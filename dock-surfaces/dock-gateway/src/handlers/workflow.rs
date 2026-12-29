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

/// 工作流脚本的流程图：对着假结果走一遍（不真起子代理）；给了 `args` 就照那次的参数走。
fn outline_of(script: &str, args: Option<&Value>) -> Result<Value, String> {
    let mut outline = dock_spine::workflow_outline(script, args)?;
    outline["tools"] = json!([]);
    Ok(outline)
}

/// `rhai/outline { script }` → `{ meta, nodes, tools }`。工作流脚本给流程图；插件脚本给它登记
/// 的工具（照语法树抽，不执行）。
pub fn outline(params: Value) -> Result<Value, RpcError> {
    let script = params
        .get("script")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("script 不能为空"))?;
    let outline = if dock_spine::is_workflow_script(script) {
        outline_of(script, None)
    } else {
        dock_scripting::plugin_tools(script)
            .map(|tools| json!({ "meta": null, "nodes": [], "tools": tools }))
    };
    outline.map_err(RpcError::invalid_params)
}

/// 工作流脚本里缺的展示说明。`dock check workflow` 用它告诉写脚本的人补哪里。只影响流程图和
/// 运行卡好不好读，不影响运行。
pub fn display_hints(script: &str) -> Vec<String> {
    dock_spine::workflow_outline(script, None)
        .map(|outline| hints_of(&outline))
        .unwrap_or_default()
}

fn hints_of(outline: &Value) -> Vec<String> {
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
    let (mut agents, mut entered) = (Vec::new(), Vec::new());
    agents_in(&outline["nodes"], &mut agents, &mut entered);
    for title in entered {
        if !phases.iter().any(|p| p["title"] == *title) {
            hints.push(format!(
                "阶段「{title}」不在 meta.phases 里：补上，写一句 detail"
            ));
        }
    }
    for agent in agents {
        let line = agent["line"].as_u64().unwrap_or_default();
        let mut missing = |what: &str| {
            let hint = format!("第 {line} 行派的子代理没写 {what}");
            if !hints.contains(&hint) {
                hints.push(hint);
            }
        };
        if blank(&agent["label"]) {
            missing("label：它是谁（「调研员-1」）");
        }
        if blank(&agent["title"]) {
            missing("title：它在做什么");
        }
        if agent["schema"].as_array().is_some_and(|s| !s.is_empty()) && blank(&agent["output"]) {
            missing("schema 顶层的 title：交回的是什么");
        }
    }
    hints
}

/// 流程图里的每个子代理和走到的每个阶段，循环里的也算。
fn agents_in<'a>(nodes: &'a Value, found: &mut Vec<&'a Value>, phases: &mut Vec<&'a str>) {
    for node in nodes.as_array().into_iter().flatten() {
        match node["type"].as_str() {
            Some("agent") => found.push(&node["agent"]),
            Some("parallel") => found.extend(node["agents"].as_array().into_iter().flatten()),
            Some("loop") => agents_in(&node["body"], found, phases),
            Some("phase") => {
                let title = node["title"].as_str().unwrap_or_default();
                if !phases.contains(&title) {
                    phases.push(title);
                }
            }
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

    fn kinds(outline: &Value) -> Vec<&str> {
        let nodes = outline["nodes"].as_array().unwrap().iter();
        nodes.map(|n| n["type"].as_str().unwrap()).collect()
    }

    #[test]
    fn a_script_is_drawn_and_told_what_it_did_not_explain() {
        let script = "export const meta = { name: 'a', description: 'd', phases: [\n\
                      { title: '读', detail: '读文件' }, { title: '审' }] }\n\
                      phase('读')\nawait agent('x', { label: '甲', title: '读一遍' })\n\
                      phase('审')\nfor (const _ of [1, 2]) await agent('y')\n\
                      phase('写')\nconst schema = { type: 'object', properties: { n: {} } }\n\
                      await agent('z', { label: '丙', title: '写', schema })";
        let outline = outline(json!({ "script": script })).unwrap();
        assert_eq!(outline["meta"]["phases"][0]["detail"], "读文件");
        assert_eq!(outline["tools"], json!([]));
        assert_eq!(
            kinds(&outline),
            ["phase", "agent", "phase", "loop", "phase", "agent", "finish"]
        );
        let hints = display_hints(script);
        let has = |line: &str, word: &str| {
            let found = hints.iter().any(|h| h.contains(line) && h.contains(word));
            assert!(found, "没提到 {line} / {word}：{hints:#?}");
        };
        has("meta", "title");
        has("「审」", "detail");
        has("「写」", "不在 meta.phases");
        has("第 6 行", "label");
        has("第 6 行", "title");
        has("第 9 行", "schema");
        assert_eq!(hints.len(), 6, "{hints:#?}");
    }

    /// 内置的两份和手册里的例子都是样板：图画得完整，说明一条不缺。
    #[test]
    fn the_scripts_people_copy_from_are_fully_explained() {
        let guide = include_str!(
            "../../../../dock-harness/dock-spine/src/tools/skills/builtin/dock-harness/references/workflows-js.md"
        );
        let examples: Vec<String> = guide
            .split("```js\n")
            .skip(1)
            .filter_map(|rest| rest.split("```").next())
            .filter(|code| dock_spine::is_workflow_script(code))
            .map(str::to_string)
            .collect();
        assert_eq!(examples.len(), 2);
        let builtin = dock_spine::workflow_catalog(None).into_iter();
        let builtin = builtin.filter(|entry| entry.info.source == "builtin");
        for script in builtin.map(|entry| entry.script).chain(examples) {
            assert_eq!(display_hints(&script), [""; 0], "{script}");
        }
    }

    #[test]
    fn the_builtin_workflows_are_drawn_to_the_end() {
        let draw = |name: &str| {
            let all = dock_spine::workflow_catalog(None);
            let entry = all.into_iter().find(|entry| entry.info.name == name);
            outline(json!({ "script": entry.unwrap().script })).unwrap()
        };
        let labels = |outline: &Value| -> Vec<String> {
            let (mut agents, mut phases) = (Vec::new(), Vec::new());
            agents_in(&outline["nodes"], &mut agents, &mut phases);
            let labels = agents.iter().map(|a| a["label"].as_str().unwrap());
            labels.map(str::to_string).collect()
        };
        let exits = |outline: &Value| -> Vec<String> {
            let nodes = outline["nodes"].as_array().unwrap().iter();
            let notes = nodes.filter_map(|n| n["note"].as_str());
            notes.map(str::to_string).collect()
        };
        let research = draw("deep-research");
        assert_eq!(
            labels(&research),
            ["规划员", "调研员-{序号}", "核实员-1", "撰稿员"]
        );
        let review = draw("code-review");
        assert_eq!(labels(&review), ["审查员", "核实员"]);
        assert_eq!(
            exits(&research),
            ["没给参数", "交回的是空的", "「来源支持它」为否"]
        );
        assert_eq!(exits(&review), ["「没有改动」为是"]);
        let endings = |outline: &Value| {
            let nodes = outline["nodes"].as_array().unwrap();
            nodes.last().unwrap()["status"].clone()
        };
        assert_eq!(endings(&research), json!(["verified"]));
        assert_eq!(endings(&review), json!(["partial", "issues", "clean"]));
    }

    #[test]
    fn a_broken_script_says_where() {
        let script = "export const meta = { name: 'a', description: 'd' }\nconst = 1";
        let error = outline(json!({ "script": script })).unwrap_err();
        assert!(error.message.contains("第 2 行"), "{}", error.message);
    }
}
