//! `dock check …`：不开会话，用 Dock 自己的规则检查插件、工作流、预设。
//!
//! 给写这些东西的 agent 用（`dock-harness` 技能的脚本经 `$DOCK_BIN check …` 调它），也给人
//! 在终端里用。检查跑在一棵离线树上（[`dock_plugins::install_offline`]）：真实的工具表与
//! 插件宿主，不连 MCP、不装磁盘插件、不起定时任务。通过回 0，有错回 1，用法错回 2。

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use cordis::Context;
use serde_json::Value;

use dock_spine::{
    Permissions, PluginSettings, ToolCall, Tools, TuiSlots, PERMISSIONS, PLUGIN_SETTINGS, TOOLS,
    TUI_SLOTS,
};

pub const CHECK_USAGE: &str = "用法：
  dock check plugin <插件目录> [--set <设置>=<值>]... [--pre-execute <工具名> <JSON 参数>]...
      下面几样按写的顺序跑，可以写多个：
      [--call <工具名> [<JSON 参数>]] [--api <网页调的函数> [<JSON 参数>]] [--tick] [--action <卡片 id> <按钮 id>]
  dock check workflow <脚本.js> [--args <JSON>] [--budget <N>]
  dock check preset <agent 文件 .yml>";

/// `--call` 等一颗工具最多这么久（插件工具可能发 HTTP）。
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// 拿来试拦截钩子的几种调用：命令、读、写、改、一颗参数形状完全不同的 MCP 工具。只过钩子，不执行。
const GUARD_SAMPLES: &[(&str, &str)] = &[
    ("bash", r#"{"command":"git push origin main"}"#),
    ("read_file", r#"{"target_file":"README.md"}"#),
    (
        "write_file",
        r#"{"target_file":"notes.txt","content":"hello"}"#,
    ),
    (
        "search_replace",
        r#"{"file_path":"notes.txt","old_string":"hello","new_string":"hi"}"#,
    ),
    ("mcp_demo__search", r#"{"query":"dock"}"#),
];

/// 真跑一步：调一颗工具、调网页界面（Dock App）用的一个函数、不等时间让定时器各跑一次、点前面
/// 几步挂出来的卡片上的按钮。
#[derive(Debug, PartialEq)]
pub enum Call {
    Tool(String, String),
    Api(String, String),
    Tick,
    Action(String, String),
}

#[derive(Debug, PartialEq)]
pub enum CheckCmd {
    Plugin {
        dir: PathBuf,
        /// 按顺序跑，前一步没成就停。
        calls: Vec<Call>,
        /// 各跑一次 `tools/pre-execute`（不执行工具），看钩子的裁决。
        pre_execute: Vec<(String, String)>,
        /// 当用户在设置卡里填了这些，不落盘。
        settings: Vec<(String, String)>,
    },
    Workflow {
        file: PathBuf,
        args: Option<Value>,
        budget: Option<u64>,
    },
    Preset {
        dir: PathBuf,
    },
}

/// 解析 `dock check` 后面的参数。
pub fn parse_check_args(args: &[String]) -> Result<CheckCmd, String> {
    let mut it = args.iter().peekable();
    let kind = it.next().map(String::as_str);
    match kind {
        Some("plugin") => {
            let Some(dir) = it.next() else {
                return Err(format!("缺少要检查的路径\n{CHECK_USAGE}"));
            };
            let mut calls = Vec::new();
            let mut pre_execute = Vec::new();
            let mut settings = Vec::new();
            while let Some(arg) = it.next() {
                match arg.as_str() {
                    "--call" | "--api" => {
                        let name = it.next().ok_or(format!("{arg} 后面要跟名字"))?.clone();
                        let given = it.next_if(|next| !next.starts_with("--"));
                        let input = given.cloned().unwrap_or_else(|| "{}".into());
                        calls.push(match arg.as_str() {
                            "--api" => Call::Api(name, input),
                            _ => Call::Tool(name, input),
                        });
                    }
                    "--tick" => calls.push(Call::Tick),
                    "--action" => {
                        let card = it.next().ok_or("--action 后面要跟卡片 id")?.clone();
                        let action = it.next().ok_or("--action 后面要跟按钮 id")?.clone();
                        calls.push(Call::Action(card, action));
                    }
                    "--pre-execute" => {
                        let tool = it.next().ok_or("--pre-execute 后面要跟工具名")?.clone();
                        let input = it.next().ok_or("--pre-execute 后面要跟 JSON 参数")?.clone();
                        pre_execute.push((tool, input));
                    }
                    "--set" => {
                        let (key, value) = it
                            .next()
                            .and_then(|s| s.split_once('='))
                            .ok_or("--set 后面要跟 <设置>=<值>")?;
                        settings.push((key.to_string(), value.to_string()));
                    }
                    other => return Err(format!("dock check plugin 不认识参数 {other}")),
                }
            }
            Ok(CheckCmd::Plugin {
                dir: PathBuf::from(dir),
                calls,
                pre_execute,
                settings,
            })
        }
        Some("workflow") => {
            let Some(file) = it.next() else {
                return Err(format!("缺少要检查的路径\n{CHECK_USAGE}"));
            };
            let mut args_json = None;
            let mut budget = None;
            while let Some(arg) = it.next() {
                match arg.as_str() {
                    "--args" => {
                        let raw = it.next().ok_or("--args 后面要跟 JSON")?;
                        args_json = Some(
                            serde_json::from_str(raw)
                                .map_err(|e| format!("--args 不是合法 JSON：{e}"))?,
                        );
                    }
                    "--budget" => {
                        let raw = it.next().ok_or("--budget 后面要跟数字")?;
                        budget = Some(
                            raw.parse::<u64>()
                                .ok()
                                .filter(|n| (1..=1024).contains(n))
                                .ok_or("--budget 是 1–1024 的整数")?,
                        );
                    }
                    other => return Err(format!("dock check workflow 不认识参数 {other}")),
                }
            }
            Ok(CheckCmd::Workflow {
                file: PathBuf::from(file),
                args: args_json,
                budget,
            })
        }
        Some("preset") => {
            let Some(dir) = it.next() else {
                return Err(format!("缺少要检查的路径\n{CHECK_USAGE}"));
            };
            if let Some(extra) = it.next() {
                return Err(format!("dock check preset 不认识参数 {extra}"));
            }
            Ok(CheckCmd::Preset {
                dir: PathBuf::from(dir),
            })
        }
        Some(other) => Err(format!("dock check 不认识 {other}\n{CHECK_USAGE}")),
        None => Err(CHECK_USAGE.into()),
    }
}

/// 跑一次检查，结果写进 `out`，回退出码（0 通过 / 1 有问题）。
pub async fn run_check(cmd: CheckCmd, out: &mut impl Write) -> i32 {
    match cmd {
        CheckCmd::Workflow { file, args, budget } => check_workflow(&file, args, budget, out).await,
        CheckCmd::Preset { dir } => check_preset(&dir, out).await,
        CheckCmd::Plugin {
            dir,
            calls,
            pre_execute,
            settings,
        } => check_plugin(&dir, calls, pre_execute, settings, out).await,
    }
}

async fn offline_root() -> Result<Context, String> {
    let root = Context::new();
    dock_plugins::install_offline(&root)
        .await
        .map_err(|e| format!("起离线检查环境失败：{e}"))?;
    Ok(root)
}

async fn check_workflow(
    file: &std::path::Path,
    args: Option<Value>,
    budget: Option<u64>,
    out: &mut impl Write,
) -> i32 {
    let script = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) => {
            let _ = writeln!(out, "✗ 读不了 {}：{e}", file.display());
            return 1;
        }
    };
    let stub_args = args.is_none();
    let hints = dock_gateway::handlers::workflow::display_hints(&script);
    let checked = tokio::task::spawn_blocking(move || {
        dock_spine::check_workflow_script(&script, args, budget)
    })
    .await
    .unwrap_or_else(|e| Err(format!("检查线程异常：{e}")));
    match checked {
        Ok(r) => {
            let _ = writeln!(out, "✓ 工作流 {} 冒烟通过（{} 个阶段）", r.name, r.phases);
            let _ = writeln!(out, "  走到的那条路径：{}", r.summary);
            let stem = file
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if !stem.is_empty() && stem != r.name {
                let _ = writeln!(
                    out,
                    "  注意：文件名 {stem} 和 meta.name {} 不一致，用户会按哪个名字找它容易混；改成一样",
                    r.name
                );
            }
            if stub_args {
                let _ = writeln!(
                    out,
                    "  没给 --args：引擎塞的是占位参数（query、objective），「缺参数」那条分支走不到；要测它用 --args '{{}}'。"
                );
            }
            if hints.is_empty() {
                let _ = writeln!(out, "  展示说明齐全：流程图和运行卡都有话可显示。");
            } else {
                let _ = writeln!(
                    out,
                    "  展示说明缺 {} 处（不影响运行；补上流程图和运行卡才读得懂，写法见 dock-harness 技能 references/workflows-js.md 的例子）：",
                    hints.len()
                );
                for hint in &hints {
                    let _ = writeln!(out, "    - {hint}");
                }
            }
            let _ = writeln!(
                out,
                "  这只证明元数据、编译和这一条 canned-host 路径没问题：没枚举分支、没碰真实工具。换几组有代表性的 --args 再跑，真跑之前先问用户。"
            );
            0
        }
        Err(e) => {
            let _ = writeln!(out, "✗ 工作流没通过：{e}");
            let _ = writeln!(
                out,
                "  按报错改脚本再跑这条命令。写法见 dock-harness 技能 references/workflows-js.md。"
            );
            1
        }
    }
}

async fn check_preset(dir: &std::path::Path, out: &mut impl Write) -> i32 {
    let tools = match offline_root().await {
        Ok(root) => root
            .get::<Tools>(TOOLS)
            .map(|t| t.specs().into_iter().map(|s| s.name).collect::<Vec<_>>())
            .unwrap_or_default(),
        Err(e) => {
            let _ = writeln!(out, "注意：{e}；不查工具名");
            Vec::new()
        }
    };
    let lint = dock_spine::lint_preset(dir, &tools);
    let title = if lint.name.is_empty() {
        lint.id.clone()
    } else {
        format!("{}（{}）", lint.id, lint.name)
    };
    let roles = if lint.roles.is_empty() {
        "谁都不派".to_string()
    } else {
        format!("能派：{}", lint.roles.join("、"))
    };
    if lint.errors.is_empty() {
        let _ = writeln!(out, "✓ 预设 {title} 能加载，{roles}");
    } else {
        let _ = writeln!(
            out,
            "✗ 预设 {title} 有 {} 处错误，{roles}",
            lint.errors.len()
        );
        for e in &lint.errors {
            let _ = writeln!(out, "  错误：{e}");
        }
    }
    for w in &lint.warnings {
        let _ = writeln!(out, "  提醒：{w}");
    }
    i32::from(!lint.errors.is_empty())
}

async fn check_plugin(
    dir: &std::path::Path,
    calls: Vec<Call>,
    pre_execute: Vec<(String, String)>,
    settings: Vec<(String, String)>,
    out: &mut impl Write,
) -> i32 {
    let root = match offline_root().await {
        Ok(root) => root,
        Err(e) => {
            let _ = writeln!(out, "✗ {e}");
            return 1;
        }
    };
    let checked = match dock_plugins::check_plugin_dir(&root, dir).await {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(out, "✗ {e}");
            return 1;
        }
    };
    // 回执里的「下一步」是写给会话里的模型的（use_tool / reload）；这里换成离线检查的说法。
    let report: Vec<&str> = checked
        .report
        .lines()
        .filter(|l| !l.starts_with("下一步："))
        .collect();
    let _ = writeln!(
        out,
        "{} {}",
        if checked.ok { "✓" } else { "✗" },
        report.join("\n")
    );
    let _ = writeln!(
        out,
        "（离线检查：装在一棵一次性的树上，用户的会话里还没装。工具用 --call 试调，钩子用 --pre-execute 看裁决；都过了再装进会话。）"
    );
    if !checked.ok {
        let _ = writeln!(out, "下一步：按报错的行号改 source.rhai，再跑这条检查。");
        return 1;
    }
    for (key, value) in &settings {
        let card = root.get::<PluginSettings>(PLUGIN_SETTINGS);
        let set = card.map_or(Err("设置服务没有挂载".into()), |card| {
            card.pretend(&checked.id, key, value)
        });
        if let Err(e) = set {
            let _ = writeln!(out, "✗ --set {key}：{e}");
            return 1;
        }
    }
    // 拦截钩子出错时会改东西的调用都会变成问用户，插件等于没在拦。没给样例也先拿几种
    // 常见调用试一遍，拼错函数名、把 `c.args.command` 当成每颗工具都有的，在这里就露出来。
    let mut broken = false;
    if checked.hooks.iter().any(|h| h == "tools/pre-execute") {
        for (tool, input) in GUARD_SAMPLES {
            if let dock_spine::PreExecuteVerdict::Broken(e) =
                dock_spine::simulate_pre_execute(&root, tool, input)
            {
                broken = true;
                let _ = writeln!(out, "✗ 自动试跑 {tool} {input} → 钩子出错：{e}");
            }
        }
        if !broken {
            let _ = writeln!(
                out,
                "✓ 拦截钩子自动试跑 {} 种调用，都没出错（拦得对不对用 --pre-execute 给样例看）",
                GUARD_SAMPLES.len()
            );
        }
    }
    for (tool, input) in &pre_execute {
        let line = match dock_spine::simulate_pre_execute(&root, tool, input) {
            dock_spine::PreExecuteVerdict::Allowed => "放行（之后照常过权限门）".to_string(),
            dock_spine::PreExecuteVerdict::Ask(r) => format!("要用户点头：{r}"),
            dock_spine::PreExecuteVerdict::Denied(r) => format!("拒绝：{r}"),
            dock_spine::PreExecuteVerdict::Rewritten { name, arguments } => {
                format!("改写成 {name} {arguments}")
            }
            dock_spine::PreExecuteVerdict::Broken(e) => {
                broken = true;
                format!("钩子出错，没给出裁决：{e}")
            }
        };
        let _ = writeln!(out, "• --pre-execute {tool} {input} → {line}");
    }
    if broken {
        let _ = writeln!(
            out,
            "下一步：按行号改 source.rhai 再检查。钩子对每颗工具都跑：先看 c.name，再取这颗工具才有的参数（没有的取到 ()）。"
        );
        return 1;
    }
    let mut failed = false;
    for call in &calls {
        failed = !run_step(&root, &checked, call, out).await;
        if failed {
            break;
        }
    }
    if !pre_execute.is_empty() || !calls.is_empty() {
        let left = checked.left_behind(&root);
        if !left.is_empty() {
            let _ = writeln!(
                out,
                "跑完以后（都没落盘）：\n  {}",
                left.replace('\n', "\n  ")
            );
        }
    }
    i32::from(failed)
}

/// 跑一步，结果写进 `out`，回成没成。
async fn run_step(
    root: &Context,
    checked: &dock_plugins::PluginCheck,
    call: &Call,
    out: &mut impl Write,
) -> bool {
    let label = match call {
        Call::Tool(name, _) => format!("--call {name}"),
        Call::Api(name, _) => format!("--api {name}"),
        Call::Tick => "--tick".to_string(),
        Call::Action(card, action) => format!("--action {card} {action}"),
    };
    let asking = root.get::<Permissions>(PERMISSIONS);
    let stuck = async {
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if let Some(prompt) = asking.as_ref().and_then(|p| p.front()) {
                return prompt;
            }
        }
    };
    let ran = tokio::select! {
        ran = tokio::time::timeout(CALL_TIMEOUT, run_call(root, checked, call)) => ran,
        prompt = stuck => {
            let _ = writeln!(
                out,
                "✗ {label}：停在一次要用户点头的调用上，离线检查里没人能点：\n  {}：{}\n要访问的域名写进 plugin.toml 的 [permissions] http 就不问；会改东西的命令和写文件装进会话再试（哪些命令不问见 references/plugins/host-api.md）。",
                prompt.tool,
                prompt.summary.replace('\n', "\n  ")
            );
            return false;
        }
    };
    let (ok, text) = match ran {
        Ok(Ok(text)) => (true, format!("回：\n{text}")),
        Ok(Err(e)) => (false, format!("没成：\n{e}")),
        Err(_) => (
            false,
            format!(
                "{} 秒没回：死循环，或者在等一个很慢的请求。",
                CALL_TIMEOUT.as_secs()
            ),
        ),
    };
    let _ = writeln!(out, "{} {label} {text}", if ok { "✓" } else { "✗" });
    ok
}

async fn run_call(
    root: &Context,
    checked: &dock_plugins::PluginCheck,
    call: &Call,
) -> Result<String, String> {
    match call {
        Call::Tool(name, arguments) => {
            if !checked.tools.contains(name) {
                let known = checked.tools.join("、");
                return Err(format!("插件没登记这颗工具（登记了：{known}）"));
            }
            let tools = root.get::<Tools>(TOOLS).ok_or("工具表没有挂载")?;
            let result = tools
                .execute(ToolCall {
                    id: "dock-check".into(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                })
                .await;
            if result.is_error {
                return Err(result.content);
            }
            Ok(result.content)
        }
        Call::Api(name, args) => {
            let app = root
                .get::<TuiSlots>(TUI_SLOTS)
                .and_then(|slots| slots.app(&checked.id))
                .ok_or("插件没有登记网页界面（host.register_app）")?;
            let args = serde_json::from_str(args).map_err(|e| format!("参数不是合法 JSON：{e}"))?;
            dock_spine::call_app(app, name.clone(), args, None, true)
                .await
                .map(|value| value.to_string())
                .map_err(|e| e.message)
        }
        Call::Tick => {
            let checked = checked.clone();
            let ran = tokio::task::spawn_blocking(move || checked.run_timers())
                .await
                .map_err(|e| format!("定时器线程异常：{e}"))?;
            match ran? {
                0 => Err("插件没有起定时器（host.every / host.after）".into()),
                n => Ok(format!("{n} 个定时器各跑了一次")),
            }
        }
        Call::Action(card, action) => checked
            .click(root, card, action)
            .await
            .map(|toast| toast.unwrap_or_else(|| "（没有提示）".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_each_kind_and_rejects_strays() {
        assert_eq!(
            parse_check_args(&args(&["plugin", "p", "--call", "ping", "{\"a\":1}"])).unwrap(),
            CheckCmd::Plugin {
                dir: "p".into(),
                calls: vec![Call::Tool("ping".into(), "{\"a\":1}".into())],
                pre_execute: Vec::new(),
                settings: Vec::new(),
            }
        );
        assert_eq!(
            parse_check_args(&args(&[
                "workflow",
                "w.js",
                "--args",
                "{\"q\":1}",
                "--budget",
                "4"
            ]))
            .unwrap(),
            CheckCmd::Workflow {
                file: "w.js".into(),
                args: Some(serde_json::json!({"q": 1})),
                budget: Some(4)
            }
        );
        // 工具不带参数时，后面的开关不会被当成它的参数。
        let CheckCmd::Plugin {
            calls, settings, ..
        } = parse_check_args(&args(&["plugin", "p", "--call", "ping", "--set", "k=v"])).unwrap()
        else {
            panic!()
        };
        assert_eq!(calls, [Call::Tool("ping".into(), "{}".into())]);
        assert_eq!(settings, [("k".to_string(), "v".to_string())]);
        assert!(parse_check_args(&args(&["workflow", "w.js", "--args", "{"])).is_err());
        assert!(parse_check_args(&args(&["workflow", "w.js", "--budget", "0"])).is_err());
        assert!(parse_check_args(&args(&["preset"])).is_err());
        assert!(parse_check_args(&args(&["preset", "d", "x"])).is_err());
        assert!(parse_check_args(&args(&["skill", "d"])).is_err());
    }

    async fn run(cmd: CheckCmd) -> (i32, String) {
        let mut out = Vec::new();
        let code = run_check(cmd, &mut out).await;
        (code, String::from_utf8(out).unwrap())
    }

    /// 插件：和 reload 同一条路编译、跑 apply、列出登记的工具；`--call` 真调一次，工具体里
    /// 的运行期错误只有这时才出现。坏了回 1 并带行号。检查不改 plugin.toml。
    #[tokio::test]
    async fn plugin_check_compiles_registers_and_calls() {
        let dir = tempfile::tempdir().unwrap();
        let _env = dock_base::test_env::scoped().home();
        let good = dir.path().join("hello");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(
            good.join("source.rhai"),
            r#"#{ inject: ["tools"], apply: |host| {
                host.register_tool(#{ name: "hello_hi", description: "hi",
                    parameters: #{ type: "object", properties: #{} },
                    execute: |args| { "hi " + args.who } });
                host.register_tool(#{ name: "hello_bad", description: "bad",
                    parameters: #{ type: "object", properties: #{} },
                    execute: |args| { no_such_fn(1) } });
            } }"#,
        )
        .unwrap();
        std::fs::write(good.join("plugin.toml"), "enabled = false\n").unwrap();
        let (code, out) = run(CheckCmd::Plugin {
            dir: good.clone(),
            calls: vec![Call::Tool("hello_hi".into(), r#"{"who":"dock"}"#.into())],
            pre_execute: Vec::new(),
            settings: Vec::new(),
        })
        .await;
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("hello_hi") && out.contains("hi dock"), "{out}");
        assert_eq!(
            std::fs::read_to_string(good.join("plugin.toml")).unwrap(),
            "enabled = false\n",
            "检查不该替用户启用插件"
        );
        let (code, out) = run(CheckCmd::Plugin {
            dir: good.clone(),
            calls: vec![Call::Tool("hello_bad".into(), "{}".into())],
            pre_execute: Vec::new(),
            settings: Vec::new(),
        })
        .await;
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("Function not found"), "{out}");

        let broken = dir.path().join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(
            broken.join("source.rhai"),
            "#{ apply: |host| { let x = ; } }",
        )
        .unwrap();
        let (code, out) = run(CheckCmd::Plugin {
            dir: broken,
            calls: Vec::new(),
            pre_execute: Vec::new(),
            settings: Vec::new(),
        })
        .await;
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("rhai syntax") && out.contains("line 1"),
            "{out}"
        );
    }

    /// `--set` 当用户填了设置来跑，不写进用户的设置文件；`--call` 停在要点头的命令上马上说清是哪一条，
    /// 以前干等 30 秒。
    #[tokio::test(flavor = "multi_thread")]
    async fn plugin_check_tries_settings_and_names_the_call_that_needs_a_yes() {
        let dir = tempfile::tempdir().unwrap();
        let _env = dock_base::test_env::scoped().home();
        let plugin = dir.path().join("opts");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(
            plugin.join("source.rhai"),
            r#"#{ inject: ["tools", "plugin.settings"], apply: |host| {
                host.register_settings(#{ title: "选项", fields: [
                    #{ key: "limit", type: "number", "default": 1 },
                    #{ key: "allow", type: "text", "default": "" },
                ] });
                host.register_tool(#{ name: "opts_show", execute: |args| `${host.setting("limit") + 1} ${host.setting("allow")}` });
                host.register_tool(#{ name: "opts_run", execute: |args| host.call_tool("bash", #{ command: "touch made.txt" }) });
            } }"#,
        )
        .unwrap();
        let check = |tool: &str, settings: &[(&str, &str)]| {
            run(CheckCmd::Plugin {
                dir: plugin.clone(),
                calls: vec![Call::Tool(tool.into(), "{}".into())],
                pre_execute: Vec::new(),
                settings: settings
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            })
        };
        let (code, out) = check("opts_show", &[("limit", "9"), ("allow", "a.js:3")]).await;
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("10 a.js:3"), "{out}");
        let saved = dock_base::config::dock_home().join("plugin-settings.json");
        assert!(!saved.exists(), "不替用户改设置");
        let (code, out) = check("opts_show", &[("limit", "很多")]).await;
        assert!(code == 1 && out.contains("--set limit"), "{out}");

        let asked = std::time::Instant::now();
        let (code, out) = check("opts_run", &[]).await;
        assert!(code == 1 && out.contains("touch made.txt"), "{out}");
        assert!(asked.elapsed() < Duration::from_secs(10), "不该干等");
    }

    /// `--tick`：后台定时的插件不用装进会话干等。设置、密钥都当用户填好了，定时器立刻各跑一次，
    /// 留下的状态和日志列出来，什么都不落盘。以前只好把密钥写死在源码里、改成马上到点再装。
    #[tokio::test(flavor = "multi_thread")]
    async fn plugin_check_runs_timers_right_away() {
        let dir = tempfile::tempdir().unwrap();
        let _env = dock_base::test_env::scoped().home();
        let plugin = dir.path().join("daily");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(
            plugin.join("source.rhai"),
            r#"#{ inject: ["plugin.settings", "status.items"], apply: |host| {
                host.register_settings(#{ title: "日报", fields: [
                    #{ key: "time", type: "string", "default": "18:30" },
                    #{ key: "daily_key", type: "secret" },
                ] });
                host.every(3600, || {
                    if host.setting("time") != "00:00" { host.log("还没到点"); return; }
                    let key = host.secret("daily_key");
                    host.save("sent", true);
                    host.log("发了，密钥 " + key.len() + " 位");
                    host.set_status(#{ id: "daily", text: "今天发过了" });
                });
            } }"#,
        )
        .unwrap();
        let tick = |settings: &[(&str, &str)]| {
            run(CheckCmd::Plugin {
                dir: plugin.clone(),
                calls: vec![Call::Tick],
                pre_execute: Vec::new(),
                settings: settings
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            })
        };
        let (code, out) = tick(&[]).await;
        assert!(code == 0 && out.contains("还没到点"), "{out}");
        let (code, out) = tick(&[("time", "00:00"), ("daily_key", "s3cret")]).await;
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("发了，密钥 6 位"), "{out}");
        assert!(out.contains("今天发过了"), "状态项也列出来：{out}");
        assert!(!out.contains("s3cret"), "密钥不印出来：{out}");
        let home = dock_base::config::dock_home();
        for made in ["plugin-state", "plugin-settings.json", "secrets.json"] {
            assert!(!home.join(made).exists(), "{made} 不该落盘");
        }
        // 没填密钥：定时器里没接住的错连原因一起报出来，退出码非 0，也不会停在一次确认上。
        let (code, out) = tick(&[("time", "00:00")]).await;
        assert!(
            code == 1 && out.contains("第 1 个定时器") && out.contains("密钥不存在"),
            "{out}"
        );
    }

    /// 几步连着试：工具挂出卡片，点它的按钮，按钮里叫醒 AI。检查里有一个假会话接着，插件不用为了过
    /// 检查到处包 `try`；留下的卡片、要送给 AI 的话都列出来。前一步没成，后面的不跑。
    #[tokio::test(flavor = "multi_thread")]
    async fn plugin_check_follows_a_card_to_its_button() {
        let dir = tempfile::tempdir().unwrap();
        let _env = dock_base::test_env::scoped().home();
        let plugin = dir.path().join(".dock/plugins/carder");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(
            plugin.join("source.rhai"),
            r#"#{ inject: ["tools"], apply: |host| {
                let home = host.view("session").home;
                host.register_tool(#{ name: "show_card", execute: |args| {
                    host.card(#{ id: "preview", title: "今天的日报", text: home, actions: [#{ id: "send", label: "发到群里" }],
                        on_action: |a| {
                            host.update_card("preview", #{ title: "发出去了", actions: [] });
                            host.followup("日报发了");
                            "发出去了"
                        } });
                    "看卡片"
                } });
            } }"#,
        )
        .unwrap();
        let check = |calls: Vec<Call>| {
            run(CheckCmd::Plugin {
                dir: plugin.clone(),
                calls,
                pre_execute: Vec::new(),
                settings: Vec::new(),
            })
        };
        let show = || Call::Tool("show_card".into(), "{}".into());
        let click = |card: &str| Call::Action(card.into(), "send".into());
        let (code, out) = check(vec![show()]).await;
        assert_eq!(code, 0, "{out}");
        let home = dir.path().canonicalize().unwrap();
        assert!(
            out.contains(&format!("card preview: 今天的日报 | {}", home.display())),
            "会话开在插件所在的项目：{out}"
        );
        assert!(out.contains("[发到群里] --action preview send"), "{out}");
        let (code, out) = check(vec![show(), click("preview")]).await;
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains("--action preview send 回：\n发出去了"),
            "{out}"
        );
        assert!(out.contains("card preview: 发出去了"), "{out}");
        assert!(out.contains("to the AI: 插件 carder"), "{out}");
        assert!(out.contains("日报发了"), "{out}");
        let (code, out) = check(vec![show(), click("nope"), click("preview")]).await;
        assert!(
            code == 1 && out.contains("没有卡片 nope（挂着的：preview）"),
            "{out}"
        );
        assert!(!out.contains("发出去了"), "前一步没成就停：{out}");
    }

    /// `--api`：网页调的函数不开页面也能试；插件 `throw` 的原话报出来。
    #[tokio::test(flavor = "multi_thread")]
    async fn plugin_check_calls_what_the_page_calls() {
        let dir = tempfile::tempdir().unwrap();
        let _env = dock_base::test_env::scoped().home();
        let plugin = dir.path().join("page");
        std::fs::create_dir_all(plugin.join("app")).unwrap();
        std::fs::write(plugin.join("app/index.html"), "<p>x</p>").unwrap();
        std::fs::write(
            plugin.join("source.rhai"),
            r#"#{ inject: ["tui.slots"], apply: |host| {
                host.register_app(#{ api: #{ half: |a| { if a.n == () { throw "要给 n"; } #{ half: a.n / 2 } } } });
            } }"#,
        )
        .unwrap();
        let check = |input: &str| {
            run(CheckCmd::Plugin {
                dir: plugin.clone(),
                calls: vec![Call::Api("half".into(), input.into())],
                pre_execute: Vec::new(),
                settings: Vec::new(),
            })
        };
        let (code, out) = check(r#"{"n":8}"#).await;
        assert!(code == 0 && out.contains(r#"{"half":4}"#), "{out}");
        let (code, out) = check("{}").await;
        assert!(code == 1 && out.contains("要给 n"), "{out}");
    }

    /// 钩子：`--pre-execute` 只跑一次 `tools/pre-execute`，不执行工具——拦 `rm -rf` 的插件
    /// 不用真跑 `rm -rf` 来试。放行 / 要确认 / 拒绝 / 改写各自报出来。
    /// 拦截钩子出错（拼错函数名；把 `c.args.command` 当成每颗工具都有）：不给样例也查得出来，
    /// 退出码非 0。以前这里打勾，装上以后那几次调用直接放行。
    #[tokio::test(flavor = "multi_thread")]
    async fn plugin_check_catches_a_broken_guard_without_samples() {
        let dir = tempfile::tempdir().unwrap();
        let _env = dock_base::test_env::scoped().home();
        let guard = dir.path().join("guard");
        std::fs::create_dir_all(&guard).unwrap();
        let check = |body: &str| {
            std::fs::write(
                guard.join("source.rhai"),
                format!(
                    "#{{ inject: [], apply: |host| {{ host.on(\"tools/pre-execute\", |c| {{ {body} }}); }} }}"
                ),
            )
            .unwrap();
            run(CheckCmd::Plugin {
                dir: guard.clone(),
                calls: Vec::new(),
                pre_execute: Vec::new(),
                settings: Vec::new(),
            })
        };
        let (code, out) =
            check(r#"if c.args.command.to_lower_typo() == "x" { 1 } else { () }"#).await;
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("to_lower_typo") && out.contains("✗ 自动试跑 bash"),
            "{out}"
        );

        let (code, out) =
            check(r#"if c.args.command.contains("push") { #{ ask: "要推" } } else { () }"#).await;
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("✗ 自动试跑 read_file") && !out.contains("✗ 自动试跑 bash"),
            "{out}"
        );

        let (code, out) =
            check(r#"if c.name == "bash" && c.args.command.contains("push") { #{ ask: "要推" } } else { () }"#).await;
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("都没出错"), "{out}");
    }

    #[tokio::test]
    async fn plugin_check_shows_what_a_hook_decides() {
        let dir = tempfile::tempdir().unwrap();
        let _env = dock_base::test_env::scoped().home();
        let guard = dir.path().join("guard");
        std::fs::create_dir_all(&guard).unwrap();
        std::fs::write(
            guard.join("source.rhai"),
            r#"#{ inject: [], apply: |host| {
                host.on("tools/pre-execute", |c| {
                    if c.name != "bash" { return (); }
                    let cmd = c.args.command;
                    if cmd.contains("rm -rf") { #{ ask: "要删目录" } }
                    else if cmd.contains("shutdown") { #{ deny: "不许关机" } }
                    else { () }
                });
            } }"#,
        )
        .unwrap();
        let pre = |cmd: &str| ("bash".to_string(), format!(r#"{{"command":"{cmd}"}}"#));
        let (code, out) = run(CheckCmd::Plugin {
            dir: guard,
            calls: Vec::new(),
            pre_execute: vec![pre("rm -rf build"), pre("shutdown now"), pre("ls")],
            settings: Vec::new(),
        })
        .await;
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains("rm -rf build\"} → 要用户点头：要删目录"),
            "{out}"
        );
        assert!(out.contains("shutdown now\"} → 拒绝：不许关机"), "{out}");
        assert!(out.contains("\"ls\"} → 放行"), "{out}");
        assert!(
            !out.contains("use_tool"),
            "离线检查不该叫模型去 use_tool：{out}"
        );
    }

    /// 工作流：同 validate_only；缺参数那条要显式给 `{}` / `null` 才走得到，没给 `--args` 时提醒这一点。
    #[tokio::test]
    async fn workflow_check_smokes_one_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("wf.js");
        std::fs::write(
            &file,
            r#"export const meta = { name: 'wf', description: 'd' }
if (!args?.query) await pause('缺 query', 'verification')
return await agent('读 ' + args?.query, { label: 'a' })"#,
        )
        .unwrap();
        let (code, out) = run(CheckCmd::Workflow {
            file: file.clone(),
            args: Some(serde_json::Value::Null),
            budget: None,
        })
        .await;
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("缺 query"), "{out}");
        assert!(out.contains("展示说明缺"), "{out}");
        assert!(out.contains("第 3 行派的子代理没写 title"), "{out}");
        let (_, out) = run(CheckCmd::Workflow {
            file: file.clone(),
            args: None,
            budget: None,
        })
        .await;
        assert!(out.contains("占位参数"), "{out}");
        std::fs::write(
            &file,
            "export const meta = { name: 'wf', description: 'd' }\ncomplete(1)\n",
        )
        .unwrap();
        let (code, out) = run(CheckCmd::Workflow {
            file,
            args: None,
            budget: None,
        })
        .await;
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("没有 complete()"), "{out}");
    }

    /// 预设：加载失败的是错误（回 1），能加载但多半写错的是提醒；工具名按真实工具表查。
    #[tokio::test]
    async fn preset_check_reports_errors_and_likely_mistakes() {
        let dir = tempfile::tempdir().unwrap();
        let _env = dock_base::test_env::scoped().home();
        let preset = dir.path().join("reviewer.yml");
        std::fs::write(
            &preset,
            "name: 审查\ntools: [read_file, Read, task]\non_demand_tool: [x]\nagents: [helper, nobody]\n\
             skills: []\nsubagents:\n  max_depth: 2\nshared_state:\n  - path: BOARD.md\n",
        )
        .unwrap();
        let helper = dir.path().join("helper.yml");
        std::fs::write(&helper, "name: 帮手\n").unwrap();
        let (code, out) = run(CheckCmd::Preset {
            dir: preset.clone(),
        })
        .await;
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("`on_demand_tool`"), "拼错的键：{out}");
        assert!(out.contains("`Read`"), "不存在的工具名：{out}");
        assert!(!out.contains("`read_file` 不是"), "真工具不该报：{out}");
        assert!(!out.contains("`subagents`"), "认识的键不该报：{out}");
        assert!(!out.contains("`skills`"), "认识的键不该报：{out}");
        assert!(out.contains("能派：helper"), "同一目录里的也读：{out}");
        assert!(out.contains("`nobody`"), "名单里没有的 agent：{out}");
        assert!(!out.contains("`helper`"), "{out}");
        assert!(out.contains("没写 description"), "{out}");
        assert!(out.contains("`BOARD.md` 在 git 项目里不共享"), "{out}");
        std::fs::write(&preset, "tools: read_file\n").unwrap();
        let (code, out) = run(CheckCmd::Preset { dir: preset }).await;
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("派不出去"), "{out}");
    }

    /// 改内置的只写几项是正常写法：叠到内置的上面检查，不说漏了这漏了那。以前的目录写法
    /// （`agent.yml` + `agents/`）照样能查。
    #[tokio::test]
    async fn a_partial_override_of_a_shipped_preset_checks_clean() {
        let dir = tempfile::tempdir().unwrap();
        let _env = dock_base::test_env::scoped().home();
        let preset = dir.path().join("code");
        std::fs::create_dir_all(preset.join("agents")).unwrap();
        std::fs::write(
            preset.join("agents").join("explore.yml"),
            "persona: 只看测试\n",
        )
        .unwrap();
        let check = || {
            run(CheckCmd::Preset {
                dir: preset.clone(),
            })
        };
        let (code, out) = check().await;
        assert_eq!(code, 0, "{out}");
        assert!(!out.contains("提醒"), "{out}");
        std::fs::write(preset.join("agent.yml"), "persona: 我的规矩\n").unwrap();
        let (code, out) = check().await;
        assert_eq!(code, 0, "{out}");
        assert!(!out.contains("提醒") && out.contains("编码"), "{out}");

        let flat = dir.path().join("explore.yml");
        std::fs::write(&flat, "persona: 只看测试\n").unwrap();
        let (code, out) = run(CheckCmd::Preset { dir: flat }).await;
        assert_eq!(code, 0, "{out}");
        assert!(!out.contains("提醒") && out.contains("调查"), "{out}");
    }
}
