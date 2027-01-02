//! App 自动升级（Tauri updater）。
//!
//! 和 Claude Code / Apellea 一样「后台备好、重启生效」：
//! - 启动后过一会儿查一次，之后每 [`CHECK_EVERY`] 查一次；端点是 GitHub Release 的
//!   `latest.json`（tauri.conf.json 的 `plugins.updater`），包要用 `~/.tauri/dock-updater.key`
//!   签过，公钥对不上就不装（tauri-plugin-updater 强制校验）；`requireSignedVersion` 要求签名里
//!   带的版本和 `latest.json` 说的一致，拿旧版的合法包冒充新版装不上。
//! - 查到新版就在后台下载、校验，**落盘**到 `~/Library/Caches/<identifier>/updates/`
//!   （[`Stage`]：包 + 记着版本和原始清单的 `pending.json`），内存里只留路径。App 重开时从
//!   `pending.json` 恢复（`restore_update`），不重下；已经不比当前新的（装过了）就删掉。
//!   下载那一刻整个包还是在内存里过一遍（`Update::download` 只交回整份字节），写完盘就放掉。
//! - 前端：侧栏「重启更新」→ `request_restart`；空闲一阵后弹「退出并安装」→ `app_update_quit`
//!   （前端 `IdleUpdatePrompt` 判断空闲）。两条都走正常退出，[`AppUpdater::install_staged`] 在
//!   `RunEvent::Exit` 里读盘上的包装上。没点、直接退出 App 也一样装，下次打开就是新版。
//! - 整个 `.app` 一起换，里面内置的 `dock-cli` 也就跟着新了。
//! - 撤回（止损）：发布后发现有问题，维护者把那一版的 Release 改成预发布，GitHub 的「最新版」
//!   连同 `latest.json` 退回上一版。正在跑被撤回那版的 App 查到远端比自己旧，问一句 GitHub
//!   （[`is_withdrawn`]），确实撤回了就下载远端那版、照常重启装上——这是唯一会装旧版的情况。
//! - debug 构建、`DOCK_DISABLE_AUTOUPDATE=1` 不跑。
//!
//! 状态变了发 `app-update` 事件（载荷 [`UpdateStatus`]），前端也能 `app_update_status` 现取。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_updater::{Update, UpdaterExt};

/// 多久查一次。
const CHECK_EVERY: Duration = Duration::from_secs(4 * 3600);
/// 启动后等一会儿再查：别和拉起 Dock、连网关抢。
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(15);
/// 推给前端的事件名。
const EVENT: &str = "app-update";

/// 给前端看的状态。
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum UpdateStatus {
    /// 这个构建不自动升级（开发版、被环境变量关了）。
    Disabled {
        reason: String,
    },
    /// 还没查过。
    Idle,
    Checking,
    /// 查过了，已是最新。
    UpToDate {
        #[serde(rename = "checkedMs")]
        checked_ms: u64,
    },
    Downloading {
        version: String,
        /// 0–100；服务器没给大小时是 `None`。
        percent: Option<u8>,
    },
    /// 下好了，重启（或退出）就装。
    Ready {
        version: String,
        notes: Option<String>,
        /// 正在跑的这版被撤回了，这次是退回 `version`：这里是被撤回的版本。
        withdrawn: Option<String>,
    },
    Failed {
        message: String,
    },
}

/// 盘上备着的那一版：`<dir>/pending.json` 记版本和原始清单，包在旁边。
/// 写的时候先写临时名再 rename，半截的包不会被当成下好的。
#[derive(Clone, Debug)]
pub struct Stage {
    dir: PathBuf,
}

/// `pending.json`。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub version: String,
    /// 服务器回的清单原文，重开时交给 `restore_update`。
    pub raw_json: serde_json::Value,
    /// 包的文件名（在同一目录）。
    pub file: String,
    /// 这是退回旧版（当前版本被撤回了）：重开时要放行比当前旧的版本。
    #[serde(default)]
    pub downgrade: bool,
}

const PENDING: &str = "pending.json";

impl Stage {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// 存下一版：换掉之前备着的，回包的路径。
    pub fn save(
        &self,
        version: &str,
        raw_json: &serde_json::Value,
        bytes: &[u8],
        downgrade: bool,
    ) -> io::Result<PathBuf> {
        self.clear();
        fs::create_dir_all(&self.dir)?;
        let file = format!("Dock-{version}.app.tar.gz");
        let path = self.dir.join(&file);
        write_atomic(&self.dir, &path, bytes)?;
        let pending = Pending {
            version: version.to_string(),
            raw_json: raw_json.clone(),
            file,
            downgrade,
        };
        let body = serde_json::to_vec_pretty(&pending).map_err(io::Error::other)?;
        write_atomic(&self.dir, &self.dir.join(PENDING), &body)?;
        Ok(path)
    }

    /// 备着的那一版（清单和包都在才算）。
    pub fn load(&self) -> Option<(Pending, PathBuf)> {
        let raw = fs::read(self.dir.join(PENDING)).ok()?;
        let pending: Pending = serde_json::from_slice(&raw).ok()?;
        let path = self.dir.join(&pending.file);
        // 只认同一目录里的文件名，不跟着清单里写的路径跑出去。
        if Path::new(&pending.file).file_name() != Some(pending.file.as_ref()) || !path.is_file() {
            return None;
        }
        Some((pending, path))
    }

    pub fn clear(&self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn write_atomic(dir: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = dir.join(format!(
        ".{}.part",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("staged")
    ));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

struct Staged {
    update: Update,
    path: PathBuf,
    downgrade: bool,
}

#[derive(Default)]
struct Inner {
    status: Option<UpdateStatus>,
    staged: Option<Staged>,
    stage: Option<Stage>,
    /// 正在查 / 下：手动「检查更新」不叠一次。
    busy: bool,
}

/// `manage` 进 Tauri 的状态。
#[derive(Clone, Default)]
pub struct AppUpdater {
    inner: Arc<Mutex<Inner>>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 不自动升级的原因；`None` = 跑。
fn disabled_reason() -> Option<String> {
    if cfg!(debug_assertions) {
        return Some("开发构建不自动升级".into());
    }
    let off = std::env::var("DOCK_DISABLE_AUTOUPDATE").is_ok_and(|v| env_on(&v));
    off.then(|| "DOCK_DISABLE_AUTOUPDATE 关掉了自动升级".into())
}

/// 环境变量算不算「开」：和 dock-cli 一样，空、`0`、`false`（不分大小写）算关。
fn env_on(v: &str) -> bool {
    let v = v.trim();
    !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")
}

fn ready_status(update: &Update, downgrade: bool) -> UpdateStatus {
    UpdateStatus::Ready {
        version: update.version.clone(),
        notes: update.body.clone().filter(|b| !b.trim().is_empty()),
        withdrawn: downgrade.then(|| update.current_version.clone()),
    }
}

/// 远端最新版比正在跑的旧，而正在跑的是正式版：可能是被撤回了，值得问一句。
fn may_be_withdrawn(current: &semver::Version, remote: Option<&semver::Version>) -> bool {
    current.pre.is_empty() && remote.is_some_and(|r| r < current)
}

/// GitHub `releases/tags/v<版本>` 的回应 → 这一版是不是被撤回了（Release 被改成了预发布）。
/// 404（没发过的版本）、别的状态码、解析不了都按没撤回：宁可不退。
fn withdrawn_from_response(code: &str, body: &str) -> bool {
    #[derive(Deserialize)]
    struct Release {
        #[serde(default)]
        prerelease: bool,
        #[serde(default)]
        draft: bool,
    }
    code.trim() == "200"
        && serde_json::from_str::<Release>(body).is_ok_and(|r| r.prerelease && !r.draft)
}

/// 这一版是不是被撤回了（同 dock-cli 的 `is_yanked`，测试同样认 `DOCK_UPGRADE_YANKED`）。
/// 走系统自带的 curl：只是一小段 JSON，不为它再挂一套 HTTP 客户端。
async fn is_withdrawn(version: String) -> bool {
    if let Ok(list) = std::env::var("DOCK_UPGRADE_YANKED") {
        return list
            .split(',')
            .any(|v| v.trim().trim_start_matches('v') == version);
    }
    let url = format!("https://api.github.com/repos/{REPO}/releases/tags/v{version}");
    tauri::async_runtime::spawn_blocking(move || {
        let out = std::process::Command::new("curl")
            .args(["-sSL", "--connect-timeout", "20", "--max-time", "60"])
            .args(["-w", "\n%{http_code}"])
            .args(["-H", "Accept: application/vnd.github+json"])
            .args(["-H", "User-Agent: dock-gui-updater", &url])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let (body, code) = text.rsplit_once('\n')?;
        Some(withdrawn_from_response(code, body))
    })
    .await
    .ok()
    .flatten()
    .unwrap_or(false)
}

const REPO: &str = "P0lar1ght/Dockon";

/// 查失败之后显示什么。已经备好一版（盘上的包还在、退出照样装）就还是「下好了」：
/// 不能让一次断网把「重启更新」和空闲提示收掉，等到下一轮查成功才回来。
fn status_after_failure(staged: Option<UpdateStatus>, message: String) -> UpdateStatus {
    staged.unwrap_or(UpdateStatus::Failed { message })
}

impl AppUpdater {
    pub fn status(&self) -> UpdateStatus {
        self.inner
            .lock()
            .unwrap()
            .status
            .clone()
            .unwrap_or(match disabled_reason() {
                Some(reason) => UpdateStatus::Disabled { reason },
                None => UpdateStatus::Idle,
            })
    }

    fn set<R: Runtime>(&self, app: &AppHandle<R>, status: UpdateStatus) {
        let changed = {
            let mut inner = self.inner.lock().unwrap();
            let changed = inner.status.as_ref() != Some(&status);
            inner.status = Some(status.clone());
            changed
        };
        if changed {
            let _ = app.emit(EVENT, status);
        }
    }

    /// 后台定时查（`setup` 里调一次）。先把上次下好没装的认回来。
    pub fn start<R: Runtime>(&self, app: AppHandle<R>) {
        if disabled_reason().is_some() {
            return;
        }
        match app.path().app_cache_dir() {
            Ok(cache) => self.inner.lock().unwrap().stage = Some(Stage::new(cache.join("updates"))),
            Err(e) => {
                eprintln!("dock-gui: 找不到缓存目录，自动升级不跑：{e}");
                return;
            }
        }
        self.restore(&app);
        let this = self.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(FIRST_CHECK_AFTER).await;
            loop {
                this.check(&app).await;
                tokio::time::sleep(CHECK_EVERY).await;
            }
        });
    }

    /// 上次下好、还没装的那一版：还比当前新就直接备着（不重下），否则删掉。
    fn restore<R: Runtime>(&self, app: &AppHandle<R>) {
        let Some(stage) = self.inner.lock().unwrap().stage.clone() else {
            return;
        };
        let Some((pending, path)) = stage.load() else {
            stage.clear();
            return;
        };
        let downgrade = pending.downgrade;
        let updater = if downgrade {
            app.updater_builder()
                .version_comparator(|current, remote| remote.version < current)
                .build()
        } else {
            app.updater()
        };
        let restored = updater
            .ok()
            .and_then(|u| u.restore_update(pending.raw_json).ok().flatten())
            .filter(|u| u.version == pending.version);
        let Some(update) = restored else {
            stage.clear();
            return;
        };
        self.set(app, ready_status(&update, downgrade));
        self.inner.lock().unwrap().staged = Some(Staged {
            update,
            path,
            downgrade,
        });
    }

    /// 查一次；有新版就下好放着。已经备好一版、或正在查时不重复。
    pub async fn check<R: Runtime>(&self, app: &AppHandle<R>) {
        if let Some(reason) = disabled_reason() {
            self.set(app, UpdateStatus::Disabled { reason });
            return;
        }
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.busy {
                return;
            }
            inner.busy = true;
        }
        let result = self.check_inner(app).await;
        let staged = {
            let mut inner = self.inner.lock().unwrap();
            inner.busy = false;
            inner
                .staged
                .as_ref()
                .map(|s| ready_status(&s.update, s.downgrade))
        };
        if let Err(message) = result {
            if staged.is_some() {
                eprintln!("dock-gui: {message}（已下好的新版还在，照样能装）");
            }
            self.set(app, status_after_failure(staged, message));
        }
    }

    async fn check_inner<R: Runtime>(&self, app: &AppHandle<R>) -> Result<(), String> {
        let (staged, stage) = {
            let inner = self.inner.lock().unwrap();
            let staged = inner.staged.as_ref().map(|s| s.update.version.clone());
            (staged, inner.stage.clone())
        };
        let stage = stage.ok_or("找不到缓存目录，没处放下载的新版")?;
        // 已经备好一版时不闪「检查中」：侧栏的「重启更新」一直留着。
        if staged.is_none() {
            self.set(app, UpdateStatus::Checking);
        }
        // 照常只认比当前新的，顺手记下远端是哪一版。
        let seen = Arc::new(Mutex::new(None::<semver::Version>));
        let saw = seen.clone();
        let updater = app
            .updater_builder()
            .version_comparator(move |current, remote| {
                let newer = remote.version > current;
                *saw.lock().unwrap() = Some(remote.version);
                newer
            })
            .build()
            .map_err(|e| format!("更新器没配好：{e}"))?;
        let mut update = updater
            .check()
            .await
            .map_err(|e| format!("检查更新失败：{e}"))?;
        let mut downgrade = false;
        let current = app.package_info().version.clone();
        let remote = seen.lock().unwrap().clone();
        if update.is_none()
            && may_be_withdrawn(&current, remote.as_ref())
            && is_withdrawn(current.to_string()).await
        {
            let back = app
                .updater_builder()
                .version_comparator(|current, remote| remote.version < current)
                .build()
                .map_err(|e| format!("更新器没配好：{e}"))?;
            update = back
                .check()
                .await
                .map_err(|e| format!("检查更新失败：{e}"))?;
            downgrade = update.is_some();
        }
        let Some(update) = update else {
            // 远端没有比当前新的（或远端撤回了）：丢掉备着的那版。
            self.inner.lock().unwrap().staged = None;
            stage.clear();
            self.set(
                app,
                UpdateStatus::UpToDate {
                    checked_ms: now_ms(),
                },
            );
            return Ok(());
        };
        if staged.as_deref() == Some(update.version.as_str()) {
            self.set(app, ready_status(&update, downgrade));
            return Ok(());
        }
        let version = update.version.clone();
        self.set(
            app,
            UpdateStatus::Downloading {
                version: version.clone(),
                percent: Some(0),
            },
        );
        let mut got = 0usize;
        let mut last = None;
        let bytes = update
            .download(
                |chunk, total| {
                    got += chunk;
                    let percent = total.map(|t| ((got as u64 * 100) / t.max(1)).min(100) as u8);
                    // 按整 5% 推，别每个分片都发事件。
                    let bucket = percent.map(|p| p / 5);
                    if bucket != last {
                        last = bucket;
                        self.set(
                            app,
                            UpdateStatus::Downloading {
                                version: version.clone(),
                                percent,
                            },
                        );
                    }
                },
                || {},
            )
            .await
            .map_err(|e| format!("下载 v{version} 失败：{e}"))?;
        // 写盘、放掉内存里那份；旧的备份一起换掉。
        let path = stage
            .save(&version, &update.raw_json, &bytes, downgrade)
            .map_err(|e| format!("保存 v{version} 失败：{e}"))?;
        drop(bytes);
        self.set(app, ready_status(&update, downgrade));
        self.inner.lock().unwrap().staged = Some(Staged {
            update,
            path,
            downgrade,
        });
        Ok(())
    }

    /// 有备好的就装（`RunEvent::Exit` 里调：这时 Dock 进程已经收掉了）。装完不管成败都清掉：
    /// 包坏了、签名不对，留着只会下次再失败；没装上的下一轮会重新下。
    pub fn install_staged(&self) {
        let (staged, stage) = {
            let mut inner = self.inner.lock().unwrap();
            (inner.staged.take(), inner.stage.clone())
        };
        let Some(Staged { update, path, .. }) = staged else {
            return;
        };
        let result = fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| update.install(&bytes).map_err(|e| e.to_string()));
        if let Err(e) = result {
            eprintln!("dock-gui: 装 v{} 失败：{e}", update.version);
        }
        if let Some(stage) = stage {
            stage.clear();
        }
    }

    pub fn has_staged(&self) -> bool {
        self.inner.lock().unwrap().staged.is_some()
    }
}

#[tauri::command]
pub fn app_update_status(updater: tauri::State<'_, AppUpdater>) -> UpdateStatus {
    updater.status()
}

/// 「检查更新」：现在查一次（有新版会接着下载）。
#[tauri::command]
pub async fn app_update_check(
    app: AppHandle,
    updater: tauri::State<'_, AppUpdater>,
) -> Result<UpdateStatus, String> {
    updater.check(&app).await;
    Ok(updater.status())
}

/// 「重启更新」：正常退出（退出时装好）再打开。
#[tauri::command]
pub fn app_update_restart(
    app: AppHandle,
    updater: tauri::State<'_, AppUpdater>,
) -> Result<(), String> {
    if !updater.has_staged() {
        return Err("还没有下载好的新版本".into());
    }
    app.request_restart();
    Ok(())
}

/// 「退出并安装」（空闲提示）：正常退出，退出时装好，下次打开就是新版。
#[tauri::command]
pub fn app_update_quit(
    app: AppHandle,
    updater: tauri::State<'_, AppUpdater>,
) -> Result<(), String> {
    if !updater.has_staged() {
        return Err("还没有下载好的新版本".into());
    }
    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_serializes_for_the_front_end() {
        let ready = UpdateStatus::Ready {
            version: "0.4.1".into(),
            notes: None,
            withdrawn: Some("0.4.2".into()),
        };
        assert_eq!(
            serde_json::to_value(&ready).unwrap(),
            serde_json::json!({ "state": "ready", "version": "0.4.1", "notes": null, "withdrawn": "0.4.2" })
        );
        let done = UpdateStatus::UpToDate { checked_ms: 5 };
        assert_eq!(
            serde_json::to_value(&done).unwrap(),
            serde_json::json!({ "state": "upToDate", "checkedMs": 5 })
        );
    }

    #[test]
    fn debug_builds_do_not_update() {
        // 测试就是 debug 构建。
        assert!(disabled_reason().is_some());
        assert!(matches!(
            AppUpdater::default().status(),
            UpdateStatus::Disabled { .. }
        ));
    }

    #[test]
    fn a_failed_check_keeps_the_staged_update_ready() {
        let ready = UpdateStatus::Ready {
            version: "0.4.2".into(),
            notes: None,
            withdrawn: None,
        };
        assert_eq!(
            status_after_failure(Some(ready.clone()), "检查更新失败：离线".into()),
            ready
        );
        assert_eq!(
            status_after_failure(None, "检查更新失败：离线".into()),
            UpdateStatus::Failed {
                message: "检查更新失败：离线".into()
            }
        );
    }

    #[test]
    fn only_a_released_version_newer_than_the_remote_may_be_withdrawn() {
        let v = |s: &str| semver::Version::parse(s).unwrap();
        assert!(may_be_withdrawn(&v("0.4.2"), Some(&v("0.4.1"))));
        assert!(!may_be_withdrawn(&v("0.4.1"), Some(&v("0.4.1"))));
        assert!(!may_be_withdrawn(&v("0.4.1"), Some(&v("0.4.2"))));
        assert!(!may_be_withdrawn(&v("0.5.0-rc.1"), Some(&v("0.4.1"))));
        assert!(!may_be_withdrawn(&v("0.4.2"), None));
    }

    #[test]
    fn a_release_turned_into_a_prerelease_counts_as_withdrawn() {
        let body =
            r#"{ "tag_name": "v0.4.2", "author": { "prerelease": false }, "prerelease": true }"#;
        assert!(withdrawn_from_response("200", body));
        assert!(!withdrawn_from_response(
            "200",
            r#"{ "prerelease": false }"#
        ));
        assert!(!withdrawn_from_response(
            "200",
            r#"{ "prerelease": true, "draft": true }"#
        ));
        // 没发过的版本（本机编的）、出错、乱码：都不退。
        assert!(!withdrawn_from_response(
            "404",
            r#"{ "message": "Not Found" }"#
        ));
        assert!(!withdrawn_from_response("403", body));
        assert!(!withdrawn_from_response("200", "<html>"));
    }

    #[test]
    fn disable_switch_reads_like_the_cli() {
        for off in ["", " ", "0", "false", "FALSE", "False"] {
            assert!(!env_on(off), "{off:?}");
        }
        for on in ["1", "true", "yes"] {
            assert!(env_on(on), "{on:?}");
        }
    }

    #[test]
    fn a_staged_rollback_is_remembered_across_a_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let stage = Stage::new(tmp.path().join("updates"));
        stage
            .save(
                "0.4.1",
                &serde_json::json!({ "version": "0.4.1" }),
                b"x",
                true,
            )
            .unwrap();
        assert!(
            Stage::new(tmp.path().join("updates"))
                .load()
                .unwrap()
                .0
                .downgrade
        );
        // 0.4.1 写的 pending.json 没有这个字段：照旧当成升级。
        let dir = tmp.path().join("old");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("Dock-0.4.2.app.tar.gz"), b"x").unwrap();
        fs::write(
            dir.join(PENDING),
            r#"{ "version": "0.4.2", "raw_json": {}, "file": "Dock-0.4.2.app.tar.gz" }"#,
        )
        .unwrap();
        assert!(!Stage::new(dir).load().unwrap().0.downgrade);
    }

    #[test]
    fn staged_package_lives_on_disk_and_survives_a_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let stage = Stage::new(tmp.path().join("updates"));
        assert!(stage.load().is_none());
        let manifest = serde_json::json!({ "version": "0.4.1" });
        let path = stage.save("0.4.1", &manifest, b"package", false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"package");
        // 「重开 App」：另起一个 Stage 也认得出来。
        let (pending, again) = Stage::new(tmp.path().join("updates")).load().unwrap();
        assert_eq!(pending.version, "0.4.1");
        assert_eq!(pending.raw_json, manifest);
        assert!(!pending.downgrade);
        assert_eq!(again, path);
        // 换成更新的一版：旧包不留。
        let newer = stage.save("0.4.2", &manifest, b"newer", false).unwrap();
        assert!(!path.exists());
        assert_eq!(stage.load().unwrap().1, newer);
        let leftovers: Vec<_> = fs::read_dir(tmp.path().join("updates"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers.len(), 2, "只该有包和 pending.json：{leftovers:?}");
        stage.clear();
        assert!(stage.load().is_none());
    }

    #[test]
    fn missing_package_or_escaping_file_name_is_not_staged() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("updates");
        let stage = Stage::new(dir.clone());
        let path = stage
            .save("0.4.1", &serde_json::json!({}), b"x", false)
            .unwrap();
        fs::remove_file(&path).unwrap();
        assert!(stage.load().is_none(), "包没了不算备好");
        fs::write(tmp.path().join("outside"), b"x").unwrap();
        let pending = Pending {
            version: "0.4.1".into(),
            raw_json: serde_json::json!({}),
            file: "../outside".into(),
            downgrade: false,
        };
        fs::write(dir.join(PENDING), serde_json::to_vec(&pending).unwrap()).unwrap();
        assert!(stage.load().is_none(), "清单里的路径不能指到目录外");
    }
}
