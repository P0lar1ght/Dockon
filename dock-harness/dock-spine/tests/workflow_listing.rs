//! 工作流目录经自带插件 `harness` 的 `listings` 部分进对话（插件宿主在 crate `dock-plugins`，
//! 所以这些写成集成测试）。

use cordis::Context;
use dock_base::types::StepStart;
use dock_base::types::{LogEvent, ToolCall, ToolResult};
use dock_spine::host::slash::slash;
use dock_spine::host::slash::{ExtraSlashKind, Slash};
use dock_spine::names::{AGENT_PRESETS, STEP_START};
use dock_spine::names::{SESSIONS, SLASH, TOOLS_EXECUTE, WORKFLOWS};
use dock_spine::prompt::context_usage::{occupancy_detail, snapshot_context, OccupancyKind};
use dock_spine::session::log::Sessions;
use dock_spine::tools::workflow::*;

/// `DOCK_HOME` 指向临时目录 + 切 cwd，退出时还原（进程级状态由 test_env 串行化）。
fn env_in(dir: &std::path::Path) -> dock_base::test_env::EnvScope {
    std::fs::create_dir_all(dir.join("dock-home")).unwrap();
    dock_base::test_env::scoped()
        .cwd(dir)
        .set("DOCK_HOME", dir.join("dock-home"))
}

fn script(name: &str, desc: &str) -> String {
    format!("export const meta = {{ name: '{name}', description: '{desc}' }}\nreturn 'ok'")
}

async fn mount_workflows(ctx: &Context) {
    dock_spine::install_without_llm(ctx).await.unwrap();
    ctx.plugin(slash(), ()).unwrap().wait().await.unwrap();
    // `workflow` 按需加载：listing 要看得到 `use_tool` 才算叫得动它。
    ctx.plugin(dock_spine::tools::mcp::mcp_client(), ())
        .unwrap()
        .wait()
        .await
        .unwrap();
    ctx.plugin(tool_workflow(), ())
        .unwrap()
        .wait()
        .await
        .unwrap();
    // 目录怎么进对话是 `harness` 插件的 `listings` 部分的策略。
    dock_plugins::install_policies(ctx).await.unwrap();
}

/// 像循环那样跑一步 step-start，把这一步会落的提醒写进 `exec` 的会话，回它们。
fn step(exec: &Context) -> Vec<String> {
    let got = dock_spine::prompt::items::step_start_reminders(exec, 1);
    let sessions = exec.require::<Sessions>(SESSIONS).unwrap();
    for text in &got {
        sessions.append(LogEvent::SystemReminder(text.clone()));
    }
    got
}

fn added_only(got: Vec<String>) -> Vec<String> {
    got.into_iter()
        .filter(|t| t.starts_with(ADDED_MARKER))
        .collect()
}

fn catalog_reminder(exec: &Context, identity: &str) -> Option<String> {
    let start = StepStart::new(0, identity);
    let seed = start.clone();
    // 和循环一样：各插件排条目，再由内核对照这一页的历史解析（去重在那里）。
    dock_spine::tools::registry::with_exec_ctx(exec, || {
        let items = exec.waterfall(STEP_START, start, move || seed).into_items();
        let sessions = exec.get::<Sessions>(SESSIONS)?;
        let (pre, tail) = dock_spine::prompt::items::resolve(&sessions, items);
        pre.into_iter()
            .chain(tail)
            .find(|text| text.starts_with(LISTING_MARKER) || text.starts_with(RETRACT_MARKER))
    })
}

/// 子代理不许再起工作流。
///
/// 宽口径的（编码）的工具集里就有 `workflow`，而 workflow 的
/// 子代理默认就是这个角色；不挡的话每一层拿一份全新的 `agent_budget` 和一个
/// 全新的并发池，run 级预算管不住。
#[tokio::test]
async fn a_subagent_cannot_launch_another_workflow() {
    let dir = tempfile::tempdir().unwrap();
    let _env = env_in(dir.path());
    let ctx = Context::new();
    mount_workflows(&ctx).await;
    let call = || ToolCall {
        id: "nested".into(),
        name: WORKFLOW_TOOL_NAME.into(),
        arguments: r#"{"source":{"type":"name","name":"deep-research"}}"#.into(),
    };

    let child = ctx.isolate(dock_spine::names::AGENT_PRESETS);
    let role = dock_spine::AgentPreset::new("general-purpose");
    let role = dock_spine::AgentPresets::overlay(role).at_depth(1);
    let _held = child
        .provide(dock_spine::names::AGENT_PRESETS, role)
        .unwrap();
    let nested =
        dock_spine::tools::registry::with_exec_ctx_async(child, run_workflow_tool(&ctx, call()))
            .await;
    assert!(
        nested.content.contains("workflow_depth_exceeded"),
        "{}",
        nested.content
    );

    // 主会话（depth 0）不受影响。
    let top = run_workflow_tool(&ctx, call()).await;
    assert!(
        !top.content.contains("workflow_depth_exceeded"),
        "{}",
        top.content
    );
}

#[tokio::test]
async fn builtin_deep_research_is_a_slash_extra() {
    let dir = tempfile::tempdir().unwrap();
    let _env = env_in(dir.path());
    let ctx = cordis::Context::new();
    mount_workflows(&ctx).await;
    let extras = ctx.get::<Slash>(SLASH).unwrap().list();
    let extra = extras
        .iter()
        .find(|e| e.command == "deep-research")
        .expect("deep-research extra");
    assert_eq!(extra.kind, ExtraSlashKind::Tool);
    assert_eq!(extra.text, WORKFLOW_TOOL_NAME);
    assert!(!extras.iter().any(|e| e.command == "workflow"));
    let catalog = ctx.get::<Workflows>(WORKFLOWS).unwrap().catalog();
    assert!(catalog.iter().any(|w| w.name == "deep-research"));
}

#[tokio::test]
async fn project_custom_workflow_registers_extra() {
    let dir = tempfile::tempdir().unwrap();
    let wf_dir = dir.path().join(".dock").join("workflows");
    std::fs::create_dir_all(&wf_dir).unwrap();
    std::fs::write(
        wf_dir.join("review-pr.js"),
        script("review-pr", "Review a PR."),
    )
    .unwrap();
    let _env = env_in(dir.path());
    let ctx = cordis::Context::new();
    mount_workflows(&ctx).await;
    let extras = ctx.get::<Slash>(SLASH).unwrap().list();
    assert!(
        extras
            .iter()
            .any(|e| e.command == "review-pr" && e.kind == ExtraSlashKind::Tool),
        "{extras:?}"
    );
}

#[tokio::test]
async fn reserved_workflow_filename_is_not_an_extra() {
    let dir = tempfile::tempdir().unwrap();
    let wf_dir = dir.path().join(".dock").join("workflows");
    std::fs::create_dir_all(&wf_dir).unwrap();
    std::fs::write(
        wf_dir.join("help.js"),
        script("help", "Must not shadow /help."),
    )
    .unwrap();
    let _env = env_in(dir.path());
    let ctx = cordis::Context::new();
    mount_workflows(&ctx).await;
    let extras = ctx.get::<Slash>(SLASH).unwrap().list();
    assert!(!extras.iter().any(|e| e.command == "help"));
    assert!(!extras.iter().any(|e| e.command == "workflow"));
}

#[tokio::test]
async fn catalog_rides_a_reminder_and_occupancy_counts_messages() {
    let dir = tempfile::tempdir().unwrap();
    let _env = env_in(dir.path());
    let ctx = cordis::Context::new();
    mount_workflows(&ctx).await;
    let assembled = ctx
        .get::<dock_spine::prompt::assemble::SystemPrompt>(dock_spine::names::SYSTEM_PROMPT)
        .unwrap()
        .assemble();
    assert!(
        !assembled.contains("可用工作流"),
        "目录走 reminder，不再进系统提示: {assembled}"
    );
    let start = StepStart::new(0, dock_spine::session::log::ROOT_IDENTITY);
    let seed = start.clone();
    let reminders = ctx
        .waterfall(STEP_START, start, move || seed)
        .into_reminders();
    let catalog = reminders
        .iter()
        .find(|t| t.contains("可用工作流"))
        .expect("工作流目录 reminder")
        .clone();
    assert!(catalog.starts_with("<system-reminder>"), "{catalog}");
    assert!(catalog.contains("deep-research"), "{catalog}");
    // 模拟循环把这条 reminder 写进历史；`/context` 报的是实际注入的这份。
    ctx.require::<Sessions>(SESSIONS)
        .unwrap()
        .append(LogEvent::SystemReminder(catalog));
    let snap = snapshot_context(&ctx);
    let extra = snap
        .categories
        .iter()
        .find(|c| c.label == "工作流")
        .expect("工作流 legend");
    assert!(extra.tokens > 0);
    assert!(
        extra
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("已计入消息")),
        "{extra:?}"
    );
    assert_eq!(
        snap.used,
        snap.system_prompt_tokens
            .saturating_add(snap.message_tokens)
            .saturating_add(snap.tool_definitions_tokens)
    );
    let detail = occupancy_detail(&ctx, OccupancyKind::Workflows);
    assert_eq!(detail.kind, OccupancyKind::Workflows);
    assert!(
        detail
            .groups
            .iter()
            .flat_map(|g| &g.rows)
            .any(|r| r.label == "deep-research"),
        "{detail:?}"
    );
}

/// 中途发现的工作流：目录不重写，下一步发一条「新增工作流」增量，只发一次；压缩吃掉了
/// 就补；别的页也知道（以前只写进第 1 页）。
#[tokio::test]
async fn tools_execute_discovers_new_workflow() {
    let dir = tempfile::tempdir().unwrap();
    let _env = env_in(dir.path());
    let ctx = cordis::Context::new();
    mount_workflows(&ctx).await;
    let first = step(&ctx);
    assert!(
        first.iter().any(|t| t.starts_with(LISTING_MARKER)),
        "{first:?}"
    );
    let wf_dir = dir.path().join(".dock").join("workflows");
    std::fs::create_dir_all(&wf_dir).unwrap();
    let path = wf_dir.join("late-flow.js");
    std::fs::write(&path, script("late-flow", "Discovered mid session.")).unwrap();
    let result = ToolResult {
        call_id: "w1".into(),
        name: "write_file".into(),
        content: format!("created {}", path.display()),
        ..Default::default()
    };
    ctx.waterfall(TOOLS_EXECUTE, result.clone(), move || result);
    let extras = ctx.get::<Slash>(SLASH).unwrap().list();
    assert!(
        extras.iter().any(|e| e.command == "late-flow"),
        "{extras:?}"
    );

    let next = step(&ctx);
    let added = added_only(next.clone());
    assert_eq!(added.len(), 1, "{next:?}");
    assert!(
        added[0].contains("- `late-flow` — Discovered mid session.\n"),
        "{}",
        added[0]
    );
    assert!(
        !added[0].contains("deep-research"),
        "目录里有的不重发：{}",
        added[0]
    );
    assert!(
        !next.iter().any(|t| t.starts_with(LISTING_MARKER)),
        "目录不重写：{next:?}"
    );
    assert!(added_only(step(&ctx)).is_empty(), "告诉过就不再发");

    let sessions = ctx.require::<Sessions>(SESSIONS).unwrap();
    sessions.replace_compacted(vec![LogEvent::SystemReminder("summary".into())]);
    let added = added_only(step(&ctx));
    assert!(
        added.len() == 1 && added[0].contains("late-flow"),
        "压缩后补：{added:?}"
    );

    let page = ctx.isolate("sessions");
    page.provide(SESSIONS, Sessions::tab(page.clone(), 2))
        .unwrap();
    let other = added_only(step(&page));
    assert!(
        other.len() == 1 && other[0].contains("late-flow"),
        "别的页也知道：{other:?}"
    );
}

/// 回归：斜杠表只扫当前目录，只经视图第一次扫到的项目登不上斜杠；而且重扫时只丢掉旧
/// 句柄（`Disposable` 丢掉不会注销），删掉的工作流一直留在斜杠表里，描述改了也不更新
/// （同名再登记撞 duplicate 被跳过）。现在斜杠表列所有扫过的项目，重扫先注销再登。
#[tokio::test]
async fn slash_extras_cover_every_project_seen() {
    let dir = tempfile::tempdir().unwrap();
    let _env = env_in(dir.path());
    let ctx = cordis::Context::new();
    mount_workflows(&ctx).await;
    let project = |name: &str, flow: &str| {
        let root = dir.path().join(name);
        let wf_dir = root.join(".dock").join("workflows");
        std::fs::create_dir_all(&wf_dir).unwrap();
        let path = wf_dir.join(format!("{flow}.js"));
        std::fs::write(&path, script(flow, "A project workflow.")).unwrap();
        (root, path)
    };
    let page = |root: &std::path::Path, index: usize| {
        let page = ctx.isolate("sessions");
        let sessions = Sessions::tab(page.clone(), index);
        sessions.pin_workspace_cwd(root);
        page.provide(SESSIONS, sessions).unwrap();
        page
    };
    // 在某一页的工具调用里写了工作流文件（tools/execute 在那一页的 exec ctx 里跑）。
    let wrote = |page: &Context, path: &std::path::Path| {
        let result = ToolResult {
            call_id: "w".into(),
            name: "write_file".into(),
            content: format!("created {}", path.display()),
            ..Default::default()
        };
        dock_spine::tools::registry::with_exec_ctx(page, || {
            ctx.waterfall(TOOLS_EXECUTE, result.clone(), move || result)
        });
    };
    let commands = || -> Vec<String> {
        ctx.get::<Slash>(SLASH)
            .unwrap()
            .list()
            .into_iter()
            .map(|e| e.command)
            .collect()
    };

    let (a_root, a_flow) = project("a", "a-flow");
    let a = page(&a_root, 2);
    wrote(&a, &a_flow);
    assert!(
        commands().contains(&"a-flow".to_string()),
        "{:?}",
        commands()
    );

    let (b_root, b_flow) = project("b", "b-flow");
    let b = page(&b_root, 3);
    wrote(&b, &b_flow);
    let now = commands();
    assert!(now.contains(&"b-flow".to_string()), "{now:?}");
    assert!(
        now.contains(&"a-flow".to_string()),
        "B 页重扫不该注销 A 项目的斜杠：{now:?}"
    );

    // 只经视图第一次扫到的项目（那一页开始第一步），斜杠也登上。
    let (c_root, _) = project("c", "c-flow");
    let c = page(&c_root, 4);
    step(&c);
    let now = commands();
    assert!(now.contains(&"c-flow".to_string()), "{now:?}");
    assert!(
        now.contains(&"a-flow".to_string()) && now.contains(&"b-flow".to_string()),
        "{now:?}"
    );
    assert!(
        now.contains(&"deep-research".to_string()),
        "内置的还在：{now:?}"
    );

    // A 项目删掉 a-flow、B 项目改了 b-flow 的描述：重扫之后斜杠表跟着变。
    std::fs::remove_file(&a_flow).unwrap();
    wrote(&a, &a_flow);
    std::fs::write(&b_flow, script("b-flow", "Rewritten description.")).unwrap();
    wrote(&b, &b_flow);
    let entries = ctx.get::<Slash>(SLASH).unwrap().list();
    assert!(
        !entries.iter().any(|e| e.command == "a-flow"),
        "删掉的工作流要从斜杠表里下去：{entries:?}"
    );
    let b_entry = entries.iter().find(|e| e.command == "b-flow").unwrap();
    assert_eq!(b_entry.description, "Rewritten description.");
    assert!(entries.iter().any(|e| e.command == "c-flow"), "{entries:?}");
}

/// 目录 reminder 只发一次；压缩抹掉旧副本后重注。
#[tokio::test]
async fn catalog_injects_once_and_again_after_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let _env = env_in(dir.path());
    let ctx = cordis::Context::new();
    mount_workflows(&ctx).await;
    let first = catalog_reminder(&ctx, dock_spine::session::log::ROOT_IDENTITY).expect("first");
    let sessions = ctx.require::<Sessions>(SESSIONS).unwrap();
    sessions.append(LogEvent::SystemReminder(first));
    assert!(
        catalog_reminder(&ctx, dock_spine::session::log::ROOT_IDENTITY).is_none(),
        "历史里已有就不再注入"
    );
    sessions.replace_compacted(vec![LogEvent::SystemReminder("summary".into())]);
    assert!(
        catalog_reminder(&ctx, dock_spine::session::log::ROOT_IDENTITY).is_some(),
        "压缩后要重注"
    );
}

/// 子代理默认不带目录；定义里开了 `listings: true` 才带。
#[tokio::test]
async fn child_catalog_is_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let _env = env_in(dir.path());
    let root = cordis::Context::new();
    mount_workflows(&root).await;

    let child = root.isolate("sessions").isolate("agentPresets");
    child
        .provide(SESSIONS, Sessions::isolated_as(child.clone(), "child-1"))
        .unwrap();
    assert!(
        catalog_reminder(&child, "child-1").is_none(),
        "子代理默认不带目录"
    );

    let mut wide = dock_spine::agent::presets::AgentPreset {
        name: "通用".into(),
        listings: true,
        ..Default::default()
    };
    wide.tools = Some(vec![WORKFLOW_TOOL_NAME.into(), "use_tool".into()]);
    child
        .provide(
            AGENT_PRESETS,
            dock_spine::agent::presets::AgentPresets::overlay(wide.clone()),
        )
        .unwrap();
    assert!(
        catalog_reminder(&child, "child-1").is_some(),
        "listings: true 才带"
    );
}

/// 切到调不动 `workflow` 的预设：补一句「目录不再适用」，且只补一次。
#[tokio::test]
async fn preset_without_workflow_retracts_the_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let _env = env_in(dir.path());
    let ctx = cordis::Context::new();
    mount_workflows(&ctx).await;
    let first = catalog_reminder(&ctx, dock_spine::session::log::ROOT_IDENTITY).expect("first");
    let sessions = ctx.require::<Sessions>(SESSIONS).unwrap();
    sessions.append(LogEvent::SystemReminder(first));

    let mut narrow = dock_spine::agent::presets::AgentPreset::new("narrow");
    narrow.tools = Some(vec!["read_file".into()]);
    ctx.provide(
        AGENT_PRESETS,
        dock_spine::agent::presets::AgentPresets::overlay(narrow),
    )
    .unwrap();

    let retract =
        catalog_reminder(&ctx, dock_spine::session::log::ROOT_IDENTITY).expect("retraction");
    assert!(retract.contains("工作流目录不再适用"), "{retract}");
    sessions.append(LogEvent::SystemReminder(retract));
    assert!(
        catalog_reminder(&ctx, dock_spine::session::log::ROOT_IDENTITY).is_none(),
        "停用说明只发一次"
    );
}
