//! `install.sh`：静态检查 + 用本地 file:// 产物真跑一遍（假 dock，不碰真实 ~/.dock）。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn install_sh() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../install.sh")
}

/// macOS 的 `sh` 是 bash 3.2：`$var` 后面紧跟全角字符时，会把字节吃进变量名，
/// `set -u` 下直接 unbound variable 退出。必须写成 `${var}`。
#[test]
fn no_unbraced_variable_before_non_ascii() {
    let text = fs::read_to_string(install_sh()).unwrap();
    let mut bad = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == '$'
                && chars
                    .get(i + 1)
                    .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
            {
                let mut j = i + 1;
                while chars
                    .get(j)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
                {
                    j += 1;
                }
                if chars.get(j).is_some_and(|c| !c.is_ascii()) {
                    bad.push(format!("install.sh:{}: {}", n + 1, line.trim()));
                }
                i = j;
            } else {
                i += 1;
            }
        }
    }
    assert!(
        bad.is_empty(),
        "变量后紧跟非 ASCII，要加花括号：\n{}",
        bad.join("\n")
    );
}

#[cfg(unix)]
fn fake_release(dir: &Path) {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;

    let stage = dir.join("stage");
    fs::create_dir_all(&stage).unwrap();
    let bin = stage.join("dock");
    fs::write(
        &bin,
        "#!/bin/sh\ncase \"$1\" in\n  --version) echo 'dock 9.9.9' ;;\n  init) echo 'fake init'; : > \"$DOCK_HOME/init-ran\" ;;\nesac\n",
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    // install.sh 按 uname 选 target：三个平台各放一份，同内容（不再发 Intel Mac）。
    for target in [
        "aarch64-apple-darwin",
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
    ] {
        let file = format!("dock-{target}.tar.gz");
        let status = Command::new("tar")
            .arg("-czf")
            .arg(dir.join(&file))
            .arg("-C")
            .arg(&stage)
            .arg("dock")
            .status()
            .unwrap();
        assert!(status.success());
        let sum = Sha256::digest(fs::read(dir.join(&file)).unwrap());
        fs::write(
            dir.join(format!("{file}.sha256")),
            format!("{sum:x}  {file}\n"),
        )
        .unwrap();
    }
}

#[cfg(unix)]
#[test]
fn install_script_runs_three_phases_and_inits() {
    let release = tempfile::tempdir().unwrap();
    let install = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    fake_release(release.path());

    let user_home = tempfile::tempdir().unwrap();
    let out = Command::new("sh")
        .arg(install_sh())
        .env(
            "DOCK_BASE_URL",
            format!("file://{}", release.path().display()),
        )
        .env("DOCK_INSTALL_DIR", install.path())
        .env("DOCK_HOME", home.path())
        // 安装目录不在 PATH 里时脚本会写 shell 配置：HOME 必须是临时目录，别改到跑测试的人的 ~/.zshrc。
        .env("HOME", user_home.path())
        .env("SHELL", "/bin/zsh")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");

    // 非 TTY：朴素输出，三阶段都走到。
    for phase in ["阶段 1/3", "阶段 2/3", "阶段 3/3"] {
        assert!(stdout.contains(phase), "缺 {phase}：\n{stdout}");
    }
    assert!(
        !stdout.contains('\u{1b}'),
        "非 TTY 不该有颜色码：\n{stdout}"
    );
    assert!(stdout.contains("已安装 dock 9.9.9"), "{stdout}");
    assert!(
        home.path().join("init-ran").is_file(),
        "没跑 dock init：\n{stdout}"
    );

    let names: Vec<_> = fs::read_dir(install.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        names,
        vec![std::ffi::OsString::from("dock")],
        "暂存文件没清掉"
    );
}

/// 跑一遍 install.sh：家目录、shell、PATH 都由测试给（PATH 里只有系统目录，不含安装目录）。
#[cfg(unix)]
fn run_install(home: &Path, install: &Path, shell: &str, extra: &[(&str, &str)]) -> String {
    let release = tempfile::tempdir().unwrap();
    let dock_home = tempfile::tempdir().unwrap();
    fake_release(release.path());
    let mut cmd = Command::new("sh");
    cmd.arg(install_sh())
        .env(
            "DOCK_BASE_URL",
            format!("file://{}", release.path().display()),
        )
        .env("DOCK_INSTALL_DIR", install)
        .env("DOCK_HOME", dock_home.path())
        .env("DOCK_SKIP_INIT", "1")
        .env("HOME", home)
        .env("SHELL", shell)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env_remove("ZDOTDIR")
        .env_remove("XDG_CONFIG_HOME");
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    format!("{stdout}{stderr}")
}

/// 照着配置文件里写的那行，在一个干净的 sh 里看 PATH 变成什么。
#[cfg(unix)]
fn path_after_sourcing(home: &Path, rc: &Path) -> String {
    let out = Command::new("sh")
        .arg("-c")
        .arg(". \"$1\"; . \"$1\"; printf %s \"$PATH\"")
        .arg("sh")
        .arg(rc)
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[cfg(unix)]
#[test]
fn install_puts_the_install_dir_on_path_for_new_zsh_terminals() {
    let home = tempfile::tempdir().unwrap();
    let install = home.path().join(".local/bin");
    let log = run_install(home.path(), &install, "/bin/zsh", &[]);
    let rc = home.path().join(".zshrc");
    let text = fs::read_to_string(&rc).unwrap_or_default();
    // 写成 $HOME/…：换了家目录也对。
    assert!(text.contains("$HOME/.local/bin"), "{text}");
    assert!(log.contains("加进 PATH"), "{log}");
    // source 两遍也只加一次。
    let path = path_after_sourcing(home.path(), &rc);
    let want = install.display().to_string();
    assert_eq!(path.split(':').filter(|p| *p == want).count(), 1, "{path}");
    // 再装一遍不重复写。
    run_install(home.path(), &install, "/bin/zsh", &[]);
    let again = fs::read_to_string(&rc).unwrap();
    assert_eq!(
        again.matches("由 Dock 的 install.sh 添加").count(),
        1,
        "{again}"
    );
}

#[cfg(unix)]
#[test]
fn bash_gets_bashrc_and_the_login_file_it_already_reads() {
    // 没有 .bash_profile：写 .bashrc 和 .profile，不新建 .bash_profile（会让 bash 不再读 .profile）。
    let home = tempfile::tempdir().unwrap();
    let install = home.path().join(".local/bin");
    run_install(home.path(), &install, "/bin/bash", &[]);
    for rc in [".bashrc", ".profile"] {
        let text = fs::read_to_string(home.path().join(rc)).unwrap_or_default();
        assert!(text.contains("$HOME/.local/bin"), "{rc}: {text}");
    }
    assert!(!home.path().join(".bash_profile").exists());

    // 已有 .bash_profile：写它，不碰 .profile。
    let home = tempfile::tempdir().unwrap();
    fs::write(home.path().join(".bash_profile"), "# mine\n").unwrap();
    run_install(home.path(), &install_dir(&home), "/bin/bash", &[]);
    let text = fs::read_to_string(home.path().join(".bash_profile")).unwrap();
    assert!(
        text.starts_with("# mine\n") && text.contains("export PATH="),
        "{text}"
    );
    assert!(!home.path().join(".profile").exists());
}

#[cfg(unix)]
fn install_dir(home: &tempfile::TempDir) -> PathBuf {
    home.path().join(".local/bin")
}

#[cfg(unix)]
#[test]
fn fish_gets_its_own_conf_d_file() {
    let home = tempfile::tempdir().unwrap();
    run_install(
        home.path(),
        &install_dir(&home),
        "/opt/homebrew/bin/fish",
        &[],
    );
    let text = fs::read_to_string(home.path().join(".config/fish/conf.d/dock.fish")).unwrap();
    assert!(
        text.contains("set -gx PATH \"$HOME/.local/bin\" $PATH"),
        "{text}"
    );
}

#[cfg(unix)]
#[test]
fn path_is_left_alone_when_asked_or_already_there() {
    let home = tempfile::tempdir().unwrap();
    let log = run_install(
        home.path(),
        &install_dir(&home),
        "/bin/zsh",
        &[("DOCK_NO_MODIFY_PATH", "1")],
    );
    assert!(!home.path().join(".zshrc").exists());
    assert!(
        log.contains("export PATH="),
        "要把手动加的那行打出来：{log}"
    );

    // 已经在 PATH 里：什么都不写。
    let home = tempfile::tempdir().unwrap();
    let install = install_dir(&home);
    let path = format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", install.display());
    run_install(home.path(), &install, "/bin/zsh", &[("PATH", &path)]);
    assert!(!home.path().join(".zshrc").exists());
}

/// 装完再用真的 `dock uninstall` 卸掉：装上的、写进配置的都拿走，用户自己的内容留着。
#[cfg(unix)]
#[test]
fn uninstall_takes_back_what_install_put_down() {
    let home = tempfile::tempdir().unwrap();
    let install = install_dir(&home);
    fs::write(home.path().join(".bash_profile"), "# mine\nexport A=1\n").unwrap();
    run_install(home.path(), &install, "/bin/bash", &[]);
    run_install(home.path(), &install, "/opt/homebrew/bin/fish", &[]);
    let bashrc = home.path().join(".bashrc");
    assert!(fs::read_to_string(&bashrc)
        .unwrap()
        .contains("由 Dock 的 install.sh 添加"));
    let dock_home = home.path().join(".dock");
    fs::create_dir_all(dock_home.join("sessions")).unwrap();

    let uninstall = |extra: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_dock"))
            .arg("uninstall")
            .args(extra)
            .env("HOME", home.path())
            .env("DOCK_INSTALL_DIR", &install)
            .env("DOCK_HOME", &dock_home)
            .env("SHELL", "/bin/bash")
            .env_remove("ZDOTDIR")
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), text)
    };

    let (ok, log) = uninstall(&[]);
    assert!(ok, "{log}");
    assert!(!install.join("dock").exists(), "{log}");
    assert_eq!(
        fs::read_to_string(home.path().join(".bash_profile")).unwrap(),
        "# mine\nexport A=1\n"
    );
    assert!(!fs::read_to_string(&bashrc).unwrap().contains("PATH"));
    assert!(!home.path().join(".config/fish/conf.d/dock.fish").exists());
    assert!(dock_home.join("sessions").is_dir(), "{log}");
    assert!(log.contains("dock uninstall --all"), "{log}");

    // --all 不在终端里、没 --yes：不删。--force：本机可能正开着别的 dock（比如宿主拉起的）。
    let (ok, log) = uninstall(&["--all", "--force"]);
    assert!(!ok && log.contains("--yes"), "{log}");
    assert!(dock_home.is_dir());
    let (ok, log) = uninstall(&["--all", "--yes", "--force"]);
    assert!(ok, "{log}");
    assert!(!dock_home.exists());
}
