//! Dock App：插件自己的网页界面（`docs/DOCK-APP.md`）。
//!
//! App 挂在同 id 的插槽上（[`crate::SlotHandler::app`]）：入口、标题、终端里的那段文字、
//! 状态项的跳转都沿用插槽那一套。这里管插槽没有的三样：
//!
//! - 网页文件：插件目录里的一个子目录，列清单（带内容哈希）、分块读。桌面端可能连着
//!   远程的 Dock，文件都经网关取，不能给路径；
//! - 网页能调的函数：[`call`] 在阻塞线程上跑，替网页所在的那一页跑（权限门、会话身份按它算）；
//! - 脚本往外说的两件事：推送（[`APP_EVENT`]）和请桌面端打开（[`APP_OPEN`]）。

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use cordis::Context;
use serde_json::Value;

use crate::tools::registry::with_exec_ctx;

/// 一个 App 最多这么多文件。
pub const MAX_FILES: usize = 500;
/// 单个文件最大多少。
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// 全部文件加起来最大多少。
pub const MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
/// 一次调用的参数、结果各最大多少（JSON 文本）。脚本引擎里一个值的文字总量也是这个数。
pub const MAX_CALL_BYTES: usize = 1024 * 1024;
pub(crate) const TOO_LARGE: &str = "结果超过 1 MB：分几次取";
/// 一条推送最大多少（JSON 文本）。
pub const MAX_EVENT_BYTES: usize = 64 * 1024;

/// 网页能用的一个文件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppFile {
    /// 相对网页目录，`/` 分隔。
    pub path: String,
    pub size: u64,
    /// 内容哈希：没变的文件客户端不用再取。
    pub hash: String,
    pub mime: &'static str,
}

/// 网页调函数没成。`code` 给程序认，`message` 给人看。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppCallError {
    pub code: &'static str,
    pub message: String,
}

impl AppCallError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// 插件登记的 App。Rhai 脚本（或测试）实现它。
pub trait AppHandler: Send + Sync {
    /// 入口网页，相对网页目录。
    fn entry(&self) -> String;
    fn dir(&self) -> &AppDir;
    /// 网页能调的函数名。
    fn functions(&self) -> Vec<String>;
    /// 调一个函数。会占住线程（脚本是同步的）：经 [`call`] 调，别直接在异步里调。
    /// `clicked`：用户在网页上点出来的（不是网页自己打开时、定时调的）。
    fn call(&self, name: &str, args: Value, clicked: bool) -> Result<Value, AppCallError>;
}

/// 脚本推给网页的一条。
#[derive(Clone, Debug, PartialEq)]
pub struct AppEvent {
    pub id: String,
    pub name: String,
    pub data: Value,
}

/// 脚本请桌面端打开它的 App。
#[derive(Clone)]
pub struct AppOpen {
    pub id: String,
    /// 替哪一页跑的时候要打开的；不在任何一页里就是 `None`。
    pub page: Option<Context>,
}

/// 网页在 `page` 那一页里调 App 的函数。没有这一页（独立窗）由插件自己定按哪一页算。
pub async fn call(
    app: Arc<dyn AppHandler>,
    name: String,
    args: Value,
    page: Option<Context>,
    clicked: bool,
) -> Result<Value, AppCallError> {
    if !app.functions().contains(&name) {
        return Err(AppCallError::new(
            "no_function",
            format!("插件没有登记函数 {name}"),
        ));
    }
    if args.to_string().len() > MAX_CALL_BYTES {
        return Err(AppCallError::new("too_large", "参数超过 1 MB"));
    }
    let result = tokio::task::spawn_blocking(move || {
        let run = || app.call(&name, args, clicked);
        match &page {
            Some(page) => with_exec_ctx(page, run),
            None => run(),
        }
    })
    .await
    .map_err(|e| AppCallError::new("app_error", format!("函数没跑完：{e}")))??;
    if result.to_string().len() > MAX_CALL_BYTES {
        return Err(AppCallError::new("too_large", TOO_LARGE));
    }
    Ok(result)
}

/// App 的网页目录：插件目录里的一个子目录。
#[derive(Clone, Debug)]
pub struct AppDir {
    root: PathBuf,
}

impl AppDir {
    /// `page`（如 `app/index.html`）所在的目录。回（目录，入口相对目录的路径）。
    pub fn of_page(plugin_dir: &Path, page: &str) -> Result<(Self, String), String> {
        let rel = Path::new(page.trim());
        if page.trim().is_empty() || !only_names(rel) {
            return Err(format!("page 要写插件目录里的相对路径：{page}"));
        }
        let (Some(parent), Some(name)) = (rel.parent(), rel.file_name().and_then(|n| n.to_str()))
        else {
            return Err(format!("page 要写插件目录里的相对路径：{page}"));
        };
        // 整个目录都交给网页：放在插件目录顶层就会把脚本和清单一起交出去。
        if parent.as_os_str().is_empty() {
            return Err(format!(
                "网页要放在插件目录的子目录里（比如 app/{name}），整个子目录都会交给网页"
            ));
        }
        let plugin_dir = plugin_dir
            .canonicalize()
            .map_err(|e| format!("插件目录：{e}"))?;
        let root = plugin_dir
            .join(parent)
            .canonicalize()
            .map_err(|e| format!("网页目录 {}：{e}", parent.display()))?;
        if !root.starts_with(&plugin_dir) || root == plugin_dir {
            return Err(format!("网页目录要在插件目录里：{}", parent.display()));
        }
        let dir = Self { root };
        dir.resolve(name)
            .map_err(|_| format!("没有找到网页 {page}"))?;
        Ok((dir, name.to_string()))
    }

    /// `real`（规范化过的路径）能不能给网页：在网页目录里，一路上没有点开头的名字。看的是最后指到
    /// 哪儿，所以换个名字的软链也绕不过去。
    fn serves(&self, real: &Path) -> bool {
        real.strip_prefix(&self.root).is_ok_and(|rel| {
            rel.iter()
                .all(|part| !part.to_string_lossy().starts_with('.'))
        })
    }

    /// 网页能用的文件，按路径排好。点开头的、指到目录外面的软链不算，管道这类不是文件的也不算。
    pub fn files(&self) -> Result<Vec<AppFile>, String> {
        use sha2::{Digest, Sha256};
        let mut out = Vec::new();
        let mut total = 0u64;
        let mut dirs = vec![self.root.clone()];
        while let Some(dir) = dirs.pop() {
            let entries = std::fs::read_dir(&dir)
                .map_err(|e| format!("读网页目录 {}：{e}", dir.display()))?;
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().starts_with('.') {
                    continue;
                }
                let path = entry.path();
                // 软链按它指到的地方算：指出去的不给，指到上层目录的会绕回来。
                let Ok(real) = path.canonicalize() else {
                    continue;
                };
                if !self.serves(&real) {
                    continue;
                }
                if real.is_dir() {
                    if !path.is_symlink() {
                        dirs.push(path);
                    }
                    continue;
                }
                if !real.is_file() {
                    continue;
                }
                let Some(rel) = path.strip_prefix(&self.root).ok().and_then(slashed) else {
                    continue;
                };
                let size = std::fs::metadata(&real)
                    .map_err(|e| format!("读 {rel}：{e}"))?
                    .len();
                fits(&rel, size)?;
                total += size;
                if total > MAX_TOTAL_BYTES {
                    return Err(format!(
                        "网页文件加起来超过 {} MB",
                        MAX_TOTAL_BYTES / 1024 / 1024
                    ));
                }
                if out.len() == MAX_FILES {
                    return Err(format!("网页文件超过 {MAX_FILES} 个"));
                }
                let bytes = std::fs::read(&real).map_err(|e| format!("读 {rel}：{e}"))?;
                let digest = Sha256::digest(&bytes);
                out.push(AppFile {
                    mime: mime_of(&rel),
                    path: rel,
                    size,
                    hash: digest.iter().take(16).map(|b| format!("{b:02x}")).collect(),
                });
            }
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    /// 从 `offset` 起读一段（最多 `length` 字节）。回（字节，是不是到头了）。
    pub fn read(&self, path: &str, offset: u64, length: usize) -> Result<(Vec<u8>, bool), String> {
        use std::io::{Read, Seek, SeekFrom};
        let real = self.resolve(path)?;
        let mut file = std::fs::File::open(&real).map_err(|e| format!("读 {path}：{e}"))?;
        let size = file
            .metadata()
            .map_err(|e| format!("读 {path}：{e}"))?
            .len();
        fits(path, size)?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| format!("读 {path}：{e}"))?;
        let mut bytes = Vec::new();
        file.take(length as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("读 {path}：{e}"))?;
        let end = offset.saturating_add(bytes.len() as u64);
        Ok((bytes, end >= size))
    }

    fn resolve(&self, path: &str) -> Result<PathBuf, String> {
        let missing = || format!("没有文件 {path}");
        let rel = Path::new(path);
        let hidden = path.split('/').any(|part| part.starts_with('.'));
        if path.is_empty() || hidden || !only_names(rel) {
            return Err(missing());
        }
        let real = self.root.join(rel).canonicalize().map_err(|_| missing())?;
        if !self.serves(&real) || !real.is_file() {
            return Err(missing());
        }
        Ok(real)
    }
}

fn fits(rel: &str, size: u64) -> Result<(), String> {
    if size > MAX_FILE_BYTES {
        return Err(format!("{rel} 超过 {} MB", MAX_FILE_BYTES / 1024 / 1024));
    }
    Ok(())
}

/// 只有普通的名字：不许绝对路径、`..`、`.`。
fn only_names(path: &Path) -> bool {
    path.components().all(|c| matches!(c, Component::Normal(_)))
}

/// 相对路径写成 `/` 分隔；名字不是 UTF-8 的回 `None`。
fn slashed(path: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = path.iter().map(|part| part.to_str()).collect();
    Some(parts?.join("/"))
}

/// 按扩展名给类型。脚本、样式、字体的类型错了浏览器会拒绝加载，所以常用的都列上。
fn mime_of(path: &str) -> &'static str {
    let ext = path
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'));
    match ext.map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("wasm") => "application/wasm",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("txt" | "md" | "csv") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, rel: &str, text: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn plugin() -> (tempfile::TempDir, AppDir) {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "source.rhai", "secret");
        write(dir.path(), "app/index.html", "<h1>hi</h1>");
        write(dir.path(), "app/js/main.js", "console.log(1)");
        write(dir.path(), "app/.env", "KEY=1");
        let (app, entry) = AppDir::of_page(dir.path(), "app/index.html").unwrap();
        assert_eq!(entry, "index.html");
        (dir, app)
    }

    #[test]
    fn lists_only_the_page_directory() {
        let (dir, app) = plugin();
        let paths = |app: &AppDir| -> Vec<String> {
            app.files().unwrap().into_iter().map(|f| f.path).collect()
        };
        assert_eq!(paths(&app), ["index.html", "js/main.js"]);
        let before = app.files().unwrap();
        assert_eq!(before[1].mime, "text/javascript; charset=utf-8");
        write(dir.path(), "app/js/main.js", "console.log(2)");
        let after = app.files().unwrap();
        assert_eq!(before[0], after[0], "没改的哈希不变，客户端就不用再取");
        assert_ne!(before[1].hash, after[1].hash);
    }

    #[cfg(unix)]
    #[test]
    fn links_out_of_the_directory_are_not_served() {
        use std::os::unix::fs::symlink;
        let (dir, app) = plugin();
        symlink(
            dir.path().join("source.rhai"),
            dir.path().join("app/leak.txt"),
        )
        .unwrap();
        symlink(dir.path(), dir.path().join("app/up")).unwrap();
        // 指回自己上层的目录链：不能绕着圈数文件。
        symlink(dir.path().join("app"), dir.path().join("app/js/loop")).unwrap();
        let paths: Vec<String> = app.files().unwrap().into_iter().map(|f| f.path).collect();
        assert_eq!(paths, ["index.html", "js/main.js"]);
        assert!(app.read("leak.txt", 0, 64).is_err());
        assert!(app.read("up/source.rhai", 0, 64).is_err());
    }

    /// 换个名字指到点开头的文件，照样不给；管道这类不是普通文件的跳过（去读它会一直等）。
    #[cfg(unix)]
    #[test]
    fn hidden_files_stay_hidden_behind_a_link_and_pipes_are_skipped() {
        use std::os::unix::fs::symlink;
        let (dir, app) = plugin();
        write(dir.path(), "app/.secret/key.txt", "k");
        symlink(".env", dir.path().join("app/visible.txt")).unwrap();
        symlink(".secret/key.txt", dir.path().join("app/key.txt")).unwrap();
        symlink("index.html", dir.path().join("app/home.html")).unwrap();
        let pipe = dir.path().join("app/pipe.txt");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        let (tx, rx) = std::sync::mpsc::channel();
        let listing = app.clone();
        std::thread::spawn(move || tx.send(listing.files()));
        let files = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("列清单不能卡在管道上")
            .unwrap();
        let paths: Vec<String> = files.into_iter().map(|f| f.path).collect();
        assert_eq!(paths, ["home.html", "index.html", "js/main.js"]);
        for path in ["visible.txt", "key.txt", "pipe.txt"] {
            assert!(app.read(path, 0, 64).is_err(), "{path}");
        }
        assert!(app.read("home.html", 0, 64).is_ok(), "普通的链照旧");
    }

    /// 清单里放不下的，直接按路径来读也不给。
    #[test]
    fn a_file_over_the_limit_cannot_be_read_either() {
        let (dir, app) = plugin();
        let big = std::fs::File::create(dir.path().join("app/big.bin")).unwrap();
        big.set_len(MAX_FILE_BYTES + 1).unwrap();
        assert!(app.files().unwrap_err().contains("big.bin 超过 8 MB"));
        assert!(app.read("big.bin", 0, 64).unwrap_err().contains("8 MB"));
    }

    #[test]
    fn reads_in_pieces_and_refuses_paths_that_leave() {
        let (_dir, app) = plugin();
        assert_eq!(
            app.read("index.html", 0, 4).unwrap(),
            (b"<h1>".to_vec(), false)
        );
        assert_eq!(
            app.read("index.html", 4, 64).unwrap(),
            (b"hi</h1>".to_vec(), true)
        );
        assert_eq!(app.read("index.html", 99, 64).unwrap(), (Vec::new(), true));
        for path in [
            "../source.rhai",
            "/etc/hosts",
            "",
            ".env",
            "js",
            "js/../index.html",
            "nope",
        ] {
            assert!(app.read(path, 0, 64).is_err(), "{path}");
        }
    }

    #[test]
    fn the_page_must_live_in_a_subdirectory() {
        let (dir, _) = plugin();
        write(dir.path(), "index.html", "x");
        let err = |page: &str| AppDir::of_page(dir.path(), page).unwrap_err();
        assert!(err("index.html").contains("子目录"));
        assert!(err("app/missing.html").contains("没有找到"));
        for page in [
            "",
            "../app/index.html",
            "/app/index.html",
            "app/../source.rhai",
        ] {
            AppDir::of_page(dir.path(), page).unwrap_err();
        }
    }

    #[test]
    fn too_much_is_an_error_not_a_partial_list() {
        let (dir, app) = plugin();
        for i in 0..MAX_FILES {
            write(dir.path(), &format!("app/many/{i}.txt"), "x");
        }
        assert!(app.files().unwrap_err().contains("500 个"));
    }
}
