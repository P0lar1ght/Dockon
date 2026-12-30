//! `host.view("environment")`：这一页在哪台机器的哪个目录干活、今天几号。
//!
//! 只给事实，都不用起进程：每一步都会读一次。怎么进对话是 `harness` 插件的 `environment`
//! 部分的策略——排在用户的话**后面**，因为目录每个会话、每棵工作树都不一样，日期每天不一样，
//! 排在前面会让后面相同的规约、记忆、目录都共用不了前缀缓存。

use std::path::Path;
use std::sync::LazyLock;

use cordis::Context;
use serde_json::{json, Value};

/// 跑着 Dock 的这台机器的系统。进程活着时不会变，读一次。
static OS: LazyLock<String> = LazyLock::new(|| {
    let name = match std::env::consts::OS {
        "macos" => macos_name(),
        "linux" => linux_name(),
        "windows" => Some("Windows".to_string()),
        _ => None,
    }
    .unwrap_or_else(|| std::env::consts::OS.to_string());
    let arch = match (std::env::consts::OS, std::env::consts::ARCH) {
        // 和 `uname -m` 一个叫法。
        ("macos", "aarch64") => "arm64",
        (_, arch) => arch,
    };
    format!("{name}（{arch}）")
});

fn macos_name() -> Option<String> {
    let plist = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist").ok()?;
    let (_, rest) = plist.split_once("<key>ProductVersion</key>")?;
    let (_, rest) = rest.split_once("<string>")?;
    let (version, _) = rest.split_once("</string>")?;
    Some(format!("macOS {}", version.trim()))
}

fn linux_name() -> Option<String> {
    pretty_name(&std::fs::read_to_string("/etc/os-release").ok()?)
}

fn pretty_name(os_release: &str) -> Option<String> {
    let name = os_release
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))?
        .trim()
        .trim_matches('"');
    (!name.is_empty()).then(|| name.to_string())
}

/// `dir` 或它的上级有没有 `.git`（工作树里它是个文件）。还没提交过的仓库也算。
fn in_git(dir: &Path) -> bool {
    dir.ancestors().any(|d| d.join(".git").exists())
}

/// `cwd`、`git`（在不在 git 仓库里）、`os`、`shell`（`bash` 工具用的）、`date`（本机时区的今天）。
pub(crate) fn view(exec: &Context) -> Option<Value> {
    let cwd = crate::session::cwd::session_cwd(exec);
    Some(json!({
        "cwd": cwd.display().to_string(),
        "git": in_git(&cwd),
        "os": *OS,
        "shell": "bash",
        "date": chrono::Local::now().format("%Y-%m-%d").to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_names_the_system_and_the_architecture() {
        assert!(OS.ends_with('）'), "{}", *OS);
        #[cfg(target_os = "macos")]
        assert!(OS.starts_with("macOS "), "{}", *OS);
        assert_eq!(
            pretty_name("NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\n").as_deref(),
            Some("Ubuntu 24.04.1 LTS")
        );
        assert_eq!(pretty_name("NAME=x\n"), None);
    }

    /// 子目录、工作树（`.git` 是文件）都算在仓库里。
    #[test]
    fn git_is_found_from_a_subdirectory_or_a_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("a/b");
        std::fs::create_dir_all(&sub).unwrap();
        assert!(!in_git(&sub));
        std::fs::write(dir.path().join(".git"), "gitdir: elsewhere\n").unwrap();
        assert!(in_git(&sub));
    }
}
