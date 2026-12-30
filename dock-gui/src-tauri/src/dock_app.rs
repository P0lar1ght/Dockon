//! Dock App 的网页（docs/DOCK-APP.md）：每台 Dock 的每个 App 一个自己的源 `dockapp://<源键>`。
//!
//! 文件由前端从 App 所在的那台 Dock 取来（可能是远程的，本机盘上没有），一个个 `dock_app_put`
//! 存进内存，再 `dock_app_open` 拿到入口的地址给 iframe。之后网页里的相对路径、模块、字体都
//! 由这里吐出。源和 GUI 自己的不同，碰不到 GUI 的 DOM 和存储；CSP 走响应头，不许联网。
//!
//! 地址里带内容版本：`dockapp://<源键>/<版本>/<路径>`，插件换了版就是新地址，不会混用旧文件。
//! Windows 上 WebView2 的自定义协议是 `http://dockapp.localhost/<源键>/<版本>/<路径>`（同 mcp_app.rs）。

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tauri::http::{header, Request, Response, StatusCode, Uri};
use tauri::{Manager, Runtime, UriSchemeContext};

use crate::mcp_app::{valid_csp, valid_origin};

pub const SCHEME: &str = "dockapp";
/// 一个 App 最多占多少内存（Dock 那边限 32 MB，HTML 里另加了桥）。
const MAX_SITE_BYTES: usize = 40 * 1024 * 1024;
/// 最多留几份、一共多少：再多就丢最久没用的。
const MAX_SITES: usize = 24;
const MAX_BYTES: usize = 256 * 1024 * 1024;

struct File {
    mime: String,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Site {
    files: HashMap<String, Arc<File>>,
    csp: String,
    bytes: usize,
    /// 最近一次用到它是第几次操作。
    used: u64,
}

#[derive(Default)]
struct Table {
    /// `<源键>/<版本>` → 一份网页。
    sites: HashMap<String, Site>,
    clock: u64,
}

#[derive(Clone, Default)]
pub struct Sites(Arc<Mutex<Table>>);

impl Table {
    fn touch(&mut self, key: &str) -> Option<&mut Site> {
        self.clock += 1;
        let now = self.clock;
        let site = self.sites.get_mut(key)?;
        site.used = now;
        Some(site)
    }

    fn put(&mut self, key: &str, path: &str, file: File) -> Result<(), String> {
        self.sites.entry(key.to_string()).or_default();
        let site = self.touch(key).ok_or("没有这份网页")?;
        let old = site.files.get(path).map_or(0, |f| f.bytes.len());
        let bytes = site.bytes - old + file.bytes.len();
        if bytes > MAX_SITE_BYTES {
            return Err("网页文件太大".into());
        }
        site.bytes = bytes;
        site.files.insert(path.to_string(), Arc::new(file));
        while self.sites.len() > MAX_SITES
            || self.sites.values().map(|s| s.bytes).sum::<usize>() > MAX_BYTES
        {
            let oldest = self
                .sites
                .iter()
                .filter(|(k, _)| k.as_str() != key)
                .min_by_key(|(_, s)| s.used)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => self.sites.remove(&k),
                None => break,
            };
        }
        Ok(())
    }
}

fn site_key(origin: &str, rev: &str) -> Result<String, String> {
    let rev_ok =
        !rev.is_empty() && rev.len() <= 64 && rev.chars().all(|c| c.is_ascii_alphanumeric());
    if !valid_origin(origin) || !rev_ok {
        return Err("界面源键不合法".into());
    }
    Ok(format!("{origin}/{rev}"))
}

#[tauri::command]
pub fn dock_app_put(
    sites: tauri::State<'_, Sites>,
    origin: String,
    rev: String,
    path: String,
    mime: String,
    data: String,
) -> Result<(), String> {
    let key = site_key(&origin, &rev)?;
    if mime.contains(['\r', '\n']) {
        return Err("文件类型不合法".into());
    }
    let bytes = crate::decode_base64(&data)?;
    sites
        .0
        .lock()
        .unwrap()
        .put(&key, &path, File { mime, bytes })
}

#[tauri::command]
pub fn dock_app_open(
    sites: tauri::State<'_, Sites>,
    origin: String,
    rev: String,
    entry: String,
    csp: String,
) -> Result<String, String> {
    let key = site_key(&origin, &rev)?;
    if !valid_csp(&csp) {
        return Err("界面 CSP 不合法".into());
    }
    let mut table = sites.0.lock().unwrap();
    let site = table.touch(&key).ok_or("没有这份网页")?;
    if !site.files.contains_key(&entry) {
        return Err(format!("网页里没有 {entry}"));
    }
    site.csp = csp;
    Ok(url(&key, &entry))
}

#[cfg(windows)]
fn url(key: &str, path: &str) -> String {
    format!("http://{SCHEME}.localhost/{key}/{}", encode(path))
}

#[cfg(not(windows))]
fn url(key: &str, path: &str) -> String {
    format!("{SCHEME}://{key}/{}", encode(path))
}

/// 路径里的中文、空格等写成 `%XX`。
fn encode(path: &str) -> String {
    path.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (b as char).to_string()
            }
            b => format!("%{b:02X}"),
        })
        .collect()
}

fn decode(path: &str) -> Option<String> {
    let mut out = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let hex = [bytes.next()?, bytes.next()?];
        out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
    }
    String::from_utf8(out).ok()
}

/// 请求 →（`<源键>/<版本>`，文件路径）。macOS / Linux：主机是源键；Windows：都在路径里。
fn locate(uri: &Uri) -> Option<(String, String)> {
    let path = decode(uri.path().trim_start_matches('/'))?;
    let full = match uri.host() {
        Some(host) if !host.is_empty() && host != format!("{SCHEME}.localhost") => {
            format!("{host}/{path}")
        }
        _ => path,
    };
    let mut parts = full.splitn(3, '/');
    let (origin, rev, file) = (parts.next()?, parts.next()?, parts.next()?);
    Some((format!("{origin}/{rev}"), file.to_string()))
}

pub fn protocol<R: Runtime>(
    ctx: UriSchemeContext<'_, R>,
    request: Request<Vec<u8>>,
) -> Response<Cow<'static, [u8]>> {
    let found = locate(request.uri()).and_then(|(key, path)| {
        let sites = ctx.app_handle().state::<Sites>();
        let mut table = sites.0.lock().unwrap();
        let site = table.touch(&key)?;
        let file = site.files.get(&path)?.clone();
        Some((file, site.csp.clone()))
    });
    let Some((file, csp)) = found else {
        return not_found();
    };
    let range = request
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok());
    respond(&file, &csp, range)
}

fn respond(file: &File, csp: &str, range: Option<&str>) -> Response<Cow<'static, [u8]>> {
    let total = file.bytes.len();
    let response = Response::builder()
        .header(header::CONTENT_TYPE, &file.mime)
        .header("Content-Security-Policy", csp)
        .header("X-Content-Type-Options", "nosniff")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "no-store");
    // 音视频在 WebKit 里要能按段取，不然放不出来。
    match range.and_then(|r| parse_range(r, total)) {
        Some((from, to)) => response
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {from}-{to}/{total}"))
            .body(Cow::Owned(file.bytes[from..=to].to_vec())),
        None => response
            .status(StatusCode::OK)
            .body(Cow::Owned(file.bytes.clone())),
    }
    .unwrap_or_else(|_| not_found())
}

/// `bytes=a-b` / `bytes=a-` / `bytes=-n` →（起，止），都含在内。看不懂的当没有。
fn parse_range(range: &str, total: usize) -> Option<(usize, usize)> {
    let (from, to) = range.strip_prefix("bytes=")?.split_once('-')?;
    let last = total.checked_sub(1)?;
    let (from, to) = match (from.is_empty(), to.is_empty()) {
        (true, _) => (total.saturating_sub(to.parse().ok()?), last),
        (false, true) => (from.parse().ok()?, last),
        (false, false) => (from.parse().ok()?, to.parse::<usize>().ok()?.min(last)),
    };
    (from <= to).then_some((from, to))
}

fn not_found() -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Cow::Borrowed("not found".as_bytes()))
        .expect("static response")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(bytes: &[u8]) -> File {
        File {
            mime: "text/html".into(),
            bytes: bytes.to_vec(),
        }
    }

    #[test]
    fn urls_lead_back_to_the_file() {
        let key = site_key("deploy-1a2b3c4d", "00ff").unwrap();
        for path in ["index.html", "js/主 页.js"] {
            let uri: Uri = url(&key, path).parse().unwrap();
            assert_eq!(locate(&uri), Some((key.clone(), path.to_string())));
            let windows = format!("http://dockapp.localhost/{key}/{}", encode(path));
            assert_eq!(
                locate(&windows.parse().unwrap()),
                Some((key.clone(), path.to_string()))
            );
        }
        assert_eq!(
            locate(&"dockapp://deploy-1a2b3c4d/00ff".parse().unwrap()),
            None
        );
        assert!(site_key("Upper", "00").is_err());
        assert!(site_key("a", "../b").is_err());
    }

    #[test]
    fn a_new_version_does_not_touch_the_old_one_and_the_oldest_goes_first() {
        let mut table = Table::default();
        table.put("a/1", "index.html", file(b"old")).unwrap();
        table.put("a/2", "index.html", file(b"new")).unwrap();
        assert_eq!(table.sites["a/1"].files["index.html"].bytes, b"old");
        for n in 0..MAX_SITES {
            table.touch("a/1");
            table.put(&format!("b/{n}"), "x", file(b"x")).unwrap();
        }
        assert!(table.sites.contains_key("a/1"), "一直在用的留着");
        assert!(!table.sites.contains_key("a/2"));
        let huge = File {
            mime: String::new(),
            bytes: vec![0; MAX_SITE_BYTES + 1],
        };
        assert!(table.put("a/1", "big", huge).is_err());
    }

    #[test]
    fn media_can_be_read_in_ranges() {
        assert_eq!(parse_range("bytes=0-1", 10), Some((0, 1)));
        assert_eq!(parse_range("bytes=4-", 10), Some((4, 9)));
        assert_eq!(parse_range("bytes=-3", 10), Some((7, 9)));
        assert_eq!(parse_range("bytes=2-99", 10), Some((2, 9)));
        for bad in ["bytes=9-2", "items=0-1", "bytes=a-b", "bytes=0-1"] {
            assert_eq!(
                parse_range(bad, if bad == "bytes=0-1" { 0 } else { 10 }),
                None,
                "{bad}"
            );
        }
        let part = respond(
            &file(b"0123456789"),
            "default-src 'none'",
            Some("bytes=2-4"),
        );
        assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(part.body().as_ref(), b"234");
        assert_eq!(part.headers()["content-range"], "bytes 2-4/10");
    }
}
