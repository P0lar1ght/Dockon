use std::sync::Arc;

use dock_cli::{cron_driver, session_actor, tab_mount, tab_mount_headless};
use dock_gateway::{
    devices, gateway, gateway_remote, gateway_serve, gateway_stdio, ServeConfig, ServeControl,
    ThreadDefaults, GATEWAY_SERVE,
};
use dock_plugins::install_app;
use dock_spine::{
    agent_loop, apply_restored_preset, AgentPresets, ApplyRestoredPreset, Sessions, AGENT_PRESETS,
    SESSIONS,
};
use dock_spine::{tabs, GatewayRef, GATEWAY};
use dock_tui::{tui, views};

enum ResumeArg {
    Off,
    Latest,
    Id(String),
}

/// `dock` 起 TUI；`dock serve` 起无头网关给父进程（桌面 GUI）用；
/// `dock serve --remote` 起给远程客户端用的常驻网关（设备令牌，前面挂反向代理）；
/// `dock mcp browser` / `dock mcp canvas` 是内置 MCP 服务（由 Dock 自己按内置行拉起）；
/// `dock device …` 管设备令牌；
/// `dock init` / `doctor` / `upgrade` 管安装初始化、诊断与原子升级。
enum Mode {
    Tui,
    Serve(ServeArgs),
    Remote { bind: String },
    McpBrowser,
    McpCanvas,
    Device(DeviceCmd),
    Schedule(dock_cli::ScheduleCmd),
    Check(dock_cli::CheckCmd),
    Init,
    Doctor,
    Upgrade(dock_cli::UpgradeArgs),
    Uninstall(dock_cli::UninstallArgs),
}

enum DeviceCmd {
    Add(String),
    List,
    Revoke(String),
}

struct ServeArgs {
    config: ServeConfig,
    bind: String,
    /// `--stdio`：stdin / stdout 直接是一条 dock.1 连接，不是控制通道。
    stdio: bool,
    /// 宿主用启动参数一次定好的开页设置（`--system-prompt` `--tools` …），只管这个进程。
    defaults: ThreadDefaults,
    /// `--mcp-config` / `--strict-mcp-config`：这个进程连哪些 MCP 服务器。
    mcp: Option<dock_base::config::McpOverride>,
    /// `--set 插件.设置=值`：只在这个进程里盖住插件设置，不写盘。
    settings: Vec<(String, String, String)>,
}

/// `dock serve` 默认让 OS 分配端口：GUI 从 ready 行里读实际地址，不和 TUI
/// `/pair` 的 18991 抢。
const SERVE_DEFAULT_BIND: &str = "127.0.0.1:0";
const SERVE_DEFAULT_APPLICATION: &str = "dock-gui";
/// `dock serve --remote` 的固定端口：反向代理照它配，占用就报错不顺延。
const REMOTE_DEFAULT_BIND: &str = "127.0.0.1:18990";

fn parse_args() -> (Mode, ResumeArg) {
    let mut args = std::env::args().skip(1).peekable();
    let mut resume = ResumeArg::Off;
    if args.peek().is_some_and(|a| a == "init") {
        args.next();
        if let Some(extra) = args.next() {
            usage_error(&format!("dock init 不认识参数 {extra}"));
        }
        return (Mode::Init, resume);
    }
    if args.peek().is_some_and(|a| a == "doctor") {
        args.next();
        if let Some(extra) = args.next() {
            usage_error(&format!("dock doctor 不认识参数 {extra}"));
        }
        return (Mode::Doctor, resume);
    }
    if args.peek().is_some_and(|a| a == "upgrade" || a == "update") {
        let cmd = args.next().unwrap();
        let mut check = false;
        let mut force = false;
        let mut rollback = false;
        for arg in args.by_ref() {
            match arg.as_str() {
                "--check" => check = true,
                "--force" => force = true,
                "--rollback" => rollback = true,
                "-h" | "--help" => {
                    print_help();
                    std::process::exit(0);
                }
                other => usage_error(&format!("dock {cmd} 不认识参数 {other}")),
            }
        }
        // `dock update` 始终只检查；`dock upgrade` 默认安装，`--check` 只检查。
        if cmd == "update" && force {
            usage_error("dock update 只检查版本，不用 --force；要升级请用 dock upgrade [--force]");
        }
        if rollback && (cmd == "update" || check) {
            usage_error("--rollback 会换掉二进制，不能和 --check / dock update 一起用");
        }
        let mode = if rollback {
            dock_cli::UpgradeMode::Rollback
        } else if cmd == "update" || check {
            dock_cli::UpgradeMode::Check
        } else {
            dock_cli::UpgradeMode::Install
        };
        return (Mode::Upgrade(dock_cli::UpgradeArgs { mode, force }), resume);
    }
    if args.peek().is_some_and(|a| a == "uninstall") {
        args.next();
        let mut un = dock_cli::UninstallArgs {
            all: false,
            yes: false,
            force: false,
        };
        for arg in args.by_ref() {
            match arg.as_str() {
                "--all" => un.all = true,
                "--yes" | "-y" => un.yes = true,
                "--force" => un.force = true,
                "-h" | "--help" => {
                    print_help();
                    std::process::exit(0);
                }
                other => usage_error(&format!("dock uninstall 不认识参数 {other}")),
            }
        }
        return (Mode::Uninstall(un), resume);
    }
    if args.peek().is_some_and(|a| a == "mcp") {
        args.next();
        let service = args.next();
        let extra = args.next();
        return match (service.as_deref(), extra) {
            (Some(dock_browser::SERVER_NAME), None) => (Mode::McpBrowser, resume),
            (Some(dock_browser::SERVER_NAME), Some(extra)) => {
                usage_error(&format!("dock mcp browser 不认识参数 {extra}"))
            }
            (Some(dock_mcp_apps::canvas::SERVER_NAME), None) => (Mode::McpCanvas, resume),
            (Some(dock_mcp_apps::canvas::SERVER_NAME), Some(extra)) => {
                usage_error(&format!("dock mcp canvas 不认识参数 {extra}"))
            }
            (Some(other), _) => usage_error(&format!(
                "dock mcp 不认识服务 {other}（有 browser、canvas）"
            )),
            (None, _) => usage_error("dock mcp 需要服务名（browser 或 canvas）"),
        };
    }
    if args.peek().is_some_and(|a| a == "device") {
        args.next();
        let action = args.next();
        let target = args.next();
        let cmd = match (action.as_deref(), target) {
            (Some("add"), Some(name)) => DeviceCmd::Add(name),
            (Some("list"), None) => DeviceCmd::List,
            (Some("revoke"), Some(which)) => DeviceCmd::Revoke(which),
            (Some("add"), None) => usage_error("dock device add 需要设备名"),
            (Some("revoke"), None) => usage_error("dock device revoke 需要设备名或 id"),
            _ => usage_error("用法：dock device add <名字> | list | revoke <名字或 id>"),
        };
        if let Some(extra) = args.next() {
            usage_error(&format!("dock device 不认识参数 {extra}"));
        }
        return (Mode::Device(cmd), resume);
    }
    if args.peek().is_some_and(|a| a == "schedule") {
        args.next();
        let rest: Vec<String> = args.by_ref().collect();
        return match dock_cli::parse_schedule_args(&rest) {
            Ok(cmd) => (Mode::Schedule(cmd), resume),
            Err(e) => usage_error(&e),
        };
    }
    if args.peek().is_some_and(|a| a == "check") {
        args.next();
        let rest: Vec<String> = args.by_ref().collect();
        return match dock_cli::parse_check_args(&rest) {
            Ok(cmd) => (Mode::Check(cmd), resume),
            Err(e) => usage_error(&e),
        };
    }
    let serve = args.peek().is_some_and(|a| a == "serve");
    if serve {
        args.next();
    }
    let mut remote = false;
    let mut stdio = false;
    let mut bind_given = false;
    let mut origin: Option<String> = None;
    let mut application = SERVE_DEFAULT_APPLICATION.to_string();
    let mut bind = SERVE_DEFAULT_BIND.to_string();
    let mut defaults = ThreadDefaults::default();
    let mut mcp: Option<dock_base::config::McpOverride> = None;
    let mut settings = Vec::new();
    let mut host_flags = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            "-V" | "--version" => {
                print_version();
                std::process::exit(0);
            }
            // 后面紧跟的是 id 才吃掉；是下一个开关就留给下一轮（`--resume --origin x`）。
            "-r" | "--resume" => {
                resume = match args.next_if(|next| !next.starts_with('-')) {
                    Some(id) => ResumeArg::Id(id),
                    None => ResumeArg::Latest,
                };
            }
            "--remote" if serve => remote = true,
            "--stdio" if serve => stdio = true,
            "--origin" | "--application" | "--bind" if serve => {
                let Some(value) = args.next() else {
                    usage_error(&format!("{arg} 需要一个值"));
                };
                match arg.as_str() {
                    "--origin" => origin = Some(value),
                    "--application" => application = value,
                    _ => {
                        bind = value;
                        bind_given = true;
                    }
                }
            }
            "--strict-mcp-config" if serve => {
                host_flags = true;
                mcp.get_or_insert_with(Default::default).strict = true;
            }
            "--no-session-persistence" if serve => {
                host_flags = true;
                defaults.ephemeral = true;
            }
            "--preset"
            | "--system-prompt"
            | "--append-system-prompt"
            | "--tools"
            | "--skills"
            | "--model"
            | "--effort"
            | "--mcp-config"
            | "--set"
                if serve =>
            {
                host_flags = true;
                let Some(value) = args.next() else {
                    usage_error(&format!("{arg} 需要一个值"));
                };
                if let Err(e) = host_flag(&arg, value, &mut defaults, &mut mcp, &mut settings) {
                    usage_error(&e);
                }
            }
            other if serve => usage_error(&format!("dock serve 不认识参数 {other}")),
            _ => {}
        }
    }
    if !serve {
        return (Mode::Tui, resume);
    }
    if remote && stdio {
        usage_error("--remote 和 --stdio 只能选一个");
    }
    if remote && host_flags {
        usage_error("--remote 服务远程客户端，不认 --system-prompt、--tools 这类开页设置");
    }
    if remote {
        if origin.is_some() {
            usage_error("dock serve --remote 不用 --origin：远程客户端用设备令牌鉴权");
        }
        let bind = if bind_given {
            bind
        } else {
            REMOTE_DEFAULT_BIND.to_string()
        };
        return (Mode::Remote { bind }, resume);
    }
    // stdio 连接不经 WebSocket，Origin 用不上：不给就用个占位的名字。
    let origin = match origin {
        Some(origin) => origin,
        None if stdio => "stdio://local".to_string(),
        None => usage_error(
            "dock serve 需要 --origin（桌面 GUI webview 的 Origin，如 tauri://localhost）",
        ),
    };
    let mode = Mode::Serve(ServeArgs {
        config: ServeConfig {
            application,
            origin,
        },
        bind,
        stdio,
        defaults,
        mcp,
        settings,
    });
    (mode, resume)
}

/// 宿主定开页设置的一个启动参数（`dock serve --system-prompt …`）。
fn host_flag(
    flag: &str,
    value: String,
    defaults: &mut ThreadDefaults,
    mcp: &mut Option<dock_base::config::McpOverride>,
    settings: &mut Vec<(String, String, String)>,
) -> Result<(), String> {
    // 逗号分开的名单；空串 = 一个都不给。
    let list = |v: &str| -> Vec<String> {
        v.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    match flag {
        "--preset" => defaults.preset = Some(value),
        "--system-prompt" | "--append-system-prompt" => {
            if defaults.instructions.is_some() {
                return Err("--system-prompt 和 --append-system-prompt 只能给一个".into());
            }
            defaults.instructions = Some((value, flag == "--system-prompt"));
        }
        "--tools" => defaults.tools = Some(list(&value)),
        "--skills" => defaults.skills = Some(list(&value)),
        "--model" => defaults.model = Some(value),
        "--effort" => defaults.effort = Some(value),
        "--mcp-config" => {
            // 直接写 JSON，或给一个 JSON 文件的路径（同 Claude 的 --mcp-config）。
            let text = if value.trim_start().starts_with(['{', '[']) {
                value
            } else {
                std::fs::read_to_string(&value)
                    .map_err(|e| format!("读不了 --mcp-config 文件 {value}：{e}"))?
            };
            let raw: serde_json::Value = serde_json::from_str(&text)
                .map_err(|e| format!("--mcp-config 不是合法的 JSON：{e}"))?;
            let servers = dock_base::config::mcp_servers_from_json(&raw)?;
            mcp.get_or_insert_with(Default::default)
                .servers
                .extend(servers);
        }
        "--set" => {
            let usage = "--set 后面要跟 <插件>.<设置>=<值>，如 harness.environment=false";
            let (path, raw) = value.split_once('=').ok_or(usage)?;
            let (plugin, key) = path.split_once('.').ok_or(usage)?;
            settings.push((plugin.to_string(), key.to_string(), raw.to_string()));
        }
        _ => unreachable!("host_flag 只收上面列的参数"),
    }
    Ok(())
}

fn usage_error(message: &str) -> ! {
    eprintln!("dock: {message}（dock --help 查看用法）");
    std::process::exit(2);
}

fn print_version() {
    println!("dock {}", env!("CARGO_PKG_VERSION"));
}

fn print_help() {
    eprintln!(
        "\
Dock — Grok-shaped TUI on a Cordis plugin tree.

Usage:
  dock [options]
  dock init
  dock doctor
  dock upgrade [--check | --rollback] [--force]
  dock uninstall [--all] [--yes] [--force]
  dock update --check
  dock serve --origin <origin> [--application <id>] [--bind <addr>] [options]
  dock serve --remote [--bind <addr>] [options]
  dock serve --stdio [--application <id>] [host options] [options]
  dock device add <name> | list | revoke <name|id>
  dock schedule list | run <id> [--input <text>] | pause <id> | resume <id>
  dock check plugin <dir> [--call <tool> [<json>]] | workflow <file.js> [--args <json>] | preset <agent.yml>
  dock mcp browser
  dock mcp canvas

Options:
  -r, --resume [id]  Restore the latest session for this cwd, or a specific id
  -V, --version      Print version and exit
  -h, --help         Show this help

init: create $DOCK_HOME (default ~/.dock) and a minimal config.toml skeleton only
when missing. Never overwrites an existing config. Uses env_key placeholders only
(no plaintext api_key). Prints next steps if models are not ready.

doctor: check PATH/binary, config.toml, model catalog, macOS quarantine / Linux
glibc hints, and --version. Exit 0 only when every check passes; problems → non-zero.

upgrade: download the release binary (sha256 → staged .new → mv → --version), same
atomic replace as install.sh. Refuses if another dock process or a *.lock under
$DOCK_HOME is currently held (no session mtime heuristic), unless --force. --check only
reports versions. Each upgrade keeps the replaced binary as .dock.previous next to it;
--rollback swaps the two back (run it again to undo) and auto-update skips the version
you left until a newer one ships. A release marked prerelease on GitHub after shipping
counts as withdrawn: upgrade / auto-update move you back to the latest release.
  DOCK_CHANNEL=stable|pre   stable=latest; pre requires a GitHub prerelease (no fallback)
  DOCK_VERSION / DOCK_BASE_URL / DOCK_INSTALL_DIR   same knobs as install.sh

update: always --check only (never installs). Use dock upgrade to install.

uninstall: remove what install.sh / dock upgrade put down: the dock binary (and the
kept previous one) in the install dir, and the PATH lines install.sh added to your shell
config (only the marked lines). $DOCK_HOME (sessions, config, secrets, memory) stays
unless --all, which asks you to type yes first (--yes skips the question). The desktop App is
not touched: drag it to the Trash.

check: validate a plugin / workflow / Agent preset with Dock's own rules, without a
session (offline tree: real tool table and plugin host, no MCP, no disk plugins).
plugin compiles and runs apply like `cordis_plugin reload` (--call invokes one of its
tools); workflow is the `validate_only` smoke run; preset lints one agent file (<id>.yml).
Exit 0 = pass, 1 = problems, 2 = usage.

serve: run headless for a parent process (the desktop GUI). The gateway listens
on loopback right away; stdout carries one JSON line per event: first
{{\"event\":\"ready\",\"ws\":…,\"ticket\":…}}, then a fresh ticket for every
{{\"cmd\":\"ticket\"}} written to stdin. Dock exits when stdin closes.
  --origin <origin>     Origin the tickets are bound to (e.g. tauri://localhost)
  --application <id>    Application id (default dock-gui)
  --bind <addr>         Loopback address (default 127.0.0.1:0, OS-assigned port)

serve --stdio: stdin / stdout are one dock.1 connection (one JSON-RPC message per
line) for a host that starts Dock itself (Apellea, an editor). The pipe is the
authentication: no ticket, no Origin; send initialize first. Dock exits when
stdin closes. Diagnostics go to stderr.

serve host options (this process only, nothing written to disk; a value sent in
thread/start or thread/open wins over the first four):
  --system-prompt <text>        Replace the whole system prompt
  --append-system-prompt <text> Append to the preset's persona
  --model <id>                  Model for new threads
  --effort <level>              Reasoning effort for new threads
  --preset <id>                 Preset for new threads (when presetId is absent)
  --tools <a,b,...>             Tool allowlist; \"\" = no tools
  --skills <a,b,...>            Skill allowlist; \"\" = no skills
  --mcp-config <json|file>      Extra MCP servers ({{\"mcpServers\":{{name:{{...}}}}}}); repeatable
  --strict-mcp-config           Only those servers: skip config.toml and built-in rows
  --set <plugin>.<key>=<value>  Override a plugin setting, e.g. harness.environment=false
  --no-session-persistence      New threads live in memory only (never saved)

serve --remote: long-running gateway for remote clients (desktop GUI or web UI
on another machine). Still binds loopback only (default 127.0.0.1:18990, never
walks to another port); put a TLS reverse proxy (Caddy / nginx) or Tailscale in
front of it. Clients authenticate with a device token, never a pairing ticket;
pairing HTTP routes are not served. Runs until SIGINT / SIGTERM.

device: manage device tokens for --remote. `add` prints the token once (only its
sha256 is stored in $DOCK_HOME/devices.json); `revoke` takes effect immediately
and drops that device's open connections.

mcp browser: Dock's browser MCP server on stdio (NDJSON JSON-RPC). Dock starts it
itself as the built-in [mcp_servers.browser] row; DOCK_BROWSER_MCP=off disables it.

mcp canvas: Dock's canvas MCP App on stdio: an Excalidraw board for diagrams plus
sandboxed HTML cards (dashboards, charts, prototypes) over MCP Apps.
Built-in [mcp_servers.canvas] row; pages and cards are per project under
$DOCK_HOME/apps/canvas/<cwd>/; DOCK_CANVAS_MCP=off disables it.

Sessions are stored in $DOCK_HOME/sessions/<cwd>/ (default ~/.dock/sessions/).
"
    );
}

/// 网关之后挂 dock.1 的功能插件（vcs、定时任务……，见 `dock_gateway::features`）。
async fn mount_gateway_features(root: &cordis::Context) -> Result<(), cordis::Error> {
    for feature in dock_gateway::features() {
        root.plugin(feature, ())?.wait().await?;
    }
    Ok(())
}

fn notify_preset_apply(outcome: ApplyRestoredPreset) {
    if let ApplyRestoredPreset::Failed { id, error } = outcome {
        eprintln!("dock: resume preset `{id}` not applied: {error}");
    }
}

fn resume_and_apply_preset(sessions: &Sessions, presets: &AgentPresets, id: &str) -> bool {
    let stamped = sessions.archived_preset_id(id);
    if !sessions.restore(id) {
        return false;
    }
    notify_preset_apply(apply_restored_preset(presets, stamped.as_deref()));
    true
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (mode, resume) = parse_args();
    if let Mode::Init = mode {
        match dock_cli::run_init() {
            Ok(outcome) => {
                dock_cli::print_init_report(&outcome);
                return Ok(());
            }
            Err(e) => {
                eprintln!("dock init 失败：{e}");
                std::process::exit(1);
            }
        }
    }
    if let Mode::Doctor = mode {
        let report = dock_cli::run_doctor();
        dock_cli::print_doctor_report(&report);
        std::process::exit(report.exit_code());
    }
    if let Mode::Upgrade(args) = &mode {
        match dock_cli::run_upgrade(args) {
            Ok(()) => return Ok(()),
            Err(e) => {
                eprintln!("dock: {e}");
                std::process::exit(1);
            }
        }
    }
    if let Mode::Uninstall(args) = &mode {
        if let Err(e) = dock_cli::run_uninstall(args) {
            eprintln!("dock: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Mode::McpBrowser = mode {
        // stdout 是协议通道：这里什么都不能往 stdout 打。
        dock_browser::serve_stdio().await?;
        return Ok(());
    }
    if let Mode::McpCanvas = mode {
        // 同上：stdout 是协议通道。
        dock_mcp_apps::canvas::serve_stdio().await?;
        return Ok(());
    }
    if let Mode::Device(cmd) = &mode {
        run_device(cmd);
        return Ok(());
    }
    if let Mode::Schedule(cmd) = mode {
        let path = dock_base::config::dock_home().join(dock_spine::SCHEDULES_FILE);
        let cron = dock_spine::Cron::at(path);
        if let Err(e) = dock_cli::run_schedule_cmd(&cron, cmd, &mut std::io::stdout()) {
            eprintln!("dock schedule: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Mode::Check(cmd) = mode {
        let code = dock_cli::run_check(cmd, &mut std::io::stdout()).await;
        std::process::exit(code);
    }
    // 内置浏览器行拉起的就是自己这个二进制（`dock mcp browser`）。
    if let Ok(exe) = std::env::current_exe() {
        // 模型跑的命令里给 `$DOCK_BIN`：技能脚本靠它调 `dock check`。
        dock_spine::set_dock_bin(exe.clone());
        dock_spine::register_builtin_browser_mcp(exe);
    }
    // 宿主给的 MCP 服务器要在挂 MCP 客户端之前定下。
    if let Mode::Serve(ServeArgs {
        mcp: Some(given), ..
    }) = &mode
    {
        dock_base::config::set_mcp_override(given.clone())?;
    }
    let root = cordis::Context::new();
    install_app(&root).await?;
    // Orchestration 层：跨会话的能力，spine 不依赖它，由组合根挂。插件的入口是
    // host.session_*，模型的入口是 project_task（在别的项目里开会话跑任务、结果回派活的那一页）。
    root.plugin(dock_orchestrator::orchestrator(), ())?
        .wait()
        .await?;
    root.plugin(dock_orchestrator::tool_project_task(), ())?
        .wait()
        .await?;
    // `--set`：插件都装好了（设置卡登记完）再盖，写错了直接退出。
    if let Mode::Serve(args) = &mode {
        if !args.settings.is_empty() {
            let card = root.require::<dock_spine::PluginSettings>(dock_spine::PLUGIN_SETTINGS)?;
            for (plugin, key, raw) in &args.settings {
                if let Err(e) = card.pretend(plugin, key, raw) {
                    usage_error(&format!("--set {plugin}.{key}={raw}：{e}"));
                }
            }
        }
    }
    // `--no-session-persistence`：根会话也不落盘。
    let ephemeral = matches!(&mode, Mode::Serve(args) if args.defaults.ephemeral);
    if let Some(sessions) = root.get::<Sessions>(SESSIONS).filter(|_| !ephemeral) {
        sessions.attach_disk();
        if let Some(presets) = root.get::<AgentPresets>(AGENT_PRESETS) {
            // Stamp the live preset on new archives even before `/preset`.
            sessions.seed_preset_if_unset(&presets.current_id());
        }
        match resume {
            ResumeArg::Off => {}
            ResumeArg::Latest => {
                if let Some(presets) = root.get::<AgentPresets>(AGENT_PRESETS) {
                    if let Some(id) = sessions.archived().into_iter().next().map(|s| s.id) {
                        let _ = resume_and_apply_preset(&sessions, &presets, &id);
                    }
                } else {
                    sessions.resume_latest();
                }
            }
            ResumeArg::Id(id) => {
                if let Some(presets) = root.get::<AgentPresets>(AGENT_PRESETS) {
                    let _ = resume_and_apply_preset(&sessions, &presets, &id);
                } else {
                    sessions.resume_id(&id);
                }
            }
        }
    }
    root.plugin(agent_loop(), ())?.wait().await?;
    root.plugin(session_actor(), ())?.wait().await?;
    match mode {
        Mode::Tui => {
            root.plugin(gateway(), ())?.wait().await?;
            mount_gateway_features(&root).await?;
            root.plugin(cron_driver(), ())?.wait().await?;
            // 后台查新版、装好，底栏提示重启生效（只管 ~/.local/bin 里那份 dock）。
            root.plugin(dock_cli::auto_update(), ())?.wait().await?;
            // 分页服务要在 TUI 之前挂上：事件循环第一帧就会问它当前是哪一页。
            root.plugin(tabs(), tab_mount())?.wait().await?;
            // 第 1 页的视图件挂在根上（第 2 页起由 `tab_mount` 按页挂），再起事件循环。
            for view in views() {
                root.plugin(view, ())?.wait().await?;
            }
            // 启动目录自带的 config.toml、lsp.json 还没点过头：在第 1 页上问。
            let page = root.clone();
            tokio::spawn(async move {
                let project = dock_spine::session_cwd(&page);
                dock_spine::confirm_project(&page, &project).await
            });
            root.plugin(tui(), ())?.wait().await?;
        }
        Mode::Serve(args) => {
            // 无头：不挂 TUI。分页服务照挂（不带视图），网关按线程开页；
            // 网关挂载即监听，stdout 只写控制行。
            // `--stdio` 的连接走管道，不绑端口。
            let mount = if args.stdio {
                gateway_stdio()
            } else {
                gateway_serve(args.bind)
            };
            root.plugin(mount, args.config)?.wait().await?;
            mount_gateway_features(&root).await?;
            root.plugin(cron_driver(), ())?.wait().await?;
            root.plugin(tabs(), tab_mount_headless())?.wait().await?;
            let control: Arc<ServeControl> = root.require::<ServeControl>(GATEWAY_SERVE)?;
            control.set_thread_defaults(args.defaults);
            let stdin = tokio::io::BufReader::new(tokio::io::stdin());
            // 父进程关了 stdin（退出或崩了）就收尾：会话是逐条实时落盘的，不用额外保存。
            if args.stdio {
                control.run_stdio(stdin, tokio::io::stdout()).await;
            } else {
                control.run(stdin, tokio::io::stdout()).await?;
            }
        }
        Mode::Remote { bind } => {
            root.plugin(gateway_remote(bind), ())?.wait().await?;
            mount_gateway_features(&root).await?;
            root.plugin(cron_driver(), ())?.wait().await?;
            // 常驻的远程网关也自动升级：装好后重启服务生效，状态项经网关推给客户端。
            root.plugin(dock_cli::auto_update(), ())?.wait().await?;
            root.plugin(tabs(), tab_mount_headless())?.wait().await?;
            let addr = root.require::<GatewayRef>(GATEWAY)?.local_addr();
            eprintln!("dock serve --remote：监听 ws://{addr}/api/ws（只绑回环）");
            eprintln!("  对外请在前面挂 TLS 反向代理或 Tailscale，见 docs/REMOTE.md。");
            match devices::list() {
                Ok(list) if list.is_empty() => {
                    eprintln!("  还没有设备令牌：dock device add <名字> 签一枚，客户端才连得上。")
                }
                Ok(list) => eprintln!("  已登记 {} 台设备（dock device list）。", list.len()),
                Err(e) => eprintln!("  读设备名单失败：{e}"),
            }
            wait_for_shutdown().await;
        }
        Mode::McpBrowser
        | Mode::McpCanvas
        | Mode::Device(_)
        | Mode::Schedule(_)
        | Mode::Check(_)
        | Mode::Init
        | Mode::Doctor
        | Mode::Upgrade(_)
        | Mode::Uninstall(_) => {
            unreachable!("handled before install_app")
        }
    }
    // 各页的会话到此为止：插件的 `session/end` 观察者在这里同步跑（之后运行时就收了）。
    dock_spine::announce_exit(&root);
    // 退出前收掉子代理的隔离工作树（docs/SUBAGENT-FORK.md 7.4）：没改动的删掉，有没合改动的留分支。
    if let Some(sub) = root.get::<dock_spine::Subagents>(dock_spine::SUBAGENTS) {
        for branch in sub.settle_worktrees() {
            eprintln!("dock: 子代理工作树还有没合回去的改动，留在分支 {branch}");
        }
    }
    Ok(())
}

/// `dock device …`：只动 `$DOCK_HOME/devices.json`，不起 Dock。
fn run_device(cmd: &DeviceCmd) {
    match cmd {
        DeviceCmd::Add(name) => match devices::add(name) {
            Ok((device, token)) => {
                println!(
                    "已添加设备「{}」（id {}）。令牌只显示这一次：",
                    device.name, device.id
                );
                println!();
                println!("{token}");
                println!();
                println!("客户端连接时填：wss://<你的域名>/api/ws 和这个令牌。");
                println!("丢了就撤销重签：dock device revoke {}", device.name);
            }
            Err(e) => fail(&e),
        },
        DeviceCmd::List => match devices::list() {
            Ok(list) if list.is_empty() => println!("还没有设备令牌（dock device add <名字>）。"),
            Ok(list) => {
                for d in list {
                    let used = d
                        .last_used_ms
                        .map(|ms| format!("最后使用 {}", when(ms)))
                        .unwrap_or_else(|| "从未使用".into());
                    println!(
                        "{}  {}  创建于 {}  {}",
                        d.id,
                        d.name,
                        when(d.created_ms),
                        used
                    );
                }
            }
            Err(e) => fail(&e),
        },
        DeviceCmd::Revoke(which) => match devices::revoke(which) {
            Ok(device) => println!(
                "已撤销设备「{}」（id {}）；它连着的连接会在几秒内断开。",
                device.name, device.id
            ),
            Err(e) => fail(&e),
        },
    }
}

fn fail(message: &str) -> ! {
    eprintln!("dock: {message}");
    std::process::exit(1);
}

/// 毫秒时间戳 → 距今多久（不引日期库）。
fn when(ms: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(ms);
    let secs = now.saturating_sub(ms) / 1000;
    match secs {
        0..=59 => "刚刚".into(),
        60..=3599 => format!("{} 分钟前", secs / 60),
        3600..=86_399 => format!("{} 小时前", secs / 3600),
        _ => format!("{} 天前", secs / 86_400),
    }
}

/// 常驻网关等 Ctrl-C 或 SIGTERM（systemd 停服务发的就是它）。会话逐条实时落盘，不用额外保存。
async fn wait_for_shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    eprintln!("dock serve --remote：收到退出信号，停止。");
}
