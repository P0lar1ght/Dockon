//! 插件宿主里和脚本语言无关的那一半：一次插件运行的状态（[`HostCore`]）、出错记录、
//! 「这段代码在替哪一页跑」的认法。Rhai 宿主（`rhai_host`）在它上面加引擎和语法树；
//! 以后接 JS / WASM 也接在这里。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cordis::Context;
use serde_json::Value;

use dock_base::types::LogEvent;

use dock_spine::host::status_items::{StatusItem, StatusItems, StatusToken};
use dock_spine::names::{STATUS_ITEMS, TOOLS_PRE_EXECUTE};

use super::persist::same_dir;

/// 一次插件运行的状态：挂在哪、是谁、登记了什么、出过什么错、跟着哪一页走、存了什么。
pub(crate) struct HostCore {
    pub(crate) ctx: Context,
    pub(crate) plugin_id: String,
    /// 磁盘插件所在目录：`register_slot` 的 `web` 文件只能在这里面。
    pub(crate) plugin_dir: Option<PathBuf>,
    /// 这个包是不是从插件目录装载的。只有这样的包能挂那五个能否决流程的钩子；
    /// 程序侧 define 的会话包打不开。
    pub(crate) disk_backed: bool,
    /// 这次运行登记了什么（reload 回执、`cordis_inspect` 读它）。
    pub(crate) surface: super::registry::SurfaceCell,
    pub(crate) faults: Faults,
    pub(crate) last_page: LastPage,
    /// 这次运行发过卡片：停的时候要把它们的按钮摘掉（卡片本身留着）。
    pub(crate) cards_owned: std::sync::atomic::AtomicBool,
    /// 每一页上次被这颗插件叫醒的时刻：一页 5 秒内最多叫醒一次。
    pub(crate) last_wake: Mutex<HashMap<String, std::time::Instant>>,
    pub(crate) timers: Arc<std::sync::atomic::AtomicUsize>,
    /// 已经跟着用户说话的那一页走了（见 [`Host::follow_the_user`]），再起定时器不用重挂。
    pub(crate) following: std::sync::atomic::AtomicBool,
    /// `apply` 跑完了：之后起的一次性定时器记得自己是哪个会话起的。
    pub(crate) started: std::sync::atomic::AtomicBool,
    /// 持久存储的文件；`None` = 程序侧 define 的包，只在内存里。
    pub(crate) store_path: Option<PathBuf>,
    /// 见 [`RunScope::trial`]。
    pub(crate) trial: Option<Trial>,
    pub(crate) store: Mutex<Option<serde_json::Map<String, Value>>>,
    pub(crate) disposers: Mutex<Vec<cordis::Disposable>>,
    /// 这个包登记的状态项 id → 凭据：只改 / 删自己的，别的包同 id 的碰不到。
    pub(crate) statuses: Mutex<HashMap<String, StatusToken>>,
}

/// 回调出错时记一笔：日志一行、[`super::registry::Fault`]（`cordis_inspect`、插件页读它）、
/// 界面上一个报警的状态项。以前只有日志那一行，坏了的插件看着和好的一样。
#[derive(Clone)]
pub(crate) struct Faults {
    pub(crate) ctx: Context,
    pub(crate) plugin_id: String,
    pub(crate) title: String,
    pub(crate) cell: super::registry::FaultCell,
    pub(crate) status: Arc<Mutex<Option<StatusToken>>>,
}

/// 报警状态项的 id 前缀：后面是插件 id，GUI 点它打开插件页。
pub(crate) const FAULT_STATUS: &str = "plugin-fault:";

impl Faults {
    pub(crate) fn record(&self, hook: &str, message: &str) {
        eprintln!("[cordis:{}] {hook}: {message}", self.plugin_id);
        let guard = hook == TOOLS_PRE_EXECUTE;
        let now = {
            let mut cell = self.cell.lock().unwrap();
            let count = cell.as_ref().map_or(0, |f| f.count) + 1;
            match cell.as_mut() {
                // 拦截钩子的错要紧：别的回调后来出的错不盖掉它。
                Some(f) if f.guard && !guard => f.count = count,
                _ => {
                    *cell = Some(super::registry::Fault {
                        hook: hook.to_string(),
                        message: message.trim().to_string(),
                        count,
                        guard,
                    })
                }
            }
            cell.clone()
        };
        if let Some(fault) = now {
            self.alert(&fault);
        }
    }

    pub(crate) fn alert(&self, fault: &super::registry::Fault) {
        let Some(items) = self.ctx.get::<StatusItems>(STATUS_ITEMS) else {
            return;
        };
        let line = fault.message.lines().next().unwrap_or_default();
        let item = StatusItem {
            tone: if fault.guard {
                dock_base::view::Tone::Danger
            } else {
                dock_base::view::Tone::Warning
            },
            tooltip: Some(if fault.guard {
                format!(
                    "拦截检查出错，会改东西的调用都会先问你。{}：{line}",
                    fault.hook
                )
            } else {
                format!("{}：{line}", fault.hook)
            }),
            ..StatusItem::new(
                format!("{FAULT_STATUS}{}", self.plugin_id),
                format!("{} 出错", self.title),
            )
        };
        // 登记和更新在一把锁里：两页同时出错时不会登记两次。
        let mut token = self.status.lock().unwrap();
        if let Some(t) = *token {
            items.update(t, item);
            return;
        }
        let Ok((t, d)) = items.register(item) else {
            return;
        };
        let gone = d.clone();
        // 跟着这次运行走：停掉、换版就撤。已经停了（回调还在收尾）就别留下。
        if self
            .ctx
            .effect("host.fault", move |scope| {
                scope.own(d);
                Ok(())
            })
            .is_ok()
        {
            *token = Some(t);
        } else {
            gone.dispose_sync();
        }
    }
}

thread_local! {
    /// 正在处理的那条 `session/entry` 属于哪一页（或哪个子代理），见 [`Within`]。
    pub(crate) static ENTRY_PAGE: PageCell<String> = const { PageCell::new(None) };
    /// 正在跑的回调不在任何会话里（定时器、面板按钮）：算在哪一页头上，见 [`LastPage`]。
    pub(crate) static IDLE_PAGE: PageCell<Context> = const { PageCell::new(None) };
    /// 这段脚本是用户点出来的：卡片按钮、面板按钮、在网页上点了之后调的函数。
    pub(crate) static CLICKED: PageCell<()> = const { PageCell::new(None) };
}

pub(crate) type PageCell<T> = std::cell::RefCell<Option<T>>;

/// 在这个线程上跑一段脚本期间，标着它是替哪一页跑的；出作用域（含 panic 展开）就撤掉，下一段
/// 不会误认。
pub(crate) struct Within<T: 'static>(&'static std::thread::LocalKey<PageCell<T>>, Option<T>);

impl<T> Within<T> {
    pub(crate) fn enter(
        cell: &'static std::thread::LocalKey<PageCell<T>>,
        page: Option<T>,
    ) -> Self {
        Self(cell, cell.with(|p| p.replace(page)))
    }
}

impl<T> Drop for Within<T> {
    fn drop(&mut self) {
        let prev = self.1.take();
        self.0.with(|p| *p.borrow_mut() = prev);
    }
}

pub(crate) fn idle_page() -> Option<Context> {
    IDLE_PAGE.with(|p| p.borrow().clone())
}

/// 一个页身份所在会话树的根（主会话页）：子代理顺着 `parent` 往上找，认不得的是 `None`。
pub(crate) fn session_root(
    identity: &str,
    parent: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let mut id = identity.to_string();
    // 子代理最多套几层是有限的；防一个坏的 parent 链转圈。
    for _ in 0..32 {
        if dock_base::types::is_main_identity(&id) {
            return Some(id);
        }
        id = parent(&id)?;
    }
    None
}

/// 正在处理的那条 `session/entry` 是哪一页（或哪个子代理）的；没在处理是 `None`。
pub(crate) fn entry_identity() -> Option<String> {
    ENTRY_PAGE.with(|p| p.borrow().clone())
}

/// 一个页身份所属的主会话页（子代理往上找），见 [`session_root`]。
pub(crate) fn main_identity(root: &Context, identity: &str) -> Option<String> {
    let subs = root.get::<dock_spine::tools::task::Subagents>(dock_spine::names::SUBAGENTS);
    session_root(identity, |id| subs.as_ref()?.snapshot(id).map(|s| s.parent))
}

/// 会话 id 或页身份 → 那一页。没挂分页服务时只有根页。
pub(crate) fn find_page(root: &Context, target: &str) -> Option<Context> {
    use dock_spine::session::log::Sessions;
    let pages = match root.get::<dock_spine::host::tabs::Tabs>(dock_spine::names::TABS) {
        Some(tabs) => tabs.contexts(),
        None => vec![root.clone()],
    };
    pages.into_iter().find(|c| {
        c.get::<Sessions>(dock_spine::names::SESSIONS)
            .is_some_and(|s| s.identity() == target || s.live_session_id() == target)
    })
}

/// 跑命令、读文件、读密钥、问模型、发 HTTP 算哪一页的（工作目录、确认框、模型都按它）：发起这次
/// 调用的那一页；在处理 `session/entry` 时是那一条的页（子代理的算它所属的主会话）；定时器、面板
/// 按钮里是最近打过交道的那一页（[`LastPage`]）；都不是才是插件挂着的那一页。
///
/// 插件挂在根上，一律拿根的话就是第 1 页：桌面端里那一页没人看，确认框弹过去就一直挂着，工作目录
/// 也是 Dock 自己的数据目录，不是项目。
pub(super) fn page_in_charge(plugin_ctx: &Context) -> Context {
    dock_spine::tools::registry::exec_ctx()
        .or_else(|| {
            let id = main_identity(plugin_ctx, &entry_identity()?)?;
            find_page(plugin_ctx, &id)
        })
        .or_else(idle_page)
        .unwrap_or_else(|| plugin_ctx.clone())
}

/// 最近和一颗插件打过交道的主会话页：装上它的那一页，之后是钩子、工具、卡片按钮跑在的那一页；
/// 有定时器的还跟着用户说话的那一页走。没有当前会话的回调（定时器、面板按钮）都算在它头上。
///
/// 项目里的插件只认自己项目的会话：它盯的是这个项目，不该跑到、也不该叫醒别的项目。手上一个都
/// 没有（在插件页打开的开关；打过交道的那个关掉了）时，用这个项目里开着的，见 [`Self::open_here`]。
#[derive(Clone)]
pub(crate) struct LastPage {
    /// 插件挂着的那棵树，从这里找开着的会话。
    root: Context,
    page: Arc<Mutex<Option<Context>>>,
    project: Option<Arc<PathBuf>>,
}

impl LastPage {
    /// `page`：装上这颗插件的那一页。
    pub(crate) fn new(root: &Context, plugin_dir: Option<&Path>, page: Option<Context>) -> Self {
        // `<项目>/.dock/plugins/<id>`。用户级的（`~/.dock/plugins`）外形一样，不属于哪个项目。
        let user = super::persist_root(super::PersistScope::User);
        let project = plugin_dir
            .and_then(Path::parent)
            .filter(|root| root.ends_with(".dock/plugins") && !same_dir(root, &user))
            .and_then(|root| root.ancestors().nth(2))
            .map(|p| Arc::new(p.to_path_buf()));
        let last = Self {
            root: root.clone(),
            page: Arc::default(),
            project,
        };
        if let Some(page) = page {
            last.set(page);
        }
        last
    }

    /// 正在跑的是主会话页就记下它。
    pub(super) fn remember(&self) {
        if let Some(page) = main_exec_page() {
            self.set(page);
        }
    }

    pub(super) fn set(&self, page: Context) {
        let mine = self.project.as_ref().is_none_or(|project| {
            page.get::<dock_spine::session::log::Sessions>(dock_spine::names::SESSIONS)
                .is_some_and(|s| same_dir(&s.space().home, project))
        });
        if mine {
            *self.page.lock().unwrap() = Some(page);
        }
    }

    /// 关掉的会话不算。
    pub(super) fn get(&self) -> Option<Context> {
        let known = self.page.lock().unwrap().clone().filter(|page| {
            page.get::<dock_spine::session::log::Sessions>(dock_spine::names::SESSIONS)
                .is_some()
        });
        known.or_else(|| {
            let page = self.open_here()?;
            self.set(page.clone());
            Some(page)
        })
    }

    /// 这个项目里开着的会话：最近有动静的那个，都没说过话就是最后开的。不是项目插件的没有。
    pub(crate) fn open_here(&self) -> Option<Context> {
        use dock_spine::host::tabs::{TabKind, Tabs};
        let project = self.project.as_ref()?;
        let tabs = self.root.get::<Tabs>(dock_spine::names::TABS)?;
        tabs.pages()
            .into_iter()
            .filter(|(_, kind)| *kind == TabKind::Normal)
            .filter_map(|(page, _)| {
                let sessions =
                    page.get::<dock_spine::session::log::Sessions>(dock_spine::names::SESSIONS)?;
                same_dir(&sessions.space().home, project)
                    .then(|| (sessions.times().last().copied(), page))
            })
            .max_by_key(|(active, _)| *active)
            .map(|(_, page)| page)
    }
}

/// 预设的 `plugins` 名单只管第三方行为插件：自带的 `harness`（系统提示、规约、记忆……）
/// 不受它约束，写了名单的预设不该因此丢掉系统提示（同 id 盖住自带的那份也算自带的）。
pub(crate) fn preset_allows(
    presets: &dock_spine::agent::presets::AgentPresets,
    plugin_id: &str,
) -> bool {
    super::is_bundled_id(plugin_id) || presets.allows_plugin(plugin_id)
}

/// 插件目录装的插件在正在跑的那一页生效吗：看那一页预设的 `plugins` 名单（子代理
/// 继承所属预设的）。不在任何一轮里、认不出页，放行。
pub(crate) fn bound_on_exec_page(plugin_id: &str) -> bool {
    dock_spine::tools::registry::exec_ctx()
        .and_then(|c| {
            c.get::<dock_spine::agent::presets::AgentPresets>(dock_spine::names::AGENT_PRESETS)
        })
        .is_none_or(|p| preset_allows(&p, plugin_id))
}

/// 同 [`bound_on_exec_page`]，按页身份找：子代理顺着会话树找到主会话页，再看那一页的
/// 预设。找不到（页关了、没挂分页服务）放行。
pub(crate) fn bound_on_identity(root: &Context, plugin_id: &str, identity: &str) -> bool {
    main_identity(root, identity)
        .and_then(|id| find_page(root, &id))
        .and_then(|c| {
            c.get::<dock_spine::agent::presets::AgentPresets>(dock_spine::names::AGENT_PRESETS)
        })
        .is_none_or(|p| preset_allows(&p, plugin_id))
}

/// 当前执行的那一页，且是主会话页（子代理的回合不算）。
pub(crate) fn main_exec_page() -> Option<Context> {
    dock_spine::tools::registry::exec_ctx().filter(|c| {
        c.get::<dock_spine::session::log::Sessions>(dock_spine::names::SESSIONS)
            .is_some_and(|s| s.is_main())
    })
}

/// 插件持久存储的文件：`$DOCK_HOME/plugin-state/<id>-<目录指纹>.json`。按插件目录区分，
/// 不同项目里的同名插件各存各的。没有目录（程序侧 define）就不落盘。
pub(crate) fn state_path(plugin_id: &str, plugin_dir: Option<&Path>) -> Option<PathBuf> {
    use sha2::{Digest, Sha256};
    let dir = plugin_dir?;
    let canon = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let digest = Sha256::digest(canon.to_string_lossy().as_bytes());
    let short: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    Some(
        dock_base::config::dock_home()
            .join("plugin-state")
            .join(format!("{plugin_id}-{short}.json")),
    )
}

pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let dir = path.parent().ok_or("bad state path")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("plugin state: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("plugin state: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("plugin state: {e}"))
}

/// `host.history` 的一条：模型历史里的事件，形状同 `session/entry`（不带页身份）。采样那条
/// 只给正文和工具调用（用量在 `session/entry` 的 `assistant` 里）。
pub(crate) fn history_json(ev: &LogEvent) -> Option<Value> {
    match ev {
        LogEvent::LlmStream(out) => {
            let calls: Vec<Value> = out
                .tool_calls
                .iter()
                .map(|c| {
                    serde_json::json!({
                        "name": c.name,
                        "arguments": c.arguments,
                        "args": serde_json::from_str::<Value>(&c.arguments).unwrap_or(Value::Null),
                    })
                })
                .collect();
            Some(serde_json::json!({
                "kind": "assistant",
                "text": out.text,
                "tool_calls": calls,
            }))
        }
        LogEvent::User(_) | LogEvent::ToolExecute { .. } | LogEvent::SystemReminder(_) => {
            let mut entry = entry_json(ev, "", true, false)?;
            if let Some(obj) = entry.as_object_mut() {
                obj.remove("identity");
                obj.remove("main");
                obj.remove("replay");
            }
            Some(entry)
        }
        _ => None,
    }
}

/// `session/entry` 的一条（采样那条走 [`assistant_entry_json`]）。流式 delta、
/// pre-step、组装好的提示不发。
pub(crate) fn entry_json(ev: &LogEvent, identity: &str, main: bool, replay: bool) -> Option<Value> {
    let mut entry = match ev {
        LogEvent::User(msg) => serde_json::json!({ "kind": "user", "text": msg.to_string() }),
        LogEvent::ToolExecute {
            id,
            name,
            arguments,
            content,
            is_error,
            ..
        } => serde_json::json!({
            "kind": "tool",
            "name": name,
            "call_id": id,
            "arguments": arguments,
            "args": serde_json::from_str::<Value>(arguments).unwrap_or(Value::Null),
            "content": content,
            "is_error": is_error,
        }),
        LogEvent::SystemReminder(text) => serde_json::json!({ "kind": "reminder", "text": text }),
        LogEvent::Notice { kind, title, body } => serde_json::json!({
            "kind": "notice", "level": kind.as_str(), "title": title, "body": body,
        }),
        LogEvent::TurnEnd(status) => serde_json::json!({
            "kind": "turn-end",
            "status": status.as_str(),
            "error": match status {
                dock_base::types::TurnEndStatus::Failed(e) => Value::String(e.clone()),
                _ => Value::Null,
            },
        }),
        LogEvent::LlmStream(_) | LogEvent::PreStep | LogEvent::Prompt(_) => return None,
    };
    let obj = entry.as_object_mut()?;
    obj.insert("identity".into(), identity.into());
    obj.insert("main".into(), main.into());
    obj.insert("replay".into(), replay.into());
    Some(entry)
}

/// 一次采样收尾：最终文本、工具调用、用量、缓存命中率（cached / prompt）、费用。
pub(crate) fn assistant_entry_json(f: &dock_spine::session::log::LlmFinished) -> Value {
    let out = &f.output;
    let calls: Vec<Value> = out
        .tool_calls
        .iter()
        .map(|c| {
            serde_json::json!({
                "name": c.name,
                "arguments": c.arguments,
                "args": serde_json::from_str::<Value>(&c.arguments).unwrap_or(Value::Null),
            })
        })
        .collect();
    let usage = f.usage.as_ref().map(|u| {
        serde_json::json!({
            "prompt_tokens": u.prompt_tokens,
            "completion_tokens": u.completion_tokens,
            "cached_prompt_tokens": u.cached_prompt_tokens,
            "cache_creation_prompt_tokens": u.cache_creation_prompt_tokens,
            "reasoning_tokens": u.reasoning_tokens,
        })
    });
    let cache_hit = f
        .usage
        .as_ref()
        .filter(|u| u.prompt_tokens > 0)
        .map(|u| u.cached_prompt_tokens as f64 / u.prompt_tokens as f64);
    serde_json::json!({
        "kind": "assistant",
        "identity": f.identity.as_ref(),
        "main": f.main,
        "replay": false,
        "text": out.text,
        "reasoning_chars": out.reasoning.chars().count(),
        "tool_calls": calls,
        "error": out.error,
        "model": f.model,
        "usage": usage,
        "cache_hit": cache_hit,
        "elapsed_ms": f.elapsed_ms,
        "cost_usd": f.cost_usd_ticks.map(|t| t as f64 / 1e10),
    })
}

/// 试跑（`dock check plugin`）：插件存的东西读得到，写只留在内存里；定时器不排时间，记在这里，
/// 要试就各跑一次（`--tick`）。
#[derive(Clone, Default)]
pub struct Trial(pub(crate) Arc<Mutex<Vec<Tick>>>);

type Tick = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

impl Trial {
    /// 登记着的定时器各跑一次；跑的过程中新起的不算。回跑了几个，出错就停在那一个。
    pub fn run_timers(&self) -> Result<usize, String> {
        let due = std::mem::take(&mut *self.0.lock().unwrap());
        for (i, tick) in due.iter().enumerate() {
            tick().map_err(|e| format!("第 {} 个定时器：{e}", i + 1))?;
        }
        Ok(due.len())
    }
}

impl std::fmt::Debug for Trial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Trial({} 个定时器)", self.0.lock().unwrap().len())
    }
}
