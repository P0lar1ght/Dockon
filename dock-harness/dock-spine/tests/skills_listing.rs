//! 技能目录经自带插件 `harness` 的 `listings` 部分进对话：目录、加载器、`/技能` 斜杠在产品
//! 同款的树上一起验（插件宿主在 crate `dock-plugins`，所以这些写成集成测试）。

use cordis::Context;
use dock_base::types::StepStart;
use dock_base::types::{LogEvent, PreStep, ToolCall, ToolResult};
use dock_spine::host::slash::{ExtraSlashKind, Slash};
use dock_spine::names::STEP_START;
use dock_spine::names::{AGENT_PRESETS, PRE_STEP, SESSIONS, SKILLS, SLASH, TOOLS, TOOLS_EXECUTE};
use dock_spine::prompt::assemble::SystemPrompt;
use dock_spine::prompt::context_usage::{occupancy_detail, snapshot_context, OccupancyKind};
use dock_spine::session::log::Sessions;
use dock_spine::tools::registry::Tools;
use dock_spine::tools::skills::discover::{scan_every_layer, SkillScope};
use dock_spine::tools::skills::*;

fn write_skill(root: &std::path::Path, name: &str, body: &str) {
    let skill_dir = root.join("skills").join(name);
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), body).unwrap();
}

/// Mount both halves, like `install_app` does: `skills` owns the catalog
/// and the listing, `tool-skills` registers the `skill` loader the listing
/// header names. Without the loader the listing is (correctly) withheld.
async fn mount_skills(ctx: &Context) {
    dock_spine::install_without_llm(ctx).await.unwrap();
    ctx.plugin(dock_spine::slash(), ())
        .unwrap()
        .wait()
        .await
        .unwrap();
    ctx.plugin(skills(), ()).unwrap().wait().await.unwrap();
    ctx.plugin(tool_skills(), ()).unwrap().wait().await.unwrap();
    // 目录怎么进对话是 `harness` 插件的 `listings` 部分的策略。
    dock_plugins::install_policies(ctx).await.unwrap();
}

/// 另一页：自己的 `Sessions`（会话身份 `main#2`），钉在 `project` 目录——桌面 GUI
/// 里进程 cwd 是数据目录，每个会话一个项目。
fn other_page(root: &Context, project: &std::path::Path) -> Context {
    let page = root.isolate(SESSIONS);
    let sessions = Sessions::tab(page.clone(), 2);
    sessions.pin_workspace_cwd(project);
    std::mem::forget(page.provide(SESSIONS, sessions).unwrap());
    page
}

fn reminders(ctx: &Context) -> Vec<String> {
    ctx.get::<Sessions>(SESSIONS)
        .unwrap()
        .events()
        .into_iter()
        .filter_map(|e| match e {
            LogEvent::SystemReminder(t) => Some(t),
            _ => None,
        })
        .collect()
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

#[tokio::test]
async fn pre_step_injects_skill_body() {
    let dir = tempfile::tempdir().unwrap();
    write_skill(
        dir.path(),
        "demo-skill",
        "---\nname: demo-skill\ndescription: Demo skill for inject tests.\n---\n\nDo the demo with $ARGUMENTS.\n",
    );
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
    let skills = ctx.get::<Skills>(SKILLS).unwrap();
    assert!(skills.get("demo-skill").is_some());
    ctx.waterfall(
        PRE_STEP,
        PreStep::new(
            "/demo-skill abc",
            true,
            dock_spine::session::log::ROOT_IDENTITY,
        ),
        || {
            PreStep::new(
                "/demo-skill abc",
                true,
                dock_spine::session::log::ROOT_IDENTITY,
            )
        },
    );
    let events = ctx.get::<Sessions>(SESSIONS).unwrap().events();
    let text = events
        .iter()
        .find_map(|e| match e {
            LogEvent::SystemReminder(t) => Some(t.as_str()),
            _ => None,
        })
        .expect("skill reminder");
    assert!(text.contains("<skill name=\"demo-skill\""), "{text}");
    assert!(text.contains("Do the demo with abc."), "{text}");
}

/// `/name` 在别的页上：按**那一页的项目**找技能，正文进**那一页**的会话。
#[tokio::test]
async fn slash_skill_resolves_in_the_pages_project_and_lands_on_that_page() {
    let startup = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let skill_dir = project
        .path()
        .join(".dock")
        .join("skills")
        .join("proj-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: proj-skill\ndescription: Only in the project.\n---\n\nProject body $ARGUMENTS.\n",
    )
    .unwrap();
    let _env = dock_base::test_env::scoped().home().cwd(startup.path());
    let root = cordis::Context::new();
    mount_skills(&root).await;
    let page = other_page(&root, project.path());
    let step = || PreStep::new("/proj-skill go", true, "main#2");
    dock_spine::tools::registry::with_exec_ctx_async(page.clone(), async {
        page.waterfall(PRE_STEP, step(), step);
    })
    .await;
    let on_page = reminders(&page);
    assert!(
        on_page.iter().any(|t| t.contains("Project body go.")),
        "技能正文该进这一页：{on_page:?}"
    );
    assert!(
        reminders(&root).is_empty(),
        "不该进第 1 页：{:?}",
        reminders(&root)
    );
}

/// 那一页的 `<system-reminder>` 目录列出它项目里的技能，`skill` 工具也加载得到。
#[tokio::test]
async fn listing_and_skill_tool_follow_the_pages_project() {
    let startup = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let skill_dir = project
        .path()
        .join(".dock")
        .join("skills")
        .join("proj-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: proj-skill\ndescription: Only in the project.\n---\n\nProject body.\n",
    )
    .unwrap();
    let _env = dock_base::test_env::scoped().home().cwd(startup.path());
    let root = cordis::Context::new();
    mount_skills(&root).await;
    let page = other_page(&root, project.path());
    let on_page = dock_spine::tools::registry::with_exec_ctx_async(page.clone(), async {
        let start = StepStart::new(0, "main#2");
        let seed = start.clone();
        page.waterfall(STEP_START, start, move || seed)
            .into_reminders()
            .join("\n")
    })
    .await;
    assert!(on_page.contains("可用技能"), "{on_page}");
    assert!(on_page.contains("proj-skill"), "{on_page}");
    let on_root = {
        let start = StepStart::new(0, dock_spine::session::log::ROOT_IDENTITY);
        let seed = start.clone();
        root.waterfall(STEP_START, start, move || seed)
            .into_reminders()
            .join("\n")
    };
    assert!(
        !on_root.contains("proj-skill"),
        "启动目录的页没有这个技能：{on_root}"
    );
    let tools = root.require::<Tools>(TOOLS).unwrap();
    // agent 循环按页调 `execute_on`（工具体跑在那一页的 exec ctx 里）。
    let out = tools
        .execute_on(
            &page,
            dock_base::types::ToolCall {
                id: "s1".into(),
                name: "skill".into(),
                arguments: r#"{"name":"proj-skill"}"#.into(),
            },
        )
        .await;
    assert!(out.content.contains("Project body."), "{}", out.content);
}

/// 关掉一个技能：斜杠、目录、`skill` 工具当场都没有它；低层同名的那份顶上；再打开就回来。
#[tokio::test]
async fn a_disabled_skill_disappears_everywhere_until_it_is_enabled() {
    let dir = tempfile::tempdir().unwrap();
    write_skill(
        dir.path(),
        "demo-skill",
        "---\nname: demo-skill\ndescription: The copy kept in the repo.\n---\n\nRepo body.\n",
    );
    write_skill(
        &dir.path().join(".dock"),
        "demo-skill",
        "---\nname: demo-skill\ndescription: The copy kept in the project.\n---\n\nProject body.\n",
    );
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
    let skills = ctx.get::<Skills>(SKILLS).unwrap();
    let projects = [Skills::cwd()];
    let top = skills.get("demo-skill").unwrap();
    assert_eq!(top.scope, SkillScope::Project);
    // 先冻结目录：开关之后得换一份，不能还是旧的。
    let listing = skills.listing_text();
    assert!(
        listing.contains("The copy kept in the project."),
        "{listing}"
    );

    skills.set_enabled(&projects, &top.path, false).unwrap();
    let lower = skills.get("demo-skill").expect("仓库那份顶上");
    assert_eq!(lower.scope, SkillScope::Bundled);
    let listing = skills.listing_text();
    assert!(listing.contains("The copy kept in the repo."), "{listing}");

    skills.set_enabled(&projects, &lower.path, false).unwrap();
    assert!(skills.get("demo-skill").is_none());
    assert!(!skills.listing_text().contains("demo-skill"));
    let slash = ctx.get::<Slash>(SLASH).unwrap();
    assert!(!slash.list().iter().any(|e| e.command == "demo-skill"));
    // agent 碰到它的文件也不会把它带回来。
    skills.notice_paths(std::slice::from_ref(&top.path));
    assert!(skills.get("demo-skill").is_none());
    let call = || ToolCall {
        id: "s1".into(),
        name: "skill".into(),
        arguments: r#"{"name":"demo-skill"}"#.into(),
    };
    let out = run_skill_tool(&ctx, call()).content;
    assert!(out.contains("turned skill \"demo-skill\" off"), "{out}");
    // 设置页照样列得出来，两份都标着关。
    let rows: Vec<_> = scan_every_layer(&projects[0])
        .into_iter()
        .filter(|r| r.skill.name == "demo-skill")
        .collect();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter().all(|r| !r.enabled && r.shadowed_by.is_none()),
        "{rows:?}"
    );

    skills.set_enabled(&projects, &top.path, true).unwrap();
    assert_eq!(skills.get("demo-skill").unwrap().scope, SkillScope::Project);
    assert!(slash.list().iter().any(|e| e.command == "demo-skill"));
    assert!(run_skill_tool(&ctx, call())
        .content
        .contains("Project body."));
}

/// 会话开着时别的工具往共享目录装了一个技能：下一轮就用得上，不用重启。只是多了一个的话
/// 目录不重写（走增量）；改了说明、删掉了才换一份。
#[tokio::test]
async fn skills_installed_while_running_show_up_on_the_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let shared = dock_base::config::agents_home();
    let put = |name: &str, desc: &str| {
        let text = format!("---\nname: {name}\ndescription: {desc}\n---\nBody of {name}.\n");
        write_skill(&shared, name, &text);
    };
    put("first", "Already installed before Dock started.");
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
    let skills = ctx.get::<Skills>(SKILLS).unwrap();
    let listing = skills.listing_text();
    assert!(listing.contains("Already installed"), "{listing}");
    let turn = || {
        let step = || PreStep::new("hi", true, dock_spine::session::log::ROOT_IDENTITY);
        ctx.waterfall(PRE_STEP, step(), step);
    };
    let slash = |name: &str| {
        let table = ctx.get::<Slash>(SLASH).unwrap().list();
        table.iter().any(|e| e.command == name)
    };

    put("second", "Installed by another tool just now.");
    assert!(!slash("second"));
    turn();
    assert!(slash("second"));
    assert_eq!(skills.listing_text(), listing, "多了一个不重写目录");
    let added = skills.added_since_listing(&Skills::cwd(), None);
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].name, "second");

    std::fs::remove_dir_all(shared.join("skills").join("first")).unwrap();
    turn();
    assert!(!slash("first"));
    let listing = skills.listing_text();
    assert!(!listing.contains("`first`"), "{listing}");
    assert!(listing.contains("`second`"), "{listing}");
}

#[tokio::test]
async fn reserved_slash_is_not_registered() {
    let dir = tempfile::tempdir().unwrap();
    write_skill(
        dir.path(),
        "help",
        "---\nname: help\ndescription: Must not shadow /help.\n---\n\nNope.\n",
    );
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
    let extras = ctx.get::<Slash>(SLASH).unwrap().list();
    assert!(extras.iter().any(|e| e.command == "skills"));
    assert!(!extras.iter().any(|e| e.command == "help"));
    assert!(extras
        .iter()
        .any(|e| e.command == "skills" && e.kind == ExtraSlashKind::Overlay));
}

#[tokio::test]
async fn catalog_rides_a_reminder_and_occupancy_counts_messages() {
    let dir = tempfile::tempdir().unwrap();
    write_skill(
        dir.path(),
        "demo-skill",
        "---\nname: demo-skill\ndescription: Demo skill for listing occupancy.\n---\n\nBody.\n",
    );
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
    let assembled = ctx
        .get::<SystemPrompt>(dock_spine::names::SYSTEM_PROMPT)
        .unwrap()
        .assemble();
    assert!(
        !assembled.contains("可用技能"),
        "目录走 reminder，不再进系统提示: {assembled}"
    );
    let start = StepStart::new(0, dock_spine::session::log::ROOT_IDENTITY);
    let seed = start.clone();
    let reminders = ctx
        .waterfall(STEP_START, start, move || seed)
        .into_reminders();
    let catalog = reminders
        .iter()
        .find(|t| t.contains("可用技能"))
        .expect("技能目录 reminder")
        .clone();
    assert!(catalog.starts_with("<system-reminder>"), "{catalog}");
    assert!(catalog.contains("demo-skill"), "{catalog}");
    // 模拟循环把这条 reminder 写进历史；`/context` 报的是实际注入的这份。
    ctx.require::<Sessions>(SESSIONS)
        .unwrap()
        .append(LogEvent::SystemReminder(catalog));
    let snap = snapshot_context(&ctx);
    let extra = snap
        .categories
        .iter()
        .find(|c| c.label == "技能")
        .expect("技能 legend");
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
    let detail = occupancy_detail(&ctx, OccupancyKind::Skills);
    assert_eq!(detail.kind, OccupancyKind::Skills);
    assert!(
        detail
            .groups
            .iter()
            .flat_map(|g| &g.rows)
            .any(|r| r.label == "demo-skill"),
        "{detail:?}"
    );
}

#[tokio::test]
async fn occupancy_lists_skills_category_even_without_project_skills() {
    let dir = tempfile::tempdir().unwrap();
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
    let snap = snapshot_context(&ctx);
    let extra = snap
        .categories
        .iter()
        .find(|c| c.label == "技能")
        .expect("技能 legend even without project skills");
    // 项目层没有技能也要有图例；内置技能（dock-harness）始终存在。
    assert!(extra.tokens > 0, "{extra:?}");
}

#[tokio::test]
async fn skill_tool_returns_body_and_siblings() {
    let dir = tempfile::tempdir().unwrap();
    write_skill(
        dir.path(),
        "demo-skill",
        "---\nname: demo-skill\ndescription: Demo skill for the skill tool.\n---\n\nLoaded $ARGUMENTS.\n",
    );
    std::fs::write(
        dir.path()
            .join("skills")
            .join("demo-skill")
            .join("notes.md"),
        "x",
    )
    .unwrap();
    let refs = dir.path().join("skills/demo-skill/references");
    std::fs::create_dir_all(&refs).unwrap();
    std::fs::write(refs.join("api.md"), "x").unwrap();
    write_skill(
        dir.path(),
        "hidden-one",
        "---\nname: hidden-one\ndescription: User slash only.\ndisable-model-invocation: true\n---\n\nSecret.\n",
    );
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
    let tools = ctx.require::<Tools>(TOOLS).unwrap();
    let out = tools
        .execute(dock_base::types::ToolCall {
            id: "s1".into(),
            name: "skill".into(),
            arguments: r#"{"name":"demo-skill","args":"zz"}"#.into(),
        })
        .await;
    assert!(
        out.content.contains("<skill name=\"demo-skill\""),
        "{}",
        out.content
    );
    assert!(out.content.contains("Loaded zz."), "{}", out.content);
    assert!(out.content.contains("notes.md"), "{}", out.content);
    // 分层技能：子目录里的文件要给出能直接读的相对路径，不能只露一个目录名。
    assert!(
        out.content.contains("- references/api.md"),
        "{}",
        out.content
    );
    assert!(!out.content.contains("- references\n"), "{}", out.content);
    let hidden = tools
        .execute(dock_base::types::ToolCall {
            id: "s2".into(),
            name: "skill".into(),
            arguments: r#"{"name":"hidden-one"}"#.into(),
        })
        .await;
    assert!(
        hidden.content.contains("user-invocable only"),
        "{}",
        hidden.content
    );
}

/// 中途在磁盘上发现的技能：目录不重写，下一步发一条「新增技能」增量（同目录的写法），
/// 只发一次；压缩吃掉了就补；别的页也知道（以前只写进动了文件的那一页，压缩后另由
/// Rust 补一句只有名字的）。
#[tokio::test]
async fn tools_execute_discovers_new_skill() {
    let dir = tempfile::tempdir().unwrap();
    write_skill(
        dir.path(),
        "demo-skill",
        "---\nname: demo-skill\ndescription: Already known.\n---\n\nOld.\n",
    );
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
    let first = step(&ctx);
    assert!(
        first
            .iter()
            .any(|t| t.starts_with(LISTING_MARKER) && t.contains("demo-skill")),
        "{first:?}"
    );
    let late = dir.path().join(".dock").join("skills").join("late-skill");
    std::fs::create_dir_all(&late).unwrap();
    let skill_md = late.join("SKILL.md");
    std::fs::write(
        &skill_md,
        "---\nname: late-skill\ndescription: Discovered mid session.\n---\n\nLate body.\n",
    )
    .unwrap();
    let result = ToolResult {
        call_id: "w1".into(),
        name: "write_file".into(),
        content: format!("created {}", skill_md.display()),
        ..Default::default()
    };
    ctx.waterfall(TOOLS_EXECUTE, result.clone(), move || result);
    let skills = ctx.get::<Skills>(SKILLS).unwrap();
    assert!(skills.get("late-skill").is_some());
    let extras = ctx.get::<Slash>(SLASH).unwrap().list();
    assert!(
        extras.iter().any(|e| e.command == "late-skill"),
        "{extras:?}"
    );
    // 回归：重扫以前只丢掉旧句柄（`Disposable` 丢掉不会注销），`/skills` 重新登记撞上
    // duplicate 被跳过，列表一直停在第一次同步。
    let overlay = extras.iter().find(|e| e.command == "skills").unwrap();
    assert!(
        overlay.text.contains("late-skill"),
        "`/skills` 要列出新发现的技能：{}",
        overlay.text
    );
    assert_eq!(
        extras.iter().filter(|e| e.command == "skills").count(),
        1,
        "{extras:?}"
    );

    let next = step(&ctx);
    let added = added_only(next.clone());
    assert_eq!(added.len(), 1, "{next:?}");
    assert!(
        added[0].contains("- `late-skill` — Discovered mid session.\n"),
        "{}",
        added[0]
    );
    assert!(
        !added[0].contains("demo-skill"),
        "目录里有的不重发：{}",
        added[0]
    );
    assert!(
        !next.iter().any(|t| t.starts_with(LISTING_MARKER)),
        "目录不重写：{next:?}"
    );
    assert!(added_only(step(&ctx)).is_empty(), "告诉过就不再发");

    // 压缩吃掉了目录和增量：目录照旧冻结的那份，新增的再补一次。
    let sessions = ctx.require::<Sessions>(SESSIONS).unwrap();
    sessions.replace_compacted(vec![LogEvent::SystemReminder("summary".into())]);
    let again = step(&ctx);
    assert!(
        again.iter().any(|t| t.starts_with(LISTING_MARKER)),
        "{again:?}"
    );
    let added = added_only(again);
    assert_eq!(added.len(), 1, "{added:?}");
    assert!(added[0].contains("late-skill"), "{}", added[0]);

    // 另一页也知道。
    let page = ctx.isolate("sessions");
    page.provide(SESSIONS, Sessions::tab(page.clone(), 2))
        .unwrap();
    let other = added_only(step(&page));
    assert_eq!(other.len(), 1, "{other:?}");
    assert!(other[0].contains("late-skill"), "{}", other[0]);
}

#[tokio::test]
async fn gated_skill_requires_activation_before_tool_load() {
    let dir = tempfile::tempdir().unwrap();
    write_skill(
        dir.path(),
        "gated-one",
        "---\nname: gated-one\ndescription: Only for Cargo manifests.\npaths:\n  - \"**/Cargo.toml\"\n---\n\nCargo rules $ARGUMENTS.\n",
    );
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
    // 激活前：不进 listing，skill 工具拒绝加载。
    let first = step(&ctx);
    assert!(first.iter().all(|t| !t.contains("gated-one")), "{first:?}");
    let tools = ctx.require::<Tools>(TOOLS).unwrap();
    let blocked = tools
        .execute(dock_base::types::ToolCall {
            id: "g1".into(),
            name: "skill".into(),
            arguments: r#"{"name":"gated-one"}"#.into(),
        })
        .await;
    assert!(
        blocked.content.contains("gated on paths"),
        "{}",
        blocked.content
    );
    // 触碰匹配路径 → 激活，下一步的增量告诉模型；之后工具可加载。
    let result = ToolResult {
        call_id: "g2".into(),
        name: "edit_file".into(),
        content: "updated Cargo.toml".into(),
        ..Default::default()
    };
    ctx.waterfall(TOOLS_EXECUTE, result.clone(), move || result);
    let added = added_only(step(&ctx));
    assert_eq!(added.len(), 1, "{added:?}");
    assert!(
        added[0].contains("- `gated-one` — Only for Cargo manifests."),
        "{}",
        added[0]
    );
    let ok = tools
        .execute(dock_base::types::ToolCall {
            id: "g3".into(),
            name: "skill".into(),
            arguments: r#"{"name":"gated-one","args":"now"}"#.into(),
        })
        .await;
    assert!(ok.content.contains("Cargo rules now"), "{}", ok.content);

    // 激活过的压缩之后也补（以前压缩后只补「中途发现的」，激活的就丢了）。
    let sessions = ctx.require::<Sessions>(SESSIONS).unwrap();
    sessions.replace_compacted(vec![LogEvent::SystemReminder("summary".into())]);
    let added = added_only(step(&ctx));
    assert!(
        added.len() == 1 && added[0].contains("gated-one"),
        "{added:?}"
    );
}

#[tokio::test]
async fn builtin_skill_is_listed_and_loadable() {
    let dir = tempfile::tempdir().unwrap();
    // 一次 scoped() 只持一把进程锁：home + cwd 必须链在同一 guard 上。
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
    let skills = ctx.get::<Skills>(SKILLS).unwrap();
    let sc = skills.get("dock-harness").expect("builtin dock-harness");
    assert_eq!(
        sc.scope,
        dock_spine::tools::skills::discover::SkillScope::Builtin
    );
    let listing = skills.listing_text();
    assert!(listing.contains("dock-harness"), "{listing}");
    let tools = ctx.require::<Tools>(TOOLS).unwrap();
    let out = tools
        .execute(dock_base::types::ToolCall {
            id: "b1".into(),
            name: "skill".into(),
            arguments: r#"{"name":"dock-harness"}"#.into(),
        })
        .await;
    assert!(
        out.content.contains("<skill name=\"dock-harness\""),
        "{}",
        out.content
    );
    // 正文里的 $SKILL_DIR 换成物化目录的绝对路径：脚本和参考文件的路径要能直接用。
    assert!(!out.content.contains("$SKILL_DIR"), "{}", out.content);
    assert!(
        out.content
            .contains("bundled/skills/dock-harness/scripts/check.sh"),
        "{}",
        out.content
    );
}

/// 别名（`aliases: [dock]`）：`/dock` 和 `/dock-harness` 是同一个技能——都登记成斜杠、
/// 都能加载；目录里只列真名一次。
#[tokio::test]
async fn a_skill_alias_is_a_second_slash_for_the_same_skill() {
    let dir = tempfile::tempdir().unwrap();
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
    let skills = ctx.get::<Skills>(SKILLS).unwrap();
    let by_alias = skills.get("dock").expect("alias resolves");
    assert_eq!(by_alias.name, "dock-harness");
    let (loaded, body) = skills.load("dock", "怎么接 MCP").unwrap();
    assert_eq!(loaded.name, "dock-harness");
    assert!(body.contains("怎么接 MCP"), "$ARGUMENTS 换成了别名后面的话");
    let listing = skills.listing_text();
    assert!(!listing.contains("`dock`"), "别名不进目录：{listing}");
    let slash = ctx.get::<Slash>(SLASH).unwrap();
    let commands: Vec<String> = slash.list().into_iter().map(|e| e.command).collect();
    assert!(
        commands.iter().any(|c| c == "dock") && commands.iter().any(|c| c == "dock-harness"),
        "{commands:?}"
    );
}

/// 目录 reminder 只发一次：历史里已经有一份就不再重注；压缩抹掉旧副本后重注。
#[tokio::test]
async fn catalog_injects_once_and_again_after_compaction() {
    let dir = tempfile::tempdir().unwrap();
    write_skill(
        dir.path(),
        "demo-skill",
        "---\nname: demo-skill\ndescription: Demo skill for the reminder test.\n---\n\nBody.\n",
    );
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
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
    write_skill(
        dir.path(),
        "demo-skill",
        "---\nname: demo-skill\ndescription: Demo skill for the child test.\n---\n\nBody.\n",
    );
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let root = cordis::Context::new();
    mount_skills(&root).await;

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
    wide.tools = Some(vec!["skill".into()]);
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

/// 切到调不动 `skill` 的预设：补一句「目录不再适用」，且只补一次。
#[tokio::test]
async fn preset_without_skill_retracts_the_catalog() {
    let dir = tempfile::tempdir().unwrap();
    write_skill(
        dir.path(),
        "demo-skill",
        "---\nname: demo-skill\ndescription: Demo skill for the retraction test.\n---\n\nBody.\n",
    );
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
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
    assert!(retract.contains("技能目录不再适用"), "{retract}");
    sessions.append(LogEvent::SystemReminder(retract));
    assert!(
        catalog_reminder(&ctx, dock_spine::session::log::ROOT_IDENTITY).is_none(),
        "停用说明只发一次"
    );
}

/// 预设的 `skills` 名单：目录只列名单里的（认 `前缀*`），`skill` 工具加载名单外的
/// 被拒；不写名单照旧全列。
#[tokio::test]
async fn preset_skill_list_narrows_the_catalog_and_the_loader() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["review-pr", "review-diff", "deploy-app"] {
        write_skill(
            dir.path(),
            name,
            &format!("---\nname: {name}\ndescription: Skill {name} for the preset filter test.\n---\n\nBody of {name}.\n"),
        );
    }
    let _env = dock_base::test_env::scoped().home().cwd(dir.path());
    let ctx = cordis::Context::new();
    mount_skills(&ctx).await;
    let all = catalog_reminder(&ctx, dock_spine::session::log::ROOT_IDENTITY).expect("listing");
    assert!(
        all.contains("deploy-app") && all.contains("review-pr"),
        "{all}"
    );

    let mut narrow = dock_spine::agent::presets::AgentPreset::new("narrow");
    narrow.skills = Some(vec!["review-*".into()]);
    let page = ctx.isolate(AGENT_PRESETS);
    page.provide(
        AGENT_PRESETS,
        dock_spine::agent::presets::AgentPresets::overlay(narrow),
    )
    .unwrap();
    let listed = catalog_reminder(&page, dock_spine::session::log::ROOT_IDENTITY).expect("listing");
    assert!(
        listed.contains("review-pr") && listed.contains("review-diff"),
        "{listed}"
    );
    assert!(!listed.contains("deploy-app"), "名单外的不列：{listed}");

    let call = |name: &str| ToolCall {
        id: "s".into(),
        name: "skill".into(),
        arguments: serde_json::json!({ "name": name }).to_string(),
    };
    let denied = dock_spine::tools::registry::with_exec_ctx(&page, || {
        run_skill_tool(&ctx, call("deploy-app"))
    });
    assert!(
        denied.content.contains("not enabled in this Agent preset"),
        "{}",
        denied.content
    );
    let loaded = dock_spine::tools::registry::with_exec_ctx(&page, || {
        run_skill_tool(&ctx, call("review-pr"))
    });
    assert!(
        loaded.content.contains("Body of review-pr"),
        "{}",
        loaded.content
    );
    // 根页没设名单：照旧能加载。
    let open = dock_spine::tools::registry::with_exec_ctx(&ctx, || {
        run_skill_tool(&ctx, call("deploy-app"))
    });
    assert!(
        open.content.contains("Body of deploy-app"),
        "{}",
        open.content
    );
}
