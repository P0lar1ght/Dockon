//! 工作流投影：`workflow/updated` / `workflow/list` 里一条 run 的样子。
//!
//! run 挂在起它的那一页（`WorkflowRunSnap::page`）：只有那一页的订阅者收到推送，
//! `workflow/*` 方法也只认那一页的线程。Dock 重启过的从会话目录里的记录补；它派的
//! 子代理照常走 `subagent/*`（`toolCallId` 为 `null`），按 `agents[].agentId` 对上。

use std::time::{SystemTime, UNIX_EPOCH};

use cordis::Context;
use dock_spine::{WorkflowRunSnap, Workflows, WORKFLOWS};
use serde_json::{json, Value};

use crate::handle::GatewayHandle;
use crate::handlers::subagent::session_dir;
use crate::protocol::RpcError;
use crate::threads;

/// 推送里最多带几条脚本日志（新的在后）。快照里留 50 条、每条 4KB，每次变化都整份推太重。
const LOG_LINES: usize = 8;
/// 一条日志最多这么多字。
const LOG_CHARS: usize = 500;
/// 一个子代理的最近一条上报最多这么多字（面板里只看摘要，全文在它自己的对话里）。
const REPORT_CHARS: usize = 2000;
/// 结果 / 错误最多这么多字。
const RESULT_CHARS: usize = 8000;
/// 结构化结果（`complete` 的 `data`）序列化后超过这么大就不带（只标 `resultDataOmitted`）。
const RESULT_DATA_BYTES: usize = 512 * 1024;

/// running / completed / failed / cancelled / paused。
pub fn status(snap: &WorkflowRunSnap) -> &'static str {
    match snap.status.as_str() {
        "active" => "running",
        "complete" => "completed",
        "cancelled" => "cancelled",
        s if s.ends_with("_paused") => "paused",
        _ => "failed",
    }
}

/// 一条 run：`workflow/updated` 的 `run`、`workflow/list` 的一项。
pub fn info(snap: &WorkflowRunSnap) -> Value {
    let status = status(snap);
    let logs: Vec<String> = snap
        .logs
        .iter()
        .skip(snap.logs.len().saturating_sub(LOG_LINES))
        .map(|l| cap(l, LOG_CHARS))
        .collect();
    let agents: Vec<Value> = snap
        .agents_in_order()
        .into_iter()
        .map(|row| {
            json!({
                "agentId": row.agent_id,
                "label": row.label,
                "title": row.title,
                "phase": row.phase,
                "status": match row.state.as_str() {
                    "done" => "completed",
                    other => other,
                },
                "durationMs": row.duration_ms,
                "tokensUsed": row.tokens_used,
                "latestReport": row.latest_report.as_deref().map(|r| cap(r.trim(), REPORT_CHARS)),
                "outcome": row.outcome,
            })
        })
        .collect();
    let phases: Vec<Value> = snap
        .phases
        .iter()
        .map(|(title, detail)| json!({ "title": title, "detail": detail }))
        .collect();
    let phase_runs: Vec<Value> = snap
        .phase_runs
        .iter()
        .map(|p| {
            json!({
                "title": p.title,
                "note": p.note.as_deref().map(|n| cap(n.trim(), LOG_CHARS)),
                "durationMs": p.elapsed_ms(),
            })
        })
        .collect();
    let mut v = json!({
        "runId": snap.run_id,
        "toolCallId": snap.tool_call_id,
        "revision": snap.revision,
        "name": snap.name,
        "title": snap.title,
        "description": snap.objective,
        "builtin": snap.builtin,
        "status": status,
        "phases": phases,
        "currentPhase": snap.current_phase,
        "phaseRuns": phase_runs,
        "startedAt": unix_ms(snap.started_wall),
        "durationMs": snap.elapsed_ms,
        "agentBudget": snap.agent_budget,
        "agentsUsed": snap.agents_used,
        "tokenBudget": snap.token_budget,
        "tokensUsed": snap.tokens_used,
        "resumable": snap.resumable,
        "outOfBudget": snap.out_of_budget(),
        "agents": agents,
        "logs": logs,
    });
    if let Some(result) = snap
        .result_summary
        .as_deref()
        .filter(|_| status == "completed")
    {
        v["result"] = json!(cap(result.trim(), RESULT_CHARS));
    }
    if let Some(view) = &snap.result_view {
        v["resultView"] = json!({
            "status": view.status,
            "path": view.path,
            "summary": view.summary.as_deref().map(|s| cap(s, REPORT_CHARS)),
            "report": view.report.as_deref().map(|s| cap(s, RESULT_CHARS)),
        });
    }
    if let Some(data) = snap.result_data.as_deref() {
        let size = serde_json::to_vec(data)
            .map(|b| b.len())
            .unwrap_or(usize::MAX);
        if size <= RESULT_DATA_BYTES {
            v["resultData"] = data.clone();
        } else {
            v["resultDataOmitted"] = json!(true);
        }
    }
    if let Some(message) = snap
        .pause_message
        .as_deref()
        .filter(|_| matches!(status, "failed" | "paused"))
    {
        v["error"] = json!(cap(message.trim(), RESULT_CHARS));
    }
    v
}

/// 一个线程起的 run，先起的在前。Dock 重启前的从会话目录里的记录补；会话关着只有这些。
pub fn runs_of(gateway: &GatewayHandle, thread_id: &str) -> Result<Vec<WorkflowRunSnap>, RpcError> {
    let page = threads::resolve(gateway, thread_id).ok();
    let session = session_dir(gateway, thread_id);
    if page.is_none() && session.is_none() {
        return Err(RpcError::app(
            "not_found",
            format!("thread {thread_id} not found"),
        ));
    }
    let Some(wf) = gateway.ctx().get::<Workflows>(WORKFLOWS) else {
        return Ok(Vec::new());
    };
    let identity = page.map(|p| p.identity).unwrap_or_default();
    let mut runs = wf.list();
    runs.retain(|r| r.page == identity);
    if let Some(session) = session {
        runs.extend(wf.saved_runs(&session, &identity));
    }
    runs.sort_by_key(|r| r.started_wall);
    Ok(runs)
}

/// 参数里点名的那条 run（`threadId` + `runId`）。别的线程的一律当没有。
pub fn run_param(gateway: &GatewayHandle, params: &Value) -> Result<WorkflowRunSnap, RpcError> {
    let run_id = params
        .get("runId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RpcError::invalid_params("runId 不能为空"))?;
    runs_of(gateway, &threads::thread_param(params))?
        .into_iter()
        .find(|r| r.run_id == run_id)
        .ok_or_else(|| RpcError::app("not_found", format!("这个线程没有工作流 {run_id}")))
}

/// 按 run id 取一条在内存里的 run 的当前快照。
pub fn run(ctx: &Context, run_id: &str) -> Option<WorkflowRunSnap> {
    ctx.get::<Workflows>(WORKFLOWS)?
        .list()
        .into_iter()
        .find(|r| r.run_id == run_id)
}

fn cap(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &s[..at]),
        None => s.to_string(),
    }
}

fn unix_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}
