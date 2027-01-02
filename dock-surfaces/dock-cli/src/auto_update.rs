//! 后台自动升级：`auto-update` 插件。
//!
//! 做法对齐 Claude Code 的原生安装：后台查到新版就下载、校验、原子替换
//! `~/.local/bin/dock`（与 `dock upgrade` 同一条路径），正在跑的进程拿的还是旧文件，
//! **下次启动生效**；底栏挂一个状态项说「vX 待重启」。
//!
//! - 多久查一次：[`CHECK_EVERY`]；结果缓存在 `$DOCK_HOME/update.json`，同一台机器上
//!   多个 dock 进程共用，没到点不上网（和 Codex 的 `version.json` 一样）。
//! - 谁来装：`$DOCK_HOME/update.lock` 上的非阻塞排他锁，拿到的那个进程查 + 装，
//!   其余只读缓存。
//! - 装失败：记进 `update.json`，同一个版本 [`CHECK_EVERY`] 内不再重下；状态项变成
//!   「新版 vX」，说明里带原因和 `dock upgrade`。
//! - 什么时候整个不跑（[`update_plan`]）：`[update] mode = "off"`、`DOCK_DISABLE_AUTOUPDATE=1`、
//!   设了 `DOCK_VERSION`（钉了版本）、debug 构建、或当前跑的不是安装目录里那份
//!   （cargo 编的、桌面 App 里内置的 `dock-cli`、别的宿主拷走的）——那些有各自的升级路径，
//!   替换 `~/.local/bin/dock` 对它们没用还会误导。
//! - `mode = "notify"`：只查、只提示，和 Codex 一样让用户自己跑 `dock upgrade`。
//!
//! 全程不往终端写字：TUI 占着整个屏幕，一行 stderr 就会把画面弄花。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cordis::{plugin, Context, Disposable, Inject, Plugin};
use dock_base::config::{dock_home, load_update_mode, UpdateMode};
use dock_base::view::Tone;
use dock_spine::host::status_items::StatusToken;
use dock_spine::{StatusItem, StatusItems, STATUS_ITEMS};
use serde::{Deserialize, Serialize};

use crate::setup::upgrade::{
    install_dir, install_release, is_remote_newer, normalize_tag, resolve_remote_version, Channel,
};

/// 多久查一次远端（也是装失败后同一版本的重试间隔）。
pub const CHECK_EVERY: Duration = Duration::from_secs(4 * 3600);
/// `$DOCK_HOME` 下的缓存文件。
pub const UPDATE_STATE_FILE: &str = "update.json";
const UPDATE_LOCK_FILE: &str = "update.lock";
/// 底栏状态项的 id。
pub const UPDATE_STATUS_ID: &str = "dock.update";

/// `update.json`：上次查的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateState {
    /// 上次成功问到远端的时刻（毫秒）。
    #[serde(default)]
    pub checked_ms: u64,
    /// 远端最新版本（不带 `v`）。
    #[serde(default)]
    pub latest: Option<String>,
    /// 上次查或装失败的原因；成功后清掉。
    #[serde(default)]
    pub error: Option<String>,
    /// 上次装失败的是哪个版本、什么时候：同一版本隔 [`CHECK_EVERY`] 才重下。
    #[serde(default)]
    pub failed_version: Option<String>,
    #[serde(default)]
    pub failed_ms: u64,
}

/// 要给用户看的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateNotice {
    /// 新版已经装到磁盘上，重启生效。
    Installed { version: String },
    /// 有新版但没装（`notify`，或装失败了）。
    Available {
        version: String,
        error: Option<String>,
    },
}

impl UpdateNotice {
    fn item(&self) -> StatusItem {
        let current = env!("CARGO_PKG_VERSION");
        match self {
            Self::Installed { version } => StatusItem {
                tone: Tone::Success,
                tooltip: Some(format!(
                    "已在后台装好 dock v{version}（当前 v{current}），重启 dock 生效"
                )),
                ..StatusItem::new(UPDATE_STATUS_ID, format!("v{version} 待重启"))
            },
            Self::Available { version, error } => {
                let mut tip =
                    format!("有新版 dock v{version}（当前 v{current}）：运行 dock upgrade 安装");
                if let Some(e) = error {
                    tip.push_str(&format!("。自动安装没成功：{e}"));
                }
                StatusItem {
                    tone: Tone::Accent,
                    tooltip: Some(tip),
                    ..StatusItem::new(UPDATE_STATUS_ID, format!("新版 v{version}"))
                }
            }
        }
    }
}

/// 这个进程怎么升级。
#[derive(Debug, Clone)]
pub struct UpdatePlan {
    pub mode: UpdateMode,
    /// 装到哪个目录（里面的 `dock`）。
    pub install_dir: PathBuf,
    /// 正在跑的版本。
    pub current: String,
}

/// 这个进程要不要自动升级；`None` = 整个不跑（条件见模块文档）。
pub fn update_plan() -> Option<UpdatePlan> {
    if cfg!(debug_assertions) || env_set("DOCK_DISABLE_AUTOUPDATE") || env_set("DOCK_VERSION") {
        return None;
    }
    let (mode, _) = load_update_mode();
    if mode == UpdateMode::Off {
        return None;
    }
    let dir = install_dir().ok()?;
    let exe = std::env::current_exe().ok()?;
    if !same_file(&exe, &dir.join("dock")) {
        return None;
    }
    Some(UpdatePlan {
        mode,
        install_dir: dir,
        current: env!("CARGO_PKG_VERSION").to_string(),
    })
}

fn env_set(key: &str) -> bool {
    std::env::var(key)
        .map(|v| {
            let v = v.trim();
            !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")
        })
        .unwrap_or(false)
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn read_state(home: &Path) -> UpdateState {
    fs::read_to_string(home.join(UPDATE_STATE_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_state(home: &Path, state: &UpdateState) -> io::Result<()> {
    let body = serde_json::to_string_pretty(state).map_err(io::Error::other)?;
    let mut tmp = tempfile::NamedTempFile::new_in(home)?;
    io::Write::write_all(&mut tmp, body.as_bytes())?;
    tmp.persist(home.join(UPDATE_STATE_FILE))
        .map(|_| ())
        .map_err(|e| e.error)
}

/// `a` 比 `b` 新；解析不了按「不新」算（不猜，猜错会装错包）。
fn newer(a: &str, b: &str) -> bool {
    is_remote_newer(b, a).unwrap_or(false)
}

/// 安装目录里那份 dock 的版本（`dock --version` → `dock 0.4.1`）。
fn disk_version(install_dir: &Path) -> Option<String> {
    let out = std::process::Command::new(install_dir.join("dock"))
        .arg("--version")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .last()
        .map(|v| v.trim_start_matches('v').to_string())
}

/// 跑一轮（阻塞：上网、下载、换文件）：到点就查，有新版且该装就装，回要给用户看的。
pub fn run_once(plan: &UpdatePlan, home: &Path, now: u64) -> Option<UpdateNotice> {
    let every = CHECK_EVERY.as_millis() as u64;
    fs::create_dir_all(home).ok()?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join(UPDATE_LOCK_FILE))
        .ok()?;
    // 别的进程正在查 / 装：只看缓存，不抢。
    let held = lock.try_lock().is_ok();
    let mut state = read_state(home);
    if held {
        // 从没查过、时钟往回拨了、或到点了。
        let due =
            state.checked_ms == 0 || state.checked_ms > now || now - state.checked_ms >= every;
        if due {
            match resolve_remote_version(Channel::from_env()) {
                Ok(tag) => {
                    state.checked_ms = now;
                    state.latest = Some(tag.trim_start_matches('v').to_string());
                    state.error = None;
                }
                // 上不了网：留着上次的结果，下一轮再问。
                Err(e) => state.error = Some(e.to_string()),
            }
            let _ = write_state(home, &state);
        }
    }
    let latest = state.latest.clone()?;
    if !newer(&latest, &plan.current) {
        return None;
    }
    let on_disk = |dir: &Path| disk_version(dir).is_some_and(|v| !newer(&latest, &v));
    if on_disk(&plan.install_dir) {
        return Some(UpdateNotice::Installed { version: latest });
    }
    let backoff = state.failed_version.as_deref() == Some(latest.as_str())
        && state.failed_ms <= now
        && now - state.failed_ms < every;
    if held && plan.mode == UpdateMode::Install && !backoff {
        match install_release(&normalize_tag(&latest), &plan.install_dir, false) {
            Ok(_) => {
                state.error = None;
                state.failed_version = None;
                state.failed_ms = 0;
                let _ = write_state(home, &state);
                return Some(UpdateNotice::Installed { version: latest });
            }
            Err(e) => {
                state.error = Some(e.to_string());
                state.failed_version = Some(latest.clone());
                state.failed_ms = now;
                let _ = write_state(home, &state);
            }
        }
    }
    let error = if plan.mode == UpdateMode::Install {
        state.error
    } else {
        None
    };
    Some(UpdateNotice::Available {
        version: latest,
        error,
    })
}

type Shown = Arc<Mutex<Option<(StatusToken, Disposable)>>>;

/// 把结果挂到底栏（`"status.items"` 在调用点现查）。
fn show(ctx: &Context, shown: &Shown, notice: Option<&UpdateNotice>) {
    let mut slot = shown.lock().unwrap();
    let Some(notice) = notice else {
        if let Some((_, d)) = slot.take() {
            d.dispose_sync();
        }
        return;
    };
    let Some(items) = ctx.get::<StatusItems>(STATUS_ITEMS) else {
        return;
    };
    let item = notice.item();
    if let Some((token, _)) = slot.as_ref() {
        if items.update(*token, item.clone()) {
            return;
        }
    }
    if let Ok(reg) = items.register(item) {
        if let Some((_, old)) = slot.replace(reg) {
            old.dispose_sync();
        }
    }
}

/// `auto-update` 插件：按 [`update_plan`] 决定跑不跑。
pub fn auto_update() -> Plugin {
    plugin("auto-update", Inject::new(), |ctx, _: &()| {
        let Some(plan) = update_plan() else {
            return Ok(None);
        };
        start(ctx, plan, dock_home(), CHECK_EVERY)
    })
}

/// 同 [`auto_update`]，升级计划、`$DOCK_HOME` 和间隔由调用方给（测试用）。
pub fn auto_update_with(plan: UpdatePlan, home: PathBuf, every: Duration) -> Plugin {
    plugin("auto-update", Inject::new(), move |ctx, _: &()| {
        start(ctx, plan.clone(), home.clone(), every)
    })
}

fn start(
    ctx: &Context,
    plan: UpdatePlan,
    home: PathBuf,
    every: Duration,
) -> cordis::Result<Option<Disposable>> {
    let shown = Shown::default();
    let task_ctx = ctx.clone();
    let task_shown = shown.clone();
    let plan = Arc::new(plan);
    let task = tokio::spawn(async move {
        loop {
            let (p, h) = (plan.clone(), home.clone());
            let notice = tokio::task::spawn_blocking(move || run_once(&p, &h, now_ms()))
                .await
                .ok()
                .flatten();
            show(&task_ctx, &task_shown, notice.as_ref());
            tokio::time::sleep(every).await;
        }
    });
    ctx.effect("auto-update-task", move |scope| {
        scope.own(Disposable::from_fn(move || {
            task.abort();
            if let Some((_, d)) = shown.lock().unwrap().take() {
                d.dispose_sync();
            }
        }));
        Ok(())
    })?;
    Ok(None)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use dock_base::test_env;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    const TARGETS: [&str; 3] = [
        "aarch64-apple-darwin",
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
    ];

    /// 假的 dock：只会回 `--version`。
    fn fake_dock(path: &Path, version: &str) {
        fs::write(
            path,
            format!("#!/bin/sh\n[ \"$1\" = --version ] && echo 'dock {version}'\n"),
        )
        .unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// 一个假的 Release 目录（`DOCK_BASE_URL=file://…`）。
    fn fake_release(dir: &Path, version: &str) {
        let stage = dir.join("stage");
        fs::create_dir_all(&stage).unwrap();
        fake_dock(&stage.join("dock"), version);
        for target in TARGETS {
            let file = format!("dock-{target}.tar.gz");
            let ok = Command::new("tar")
                .arg("-czf")
                .arg(dir.join(&file))
                .arg("-C")
                .arg(&stage)
                .arg("dock")
                .status()
                .unwrap()
                .success();
            assert!(ok);
            let sum = Sha256::digest(fs::read(dir.join(&file)).unwrap());
            fs::write(
                dir.join(format!("{file}.sha256")),
                format!("{sum:x}  {file}\n"),
            )
            .unwrap();
        }
    }

    struct Rig {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        bin: PathBuf,
        release: PathBuf,
    }

    fn rig(installed: &str) -> Rig {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let bin = tmp.path().join("bin");
        let release = tmp.path().join("release");
        for d in [&home, &bin, &release] {
            fs::create_dir_all(d).unwrap();
        }
        fake_dock(&bin.join("dock"), installed);
        Rig {
            _tmp: tmp,
            home,
            bin,
            release,
        }
    }

    fn plan(rig: &Rig, mode: UpdateMode, current: &str) -> UpdatePlan {
        UpdatePlan {
            mode,
            install_dir: rig.bin.clone(),
            current: current.into(),
        }
    }

    /// 终端底栏每个状态项最多 20 列（dock-tui `status_items::MAX_ITEM`），超了被截成「重启…」。
    #[test]
    fn status_text_fits_the_terminal_status_bar() {
        let width = |s: &str| {
            s.chars()
                .map(|c| if c > '\u{2e80}' { 2 } else { 1 })
                .sum::<usize>()
        };
        for version in ["0.4.2", "0.10.12", "1.2.3-rc.1"] {
            for notice in [
                UpdateNotice::Installed {
                    version: version.into(),
                },
                UpdateNotice::Available {
                    version: version.into(),
                    error: None,
                },
            ] {
                let text = notice.item().text;
                assert!(width(&text) <= 20, "{text} 占 {} 列", width(&text));
            }
        }
    }

    #[test]
    fn installs_a_newer_release_and_says_restart() {
        let rig = rig("0.4.0");
        fake_release(&rig.release, "0.4.1");
        let _env = test_env::scoped()
            .set("DOCK_UPGRADE_REMOTE_VERSION", "v0.4.1")
            .set("DOCK_BASE_URL", format!("file://{}", rig.release.display()))
            .remove("DOCK_CHANNEL");
        let p = plan(&rig, UpdateMode::Install, "0.4.0");
        let notice = run_once(&p, &rig.home, 1_000);
        assert_eq!(
            notice,
            Some(UpdateNotice::Installed {
                version: "0.4.1".into()
            })
        );
        assert_eq!(disk_version(&rig.bin).as_deref(), Some("0.4.1"));
        let state = read_state(&rig.home);
        assert_eq!(state.latest.as_deref(), Some("0.4.1"));
        assert_eq!(state.checked_ms, 1_000);
        assert_eq!(state.error, None);
    }

    #[test]
    fn notify_mode_only_reports() {
        let rig = rig("0.4.0");
        fake_release(&rig.release, "0.4.1");
        let _env = test_env::scoped()
            .set("DOCK_UPGRADE_REMOTE_VERSION", "0.4.1")
            .set("DOCK_BASE_URL", format!("file://{}", rig.release.display()))
            .remove("DOCK_CHANNEL");
        let p = plan(&rig, UpdateMode::Notify, "0.4.0");
        let notice = run_once(&p, &rig.home, 1_000);
        assert_eq!(
            notice,
            Some(UpdateNotice::Available {
                version: "0.4.1".into(),
                error: None
            })
        );
        assert_eq!(disk_version(&rig.bin).as_deref(), Some("0.4.0"));
    }

    #[test]
    fn cached_check_is_not_repeated_before_it_is_due() {
        let rig = rig("0.4.0");
        let _env = test_env::scoped()
            .set("DOCK_UPGRADE_REMOTE_VERSION", "0.4.0")
            .remove("DOCK_CHANNEL");
        let p = plan(&rig, UpdateMode::Notify, "0.4.0");
        assert_eq!(run_once(&p, &rig.home, 1_000), None);
        assert_eq!(read_state(&rig.home).checked_ms, 1_000);
        // 没到点：远端变了也不问。
        std::env::set_var("DOCK_UPGRADE_REMOTE_VERSION", "0.5.0");
        assert_eq!(run_once(&p, &rig.home, 2_000), None);
        assert_eq!(read_state(&rig.home).checked_ms, 1_000);
        // 到点了才问。
        let later = 1_000 + CHECK_EVERY.as_millis() as u64;
        assert!(matches!(
            run_once(&p, &rig.home, later),
            Some(UpdateNotice::Available { ref version, .. }) if version == "0.5.0"
        ));
    }

    #[test]
    fn failed_install_is_reported_and_not_retried_at_once() {
        let rig = rig("0.4.0");
        // 没有 Release 产物：下载失败。
        let _env = test_env::scoped()
            .set("DOCK_UPGRADE_REMOTE_VERSION", "0.4.1")
            .set("DOCK_BASE_URL", format!("file://{}", rig.release.display()))
            .remove("DOCK_CHANNEL");
        let p = plan(&rig, UpdateMode::Install, "0.4.0");
        let Some(UpdateNotice::Available { version, error }) = run_once(&p, &rig.home, 1_000)
        else {
            panic!("装失败应提示可手动升级");
        };
        assert_eq!(version, "0.4.1");
        assert!(error.unwrap().contains("复制本地产物失败"));
        assert_eq!(
            read_state(&rig.home).failed_version.as_deref(),
            Some("0.4.1")
        );
        // 产物补上了，但还在退避期：不重下。
        fake_release(&rig.release, "0.4.1");
        run_once(&p, &rig.home, 2_000);
        assert_eq!(disk_version(&rig.bin).as_deref(), Some("0.4.0"));
        // 过了退避期再装。
        let later = 1_000 + CHECK_EVERY.as_millis() as u64;
        assert_eq!(
            run_once(&p, &rig.home, later),
            Some(UpdateNotice::Installed {
                version: "0.4.1".into()
            })
        );
    }

    #[test]
    fn another_process_holding_the_lock_is_left_alone() {
        let rig = rig("0.4.0");
        fake_release(&rig.release, "0.4.1");
        let _env = test_env::scoped()
            .set("DOCK_UPGRADE_REMOTE_VERSION", "0.4.1")
            .set("DOCK_BASE_URL", format!("file://{}", rig.release.display()))
            .remove("DOCK_CHANNEL");
        let holder = fs::File::create(rig.home.join(UPDATE_LOCK_FILE)).unwrap();
        holder.lock().unwrap();
        let p = plan(&rig, UpdateMode::Install, "0.4.0");
        // 没缓存、也没拿到锁：什么都不做。
        assert_eq!(run_once(&p, &rig.home, 1_000), None);
        assert_eq!(disk_version(&rig.bin).as_deref(), Some("0.4.0"));
        assert_eq!(read_state(&rig.home), UpdateState::default());
    }

    #[test]
    fn a_newer_binary_already_on_disk_needs_only_a_restart() {
        // 别的进程（或手动 dock upgrade）已经装好了。
        let rig = rig("0.4.1");
        let _env = test_env::scoped()
            .set("DOCK_UPGRADE_REMOTE_VERSION", "0.4.1")
            .remove("DOCK_CHANNEL");
        let p = plan(&rig, UpdateMode::Notify, "0.4.0");
        assert_eq!(
            run_once(&p, &rig.home, 1_000),
            Some(UpdateNotice::Installed {
                version: "0.4.1".into()
            })
        );
    }

    #[tokio::test]
    async fn plugin_puts_the_notice_on_the_status_bar_and_removes_it_on_unload() {
        let rig = rig("0.4.0");
        fake_release(&rig.release, "0.4.1");
        let _env = test_env::scoped()
            .set("DOCK_UPGRADE_REMOTE_VERSION", "0.4.1")
            .set("DOCK_BASE_URL", format!("file://{}", rig.release.display()))
            .remove("DOCK_CHANNEL");
        let root = Context::new();
        root.plugin(dock_spine::status_items(), ())
            .unwrap()
            .wait()
            .await
            .unwrap();
        let p = plan(&rig, UpdateMode::Install, "0.4.0");
        let fiber = root
            .plugin(
                auto_update_with(p, rig.home.clone(), Duration::from_secs(3600)),
                (),
            )
            .unwrap();
        fiber.wait().await.unwrap();
        let items = root.require::<StatusItems>(STATUS_ITEMS).unwrap();
        let mut found = None;
        for _ in 0..200 {
            found = items.list().into_iter().find(|i| i.id == UPDATE_STATUS_ID);
            if found.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let item = found.expect("装好后底栏应有更新提示");
        assert_eq!(item.text, "v0.4.1 待重启");
        assert_eq!(item.tone, Tone::Success);
        fiber.dispose().await.unwrap();
        assert!(items.list().iter().all(|i| i.id != UPDATE_STATUS_ID));
    }
}
