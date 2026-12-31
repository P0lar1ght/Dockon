//! hooks 桥接：把 Claude Code / Codex 格式的 command hook 挂到 Dock 的控制点上。
//! 用户已经写好的 hooks 配置拿来就能用，不用学 Rhai（DSH 的 `hooks-claude-code` /
//! `hooks-codex` 是同一个思路，语义照它们对齐）。
//!
//! 它是控制点表（[`crate::runner::control`]）的又一种「脚本语言」：每个 hook 事件包成一个
//! [`crate::runner::control::ScriptFn`]，收控制点的 JSON 载荷、翻成 Claude 的 stdin、跑命令、
//! 再把回答翻成控制点认的效果。只看的事件（等人、会话结束、权限被拒、一轮失败 / 被停）
//! 直接听 spine 发的事件。哪个 hook 落在哪个控制点、能做什么见 [`events`] 和 docs/HOOKS.md。
//!
//! 和 Rhai 插件不同的三条规矩：
//! - hook 坏了（起不来、超时、非 0/2 退出码）**不拦**，只记一行——控制点上它永远「没意见」，
//!   不会触发拦截类控制点的「脚本坏了就问人」。
//! - `allow` 不绕过 Dock 的权限门——只能收紧，不能放宽。
//! - 项目里的 hooks 文件第一次跑之前要用户点头（[`trust`]），自动批准不算数。
//!
//! 读哪些文件见 [`config`]。hook 默认在回合里同步跑，会卡住这一步直到它返回（和 Claude Code
//! 一样）；命令按配置顺序一条条跑，超时（默认 10 分钟，`timeout` 改）连同它起的子进程一起杀掉。
//! 写了 `async: true` / `asyncRewake: true` 的放后台跑，见 [`background`]。

mod background;
mod events;

pub use dock_spine::host::hooks::{config, run, trust};

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cordis::{plugin, Context, Inject, Plugin};
use serde_json::{json, Value};

use dock_base::types::{LogEvent, NoticeKind};
use dock_spine::host::permissions::Permissions;
use dock_spine::host::slash::{register_commands, slash_handler, SlashCommand, SlashOutcome};
use dock_spine::names::{PERMISSIONS, SESSIONS, SLASH};
use dock_spine::session::log::Sessions;

use background::{Background, Job};
use config::{CommandHook, HookMode, Source};
use run::Outcome;

/// 条目 / 续跑票排在内建（todo 10、goal 20）和 Rhai 钩子（50）后面。
const ORDER: i32 = 55;
/// hooks 附加的上下文（docs/HARNESS-POLICY.md 第 7 节）。
pub const ITEM_ID: &str = "hooks.context";
/// `Stop` / `SubagentStop` hook 挡住收尾时的续跑票（`agent/turn-end`）。
pub const VOTE_STOP: &str = "hooks.stop";
/// `PostToolBatch` hook 拦下时停下这一轮的票（`agent/step-end`）。
pub const VOTE_BATCH: &str = "hooks.batch";
/// 控制点上记的插件 id（拒绝理由后面的「（插件 …）」）。
const PLUGIN_ID: &str = "hooks-bridge";

/// `Stop` hook 一轮里最多让它接着干几次（hook 自己该看 `stop_hook_active` 收手，这是兜底）。
const MAX_STOP_ROUNDS: usize = 8;
/// `SessionEnd` 的 hook 一共只给这么久（同 Claude Code）：关页、退出不能被它拖住。
const SESSION_END_BUDGET: Duration = Duration::from_millis(1500);

pub(crate) struct Bridge {
    root: Context,
    /// 上一次回合结束是被 `Stop` hook 拦回去的（给 hook 的 `stop_hook_active`）。
    stop_active: Mutex<HashSet<String>>,
    /// 没有现成去处的附加上下文（`PreToolUse` 的 `additionalContext`），等这一页下一次采样
    /// 前送进去。
    pending: Mutex<HashMap<String, Vec<String>>>,
    /// 这个进程里用户拒绝过的项目 hooks 文件（路径 + 内容指纹）：不再问。
    refused: Mutex<HashSet<(PathBuf, String)>>,
    /// 后台跑的 hook。
    background: Arc<Background>,
}

/// 跑一个事件要的几样：哪一页、事件名、matcher 对着的名字、事件自己的 stdin 字段。
pub(crate) struct Fire<'a> {
    pub page: &'a Context,
    pub event: &'a str,
    pub names: &'a [&'a str],
    pub extra: Value,
    /// 给 `CLAUDE_ENV_FILE`（`SessionStart`）：跑完读回普通赋值。
    pub env_file: bool,
    /// 这一批命令一共最多跑多久（`SessionEnd`）。
    pub budget: Option<Duration>,
}

impl<'a> Fire<'a> {
    pub fn new(page: &'a Context, event: &'a str, names: &'a [&'a str], extra: Value) -> Self {
        Self {
            page,
            event,
            names,
            extra,
            env_file: false,
            budget: None,
        }
    }
}

/// 跑完的结果：合并好的回答 + `CLAUDE_ENV_FILE` 里读回来的环境变量。
#[derive(Default)]
pub(crate) struct Fired {
    pub out: Outcome,
    pub env: Vec<(String, String)>,
}

impl Bridge {
    /// 发起这一步的那一页；不在任何一轮里就是根。
    fn exec_page(&self) -> Context {
        dock_spine::tools::registry::exec_ctx().unwrap_or_else(|| self.root.clone())
    }

    /// 身份是 `identity` 的那一页（子代理算它所属的主会话那一页）；找不到是根。
    fn page_of(&self, identity: &str) -> Context {
        crate::runner::host_core::main_identity(&self.root, identity)
            .and_then(|id| crate::runner::host_core::find_page(&self.root, &id))
            .unwrap_or_else(|| self.root.clone())
    }

    fn home() -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"))
    }

    fn sources(project: &Path) -> Vec<Source> {
        config::discover(
            &Self::home(),
            project,
            dock_base::config::load_hooks_import(),
        )
        .into_iter()
        .filter_map(|r| match r {
            Ok(s) => Some(s),
            Err((path, e)) => {
                eprintln!("[hooks] {}: {e}", path.display());
                None
            }
        })
        .collect()
    }

    /// 这个事件要跑的命令（按配置顺序）。项目里的文件只有点过头的才算；还没点过头、
    /// 这次又真有命令要跑的，在这一页上问一次。
    fn jobs(
        &self,
        page: &Context,
        project: &Path,
        event: &str,
        names: &[&str],
    ) -> Vec<CommandHook> {
        // 这一页的预设关了 hooks（`hooks: false`）：一条都不跑，也不问信任。
        let enabled = page
            .get::<dock_spine::agent::presets::AgentPresets>(dock_spine::names::AGENT_PRESETS)
            .is_none_or(|p| p.hooks_enabled());
        if !enabled {
            return Vec::new();
        }
        let mut out = Vec::new();
        for source in Self::sources(project) {
            let hooks = source.select(event, names);
            if hooks.is_empty() {
                continue;
            }
            if source.project && !self.trusted(page, &source) {
                continue;
            }
            out.extend(hooks);
        }
        out
    }

    fn trusted(&self, page: &Context, source: &Source) -> bool {
        if trust::is_trusted(&source.path, &source.digest) {
            return true;
        }
        let key = (source.path.clone(), source.digest.clone());
        if self.refused.lock().unwrap().contains(&key) {
            return false;
        }
        let approved = ask_trust(page, source);
        if approved {
            if let Err(e) = trust::remember(&source.path, &source.digest) {
                eprintln!("[hooks] 记不下信任：{e}");
            }
        } else {
            self.refused.lock().unwrap().insert(key);
        }
        approved
    }

    /// 跑一个事件上所有匹配的 hook，合并结论；坏了的、要停的记一行，`systemMessage`
    /// 记进这一页给人看。
    pub(crate) fn fire(&self, f: Fire) -> Fired {
        let project = dock_spine::session::cwd::session_cwd(f.page);
        let all = self.jobs(f.page, &project, f.event, f.names);
        if all.is_empty() {
            return Fired::default();
        }
        // 有总时限的（`SessionEnd`：进程马上要退了）不放后台，照常在时限里同步跑。
        let (jobs, later): (Vec<_>, Vec<_>) = all
            .into_iter()
            .partition(|j| j.mode == HookMode::Wait || f.budget.is_some());
        let sessions = f.page.get::<Sessions>(SESSIONS);
        let session_id = sessions
            .as_ref()
            .map(|s| s.live_session_id())
            .unwrap_or_default();
        let mut input = json!({
            "session_id": session_id,
            // Dock 的会话日志不是 Claude 的 transcript 格式，给空串（DSH 也是）。
            "transcript_path": "",
            "cwd": project.display().to_string(),
            "hook_event_name": f.event,
        });
        if let (Some(obj), Value::Object(extra)) = (input.as_object_mut(), f.extra) {
            obj.extend(extra);
        }
        let identity = sessions
            .as_ref()
            .map(|s| s.identity().to_string())
            .unwrap_or_default();
        for hook in later {
            self.background.launch(Job {
                identity: identity.clone(),
                event: f.event.to_string(),
                hook,
                input: input.clone(),
                project: project.clone(),
            });
        }
        if jobs.is_empty() {
            return Fired::default();
        }
        let env_file = match f.env_file.then(create_env_file) {
            Some(Ok(path)) => Some(path),
            Some(Err(e)) => {
                eprintln!("[hooks] {}: 建不了 CLAUDE_ENV_FILE，这次不给：{e}", f.event);
                None
            }
            None => None,
        };
        let started = Instant::now();
        let fired = blocking(|| {
            let mut merged = Outcome::default();
            let file = env_file
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let env: Vec<(&str, &str)> = match &env_file {
                Some(_) => vec![("CLAUDE_ENV_FILE", file.as_str())],
                None => Vec::new(),
            };
            for job in &jobs {
                let timeout = match f.budget {
                    Some(total) => {
                        let left = total.saturating_sub(started.elapsed());
                        if left.is_zero() {
                            merged
                                .errors
                                .push(format!("{}: 没时间了，没跑", job.command));
                            continue;
                        }
                        job.timeout.min(left)
                    }
                    None => job.timeout,
                };
                let r = run::run_command_env(
                    &job.command,
                    &input,
                    &project,
                    &project,
                    timeout,
                    &env,
                    None,
                );
                merged.merge(run::decode(f.event, &job.command, &r));
            }
            let mut vars = Vec::new();
            if let Some(path) = &env_file {
                if let Ok(text) = std::fs::read_to_string(path) {
                    let (got, skipped) = run::parse_env_file(&text);
                    vars = got;
                    for line in skipped {
                        merged.errors.push(format!(
                            "CLAUDE_ENV_FILE 里这一行不是普通赋值，Dock 不认：{line}"
                        ));
                    }
                }
                let _ = std::fs::remove_file(path);
            }
            Fired {
                out: merged,
                env: vars,
            }
        });
        for e in &fired.out.errors {
            eprintln!("[hooks] {}: {e}", f.event);
        }
        if let Some(reason) = &fired.out.stop {
            eprintln!(
                "[hooks] {}: hook 要求停下（continue: false）：{reason}",
                f.event
            );
        }
        if !fired.out.messages.is_empty() {
            if let Some(sessions) = f.page.get::<Sessions>(SESSIONS) {
                for message in &fired.out.messages {
                    sessions.append(LogEvent::Notice {
                        kind: NoticeKind::Other,
                        title: format!("{} hook", f.event),
                        body: message.clone(),
                    });
                }
            }
        }
        fired
    }

    fn queue_context(&self, identity: &str, context: Vec<String>) {
        if context.is_empty() {
            return;
        }
        self.pending
            .lock()
            .unwrap()
            .entry(identity.to_string())
            .or_default()
            .extend(context);
    }

    fn take_pending(&self, identity: &str) -> Option<Vec<String>> {
        self.pending.lock().unwrap().remove(identity)
    }
}

/// `CLAUDE_ENV_FILE` 给的文件：每次一个新的，跑完读回就删。读回来的内容会进这段会话里
/// 每条命令的环境，所以在共用的临时目录里要防别人抢先占位：名字随机（猜不到），独占创建
/// （`O_CREAT | O_EXCL`：已经有同名文件或符号链接就失败，不跟过去），只有自己能读写。
fn create_env_file() -> std::io::Result<PathBuf> {
    let mut last = None;
    for _ in 0..4 {
        let path =
            std::env::temp_dir().join(format!("dock-hook-env-{:032x}", rand::random::<u128>()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("建不了临时文件")))
}

/// 多线程运行时上让出 worker 再跑（hook 会阻塞）；单线程（测试）就地跑。
fn blocking<R>(f: impl FnOnce() -> R) -> R {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

/// 在这一页上问：要不要跑这个项目文件里的 hooks。自动批准、「始终允许」都不算数。
fn ask_trust(page: &Context, source: &Source) -> bool {
    let Some(perms) = page.get::<Permissions>(PERMISSIONS) else {
        return false;
    };
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return false;
    };
    if handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread {
        eprintln!(
            "[hooks] {} 还没确认过，这里问不了，先不跑",
            source.path.display()
        );
        return false;
    }
    let mut lines = vec![
        format!(
            "运行项目里的 hooks（{} 格式）：{}",
            source.dialect.label(),
            trust::one_line(&source.path.display().to_string())
        ),
        "这些命令会在本机直接跑：".into(),
    ];
    // 一条都不省，长了由界面滚动。
    for (event, groups) in &source.events {
        for g in groups {
            for h in &g.hooks {
                let matcher = match g.matcher.is_empty() {
                    true => String::new(),
                    false => format!(" [{}]", g.matcher),
                };
                let how = match h.mode.label() {
                    "" => String::new(),
                    label => format!("，{label}"),
                };
                lines.push(trust::one_line(&format!(
                    "{event}{matcher}: {}（超时 {} 秒{how}）",
                    h.command,
                    h.timeout.as_secs_f64()
                )));
            }
        }
    }
    let key = format!("hooks {}", source.path.display());
    let summary = lines.join("\n");
    blocking(|| handle.block_on(perms.request_strict(&key, &summary, None)))
}

pub fn hooks_bridge() -> Plugin {
    plugin(PLUGIN_ID, Inject::new(), |ctx, _: &()| {
        let background = Background::new(ctx.clone());
        let bridge = Arc::new(Bridge {
            root: ctx.clone(),
            stop_active: Mutex::default(),
            pending: Mutex::default(),
            refused: Mutex::default(),
            background: background.clone(),
        });
        let mut owned = events::attach_all(ctx, &bridge)?;
        // 插件卸下：后台还在跑的一起收掉。
        owned.push(cordis::Disposable::from_fn(move || background.close()));
        ctx.effect(PLUGIN_ID, move |scope| {
            for d in owned {
                scope.own(d);
            }
            Ok(())
        })?;
        Ok(None)
    })
}

/// `/hooks`：这一页生效的 hooks 配置。
pub fn hooks_command() -> Plugin {
    plugin("command-hooks", Inject::from([SLASH]), |ctx, _: &()| {
        register_commands(
            ctx,
            vec![SlashCommand::host(
                "hooks",
                "列出这个项目生效的 hooks（Dock / Claude Code / Codex 格式）",
                slash_handler(|page, _| SlashOutcome::Notice {
                    title: "hooks".into(),
                    body: describe(&dock_spine::session::cwd::session_cwd(page)),
                }),
            )],
        )?;
        Ok(None)
    })
}

/// 给人看的清单：每个文件、格式、信任状态、事件和命令数、警告，以及怎么打开别家的格式。
pub fn describe(project: &Path) -> String {
    let import = dock_base::config::load_hooks_import();
    let mut lines = Vec::new();
    let found = config::discover(&Bridge::home(), project, import);
    if found.is_empty() {
        lines.push("没有 hooks 配置。".to_string());
    }
    for item in found {
        match item {
            Err((path, e)) => lines.push(format!("✗ {}：{e}", path.display())),
            Ok(s) => {
                let trust = if !s.project {
                    "用户目录，直接生效"
                } else if trust::is_trusted(&s.path, &s.digest) {
                    "项目文件，已确认"
                } else {
                    "项目文件，第一次触发时会问你要不要跑"
                };
                lines.push(format!(
                    "{}（{} 格式，{} 条命令，{trust}）",
                    s.path.display(),
                    s.dialect.label(),
                    s.command_count()
                ));
                for (event, groups) in &s.events {
                    let hooks: Vec<_> = groups.iter().flat_map(|g| g.hooks.iter()).collect();
                    let later = hooks.iter().filter(|h| h.mode != HookMode::Wait).count();
                    match later {
                        0 => lines.push(format!("  {event}：{} 条命令", hooks.len())),
                        n => {
                            lines.push(format!("  {event}：{} 条命令（{n} 条后台跑）", hooks.len()))
                        }
                    }
                }
                for w in &s.warnings {
                    lines.push(format!("  注意：{w}"));
                }
            }
        }
    }
    lines.push(String::new());
    lines.push("读哪些文件：~/.dock/hooks.json、<项目>/.dock/hooks.json 一直读。".into());
    lines.push(format!(
        "Claude Code（~/.claude/settings.json、<项目>/.claude/settings{{,.local}}.json）：{}",
        if import.claude_code {
            "已打开"
        } else {
            "没打开——在 ~/.dock/config.toml 写 [hooks] claude_code = true"
        }
    ));
    lines.push(format!(
        "Codex（~/.codex/hooks.json、<项目>/.codex/hooks.json）：{}",
        if import.codex {
            "已打开"
        } else {
            "没打开——在 ~/.dock/config.toml 写 [hooks] codex = true"
        }
    ));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 读回来的内容会进这段会话里每条命令的环境：文件要当场独占建好（别人抢先建的同名文件、
    /// 符号链接都不认）、只有自己能读写、名字猜不到。
    #[cfg(unix)]
    #[test]
    fn env_files_are_created_private_and_unpredictable() {
        use std::os::unix::fs::PermissionsExt;
        let a = create_env_file().unwrap();
        let b = create_env_file().unwrap();
        assert_ne!(a, b);
        for path in [&a, &b] {
            let meta = std::fs::symlink_metadata(path).expect("要当场建好");
            assert!(meta.is_file());
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            assert!(
                !name.contains(&std::process::id().to_string()),
                "名字里不该有能猜的进程号：{name}"
            );
            std::fs::remove_file(path).unwrap();
        }
    }
}
