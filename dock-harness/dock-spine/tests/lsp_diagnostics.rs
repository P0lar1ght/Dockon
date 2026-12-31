//! 改完代码自动报错的整条链：编辑工具 → 语言服务器（假的，规则见 `dock_lsp::fake`）→ 自带策略
//! 插件 `diagnostics` → 进这一轮的对话。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cordis::Context;
use dock_lsp::fake::Fake;
use dock_plugins::{install_policies, DynamicRunner, PersistScope};
use dock_spine::{
    agent_loop, install_core, jobs, permissions, settings, tool_lsp, turn, workspace_tools,
    AppSettings, BoxFuture, Llm, LlmOutput, LogEvent, LoopHandle, PermissionMode,
    PermissionOptionKind, Permissions, PluginSettings, PromptRequest, Sampler, Sessions,
    StreamDelta, ToolCall, AGENT_LOOP, DYNAMIC_CORDIS_RUNNER, LLM, PERMISSIONS, PLUGIN_SETTINGS,
    SESSIONS, SETTINGS,
};
use serde_json::{json, Value};

/// 照排好的来：一次采样发一颗调用，排完了就说「好了」。
#[derive(Default)]
struct Script(Mutex<VecDeque<ToolCall>>);

impl Sampler for Script {
    fn sample<'a>(
        &'a self,
        _request: PromptRequest,
        _on_delta: Box<dyn FnMut(StreamDelta) + Send + 'a>,
    ) -> BoxFuture<'a, LlmOutput> {
        let next = self.0.lock().unwrap().pop_front();
        Box::pin(async move {
            match next {
                Some(call) => LlmOutput {
                    tool_calls: vec![call],
                    ..LlmOutput::default()
                },
                None => LlmOutput {
                    text: "好了".into(),
                    ..LlmOutput::default()
                },
            }
        })
    }
}

struct Project {
    dir: PathBuf,
    fake: Arc<Fake>,
    script: Arc<Script>,
    root: Context,
}

impl Project {
    async fn boot(home: &Path) -> Self {
        let p = Self::boot_unconfirmed(home).await;
        dock_base::trust::seen(&p.dir.join(".dock/lsp.json"))
            .unwrap()
            .remember()
            .unwrap();
        p
    }

    /// 项目自带的 lsp.json 还没点过头。
    async fn boot_unconfirmed(home: &Path) -> Self {
        let dir = home.join("proj").canonicalize().unwrap();
        let fake = Arc::new(Fake::default());
        let config = json!({ "fake": {
            "command": fake.serve().await,
            "transport": "socket",
            "extensionToLanguage": { ".x": "x" },
        } });
        std::fs::create_dir_all(dir.join(".dock")).unwrap();
        std::fs::write(dir.join(".dock/lsp.json"), config.to_string()).unwrap();

        let root = Context::new();
        install_core(&root).await.unwrap();
        for plugin in [settings(), turn(), permissions(), jobs(), workspace_tools()] {
            root.plugin(plugin, ()).unwrap().wait().await.unwrap();
        }
        root.require::<AppSettings>(SETTINGS)
            .unwrap()
            .set_permission_mode(PermissionMode::Allow);
        root.plugin(tool_lsp(), ()).unwrap().wait().await.unwrap();
        install_policies(&root).await.unwrap();
        let script = Arc::new(Script::default());
        root.provide(LLM, Llm::from_sampler(root.clone(), script.clone()))
            .unwrap();
        root.plugin(agent_loop(), ()).unwrap().wait().await.unwrap();
        Self {
            dir,
            fake,
            script,
            root,
        }
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.dir.join(name), text).unwrap();
    }

    fn call(&self, tool: &str, arguments: Value) {
        let mut calls = self.script.0.lock().unwrap();
        let id = format!("c{}", calls.len());
        calls.push_back(ToolCall {
            id,
            name: tool.into(),
            arguments: arguments.to_string(),
        });
    }

    /// 跑一轮，回这一轮里的代码检查提醒。
    async fn turn(&self) -> Vec<String> {
        let seen = self.checks().len();
        self.root
            .require::<LoopHandle>(AGENT_LOOP)
            .unwrap()
            .run("改一下")
            .await
            .unwrap();
        self.checks().split_off(seen)
    }

    fn checks(&self) -> Vec<String> {
        let sessions = self.root.require::<Sessions>(SESSIONS).unwrap();
        sessions.with_log(|events, _| {
            events
                .iter()
                .filter_map(|e| match e {
                    LogEvent::SystemReminder(t) if t.contains("# 代码检查") => Some(t.clone()),
                    _ => None,
                })
                .collect()
        })
    }

    /// 服务器起来、看完项目之前什么都报不出来：等到它真报得出错来，再把错改掉。
    async fn warm(&self) {
        let write = |text: &str| {
            self.call(
                "write_file",
                json!({ "target_file": "lib.x", "contents": text }),
            );
        };
        self.write("lib.x", "DEF add\n");
        write("DEF add\nBAD warming\n");
        let from = Instant::now();
        while self.turn().await.is_empty() {
            assert!(from.elapsed() < Duration::from_secs(20), "服务器没起来");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        write("DEF add\nDEF sub\n");
        assert!(self.turn().await.is_empty(), "没有错就一个字都不说");
    }
}

fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("proj")).unwrap();
    home
}

macro_rules! env {
    ($home:expr) => {
        dock_base::test_env::scoped()
            .set("DOCK_HOME", $home.path().join("dock-home"))
            .cwd(&$home.path().join("proj"))
    };
}

/// 改错了：下一步就说，只说新的，最多 5 条；改好了不再出声。一次替换多处也认得出改的是哪个
/// 文件（结果首行带「N 处」，以前认不出来）。
#[tokio::test(flavor = "multi_thread")]
async fn a_broken_edit_is_reported_on_the_next_step() {
    let home = home();
    let _env = env!(home);
    let p = Project::boot(home.path()).await;
    p.warm().await;
    p.write("a.x", &format!("BAD 旧的\n{}", "USE add\n".repeat(7)));
    p.call("read_file", json!({ "target_file": "a.x" }));
    p.call(
        "search_replace",
        json!({ "file_path": "a.x", "old_string": "USE add", "new_string": "USE nope", "replace_all": true }),
    );
    p.call(
        "search_replace",
        json!({ "file_path": "a.x", "old_string": "USE nope", "new_string": "USE sub", "replace_all": true }),
    );
    let checks = p.turn().await;
    assert_eq!(checks.len(), 1, "{checks:#?}");
    assert_eq!(
        checks[0],
        "<system-reminder>\n# 代码检查\n刚才的改动之后多出 7 个错误：\n\
         a.x:2 no nope\na.x:3 no nope\na.x:4 no nope\na.x:5 no nope\na.x:6 no nope\n\
         另有 2 个没列。\n还没改完就接着改，改错了就修。\n</system-reminder>"
    );
}

/// 改了签名、调用的地方没改：收尾前拦一次；模型说不用管就放它收尾，不反复拦。
#[tokio::test(flavor = "multi_thread")]
async fn breaking_another_file_holds_the_turn_once() {
    let home = home();
    let _env = env!(home);
    let p = Project::boot(home.path()).await;
    p.write("caller.x", "USE add\n");
    p.call("read_file", json!({ "target_file": "caller.x" }));
    p.warm().await;
    p.call(
        "write_file",
        json!({ "target_file": "lib.x", "contents": "DEF add2\nDEF sub\n" }),
    );
    let checks = p.turn().await;
    assert_eq!(checks.len(), 1, "{checks:#?}");
    assert!(
        checks[0].contains("收尾前又看了一遍，多出 1 个错误")
            && checks[0].contains("caller.x:1 no add"),
        "{}",
        checks[0]
    );
    assert!(p.turn().await.is_empty(), "说过的不再说");
}

/// 关掉 `harness` 的「代码检查」、或停掉整个 `harness` = 整个关掉：不起语言服务器，也不等。
#[tokio::test(flavor = "multi_thread")]
async fn switching_it_off_turns_everything_off() {
    let home = home();
    let _env = env!(home);
    let p = Project::boot(home.path()).await;
    let settings = p.root.require::<PluginSettings>(PLUGIN_SETTINGS).unwrap();
    let switch = |on: bool| {
        let values = json!({ "diagnostics": on });
        settings
            .set("harness", values.as_object().unwrap())
            .unwrap();
    };
    switch(false);
    p.call(
        "write_file",
        json!({ "target_file": "lib.x", "contents": "BAD\n" }),
    );
    let from = Instant::now();
    assert!(p.turn().await.is_empty());
    assert!(
        from.elapsed() < Duration::from_millis(1000),
        "{:?}",
        from.elapsed()
    );
    assert_eq!(p.fake.writes.load(Ordering::Relaxed), 0);

    // 开关开着、整个插件停了，也一样。
    switch(true);
    p.root
        .require::<DynamicRunner>(DYNAMIC_CORDIS_RUNNER)
        .unwrap()
        .stop("*", "harness")
        .await
        .unwrap();
    p.call(
        "write_file",
        json!({ "target_file": "lib.x", "contents": "BAD BAD\n" }),
    );
    assert!(p.turn().await.is_empty());
    assert_eq!(p.fake.writes.load(Ordering::Relaxed), 0);
}

/// `harness` 的「代码检查」从头关着，换自己的插件来说：它声明要，就照样起服务器、照样收集，
/// 只听得到它的说法。
#[tokio::test(flavor = "multi_thread")]
async fn another_plugin_can_take_over_the_wording() {
    let home = home();
    let _env = env!(home);
    let p = Project::boot(home.path()).await;
    let off = json!({ "diagnostics": false });
    p.root
        .require::<PluginSettings>(PLUGIN_SETTINGS)
        .unwrap()
        .set("harness", off.as_object().unwrap())
        .unwrap();
    let plugins = home.path().join("mine");
    std::fs::create_dir_all(plugins.join("my-checks")).unwrap();
    std::fs::write(
        plugins.join("my-checks/source.rhai"),
        r#"fn say(v) {
            if v == () || v.total == 0 { () } else { "<system-reminder>我来说：" + v.total + " 个</system-reminder>" }
        }
        #{ inject: [], apply: |host| {
            host.provide("lspDiagnostics", #{ wait_ms: 1500 });
            host.on("agent/step-start", |s| say(host.view("diagnostics")));
            host.on("agent/turn-end", |e| say(host.view("diagnostics")));
        } }"#,
    )
    .unwrap();
    p.root
        .require::<DynamicRunner>(DYNAMIC_CORDIS_RUNNER)
        .unwrap()
        .boot_disk_from(&[(PersistScope::User, plugins)])
        .await;
    let said = || -> Vec<String> {
        let sessions = p.root.require::<Sessions>(SESSIONS).unwrap();
        sessions
            .events()
            .iter()
            .filter_map(|e| match e {
                LogEvent::SystemReminder(t) if t.contains("我来说") || t.contains("# 代码检查") => {
                    Some(t.clone())
                }
                _ => None,
            })
            .collect()
    };
    p.call(
        "write_file",
        json!({ "target_file": "lib.x", "contents": "BAD\n" }),
    );
    // 服务器还在起的时候问不出来，留到下一次：一直问到它报出来。
    let from = Instant::now();
    while said().is_empty() {
        assert!(from.elapsed() < Duration::from_secs(20), "服务器没起来");
        p.turn().await;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(said(), ["<system-reminder>我来说：1 个</system-reminder>"]);
}

/// 项目自带的 lsp.json 没点头之前一台都不起，自动批准也不算；这一轮不等答复。点头之后就用上。
#[tokio::test(flavor = "multi_thread")]
async fn a_project_file_starts_nothing_until_the_user_agrees() {
    let home = home();
    let _env = env!(home);
    let p = Project::boot_unconfirmed(home.path()).await;
    let edit = || {
        p.call(
            "write_file",
            json!({ "target_file": "lib.x", "contents": "DEF add\n" }),
        );
    };
    edit();
    assert!(p.turn().await.is_empty());
    assert_eq!(p.fake.writes.load(Ordering::Relaxed), 0, "没起");

    let perms = p.root.require::<Permissions>(PERMISSIONS).unwrap();
    // 询问是后台发出的（这一轮不等它），机器忙时会晚一点到。
    let from = Instant::now();
    let asked = loop {
        if let Some(asked) = perms.front() {
            break asked;
        }
        assert!(from.elapsed() < Duration::from_secs(10), "没问");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert!(
        asked.summary.contains("语言服务器 fake"),
        "{}",
        asked.summary
    );
    perms.resolve(PermissionOptionKind::AllowOnce);
    tokio::time::sleep(Duration::from_millis(200)).await;
    edit();
    p.turn().await;
    for _ in 0..100 {
        if p.fake.writes.load(Ordering::Relaxed) > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("点了头还是没用上");
}
