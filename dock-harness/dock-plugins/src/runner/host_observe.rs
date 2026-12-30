//! `host.on(name, f)`：控制点（[`control`]）和两个观察者（`session/event`、`session/entry`）。
//! 和语言无关：`f` 到这里已经是 [`Callback`]。

use std::sync::Arc;

use serde_json::Value;

use dock_base::types::LogEvent;
use dock_spine::host::hook_wait as wait;
use dock_spine::names::SESSION_EVENT;

use super::callback::Callback;
use super::control;
use super::host_core::*;

/// 结构化会话事件：`user` / `assistant` / `tool` / `reminder` / `notice` / `turn-end`，带页身份。
pub(crate) const SESSION_ENTRY: &str = "session/entry";

/// 观察者：只看、不改流程，异步按发出的顺序一条跑完再跑下一条。
pub(crate) struct Observer {
    pub name: &'static str,
    /// 回调收到什么。
    pub payload: &'static str,
}

/// 能 `host.on` 的观察者。能拦流程的控制点在 [`control::POINTS`]。
pub(crate) static OBSERVERS: &[Observer] = &[
    Observer {
        name: SESSION_EVENT,
        payload: "line: user\\t… / assistant\\t… / tool\\tname / reminder\\t…",
    },
    Observer {
        name: SESSION_ENTRY,
        payload:
            "#{ kind: user|assistant|tool|reminder|notice|turn-end, identity, main, replay, … }",
    },
];

/// `cordis_inspect` 和 `host.on` 说明里观察者那几行（同控制点表一样从表生成）。
pub(crate) fn describe_lines() -> Vec<String> {
    OBSERVERS
        .iter()
        .map(|o| {
            format!(
                "- {} (observe) — {}; runs after append, in order",
                o.name, o.payload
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
