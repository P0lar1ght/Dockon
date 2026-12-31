//! 每个 hook 事件落在 Dock 的哪里、怎么翻。
//!
//! | hook | Dock 的时机 | 能做什么 |
//! | --- | --- | --- |
//! | `SessionStart` | `session/start`（startup / resume / clear / fork）；压缩成功后再跑一次（compact） | 附加上下文、起标题、`CLAUDE_ENV_FILE` 定之后命令的环境变量 |
//! | `UserPromptSubmit` | `agent/pre-step` | 拦下这一轮、附加上下文、起标题 |
//! | `PreToolUse` | `tools/pre-execute` | 拒绝、要用户确认（自动批准下也问）、`updatedInput` 改参数；附加上下文下一次采样前送进去 |
//! | `PermissionRequest` | `permission/request` | 替用户拒（`allow` 不算数） |
//! | `PermissionDenied` | `permission/denied`（「始终拒绝」、等审批超时） | 只报 |
//! | `PostToolUse` / `PostToolUseFailure` | `tools/execute`（成功 / 失败分开） | `updatedToolOutput` 换结果；拦下的理由、附加上下文补在结果后面 |
//! | `PostToolBatch` | `agent/step-end`（这一步跑了工具） | 拦下 = 停下这一轮；附加上下文 |
//! | `Stop` / `SubagentStop` | `agent/turn-end` | 拦下或附加上下文 = 接着干 |
//! | `SubagentStart` | `session/spawn`（子代理） | 附加上下文进子代理的提醒 |
//! | `PreCompact` / `PostCompact` | `compact/pre` / `compact/post` | 拦下（overflow 拦不住）、stdout 是写摘要的说明 / 只报 |
//! | `PostModelSwitch` | `model/switch` | 附加上下文 |
//! | `Notification` | `notify`（审批、提问、MCP 要输入、跑完等下一句） | 只报（后台跑，不挡） |
//! | `StopFailure` / `Interrupt` | 主会话一轮失败 / 被停 | 只报（后台跑） |
//! | `SessionEnd` | `session/end` | 只报（一共 1.5 秒，async 的也同步跑）；退出时收掉后台还在跑的 hook |

use std::sync::Arc;

use cordis::{Context, Disposable};
use serde_json::{json, Map, Value};

use dock_base::types::{LogEvent, TurnEndStatus};
use dock_spine::names::{
    COMPACT_POST, COMPACT_PRE, MODEL_SWITCH, NOTIFY, PERMISSION_DENIED, PERMISSION_REQUEST,
    PRE_STEP, SESSIONS, SESSION_END, SESSION_PAGE_EVENT, SESSION_SPAWN, SESSION_START, STEP_END,
    STEP_START, TOOLS_EXECUTE, TOOLS_PRE_EXECUTE, TURN_END,
};
use dock_spine::session::log::{Notify, PageLogEvent, PermissionDenied, SessionEnded, Sessions};

use super::config::{claude_tool_input, claude_tool_name, dock_tool_input};
use super::run::Decision;
use super::{Bridge, Fire, Fired, ITEM_ID, MAX_STOP_ROUNDS, ORDER, PLUGIN_ID, SESSION_END_BUDGET};
use super::{VOTE_BATCH, VOTE_STOP};
use crate::runner::control::{self, Env};

type Handler = fn(&Bridge, &Value) -> Option<Value>;

/// 挂上全部事件；返回要随插件一起卸下的句柄。
pub(super) fn attach_all(ctx: &Context, bridge: &Arc<Bridge>) -> cordis::Result<Vec<Disposable>> {
    let env = Env {
        ctx: ctx.clone(),
        plugin_id: PLUGIN_ID.into(),
        // hooks 是用户自己的配置（项目里的要先点头），和插件目录装的插件同级。
        trusted: true,
        note: Arc::new(|point, message| eprintln!("[hooks] {point}: {message}")),
    };
    let points: [(&str, Handler); 12] = [
        (PRE_STEP, user_prompt_submit),
        (SESSION_START, session_start),
        (MODEL_SWITCH, post_model_switch),
        (STEP_START, deliver_pending),
        (TOOLS_PRE_EXECUTE, pre_tool_use),
        (PERMISSION_REQUEST, permission_request),
        (TOOLS_EXECUTE, post_tool_use),
        (STEP_END, post_tool_batch),
        (TURN_END, stop),
        (COMPACT_PRE, pre_compact),
        (COMPACT_POST, post_compact),
        (SESSION_SPAWN, subagent_start),
    ];
    let mut owned = Vec::new();
    for (name, handler) in points {
        let point = control::find(name).unwrap_or_else(|| panic!("控制点表里没有 {name}"));
        let b = bridge.clone();
        // hook 坏了在 `Bridge::fire` 里已经记过：这里永远是「没意见」或一个效果，不报错——
        // 拦截类控制点「脚本坏了就问人」的规矩不该套到用户的 shell 脚本上。
        let script: control::ScriptFn = Arc::new(move |payload: Value| Ok(handler(&b, &payload)));
        owned.push(control::attach(point, &env, script)?);
    }

    let handle = tokio::runtime::Handle::try_current()
        .map_err(|_| cordis::Error::Message("hooks-bridge needs a tokio runtime".into()))?;
    // 只看的事件后台跑：等人的通知、权限被拒、一轮失败不该再挡住发它的那条路。
    let b = bridge.clone();
    let h = handle.clone();
    owned.push(ctx.on(NOTIFY, move |n: &Notify| {
        let (b, n) = (b.clone(), n.clone());
        h.spawn_blocking(move || notification(&b, &n));
    })?);
    let b = bridge.clone();
    let h = handle.clone();
    owned.push(ctx.on(PERMISSION_DENIED, move |d: &PermissionDenied| {
        let (b, d) = (b.clone(), d.clone());
        h.spawn_blocking(move || permission_denied(&b, &d));
    })?);
    let b = bridge.clone();
    let h = handle;
    owned.push(ctx.on(SESSION_PAGE_EVENT, move |e: &PageLogEvent| {
        if let LogEvent::TurnEnd(status) = e.event.as_ref() {
            if matches!(status, TurnEndStatus::Completed) {
                return;
            }
            let (b, status, page) = (b.clone(), status.clone(), e.page.to_string());
            h.spawn_blocking(move || turn_failed(&b, &page, &status));
        }
    })?);
    // 会话结束就地跑：进程退出时后台的来不及。
    let b = bridge.clone();
    owned.push(ctx.on(SESSION_END, move |e: &SessionEnded| session_end(&b, e))?);
    Ok(owned)
}

fn wrap_reminder(text: &str) -> String {
    let body = text.replace("</system-reminder>", "<\\/system-reminder>");
    format!("<system-reminder>\n{body}\n</system-reminder>")
}

/// hooks 附加的上下文写成一条条目。
fn context_effect(event: &str, context: &[String]) -> Value {
    json!([{
        "id": ITEM_ID,
        "order": ORDER,
        "body": wrap_reminder(&format!("{event} hook 附加的上下文：\n{}", context.join("\n\n"))),
    }])
}

fn str_of<'a>(payload: &'a Value, key: &str) -> &'a str {
    payload.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn some_if(effect: Map<String, Value>) -> Option<Value> {
    (!effect.is_empty()).then_some(Value::Object(effect))
}

/// 工具调用的 stdin：Claude 的工具名、照 Claude 键名补过的参数。
fn tool_input(dock: &str, payload: &Value) -> (String, Value) {
    let claude = claude_tool_name(dock);
    let args = payload.get("args").cloned().unwrap_or(Value::Null);
    let input = json!({ "tool_name": claude, "tool_input": claude_tool_input(dock, &args) });
    (claude, input)
}

fn user_prompt_submit(b: &Bridge, p: &Value) -> Option<Value> {
    let identity = str_of(p, "identity");
    b.stop_active.lock().unwrap().remove(identity);
    let page = b.exec_page();
    let Fired { out, .. } = b.fire(Fire::new(
        &page,
        "UserPromptSubmit",
        &[],
        json!({ "prompt": str_of(p, "user") }),
    ));
    let mut effect = Map::new();
    if let Some(title) = out.title {
        effect.insert("title".into(), title.into());
    }
    match out.block {
        Some(reason) => {
            effect.insert(
                "deny".into(),
                format!("{reason}（UserPromptSubmit hook）").into(),
            );
        }
        None if !out.context.is_empty() => {
            effect.insert(
                "context".into(),
                context_effect("UserPromptSubmit", &out.context),
            );
        }
        None => {}
    }
    some_if(effect)
}

fn session_start(b: &Bridge, p: &Value) -> Option<Value> {
    let source = str_of(p, "source");
    let page = b.exec_page();
    let names = [source];
    let mut fire = Fire::new(&page, "SessionStart", &names, json!({ "source": source }));
    fire.env_file = true;
    let Fired { out, env } = b.fire(fire);
    let mut effect = Map::new();
    if !out.context.is_empty() {
        effect.insert(
            "context".into(),
            context_effect("SessionStart", &out.context),
        );
    }
    if let Some(title) = out.title {
        effect.insert("title".into(), title.into());
    }
    if !env.is_empty() {
        let vars: Map<String, Value> = env.into_iter().map(|(k, v)| (k, v.into())).collect();
        effect.insert("env".into(), Value::Object(vars));
    }
    some_if(effect)
}

fn post_model_switch(b: &Bridge, p: &Value) -> Option<Value> {
    let side = |key: &str, field: &str| {
        p.get(key)
            .and_then(|s| s.get(field))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let model = side("to", "model");
    let page = b.exec_page();
    let Fired { out, .. } = b.fire(Fire::new(
        &page,
        "PostModelSwitch",
        &[&model],
        json!({
            "model": model,
            "previous_model": side("from", "model"),
            "effort": side("to", "effort"),
            "previous_effort": side("from", "effort"),
            "preset": side("to", "preset"),
        }),
    ));
    (!out.context.is_empty())
        .then(|| json!({ "context": context_effect("PostModelSwitch", &out.context) }))
}

/// 没有现成去处的上下文（`PreToolUse` 的 `additionalContext`）在下一次采样前送进去。
fn deliver_pending(b: &Bridge, p: &Value) -> Option<Value> {
    let context = b.take_pending(str_of(p, "identity"))?;
    Some(json!({ "context": context_effect("PreToolUse", &context) }))
}

fn pre_tool_use(b: &Bridge, p: &Value) -> Option<Value> {
    let dock = str_of(p, "name").to_string();
    let (claude, input) = tool_input(&dock, p);
    let page = b.exec_page();
    let Fired { out, .. } = b.fire(Fire::new(&page, "PreToolUse", &[&claude, &dock], input));
    b.queue_context(str_of(p, "identity"), out.context);
    // 一次只能给一个效果：拒 > 问人 > 改参数（要问人时不悄悄改掉用户要批准的东西）。
    match (out.block, out.decision) {
        (Some(reason), _) | (None, Decision::Deny(reason)) => {
            Some(json!({ "deny": format!("{reason}（PreToolUse hook）") }))
        }
        (None, Decision::Ask(reason)) => {
            Some(json!({ "ask": format!("PreToolUse hook：{reason}") }))
        }
        _ => out.updated_input.map(|updated| {
            json!({ "rewrite": { "name": dock, "arguments": dock_tool_input(&dock, &updated) } })
        }),
    }
}

fn permission_request(b: &Bridge, p: &Value) -> Option<Value> {
    let dock = str_of(p, "name").to_string();
    let (claude, input) = tool_input(&dock, p);
    let page = b.exec_page();
    let Fired { out, .. } = b.fire(Fire::new(
        &page,
        "PermissionRequest",
        &[&claude, &dock],
        input,
    ));
    match (out.block, out.decision) {
        (Some(reason), _) | (None, Decision::Deny(reason)) => {
            Some(json!({ "deny": format!("PermissionRequest hook：{reason}") }))
        }
        (None, Decision::Allow) => {
            eprintln!("[hooks] PermissionRequest: allow 不替用户点头，照样问人");
            None
        }
        _ => None,
    }
}

fn post_tool_use(b: &Bridge, p: &Value) -> Option<Value> {
    let dock = str_of(p, "name").to_string();
    let content = str_of(p, "content").to_string();
    let failed = p.get("is_error").and_then(Value::as_bool).unwrap_or(false);
    let (claude, mut input) = tool_input(&dock, p);
    let event = if failed {
        input["error"] = content.clone().into();
        "PostToolUseFailure"
    } else {
        input["tool_response"] = json!({ "output": content, "is_error": false });
        "PostToolUse"
    };
    let page = b.exec_page();
    let Fired { out, .. } = b.fire(Fire::new(&page, event, &[&claude, &dock], input));
    let mut next = match out.updated_output {
        Some(replaced) if !failed => replaced,
        _ => content.clone(),
    };
    for note in out.block.into_iter().chain(out.context) {
        next.push_str(&format!("\n\n[{event} hook] {note}"));
    }
    (next != content).then(|| next.into())
}

fn post_tool_batch(b: &Bridge, p: &Value) -> Option<Value> {
    if str_of(p, "kind") != "tools" {
        return None;
    }
    let page = b.exec_page();
    let Fired { out, .. } = b.fire(Fire::new(
        &page,
        "PostToolBatch",
        &[],
        json!({ "tool_calls": p.get("tools").cloned().unwrap_or(Value::Null) }),
    ));
    let mut effect = Map::new();
    if !out.context.is_empty() {
        effect.insert(
            "context".into(),
            context_effect("PostToolBatch", &out.context),
        );
    }
    if let Some(reason) = out.block {
        effect.insert(
            "stop".into(),
            json!({
                "id": VOTE_BATCH,
                "order": ORDER,
                "reason": format!("PostToolBatch hook 要求停下：{reason}"),
            }),
        );
    }
    some_if(effect)
}

fn stop(b: &Bridge, p: &Value) -> Option<Value> {
    let identity = str_of(p, "identity").to_string();
    let event = if dock_base::types::is_main_identity(&identity) {
        "Stop"
    } else {
        "SubagentStop"
    };
    let active = b.stop_active.lock().unwrap().contains(&identity);
    let page = b.exec_page();
    let mut extra = json!({
        "stop_hook_active": active,
        "last_assistant_message": str_of(p, "text"),
    });
    if event == "SubagentStop" {
        extra["agent_id"] = identity.clone().into();
    }
    let Fired { out, .. } = b.fire(Fire::new(&page, event, &[], extra));
    // 拦下的理由、或者给的附加上下文（Claude Code 里它也让对话接着走），都让它接着干。
    let reason = match (out.block, out.context.is_empty()) {
        (Some(reason), _) => Some(format!("{event} hook 要求继续：{reason}")),
        (None, false) => Some(format!(
            "{event} hook 附加的上下文：\n{}",
            out.context.join("\n\n")
        )),
        (None, true) => None,
    };
    let rounds = p.get("rounds").and_then(Value::as_u64).unwrap_or(0) as usize;
    match reason {
        Some(reason) if rounds < MAX_STOP_ROUNDS => {
            b.stop_active.lock().unwrap().insert(identity);
            Some(json!({
                "keep_working": { "id": VOTE_STOP, "order": ORDER, "reason": wrap_reminder(&reason) }
            }))
        }
        Some(_) => {
            eprintln!("[hooks] {event}: 已经续跑 {MAX_STOP_ROUNDS} 次，不再续");
            b.stop_active.lock().unwrap().remove(&identity);
            None
        }
        None => {
            b.stop_active.lock().unwrap().remove(&identity);
            None
        }
    }
}

/// Dock 的 overflow（上游报超长后的恢复）在 Claude Code 里也是自动压缩。
fn compact_trigger(p: &Value) -> &'static str {
    match str_of(p, "trigger") {
        "manual" => "manual",
        _ => "auto",
    }
}

fn pre_compact(b: &Bridge, p: &Value) -> Option<Value> {
    let trigger = compact_trigger(p);
    let page = b.exec_page();
    let Fired { out, .. } = b.fire(Fire::new(
        &page,
        "PreCompact",
        &[trigger],
        json!({ "trigger": trigger, "custom_instructions": str_of(p, "extra") }),
    ));
    let mut effect = Map::new();
    if !out.context.is_empty() {
        effect.insert("instructions".into(), out.context.join("\n\n").into());
    }
    if let Some(reason) = out.block {
        effect.insert("deny".into(), format!("PreCompact hook：{reason}").into());
    }
    some_if(effect)
}

/// 压缩成功后：先报 `PostCompact`，再照 Claude Code 跑一次来源是 `compact` 的 `SessionStart`
/// （压缩吃掉了它当初给的上下文，这里补回去）。
fn post_compact(b: &Bridge, p: &Value) -> Option<Value> {
    let trigger = compact_trigger(p);
    let page = b.exec_page();
    b.fire(Fire::new(
        &page,
        "PostCompact",
        &[trigger],
        json!({ "trigger": trigger }),
    ));
    let mut fire = Fire::new(
        &page,
        "SessionStart",
        &["compact"],
        json!({ "source": "compact" }),
    );
    fire.env_file = true;
    let Fired { out, env } = b.fire(fire);
    if !env.is_empty() {
        if let Some(sessions) = page.get::<Sessions>(SESSIONS) {
            sessions.merge_env(env.into_iter().collect());
        }
    }
    (!out.context.is_empty())
        .then(|| json!({ "context": context_effect("SessionStart", &out.context) }))
}

fn subagent_start(b: &Bridge, p: &Value) -> Option<Value> {
    if str_of(p, "kind") != "subagent" {
        return None;
    }
    let agent = str_of(p, "agent");
    let page = b.exec_page();
    let Fired { out, .. } = b.fire(Fire::new(
        &page,
        "SubagentStart",
        &[agent],
        json!({ "agent_id": str_of(p, "identity"), "agent_type": agent }),
    ));
    if out.context.is_empty() {
        return None;
    }
    let added = format!(
        "SubagentStart hook 附加的上下文：\n{}",
        out.context.join("\n\n")
    );
    let reminder = match p.get("reminder").and_then(Value::as_str) {
        Some(before) if !before.trim().is_empty() => format!("{before}\n\n{added}"),
        _ => added,
    };
    Some(json!({ "reminder": reminder }))
}

fn notification(b: &Bridge, n: &Notify) {
    let kind = match n.kind {
        "permission" => "permission_prompt",
        "idle" => "idle_prompt",
        "elicitation" => "elicitation_dialog",
        other => other,
    };
    let page = b.page_of(&n.identity);
    b.fire(Fire::new(
        &page,
        "Notification",
        &[kind],
        json!({ "message": n.summary, "notification_type": kind, "title": "Dock" }),
    ));
}

/// Claude Code 的 `PermissionDenied` 只在自动判定拒了时发：Dock 里是「始终拒绝」和没人看着时
/// 等审批超时。用户点的拒绝、插件替用户拒的不报。
fn permission_denied(b: &Bridge, d: &PermissionDenied) {
    let reason = match d.by {
        "rule" => "始终拒绝",
        "timeout" => "等审批超时",
        _ => return,
    };
    let claude = claude_tool_name(&d.name);
    let args = serde_json::from_str::<Value>(&d.arguments).unwrap_or(Value::Null);
    let page = b.page_of(&d.identity);
    b.fire(Fire::new(
        &page,
        "PermissionDenied",
        &[&claude, &d.name],
        json!({
            "tool_name": claude,
            "tool_input": claude_tool_input(&d.name, &args),
            "reason": reason,
        }),
    ));
}

fn turn_failed(b: &Bridge, identity: &str, status: &TurnEndStatus) {
    let page = b.page_of(identity);
    match status {
        TurnEndStatus::Cancelled => {
            b.fire(Fire::new(&page, "Interrupt", &["user"], json!({})));
        }
        TurnEndStatus::Failed(error) => {
            b.fire(Fire::new(
                &page,
                "StopFailure",
                &["unknown"],
                json!({ "error": error }),
            ));
        }
        TurnEndStatus::Completed => {}
    }
}

fn session_end(b: &Bridge, e: &SessionEnded) {
    let reason = match e.reason {
        "clear" => "clear",
        "resume" => "resume",
        "exit" => "prompt_input_exit",
        _ => "other",
    };
    let page = b.page_of(&e.identity);
    let names = [reason];
    let mut fire = Fire::new(&page, "SessionEnd", &names, json!({ "reason": reason }));
    fire.budget = Some(SESSION_END_BUDGET);
    b.fire(fire);
    // Dock 要退了：后台还在跑的 hook 连同子进程一起收掉，不留孤儿进程。
    if e.reason == "exit" {
        b.background.close();
    }
}
