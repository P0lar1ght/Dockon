use std::sync::{Arc, Mutex};

use dock_base::llm_error::LlmFailureKind;
use dock_base::types::{
    ContextPlace, PreExecute, RecoveryAction, RequestError, StepStart, ROOT_IDENTITY,
};
use serde_json::{json, Value};

use super::*;

/// 跑一段要 `Who` 的代码，顺手收集它记下的不致命错误。
fn with_who<T>(f: impl FnOnce(&Who) -> T) -> (T, Vec<String>) {
    let notes = Arc::new(Mutex::new(Vec::new()));
    let sink = notes.clone();
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let env = Env {
        ctx: Context::new(),
        plugin_id: "guard".into(),
        trusted: true,
        note: Arc::new(move |_, e| sink.lock().unwrap().push(e.to_string())),
    };
    let who = Who {
        env: &env,
        point: "test",
    };
    let out = f(&who);
    let notes = notes.lock().unwrap().clone();
    (out, notes)
}

#[test]
fn pre_execute_payload_parses_args_and_keeps_bad_json_as_null() {
    let (ok, _) =
        with_who(|who| PreExecute::new("bash", r#"{"command":"ls"}"#, ROOT_IDENTITY).payload(who));
    assert_eq!(ok["args"]["command"], "ls");
    assert_eq!(ok["main"], true);
    let (bad, _) = with_who(|who| PreExecute::new("bash", "not json", "child-1").payload(who));
    assert_eq!(bad["args"], Value::Null);
    assert_eq!(bad["main"], false);
}

#[test]
fn pre_execute_effects() {
    // 光一个字符串 = 拒；去首尾空白。
    let mut pre = PreExecute::new("bash", "{}", "main");
    with_who(|who| pre.apply(&json!("  不许  "), who))
        .0
        .unwrap();
    assert_eq!(pre.denial(), Some("不许"));

    // rewrite 的 arguments 是 map 就转成 JSON 文本，没写是 `{}`。
    let mut pre = PreExecute::new("bash", "{}", "main");
    let effect = json!({ "rewrite": { "name": "read_file", "arguments": { "path": "a" } } });
    with_who(|who| pre.apply(&effect, who)).0.unwrap();
    assert_eq!(pre.name(), "read_file");
    assert_eq!(pre.arguments(), r#"{"path":"a"}"#);

    // ask 带上插件名。
    let mut pre = PreExecute::new("bash", "{}", "main");
    with_who(|who| pre.apply(&json!({ "ask": "要推送" }), who))
        .0
        .unwrap();
    assert_eq!(pre.ask_reason(), Some("要推送（插件 guard）"));

    // 认不得的形状是错，不是放行；坏了的拦截只留第一行。
    let mut pre = PreExecute::new("bash", "{}", "main");
    assert!(with_who(|who| pre.apply(&json!({ "allow": true }), who))
        .0
        .is_err());
    with_who(|who| pre.broke("boom\n第二行", who));
    assert_eq!(pre.broken_guard(), Some("boom（插件 guard）"));

    // 停了的一轮直接拒。
    let mut pre = PreExecute::new("bash", "{}", "main");
    pre.stopped();
    assert!(pre.denial().is_some());
}

#[test]
fn step_start_items_skip_bad_entries_and_keep_the_rest() {
    let mut start = StepStart::new(0, "main");
    let effect = json!({
        "context": [
            { "id": " notes ", "body": "看一下", "place": "preamble", "refresh": "changed", "order": 7, "marker": "看" },
            { "body": "坏的", "place": "middle" },
            "不是 map",
            { "body": "默认 id" }
        ],
        "suppress": [" loop.empty ", ""]
    });
    let (out, notes) = with_who(|who| start.apply(&effect, who));
    out.unwrap();
    let items = start.items();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].id, "notes");
    assert_eq!(items[0].place, ContextPlace::Preamble);
    assert_eq!(items[0].order, 7);
    assert_eq!(items[0].markers, vec!["看".to_string()]);
    assert_eq!(items[1].id, "plugin:guard");
    assert_eq!(start.suppressed(), ["loop.empty".to_string()]);
    assert_eq!(notes.len(), 2, "{notes:?}");

    // 空白字符串 = 没意见；数字是错的形状。
    let mut start = StepStart::new(1, "main");
    with_who(|who| start.apply(&json!("   "), who)).0.unwrap();
    assert!(start.items().is_empty());
    assert!(with_who(|who| start.apply(&json!(3), who)).0.is_err());
}

fn request_error(kind: LlmFailureKind) -> RequestError {
    RequestError::new(
        "main",
        kind,
        "429 too many",
        "deepseek-v4-pro",
        false,
        0,
        vec![],
    )
}

#[test]
fn request_error_payload_and_actions() {
    let req = request_error(LlmFailureKind::RateLimit {
        retry_after_ms: Some(2000),
    });
    let (payload, _) = with_who(|who| req.payload(who));
    assert_eq!(payload["kind"], "rate_limit");
    assert_eq!(payload["retry_after_ms"], 2000);
    assert_eq!(payload["primary_model"], "deepseek-v4-pro");
    assert!(
        payload.get("decided").is_none(),
        "定了的不会再叫脚本，载荷里不放这个字段"
    );
    assert!(!req.skip());

    let mut req = request_error(LlmFailureKind::Timeout);
    with_who(|who| req.apply(&json!({ "switch_model": " deepseek-v4-flash " }), who))
        .0
        .unwrap();
    assert_eq!(
        req.action,
        RecoveryAction::SwitchModelAndRetry("deepseek-v4-flash".into())
    );
    // 先定的算数：已经有人管了就不再问脚本。
    assert!(req.skip());

    let mut req = request_error(LlmFailureKind::Timeout);
    with_who(|who| req.apply(&json!("retry"), who)).0.unwrap();
    assert_eq!(req.action, RecoveryAction::Retry);

    let mut req = request_error(LlmFailureKind::Timeout);
    assert!(with_who(|who| req.apply(&json!("explode"), who)).0.is_err());
    assert_eq!(req.action, RecoveryAction::Unhandled);
}

#[test]
fn every_point_is_listed_once_with_a_doc() {
    let mut names: Vec<&str> = POINTS.iter().map(|p| p.name).collect();
    let total = names.len();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), total, "控制点表里有重名");
    for p in POINTS {
        let doc = (p.doc)();
        assert!(!doc.when.is_empty() && !doc.payload.is_empty() && !doc.returns.is_empty());
    }
    assert_eq!(describe_lines().len(), POINTS.len());
}

/// 手册里的速查表是从控制点表生成的：两个标记之间的内容和生成的不一样就挂。改了控制点之后
/// `DOCK_BLESS=1 cargo test -p dock-plugins control` 重写那一段。
#[test]
fn hooks_reference_table_matches_the_points() {
    const BEGIN: &str =
        "<!-- control-points:begin（由 control::markdown_table 生成，别手改） -->\n";
    const END: &str = "<!-- control-points:end -->";
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dock-spine/src/tools/skills/builtin/dock-harness/references/plugins/hooks.md");
    let text = std::fs::read_to_string(&path).unwrap();
    let start = text
        .find(BEGIN)
        .expect("hooks.md 里缺 control-points:begin 标记")
        + BEGIN.len();
    let end = text[start..]
        .find(END)
        .expect("hooks.md 里缺 control-points:end 标记")
        + start;
    let want = markdown_table();
    if text[start..end] != want {
        if std::env::var_os("DOCK_BLESS").is_some() {
            let fixed = format!("{}{want}{}", &text[..start], &text[end..]);
            std::fs::write(&path, fixed).unwrap();
            return;
        }
        panic!("hooks.md 的速查表过时了：DOCK_BLESS=1 cargo test -p dock-spine control 重新生成");
    }
}
