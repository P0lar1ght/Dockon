//! `dock upgrade` 的下载进度，照 `install.sh` 的样子：curl 在后台下，每 0.2 秒看一眼落盘的
//! 字节数，画进度条 / 速度 / 剩余时间；还没收到字节时显示「连接中… Ns」，分得清是在等网络
//! 还是卡住了。只在 stderr 是终端时用（后台自动升级、管道里都不画）。

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 多久刷一次。
const TICK: Duration = Duration::from_millis(200);
/// 进度条最宽几格。
const BAR_MAX: usize = 30;

/// `curl -D` 的头文件里可能有好几段（302 → 200），只认最后一段的 Content-Length；没有 = 0（未知）。
pub(crate) fn content_length(headers: &str) -> u64 {
    let mut len = 0;
    for line in headers.lines() {
        let line = line.trim();
        if line.len() >= 5 && line[..5].eq_ignore_ascii_case("HTTP/") {
            len = 0;
        } else if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().unwrap_or(0);
            }
        }
    }
    len
}

/// 12.3 MB / 456 KB / 789 B（和 install.sh 一样）。
pub(crate) fn human(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MB", bytes as f64 / (1 << 20) as f64)
    } else if bytes >= 1 << 10 {
        format!("{:.0} KB", bytes as f64 / (1 << 10) as f64)
    } else {
        format!("{bytes} B")
    }
}

/// 一行进度。`total` 为 0 = 服务器没说多大；`speed` 为 `None` = 还没测出来。
pub(crate) fn progress_line(
    done: u64,
    total: u64,
    speed: Option<u64>,
    elapsed: Duration,
    width: usize,
) -> String {
    if done == 0 {
        return format!("  \x1b[2m连接中… {}s\x1b[0m", elapsed.as_secs());
    }
    let rate = match speed {
        Some(s) => format!("{}/s", human(s)),
        None => "测速中".into(),
    };
    if total == 0 {
        return format!("  已下载 {}  {rate}", human(done));
    }
    let filled = ((done as u128 * width as u128) / total as u128).min(width as u128) as usize;
    let pct = (done as u128 * 100 / total as u128).min(100);
    let mut line = format!(
        "  \x1b[32m{}\x1b[2m{}\x1b[0m {pct:>3}%  {} / {}  {rate}",
        "━".repeat(filled),
        "─".repeat(width - filled),
        human(done),
        human(total),
    );
    if let Some(s) = speed.filter(|s| *s > 0 && total > done) {
        line.push_str(&format!("  剩余 {}s", (total - done) / s + 1));
    }
    line
}

/// 进度条宽度：跟着终端宽度（`COLUMNS`）缩，10–30 格。
fn bar_width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|c| c.trim().parse::<usize>().ok())
        .map(|cols| cols.saturating_sub(56).clamp(10, BAR_MAX))
        .unwrap_or(BAR_MAX)
}

/// 边下边画进度，下完打一行汇总。`limits` 是 curl 的超时参数。
pub(crate) fn download_with_bar(url: &str, dest: &Path, limits: &[&str]) -> Result<(), String> {
    let headers = dest.with_file_name(format!(
        "{}.headers",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download")
    ));
    let mut child = Command::new("curl")
        .args(["-fsSL"])
        .args(limits)
        .arg("-D")
        .arg(&headers)
        .arg(url)
        .arg("-o")
        .arg(dest)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("需要 curl：{e}"))?;
    let width = bar_width();
    let start = Instant::now();
    let (mut tick, mut tick_bytes, mut speed) = (start, 0u64, None);
    let mut err = std::io::stderr();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        let now = Instant::now();
        let done = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
        // 收到第一个字节前不测速，否则连接的耗时会被算成 0 B/s。
        if done == 0 {
            tick = now;
        } else if now.duration_since(tick) >= Duration::from_secs(1) {
            let secs = now.duration_since(tick).as_secs_f64();
            speed = Some(((done - tick_bytes) as f64 / secs) as u64);
            tick = now;
            tick_bytes = done;
        }
        let total = fs::read_to_string(&headers)
            .map(|h| content_length(&h))
            .unwrap_or(0);
        let _ = write!(
            err,
            "\r\x1b[K{}",
            progress_line(done, total, speed, now.duration_since(start), width)
        );
        let _ = err.flush();
        std::thread::sleep(TICK);
    };
    let _ = write!(err, "\r\x1b[K");
    let _ = fs::remove_file(&headers);
    if !status.success() {
        let mut msg = String::new();
        if let Some(mut e) = child.stderr.take() {
            let _ = e.read_to_string(&mut msg);
        }
        return Err(format!("下载失败：{url}：{}", msg.trim()));
    }
    let bytes = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    let secs = start.elapsed().as_secs_f64().max(1.0);
    println!(
        "已下载 {}（平均 {}/s）",
        human(bytes),
        human((bytes as f64 / secs) as u64)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_length_takes_the_last_response() {
        // GitHub 的下载先 302 到存储，再 200。
        let headers = "HTTP/2 302\r\ncontent-length: 0\r\nlocation: x\r\n\r\n\
                       HTTP/2 200\r\nContent-Length: 41789594\r\n\r\n";
        assert_eq!(content_length(headers), 41_789_594);
        assert_eq!(
            content_length("HTTP/2 302\r\ncontent-length: 5\r\n\r\nHTTP/2 200\r\n"),
            0
        );
        assert_eq!(content_length(""), 0);
    }

    #[test]
    fn progress_line_reads_like_install_sh() {
        let plain = |s: String| {
            // 去掉颜色码再比。
            let mut out = String::new();
            let mut skip = false;
            for c in s.chars() {
                match (skip, c) {
                    (_, '\x1b') => skip = true,
                    (true, 'm') => skip = false,
                    (true, _) => {}
                    (false, c) => out.push(c),
                }
            }
            out
        };
        assert_eq!(
            plain(progress_line(0, 0, None, Duration::from_secs(3), 10)),
            "  连接中… 3s"
        );
        let mb = 1 << 20;
        assert_eq!(
            plain(progress_line(
                10 * mb,
                40 * mb,
                Some(5 * mb),
                Duration::from_secs(2),
                10
            )),
            "  ━━────────  25%  10.0 MB / 40.0 MB  5.0 MB/s  剩余 7s"
        );
        assert_eq!(
            plain(progress_line(3 * mb, 0, None, Duration::from_secs(1), 10)),
            "  已下载 3.0 MB  测速中"
        );
        // 下完那一刻不写「剩余」。
        let done = plain(progress_line(
            40 * mb,
            40 * mb,
            Some(mb),
            Duration::from_secs(9),
            10,
        ));
        assert!(done.contains("100%") && !done.contains("剩余"), "{done}");
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human(789), "789 B");
        assert_eq!(human(456 * 1024), "456 KB");
        assert_eq!(human(12 * (1 << 20) + (1 << 19)), "12.5 MB");
    }
}
