//! `workflow/*`：一个线程起的工作流 run。只认起它的那一页（`threadId`），别的线程
//! 拿着 run id 也查不到、停不了。Dock 重启过的，从会话目录里的记录补。

use std::sync::Arc;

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

/// 一份脚本的流程图。Rhai 照语法树抽；JS 对着假结果走一遍（不真起子代理），给了 `args` 就
/// 照那次的参数走。
fn outline_of(script: &str, args: Option<&Value>) -> Result<Value, String> {
    let Some(drawn) = dock_spine::js_workflow_outline(script, args) else {
        return dock_scripting::outline_script(script);
    };
    let mut outline = drawn?;
    outline["tools"] = json!([]);
    Ok(outline)
}

/// `rhai/outline { script }` → `{ meta, nodes, tools }`，见 [`outline_of`]。
pub fn outline(params: Value) -> Result<Value, RpcError> {
    let script = params
        .get("script")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("script 不能为空"))?;
    outline_of(script, None).map_err(RpcError::invalid_params)
}

/// 脚本里缺的展示说明。`dock check workflow` 用它告诉写脚本的人补哪里。
pub fn display_hints(script: &str) -> Vec<String> {
    match dock_spine::js_workflow_outline(script, None) {
        Some(outline) => outline.map(|o| js_hints(&o)).unwrap_or_default(),
        None => dock_scripting::display_hints(script).unwrap_or_default(),
    }
}

fn js_hints(outline: &Value) -> Vec<String> {
    let blank = |v: &Value| v.as_str().is_none_or(|s| s.trim().is_empty());
    let meta = &outline["meta"];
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
    let mut agents = Vec::new();
    agents_in(&outline["nodes"], &mut agents);
    let mut lines: Vec<u64> = agents
        .iter()
        .filter(|agent| blank(&agent["title"]))
        .filter_map(|agent| agent["line"].as_u64())
        .collect();
    lines.sort_unstable();
    lines.dedup();
    for line in lines {
        hints.push(format!(
            "第 {line} 行派的子代理没写 title：说一句它在做什么"
        ));
    }
    hints
}

/// 流程图里的每个子代理，循环里的也算。
fn agents_in<'a>(nodes: &'a Value, found: &mut Vec<&'a Value>) {
    for node in nodes.as_array().into_iter().flatten() {
        match node["type"].as_str() {
            Some("agent") => found.push(&node["agent"]),
            Some("parallel") => found.extend(node["agents"].as_array().into_iter().flatten()),
            Some("loop") => agents_in(&node["body"], found),
            _ => {}
        }
    }
}

/// `workflow/outline { threadId, runId }` → `{ meta, nodes, tools }`：这条 run 启动时那份脚本的
/// 流程图（同 `rhai/outline`）。只认起它的那一页。
pub fn run_outline(gateway: &GatewayHandle, params: Value) -> Result<Value, RpcError> {
    let run = workflows::run_param(gateway, &params)?;
    outline_of(&run.script, Some(&run.args)).map_err(|e| RpcError::app("invalid_script", e))
}

/// `workflow/list { threadId }` → `{ runs }`，先起的在前。会话关着时只有盘上记着的。
pub fn list(gateway: &GatewayHandle, params: Value) -> Result<Value, RpcError> {
    let runs = workflows::runs_of(gateway, &threads::thread_param(&params))?;
    let runs: Vec<Value> = runs.iter().map(workflows::info).collect();
    Ok(json!({ "runs": runs }))
}

/// `workflow/stop { threadId, runId }`：停下一条在跑的 run（连同它派的子代理）。
/// 已经结束的什么都不做（`stopped: false`）。
pub fn stop(gateway: &GatewayHandle, params: Value) -> Result<Value, RpcError> {
    let run = workflows::run_param(gateway, &params)?;
    let stopped = service(gateway)?.stop(&run.run_id).is_some();
    Ok(json!({ "ok": true, "stopped": stopped }))
}

/// `workflow/resume { threadId, runId }`：接着跑一条停下 / 失败 / Dock 退出时没跑完的 run，
/// 不经模型。到上限停下的，说「接着跑」就是再给一倍。起不了说清为什么（`cannot_resume`）。
pub async fn resume(gateway: &GatewayHandle, params: Value) -> Result<Value, RpcError> {
    let run = workflows::run_param(gateway, &params)?;
    let page = threads::resolve_param(gateway, &params)?;
    service(gateway)?
        .resume(page.ctx, &run.run_id)
        .await
        .map_err(|why| RpcError::app("cannot_resume", why))?;
    Ok(json!({ "ok": true }))
}

fn service(gateway: &GatewayHandle) -> Result<Arc<Workflows>, RpcError> {
    gateway
        .ctx()
        .get::<Workflows>(WORKFLOWS)
        .ok_or_else(|| RpcError::app("unavailable", "workflows service is not mounted"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_js_script_is_drawn_and_told_what_it_did_not_explain() {
        let script = "export const meta = { name: 'a', description: 'd', phases: [\n\
                      { title: '读', detail: '读文件' }, { title: '审' }] }\n\
                      phase('读')\nawait agent('x', { title: '读一遍' })\n\
                      phase('审')\nfor (const _ of [1, 2]) await agent('y')";
        let outline = outline(json!({ "script": script })).unwrap();
        assert_eq!(outline["meta"]["phases"][0]["detail"], "读文件");
        assert_eq!(outline["tools"], json!([]));
        let nodes = outline["nodes"].as_array().unwrap().iter();
        let kinds: Vec<_> = nodes.map(|n| n["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["phase", "agent", "phase", "loop", "finish"]);
        let hints = display_hints(script);
        assert_eq!(hints.len(), 3, "{hints:?}");
        assert!(hints[0].contains("title") && hints[1].contains("「审」"));
        assert!(hints[2].contains("第 6 行"), "{hints:?}");
    }

    #[test]
    fn a_broken_js_script_says_where() {
        let script = "export const meta = { name: 'a', description: 'd' }\nconst = 1";
        let error = outline(json!({ "script": script })).unwrap_err();
        assert!(error.message.contains("第 2 行"), "{}", error.message);
    }
}
