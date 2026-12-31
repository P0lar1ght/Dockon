//! `host.on(name, f)`：控制点（[`control`]）和观察者（[`OBSERVERS`]）。
//! 和语言无关：`f` 到这里已经是 [`Callback`]。

use std::sync::Arc;

use cordis::Context;
use serde_json::{json, Value};

use dock_base::types::{is_main_identity, LogEvent};
use dock_spine::host::hook_wait as wait;
use dock_spine::llm::compact::CompactFinished;
use dock_spine::names::{
    COMPACT_FINISHED, JOB_FINISHED, NOTIFY, PERMISSION_DENIED, SESSION_END, SESSION_EVENT,
    SUBAGENTS, SUBAGENT_CHANGED,
};
use dock_spine::session::log::{Notify, PermissionDenied, SessionEnded};
use dock_spine::tools::jobs::{JobEnd, JobFinished};
use dock_spine::tools::task::{SubagentChanged, Subagents};

use super::callback::Callback;
use super::control;
use super::host_core::*;

/// 结构化会话事件：`user` / `assistant` / `tool` / `reminder` / `notice` / `turn-end`，带页身份。
pub(crate) const SESSION_ENTRY: &str = "session/entry";

/// 观察者：只看、不改流程。
pub(crate) struct Observer {
    pub name: &'static str,
    /// 什么时候发。
    pub when: &'static str,
    /// 回调收到什么。
    pub payload: &'static str,
    /// 在发的地方就地跑完（`session/end`：进程退出时异步的来不及跑）。别的都是异步、每个观察者
    /// 一条队列：同一个观察者按发出的顺序一条跑完再跑下一条，不同观察者之间不保证先后。
    pub sync: bool,
}

/// 能 `host.on` 的观察者。能拦流程的控制点在 [`control::POINTS`]。
pub(crate) static OBSERVERS: &[Observer] = &[
    Observer {
        name: SESSION_EVENT,
        when: "会话里每落一条事件",
        payload: "line: user\\t… / assistant\\t… / tool\\tname / reminder\\t…",
        sync: false,
    },
    Observer {
        name: SESSION_ENTRY,
        when: "会话里每落一条事件（结构化；助手那条带最终文本和用量，turn-end 带 completed / cancelled / failed）",
        payload:
            "#{ kind: user|assistant|tool|reminder|notice|turn-end, identity, main, replay, … }",
        sync: false,
    },
    Observer {
        name: SESSION_END,
        when: "一段会话结束：页关掉、/new 清空、/resume 换成别的会话、进程退出（子代理不发）",
        payload: "#{ reason: close|clear|resume|exit, identity, main, session_id }",
        sync: true,
    },
    Observer {
        name: NOTIFY,
        when: "有事在等人：审批进了队、ask_user_question 提了问、MCP 服务器要用户输入（只在进队时发）；主会话一轮跑完、等下一句（idle）",
        payload: "#{ kind: permission|question|elicitation|idle, identity, main, summary }",
        sync: false,
    },
    Observer {
        name: JOB_FINISHED,
        when: "一条后台任务跑完（后台 bash、转入后台的命令、monitor）",
        payload: "#{ id, identity, session_id, command, description, monitor, end: exited|signaled|killed|spawn_failed|expired, exit_code, elapsed_ms, ending }",
        sync: false,
    },
    Observer {
        name: SUBAGENT_CHANGED,
        when: "一个子代理出现了或状态变了",
        payload: "#{ id, identity（派它的会话）, main, agent, description, status: running|idle|completed|failed|cancelled }",
        sync: false,
    },
    Observer {
        name: COMPACT_FINISHED,
        when: "一次压缩结束（成功、失败、被取消、被插件拦下都发）",
        payload: "#{ trigger: manual|auto|overflow, status: completed|failed|cancelled|denied, error, before_tokens, after_tokens, identity, main }",
        sync: false,
    },
    Observer {
        name: PERMISSION_DENIED,
        when: "权限门拒了一次调用：用户点了拒绝、「始终拒绝」、没人看着时等审批超时、插件在 permission/request 上替用户拒",
        payload: "#{ identity, main, name, arguments, args, key, by: user|rule|timeout|plugin, reason }",
        sync: false,
    },
];

/// `cordis_inspect` 和 `host.on` 说明里观察者那几行（同控制点表一样从表生成）。
pub(crate) fn describe_lines() -> Vec<String> {
    OBSERVERS
        .iter()
        .map(|o| {
            let how = if o.sync {
                "就地跑完"
            } else {
                "异步，按发出的顺序"
            };
            format!(
                "- {}（只看，{how}）— {}；收到 {}",
                o.name, o.when, o.payload
            )
        })
        .collect()
}

pub(crate) fn disk_only(name: &str) -> String {
    format!(
        "host.on({name:?}) is only available to plugins loaded from a plugins directory \
         (.dock/plugins/<id>/ via cordis_plugin reload or autoload); a package defined \
         programmatically cannot register it"
    )
}

impl HostCore {
    pub(crate) fn on(&self, name: &str, handler: Callback) -> Result<(), String> {
        match name {
            SESSION_EVENT => self.on_session_event(handler)?,
            SESSION_ENTRY => self.on_session_entry(handler)?,
            SESSION_END => self.on_json(SESSION_END, handler, session_end_json)?,
            NOTIFY => self.on_json(NOTIFY, handler, notify_json)?,
            JOB_FINISHED => self.on_json(JOB_FINISHED, handler, job_json)?,
            SUBAGENT_CHANGED => self.on_json(SUBAGENT_CHANGED, handler, subagent_json)?,
            PERMISSION_DENIED => {
                self.on_json(PERMISSION_DENIED, handler, permission_denied_json)?
            }
            COMPACT_FINISHED => self.on_json(COMPACT_FINISHED, handler, compact_json)?,
            _ => match control::find(name) {
                Some(point) => self.attach_point(point, handler)?,
                None => {
                    let mut names: Vec<&str> = OBSERVERS.iter().map(|o| o.name).collect();
                    names.extend(control::POINTS.iter().map(|p| p.name));
                    return Err(format!(
                        "host.on 只认这些名字：{}（收到 {name:?}）",
                        names.join("、")
                    ));
                }
            },
        }
        self.note(|s| super::registry::Surface::push(&mut s.hooks, name));
        Ok(())
    }

    /// 挂一个控制点：把回调包成 [`control::ScriptFn`]，怎么解释效果由控制点自己定。
    fn attach_point(
        &self,
        point: &'static control::PointEntry,
        handler: Callback,
    ) -> Result<(), String> {
        // 能否决流程的只给从插件目录装载的插件（启动 / 开项目时自动装、设置里启用、
        // 用户批准过的 `cordis_plugin reload`）。程序侧 define 的会话包打不开。
        if point.disk_only && !self.disk_backed {
            return Err(disk_only(point.name));
        }
        let script = self.script_guard(point.name, handler);
        let call: control::ScriptFn = Arc::new(move |payload: Value| match script(payload) {
            Ok(v) => Ok(v),
            Err(e) if e == wait::STOPPED => Err(control::CallError::Stopped),
            Err(e) => Err(control::CallError::Broke(e)),
        });
        let faults = self.faults.clone();
        let env = control::Env {
            ctx: self.ctx.clone(),
            plugin_id: self.plugin_id.clone(),
            trusted: self.disk_backed,
            note: Arc::new(move |point, message| faults.record(point, message)),
        };
        let d = control::attach(point, &env, call).map_err(|e| e.to_string())?;
        self.own(d)
    }

    /// 跑一个控制点回调：预设没绑这颗插件的页上不跑；出错和「没意见」分开报——拦截钩子坏了
    /// 不能当作放行。用户停了这一轮回 [`wait::STOPPED`]，不记成插件的错。
    fn script_guard(
        &self,
        hook: &'static str,
        handler: Callback,
    ) -> impl Fn(Value) -> Result<Option<Value>, String> + Send + Sync + 'static {
        let plugin_id = self.plugin_id.clone();
        let faults = self.faults.clone();
        let last_page = self.last_page.clone();
        let gated = self.disk_backed;
        move |payload: Value| {
            if gated && !bound_on_exec_page(&plugin_id) {
                return Ok(None);
            }
            last_page.remember();
            let clock = wait::HookClock::start(wait::hook_limit(hook));
            let out = handler.call(payload);
            drop(clock);
            match out {
                Ok(Value::Null) => Ok(None),
                Ok(v) => Ok(Some(v)),
                // 用户停了这一轮，不是插件写错。
                Err(e) if e.message.contains(wait::STOPPED) => Err(wait::STOPPED.to_string()),
                Err(e) => {
                    faults.record(hook, &e.message);
                    Err(e.message)
                }
            }
        }
    }

    /// 一个转成 JSON 的观察者：`map` 把事件载荷转成回调收到的那份（`None` = 这条不给）。
    /// 载荷里的 `identity` 认页：预设没绑这颗插件的页上不跑，`host.followup` 也知道在替谁跑。
    fn on_json<T: Send + Sync + 'static>(
        &self,
        name: &'static str,
        handler: Callback,
        map: fn(&Context, &T) -> Option<Value>,
    ) -> Result<(), String> {
        let sync = OBSERVERS.iter().any(|o| o.name == name && o.sync);
        let plugin_id = self.plugin_id.clone();
        let faults = self.faults.clone();
        let gated = self.disk_backed;
        let root = self.ctx.clone();
        let run = Arc::new(move |entry: Value| {
            let page = entry
                .get("identity")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_string);
            if gated
                && page
                    .as_deref()
                    .is_some_and(|id| !bound_on_identity(&root, &plugin_id, id))
            {
                return;
            }
            let _entry_page = Within::enter(&ENTRY_PAGE, page);
            if let Err(e) = handler.call(entry) {
                faults.record(name, &e.message);
            }
        });
        let source = self.ctx.clone();
        let listener = if sync {
            self.ctx.on(name, move |event: &T| {
                if let Some(entry) = map(&source, event) {
                    let _clock = wait::HookClock::start(wait::hook_limit(name));
                    run(entry);
                }
            })
        } else {
            let handle = tokio::runtime::Handle::try_current()
                .map_err(|_| format!("{name} needs a tokio runtime"))?;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
            handle.spawn(async move {
                while let Some(entry) = rx.recv().await {
                    let run = run.clone();
                    let _ = tokio::task::spawn_blocking(move || run(entry)).await;
                }
            });
            self.ctx.on(name, move |event: &T| {
                if let Some(entry) = map(&source, event) {
                    let _ = tx.send(entry);
                }
            })
        }
        .map_err(|e| e.to_string())?;
        self.own(listener)
    }

    fn on_session_event(&self, handler: Callback) -> Result<(), String> {
        let faults = self.faults.clone();
        let gated = self.disk_backed;
        let gate_id = self.plugin_id.clone();
        let run = move |line: String| {
            if let Err(e) = handler.call(Value::String(line)) {
                faults.record(SESSION_EVENT, &e.message);
            }
        };
        // 一个登记一条队列、一个干活的：回调按发出的顺序一条跑完再跑下一条（脚本里的共享状态
        // 不会被并发的回调改乱）。卸下时监听连同发送端一起丢掉，干活的读到队尾就退出。
        let listener = match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
                let run = Arc::new(run);
                handle.spawn(async move {
                    while let Some(line) = rx.recv().await {
                        let run = run.clone();
                        let _ = tokio::task::spawn_blocking(move || run(line)).await;
                    }
                });
                self.ctx.on(SESSION_EVENT, move |ev: &LogEvent| {
                    // 这条事件没带页身份：认得出正在跑的那一页就按它的预设判断。
                    if gated && !bound_on_exec_page(&gate_id) {
                        return;
                    }
                    if let Some(line) = event_line(ev) {
                        let _ = tx.send(line);
                    }
                })
            }
            // 没有 tokio 运行时（只在同步测试里）：就地跑。
            Err(_) => self.ctx.on(SESSION_EVENT, move |ev: &LogEvent| {
                if gated && !bound_on_exec_page(&gate_id) {
                    return;
                }
                if let Some(line) = event_line(ev) {
                    run(line);
                }
            }),
        }
        .map_err(|e| e.to_string())?;
        self.own(listener)
    }

    /// `session/entry`：结构化的会话事件（[`entry_json`]）。和 `session/event` 一样
    /// 异步、按发出顺序一条跑完再跑下一条，只观察。助手那一条来自采样收尾
    /// （[`dock_spine::LLM_FINISHED`]），带最终文本、工具调用和用量；流式 delta 不发。
    fn on_session_entry(&self, handler: Callback) -> Result<(), String> {
        use dock_spine::session::log::{ChildLogEvent, LlmFinished, PageLogEvent};
        let plugin_id = self.plugin_id.clone();
        let faults = self.faults.clone();
        let gated = self.disk_backed;
        let root = self.ctx.clone();
        let run = Arc::new(move |entry: Value| {
            // 处理器不在任何一轮里跑：记下这一条是哪一页的，`host.followup` 才知道在替谁跑。
            let page = entry
                .get("identity")
                .and_then(Value::as_str)
                .map(str::to_string);
            if gated
                && page
                    .as_deref()
                    .is_some_and(|id| !bound_on_identity(&root, &plugin_id, id))
            {
                return;
            }
            let _entry_page = Within::enter(&ENTRY_PAGE, page);
            if let Err(e) = handler.call(entry) {
                faults.record(SESSION_ENTRY, &e.message);
            }
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|_| "session/entry needs a tokio runtime".to_string())?;
        handle.spawn(async move {
            while let Some(entry) = rx.recv().await {
                let run = run.clone();
                let _ = tokio::task::spawn_blocking(move || run(entry)).await;
            }
        });
        let page_tx = tx.clone();
        let page = self
            .ctx
            .on(
                dock_spine::names::SESSION_PAGE_EVENT,
                move |e: &PageLogEvent| {
                    if let Some(entry) = entry_json(&e.event, &e.page, true, e.preamble) {
                        let _ = page_tx.send(entry);
                    }
                },
            )
            .map_err(|e| e.to_string())?;
        self.own(page)?;
        let child_tx = tx.clone();
        let child = self
            .ctx
            .on(
                dock_spine::names::SESSION_CHILD_EVENT,
                move |e: &ChildLogEvent| {
                    if let Some(entry) = entry_json(&e.event, &e.child, false, false) {
                        let _ = child_tx.send(entry);
                    }
                },
            )
            .map_err(|e| e.to_string())?;
        self.own(child)?;
        let finished = self
            .ctx
            .on(dock_spine::names::LLM_FINISHED, move |f: &LlmFinished| {
                let _ = tx.send(assistant_entry_json(f));
            })
            .map_err(|e| e.to_string())?;
        self.own(finished)
    }
}

fn event_line(ev: &LogEvent) -> Option<String> {
    let line = match ev {
        LogEvent::User(text) => format!(
            "user\t{}",
            dock_spine::session::log::event_preview(text, 160)
        ),
        LogEvent::LlmStream(out) => {
            if out.text.trim().is_empty() && !out.tool_calls.is_empty() {
                let names = out
                    .tool_calls
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(",");
                format!("assistant\ttools:{names}")
            } else {
                format!(
                    "assistant\t{}",
                    dock_spine::session::log::event_preview(&out.text, 160)
                )
            }
        }
        LogEvent::ToolExecute { name, .. } => format!("tool\t{name}"),
        LogEvent::SystemReminder(text) => format!(
            "reminder\t{}",
            dock_spine::session::log::event_preview(text, 80)
        ),
        LogEvent::PreStep | LogEvent::Prompt(_) => return None,
        LogEvent::Notice { kind, title, .. } => format!("notice[{}]\t{title}", kind.as_str()),
        LogEvent::TurnEnd(status) => format!("turn-end\t{}", status.as_str()),
    };
    Some(line)
}

pub(crate) fn session_end_json(_: &Context, e: &SessionEnded) -> Option<Value> {
    Some(json!({
        "reason": e.reason,
        "identity": e.identity,
        "main": is_main_identity(&e.identity),
        "session_id": e.session,
    }))
}

pub(crate) fn notify_json(_: &Context, n: &Notify) -> Option<Value> {
    Some(json!({
        "kind": n.kind,
        "identity": n.identity,
        "main": is_main_identity(&n.identity),
        "summary": n.summary,
    }))
}

pub(crate) fn job_json(_: &Context, j: &JobFinished) -> Option<Value> {
    let (end, code) = match j.end {
        JobEnd::Exited(code) => ("exited", Some(code)),
        JobEnd::Signaled => ("signaled", None),
        JobEnd::Killed => ("killed", None),
        JobEnd::SpawnFailed => ("spawn_failed", None),
        JobEnd::Expired => ("expired", None),
    };
    Some(json!({
        "id": j.id,
        "identity": j.owner.clone().unwrap_or_default(),
        "session_id": j.session.clone().unwrap_or_default(),
        "command": j.command,
        "description": j.description,
        "monitor": j.is_monitor,
        "end": end,
        "exit_code": code,
        "elapsed_ms": j.elapsed.as_millis() as i64,
        "ending": j.ending,
    }))
}

pub(crate) fn subagent_json(root: &Context, c: &SubagentChanged) -> Option<Value> {
    let snap = root.get::<Subagents>(SUBAGENTS)?.snapshot(&c.id)?;
    let status = if !snap.done {
        if snap.idle {
            "idle"
        } else {
            "running"
        }
    } else if snap.cancelled {
        "cancelled"
    } else if snap.failed {
        "failed"
    } else {
        "completed"
    };
    Some(json!({
        "id": snap.id,
        "identity": snap.parent,
        "main": is_main_identity(&snap.parent),
        "agent": snap.subagent_type,
        "description": snap.description,
        "status": status,
    }))
}

pub(crate) fn permission_denied_json(_: &Context, d: &PermissionDenied) -> Option<Value> {
    Some(json!({
        "identity": d.identity,
        "main": is_main_identity(&d.identity),
        "name": d.name,
        "arguments": d.arguments,
        "args": serde_json::from_str::<Value>(&d.arguments).unwrap_or(Value::Null),
        "key": d.key,
        "by": d.by,
        "reason": d.reason,
    }))
}

pub(crate) fn compact_json(_: &Context, c: &CompactFinished) -> Option<Value> {
    Some(json!({
        "trigger": c.cause,
        "status": c.status,
        "error": c.error,
        "before_tokens": c.before_tokens as i64,
        "after_tokens": c.after_tokens.map(|n| n as i64),
        "identity": c.identity,
        "main": is_main_identity(&c.identity),
    }))
}
