//! `dock uninstall`：把 install.sh / `dock upgrade` 装上的东西拿掉。
//!
//! - 安装目录里的 `dock`、升级留下的上一版 `.dock.previous`、半截的临时文件；
//! - install.sh 写进 shell 配置的那两行（认标记，别的内容原样留着；fish 的 `conf.d/dock.fish`
//!   只剩这几行就整个删掉）；
//! - `--all` 连 `$DOCK_HOME`（默认 `~/.dock`：会话、配置、密钥、记忆）一起删，要确认。
//!
//! 桌面 App 不归这里管：拖进废纸篓，结尾提示它的数据在哪。

use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use super::upgrade::{install_dir, PREVIOUS};

/// install.sh 写进配置文件的标记行（`PATH_MARK`，两边一字不差）。
pub(crate) const PATH_MARK: &str = "# 由 Dock 的 install.sh 添加：把 dock 的安装目录加进 PATH";

#[derive(Debug, Clone)]
pub struct UninstallArgs {
    /// 连 `$DOCK_HOME` 一起删。
    pub all: bool,
    /// 不问，直接删（脚本里用）。
    pub yes: bool,
    /// 有进行中的会话也删。
    pub force: bool,
}

/// 要清的地方。
#[derive(Debug, Clone)]
pub(crate) struct Paths {
    pub install_dir: PathBuf,
    pub dock_home: PathBuf,
    /// install.sh 可能写过的配置文件。
    pub rc_files: Vec<PathBuf>,
    /// fish 的 `conf.d/dock.fish`：只剩我们那几行就整个删。
    pub fish_file: PathBuf,
}

impl Paths {
    fn from_env() -> Result<Self, String> {
        let home = PathBuf::from(std::env::var_os("HOME").ok_or("不知道家目录在哪（没有 HOME）")?);
        let zdot = std::env::var_os("ZDOTDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.clone());
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        Ok(Self {
            install_dir: install_dir().map_err(|e| e.to_string())?,
            dock_home: dock_base::config::dock_home(),
            rc_files: vec![
                zdot.join(".zshrc"),
                home.join(".bashrc"),
                home.join(".bash_profile"),
                home.join(".bash_login"),
                home.join(".profile"),
            ],
            fish_file: xdg.join("fish/conf.d/dock.fish"),
        })
    }
}

/// 做了什么。
#[derive(Debug, Default)]
pub(crate) struct Report {
    pub removed: Vec<PathBuf>,
    pub cleaned: Vec<PathBuf>,
    /// 安装目录里有个 `dock` 但不是 Dock：没动。
    pub skipped: Vec<PathBuf>,
}

/// 去掉 install.sh 加的那两行（标记 + 下一行）和它前面的空行；没有标记回 `None`。
pub(crate) fn strip_path_lines(text: &str) -> Option<String> {
    if !text.contains(PATH_MARK) {
        return None;
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim_end() == PATH_MARK {
            // install.sh 写的是 "\n标记\n那一行\n"：前面那个空行也是它加的。
            if out.last().is_some_and(|l| l.trim().is_empty()) {
                out.pop();
            }
            i += 1;
            if lines.get(i).is_some_and(|l| l.contains("PATH")) {
                i += 1;
            }
            continue;
        }
        out.push(lines[i]);
        i += 1;
    }
    Some(out.join("\n"))
}

/// 清掉 `paths` 里的东西（不问、不打印）。`all` = 连 `$DOCK_HOME` 一起。
pub(crate) fn uninstall_in(paths: &Paths, all: bool) -> io::Result<Report> {
    let mut report = Report::default();
    let bin = paths.install_dir.join("dock");
    if bin.is_file() {
        // DOCK_INSTALL_DIR 指错了地方时，别把别人叫 dock 的程序删了。
        if is_dock(&bin) {
            fs::remove_file(&bin)?;
            report.removed.push(bin);
        } else {
            report.skipped.push(bin);
        }
    }
    if let Ok(entries) = fs::read_dir(&paths.install_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == PREVIOUS || name.starts_with(".dock.new.") || name.starts_with(".dock.swap.")
            {
                fs::remove_file(entry.path())?;
                report.removed.push(entry.path());
            }
        }
    }
    for rc in &paths.rc_files {
        let Ok(text) = fs::read_to_string(rc) else {
            continue;
        };
        if let Some(stripped) = strip_path_lines(&text) {
            fs::write(rc, stripped)?;
            report.cleaned.push(rc.clone());
        }
    }
    if let Ok(text) = fs::read_to_string(&paths.fish_file) {
        if let Some(stripped) = strip_path_lines(&text) {
            if stripped.trim().is_empty() {
                fs::remove_file(&paths.fish_file)?;
                report.removed.push(paths.fish_file.clone());
            } else {
                fs::write(&paths.fish_file, stripped)?;
                report.cleaned.push(paths.fish_file.clone());
            }
        }
    }
    if all && paths.dock_home.is_dir() {
        fs::remove_dir_all(&paths.dock_home)?;
        report.removed.push(paths.dock_home.clone());
    }
    Ok(report)
}

/// 确实是 Dock：`--version` 回 `dock <版本>`。
fn is_dock(bin: &Path) -> bool {
    std::process::Command::new(bin)
        .arg("--version")
        .output()
        .is_ok_and(|o| {
            o.status.success() && String::from_utf8_lossy(&o.stdout).starts_with("dock ")
        })
}

fn tilde(p: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.as_deref().and_then(|h| p.strip_prefix(h).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => p.display().to_string(),
    }
}

pub fn run_uninstall(args: &UninstallArgs) -> Result<(), String> {
    let paths = Paths::from_env()?;
    if args.all {
        super::upgrade::refuse_if_busy(args.force, "卸载").map_err(|e| e.to_string())?;
        if !args.yes && !confirm_delete_home(&paths.dock_home)? {
            println!("没删任何东西。");
            return Ok(());
        }
    }
    // 文件删掉之后就取不到规范路径了：先记下正在跑的这份是不是安装目录里那份。
    let running = std::env::current_exe()
        .and_then(fs::canonicalize)
        .ok()
        .filter(|exe| {
            fs::canonicalize(paths.install_dir.join("dock"))
                .ok()
                .as_ref()
                != Some(exe)
        });
    let report = uninstall_in(&paths, args.all).map_err(|e| format!("卸载没做完：{e}"))?;
    for p in &report.removed {
        println!("已删除 {}", tilde(p));
    }
    for p in &report.cleaned {
        println!("已从 {} 去掉 install.sh 加的 PATH", tilde(p));
    }
    for p in &report.skipped {
        println!("没动 {}：它不是 Dock（--version 对不上）", tilde(p));
    }
    if report.removed.is_empty() && report.cleaned.is_empty() {
        println!("{} 下没有 Dock 装的东西。", tilde(&paths.install_dir));
    }
    // 删之前记下的：正在跑的这份不在安装目录里（cargo 编的、别处拷的），卸载管不到它。
    if let Some(exe) = running.filter(|exe| exe.exists()) {
        println!("正在跑的 {} 不是 install.sh 装的，没动它。", tilde(&exe));
    }
    if !args.all && paths.dock_home.is_dir() {
        println!(
            "保留了 {}（会话、配置、密钥、记忆）；要一起删：dock uninstall --all",
            tilde(&paths.dock_home)
        );
    }
    if cfg!(target_os = "macos") && Path::new("/Applications/Dock.app").exists() {
        println!(
            "桌面 App 在 /Applications/Dock.app：拖进废纸篓即可。它自己的数据在 \
             ~/Library/Application Support/com.p0lar1ght.dock 和 ~/Library/Caches/com.p0lar1ght.dock。"
        );
    }
    println!("已经开着的终端里 PATH 还是旧的，新开一个就好。");
    Ok(())
}

fn confirm_delete_home(home: &Path) -> Result<bool, String> {
    if !home.is_dir() {
        return Ok(true);
    }
    if !io::stdin().is_terminal() {
        return Err(format!(
            "--all 会删掉 {}（会话、配置、密钥、记忆），删了找不回；不在终端里时要加 --yes",
            home.display()
        ));
    }
    print!(
        "会删掉 {}：会话记录、配置、密钥、记忆都在里面，删了找不回。输入 yes 确认：",
        home.display()
    );
    io::stdout().flush().ok();
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line.trim() == "yes")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn only_the_lines_install_sh_wrote_are_removed() {
        let line = r#"case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) export PATH="$HOME/.local/bin:$PATH" ;; esac"#;
        let before = "export EDITOR=vim\n# 我的\n\nalias ll='ls -l'\n";
        let text = format!("{before}\n{PATH_MARK}\n{line}\n");
        assert_eq!(strip_path_lines(&text).unwrap(), before);
        // 标记后面还有用户自己的内容。
        let text = format!("a\n\n{PATH_MARK}\n{line}\n\nb\n");
        assert_eq!(strip_path_lines(&text).unwrap(), "a\n\nb\n");
        assert_eq!(strip_path_lines("export PATH=/x:$PATH\n"), None);
    }

    fn fake_dock(path: &Path) {
        fs::write(path, "#!/bin/sh\necho 'dock 0.4.2'\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn paths(root: &Path) -> Paths {
        Paths {
            install_dir: root.join("bin"),
            dock_home: root.join(".dock"),
            rc_files: vec![root.join(".zshrc"), root.join(".profile")],
            fish_file: root.join("dock.fish"),
        }
    }

    #[test]
    fn removes_binaries_and_path_lines_but_keeps_data_unless_asked() {
        let tmp = tempfile::tempdir().unwrap();
        let p = paths(tmp.path());
        fs::create_dir_all(&p.install_dir).unwrap();
        fs::create_dir_all(p.dock_home.join("sessions")).unwrap();
        fake_dock(&p.install_dir.join("dock"));
        fake_dock(&p.install_dir.join(PREVIOUS));
        fs::write(p.install_dir.join("other-tool"), "x").unwrap();
        fs::write(
            &p.rc_files[0],
            format!("# mine\n\n{PATH_MARK}\nexport PATH=\"$HOME/.local/bin:$PATH\"\n"),
        )
        .unwrap();
        fs::write(&p.fish_file, format!("\n{PATH_MARK}\ncontains -- \"$HOME/.local/bin\" $PATH; or set -gx PATH \"$HOME/.local/bin\" $PATH\n")).unwrap();

        let report = uninstall_in(&p, false).unwrap();
        assert!(!p.install_dir.join("dock").exists());
        assert!(!p.install_dir.join(PREVIOUS).exists());
        assert!(p.install_dir.join("other-tool").exists());
        assert_eq!(fs::read_to_string(&p.rc_files[0]).unwrap(), "# mine\n");
        assert!(!p.fish_file.exists());
        assert!(p.dock_home.join("sessions").is_dir(), "不加 --all 不删数据");
        assert_eq!(report.cleaned, vec![p.rc_files[0].clone()]);

        uninstall_in(&p, true).unwrap();
        assert!(!p.dock_home.exists());
    }

    #[test]
    fn a_dock_that_is_not_ours_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let p = paths(tmp.path());
        fs::create_dir_all(&p.install_dir).unwrap();
        let other = p.install_dir.join("dock");
        fs::write(&other, "#!/bin/sh\necho 'Docker-ish 1.0'\n").unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o755)).unwrap();
        let report = uninstall_in(&p, false).unwrap();
        assert!(other.exists());
        assert_eq!(report.skipped, vec![other]);
    }
}
