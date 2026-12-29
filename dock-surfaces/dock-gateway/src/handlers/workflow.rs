//! `workflow/*`：一个线程起的工作流 run。只认起它的那一页（`threadId`），别的线程
//! 拿着 run id 也查不到、停不了。run 只在内存里，Dock 重启后没有。

use serde_json::{json, Value};

use dock_spine::{Workflows, WORKFLOWS};

use crate::handle::GatewayHandle;
use crate::protocol::RpcError;
use crate::threads;
use crate::workflows;

/// `workflow/catalog { cwd? }` → `{ workflows: [{ name, description, whenToUse, source, path, script }] }`。
/// 不看会话。`cwd` 是绝对路径时，把这个项目的 `.dock/workflows` 也算进去。
pub fn catalog(params: Value) -> Result<Value, RpcError> {
    let cwd = match params.get("cwd").and_then(Value::as_str).map(str::trim) {
        Some("") | None => None,
        Some(raw) => {
            let path = std::path::PathBuf::from(raw);
            if !path.is_absolute() {
                return Err(RpcError::invalid_params("cwd 要是绝对路径"));
            }
            Some(path)
        }
    };
    let workflows: Vec<Value> = dock_spine::workflow_catalog(cwd.as_deref())
        .into_iter()
        .map(|entry| {
            json!({
                "name": entry.info.name,
                "description": entry.info.description,
                "whenToUse": entry.info.when_to_use,
                "source": entry.info.source,
                "path": entry.info.path,
                "script": entry.script,
            })
        })
        .collect();
    Ok(json!({ "workflows": workflows }))
}

/// 一份脚本的流程图。Rhai 照语法树抽，逐句都有；JS 只有 `meta` 里写的那几步。
fn outline_of(script: &str) -> Result<Value, String> {
    let Some(meta) = dock_spine::js_workflow_meta(script) else {
        return dock_scripting::outline_script(script);
    };
    let meta = meta?;
    let nodes: Vec<Value> = meta["phases"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|phase| json!({ "type": "phase", "title": phase["title"] }))
        .collect();
    Ok(json!({ "meta": meta, "nodes": nodes, "tools": [] }))
}

/// `rhai/outline { script }` → `{ meta, nodes, tools }`，见 [`outline_of`]。不执行脚本。
pub fn outline(params: Value) -> Result<Value, RpcError> {
    let script = params
        .get("script")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("script 不能为空"))?;
    outline_of(script).map_err(RpcError::invalid_params)
}

/// 脚本里缺的展示说明（同一套语法树分析）。`dock check workflow` 用它告诉写脚本的人补哪里。
pub fn display_hints(script: &str) -> Vec<String> {
    if let Some(meta) = dock_spine::js_workflow_meta(script) {
        return meta.map(|meta| js_hints(&meta)).unwrap_or_default();
    }
    dock_scripting::display_hints(script).unwrap_or_default()
}

/// JS 脚本能从 `meta` 里看出来缺的那几样。
fn js_hints(meta: &Value) -> Vec<String> {
    let blank = |v: &Value| v.as_str().is_none_or(|s| s.trim().is_empty());
    let phases = meta["phases"].as_array().cloned().unwrap_or_default();
    let mut hints = Vec::new();
    if blank(&meta["title"]) {
        hints
            .push("meta 没写 title（给人看的名字，如「代码审查」）：界面只能显示 name".to_string());
    }
    if phases.is_empty() {
        hints.push("meta 没写 phases：界面上看不出有哪几步".to_string());
    }
    for phase in phases.iter().filter(|p| blank(&p["detail"])) {
        hints.push(format!(
            "阶段「{}」没写 detail：说一句这一步做什么",
            phase["title"].as_str().unwrap_or_default()
        ));
    }
    hints
}

/// `workflow/outline { threadId, runId }` → `{ meta, nodes, tools }`：这条 run 启动时那份脚本的
/// 流程图（同 `rhai/outline`）。只认起它的那一页。
pub fn run_outline(gateway: &GatewayHandle, params: Value) -> Result<Value, RpcError> {
    let page = threads::resolve_param(gateway, &params)?;
    let run_id = params
        .get("runId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RpcError::invalid_params("runId 不能为空"))?;
    let run = workflows::run(gateway.ctx(), run_id)
        .filter(|r| r.page == page.identity)
        .ok_or_else(|| RpcError::app("not_found", format!("这个线程没有工作流 {run_id}")))?;
    outline_of(&run.script).map_err(|e| RpcError::app("invalid_script", e))
}

/// `workflow/list { threadId }` → `{ runs }`，先起的在前。
pub fn list(gateway: &GatewayHandle, params: Value) -> Result<Value, RpcError> {
    let page = threads::resolve_param(gateway, &params)?;
    let runs: Vec<Value> = workflows::runs_of(gateway.ctx(), &page.identity)
        .iter()
        .map(workflows::info)
        .collect();
    Ok(json!({ "runs": runs }))
}

/// `workflow/stop { threadId, runId }`：停下一条在跑的 run（连同它派的子代理）。
/// 已经结束的什么都不做（`stopped: false`）。
pub fn stop(gateway: &GatewayHandle, params: Value) -> Result<Value, RpcError> {
    let page = threads::resolve_param(gateway, &params)?;
    let run_id = params
        .get("runId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RpcError::invalid_params("runId 不能为空"))?;
    let run = workflows::run(gateway.ctx(), run_id)
        .filter(|r| r.page == page.identity)
        .ok_or_else(|| RpcError::app("not_found", format!("这个线程没有工作流 {run_id}")))?;
    let wf = gateway
        .ctx()
        .get::<Workflows>(WORKFLOWS)
        .ok_or_else(|| RpcError::app("unavailable", "workflows service is not mounted"))?;
    let stopped = wf.stop(&run.run_id).is_some();
    Ok(json!({ "ok": true, "stopped": stopped }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_js_script_shows_its_declared_phases() {
        let script = "export const meta = { name: 'a', description: 'd', phases: [\n\
                      { title: '读', detail: '读文件' }, { title: '审' }] }\nawait agent('x')";
        let outline = outline(json!({ "script": script })).unwrap();
        assert_eq!(outline["meta"]["phases"][0]["detail"], "读文件");
        assert_eq!(
            outline["nodes"],
            json!([{ "type": "phase", "title": "读" }, { "type": "phase", "title": "审" }])
        );
        let hints = display_hints(script);
        assert_eq!(hints.len(), 2, "{hints:?}");
        assert!(hints[0].contains("title") && hints[1].contains("「审」"));
    }

    #[test]
    fn a_broken_js_script_says_where() {
        let script = "export const meta = { name: 'a', description: 'd' }\nconst = 1";
        let error = outline(json!({ "script": script })).unwrap_err();
        assert!(error.message.contains("第 2 行"), "{}", error.message);
    }
}
