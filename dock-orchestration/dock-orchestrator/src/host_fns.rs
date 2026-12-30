//! `host.session_*`：多会话原语的 host 函数，经插件宿主的扩展点（`"hostExtensions"`）登记，
//! 所有插件都能用。和脚本语言无关：参数、返回都是 JSON。

use std::sync::Arc;

use serde_json::{json, Value};

use dock_plugins::{HostExtension, PluginHost};
use dock_spine::lineage::Seed;

use crate::{Orchestrator, StartSpec, ORCHESTRATOR};

fn orch(host: &PluginHost<'_>) -> Result<Arc<Orchestrator>, String> {
    host.plugin_ctx()
        .get::<Orchestrator>(ORCHESTRATOR)
        .ok_or_else(|| "orchestrator is not mounted; host.session_* is unavailable".into())
}

fn text(args: &[Value], i: usize, f: &str, what: &str) -> Result<String, String> {
    match &args[i] {
        Value::String(s) => Ok(s.clone()),
        _ => Err(format!("host.{f} 的 {what} 要是字符串")),
    }
}

fn session_start(host: &PluginHost<'_>, args: &[Value]) -> Result<Value, String> {
    let Value::Object(spec) = &args[0] else {
        return Err("host.session_start 的 spec 要是 map".into());
    };
    let orch = orch(host)?;
    let text = |key: &str| {
        spec.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let context = match text("context").as_deref() {
        None | Some("empty") => Seed::Empty,
        Some("fork") => Seed::Fork,
        Some(other) => {
            return Err(format!(
                "host.session_start: context must be \"fork\" or \"empty\", got {other:?}"
            ))
        }
    };
    let start = StartSpec {
        prompt: text("prompt").unwrap_or_default(),
        title: text("title"),
        from: text("from"),
        context,
        preset: text("preset"),
        cwd: text("cwd").map(std::path::PathBuf::from),
        by: host.plugin_id().to_string(),
    };
    let caller = host.page();
    let handle = tokio::runtime::Handle::try_current().map_err(|e| e.to_string())?;
    let id = tokio::task::block_in_place(|| handle.block_on(orch.start(&caller, start)))
        .map_err(|e| format!("host.session_start: {e}"))?;
    Ok(Value::String(id))
}

fn session_send(host: &PluginHost<'_>, args: &[Value]) -> Result<Value, String> {
    let id = text(args, 0, "session_send", "id")?;
    let body = text(args, 1, "session_send", "text")?;
    orch(host)?
        .send(&id, &body)
        .map_err(|e| format!("host.session_send: {e}"))?;
    Ok(Value::Null)
}

fn session_list(host: &PluginHost<'_>, _: &[Value]) -> Result<Value, String> {
    Ok(Value::Array(
        orch(host)?
            .list()
            .into_iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "identity": s.identity,
                    "title": s.title,
                    "parent": s.parent,
                    "root": s.root,
                    "status": s.status,
                    "started_by": s.started_by,
                    "tokens": s.tokens,
                })
            })
            .collect(),
    ))
}

fn session_stop(host: &PluginHost<'_>, args: &[Value]) -> Result<Value, String> {
    let id = text(args, 0, "session_stop", "id")?;
    let tree = match args.get(1) {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("host.session_stop 的 tree 要是 true / false".into()),
    };
    let stopped = orch(host)?
        .stop(&id, tree)
        .map_err(|e| format!("host.session_stop: {e}"))?;
    Ok(json!(stopped))
}

fn session_max_running(host: &PluginHost<'_>, args: &[Value]) -> Result<Value, String> {
    let n = args[0]
        .as_i64()
        .ok_or("host.session_max_running 的 n 要是整数")?;
    if n < 1 {
        return Err("host.session_max_running needs n >= 1".into());
    }
    orch(host)?.set_max_running(n as usize);
    Ok(Value::Null)
}

const DOC: &str = "Multi-session primitives (dock-orchestrator, docs/SUBAGENT-FORK.md Orchestration): run other sessions side by side. session_start opens an independent session and sends prompt; spec: prompt, title?, from? (session id to branch from; default the page that triggered this script), context? (\"empty\" default | \"fork\": carry that session's conversation), preset? (empty only), cwd?. Its lineage records by: plugin and this plugin's id; the workspace policy (session/spawn) applies. Sessions started here run at most session_max_running at once (default 4); extra ones open right away with their first message queued. session_send queues behind a running turn or starts one on an idle session. session_list returns the open sessions: #{ id, identity, title, parent, root, status: queued|running|idle, started_by, tokens } — tokens is reported, not enforced: stop by policy. session_stop stops a session's current turn (its subagents too) and drops what is queued; tree: true also stops every open session branched from it. Returns the stopped ids. Open sessions only. Runtime only.";

fn entry(
    name: &str,
    doc: &str,
    sigs: &[&str],
    arity: &[usize],
    run: fn(&PluginHost<'_>, &[Value]) -> Result<Value, String>,
) -> HostExtension {
    HostExtension {
        name: name.into(),
        doc: doc.into(),
        sigs: sigs.iter().map(|s| s.to_string()).collect(),
        arity: arity.to_vec(),
        run: Arc::new(run),
    }
}

/// `host.session_*` 那一组。
pub(crate) fn extensions() -> Vec<HostExtension> {
    vec![
        entry(
            "session_start",
            DOC,
            &["host.session_start(spec: Map) -> String"],
            &[1],
            session_start,
        ),
        entry(
            "session_send",
            "",
            &["host.session_send(id: String, text: String)"],
            &[2],
            session_send,
        ),
        entry(
            "session_list",
            "",
            &["host.session_list() -> Array"],
            &[0],
            session_list,
        ),
        entry(
            "session_stop",
            "",
            &[
                "host.session_stop(id: String) -> Array",
                "host.session_stop(id: String, tree: bool) -> Array",
            ],
            &[1, 2],
            session_stop,
        ),
        entry(
            "session_max_running",
            "",
            &["host.session_max_running(n: i64)"],
            &[1],
            session_max_running,
        ),
    ]
}
