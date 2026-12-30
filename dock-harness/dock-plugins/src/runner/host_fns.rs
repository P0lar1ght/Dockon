//! host 函数表：插件能调的宿主函数，一个函数一行（名字、说明、签名、参数个数、实现）。
//!
//! 实现只认 JSON：参数是一串 JSON 值，返回一个 JSON 值（`null` = 没有）。和脚本语言无关——
//! Rhai 宿主按这张表一次性登记（`rhai_host::register_table`），以后接 JS / WASM 也读这张表。
//! 加一个宿主函数 = 在 [`HOST_FNS`] 加一行，不用再给每种语言各写一遍绑定。
//!
//! 带回调的（`register_tool`、`card`、`every`……）还在 Rhai 宿主里：回调要先有语言无关的
//! 句柄（`control::ScriptFn` 那种）才能搬进来。

use std::sync::{Arc, Mutex};

use cordis::Context;
use serde_json::{json, Map as JsonMap, Value};

use dock_base::types::{LogEvent, ToolCall, ToolResult};
use dock_spine::host::hook_wait as wait;
use dock_spine::host::plugin_bag::PluginBag;
use dock_spine::host::plugin_settings::PluginSettings;
use dock_spine::host::slash::Slash;
use dock_spine::host::status_items::{StatusItem, StatusItems};
use dock_spine::host::tui_slots::TuiSlots;
use dock_spine::names::{PLUGIN_BAGS, PLUGIN_SETTINGS, SLASH, STATUS_ITEMS, TOOLS, TUI_SLOTS};
use dock_spine::tools::registry::Tools;

use super::callback::Args;
use super::control;
use super::host_core::*;

/// 表里的一个宿主函数。脚本里写 `host.<name>(…)`。
pub(crate) struct HostFn {
    pub name: &'static str,
    /// 给写插件的人（和模型）看的说明。空 = 和上一行同一段说明（`describe_lines` 合成一条）。
    pub doc: &'static str,
    pub sigs: &'static [&'static str],
    /// 收几个参数（不算 `host` 自己）。重载就写几个：`followup(text)` / `followup(identity, text)`。
    pub arity: &'static [usize],
    /// 参数里能不能有函数（`|x| …`）。有的话函数换成占位，用 [`Args::callback`] 换回句柄；
    /// 不能有的，传了函数就报「不是数据」。
    pub callbacks: bool,
    pub run: fn(&HostCore, &Args) -> Result<Value, String>,
}

/// 插件运行期能调的宿主函数（`apply` 里和之后的回调里都能调）。
pub(crate) static HOST_FNS: &[HostFn] = &[
    HostFn {
        name: "provide",
        doc: "Mount an in-memory JSON map under a named service (PluginBag). Stop unregisters it.",
        sigs: &["host.provide(name: String, value: Map)"],
        arity: &[2],
        callbacks: false,
        run: |h, a| h.provide(&text(a, 0, "provide", "name")?, &a[1]).map(|()| Value::Null),
    },
    HostFn {
        name: "get",
        doc: "Read a PluginBag as a map, true if that name is live (tools/slash/tui.slots or another bag), otherwise ().",
        sigs: &["host.get(name: String) -> Map | true | ()"],
        arity: &[1],
        callbacks: false,
        run: |h, a| Ok(h.get(&text(a, 0, "get", "name")?)),
    },
    HostFn {
        name: "setting",
        doc: "Read a non-secret field of this plugin's settings card: the saved value, else the field default, else (). Secrets: use host.secret(key).",
        sigs: &["host.setting(key: String) -> value | ()"],
        arity: &[1],
        callbacks: false,
        run: |h, a| {
            let key = text(a, 0, "setting", "key")?;
            Ok(h.plugin_settings()?.get(&h.plugin_id, &key).unwrap_or(Value::Null))
        },
    },
    HostFn {
        name: "set_status",
        doc: "Put a small always-on status item on the terminal status row and the GUI (docs/PLUGIN-VIEWS.md). First call registers it (removed when the package stops); later calls with the same id update it. tone: default / muted / accent / success / warning / danger; surface: slot id to open on click.",
        sigs: &["host.set_status(#{ id, text, tone?, tooltip?, surface? })"],
        arity: &[1],
        callbacks: false,
        run: |h, a| h.set_status(object(a, 0, "set_status", "spec")?).map(|()| Value::Null),
    },
    HostFn {
        name: "clear_status",
        doc: "Remove a status item set by host.set_status.",
        sigs: &["host.clear_status(id: String)"],
        arity: &[1],
        callbacks: false,
        run: |h, a| h.clear_status(&text(a, 0, "clear_status", "id")?).map(|()| Value::Null),
    },
    HostFn {
        name: "slot_changed",
        doc: "Tell clients a slot's body changed (GUI re-fetches; the terminal redraws every frame anyway).",
        sigs: &["host.slot_changed(id: String)"],
        arity: &[1],
        callbacks: false,
        run: |h, a| {
            h.tui_slots()?.changed(&text(a, 0, "slot_changed", "id")?);
            Ok(Value::Null)
        },
    },
    HostFn {
        name: "open_slot",
        doc: "Ask the TUI to open a registered slot overlay.",
        sigs: &["host.open_slot(id: String)"],
        arity: &[1],
        callbacks: false,
        run: |h, a| {
            h.tui_slots()?.request_open(&text(a, 0, "open_slot", "id")?)?;
            Ok(Value::Null)
        },
    },
    HostFn {
        name: "app_emit",
        doc: "Push a small update (max 64 KB) to this plugin's open pages; the page receives it with dock.app.on(name, fn). Dropped when no page is open: the page fetches its state with dock.app.call when it connects.",
        sigs: &["host.app_emit(name: String, data)", "host.app_emit(name: String)"],
        arity: &[1, 2],
        callbacks: false,
        run: |h, a| {
            let name = text(a, 0, "app_emit", "name")?;
            h.app_emit(&name, a.get(1).cloned().unwrap_or(Value::Null)).map(|()| Value::Null)
        },
    },
    HostFn {
        name: "open_app",
        doc: "Open this plugin's page in the desktop app, in the window that is showing this conversation. Does nothing in the terminal.",
        sigs: &["host.open_app()"],
        arity: &[0],
        callbacks: false,
        run: |h, _| h.open_app().map(|()| Value::Null),
    },
    HostFn {
        name: "view",
        doc: VIEW_DOC,
        sigs: &["host.view(name: String) -> Map | ()"],
        arity: &[1],
        callbacks: false,
        run: |h, a| h.view(&text(a, 0, "view", "name")?),
    },
    HostFn {
        name: "history",
        doc: "The model-visible history of the page that triggered this script (what the next sample will see — after compaction or a rewind, the new one), oldest first. Each entry is shaped like a session/entry: #{ kind: \"user\", text } | #{ kind: \"assistant\", text, tool_calls: [#{ name, arguments, args }] } | #{ kind: \"tool\", name, call_id, arguments, args, content, is_error } | #{ kind: \"reminder\", text }. filter: kind (string or string array), prefix (text starts with it), last (only the last n after filtering). Invalid filter types or kind values throw. Use it to send only what changed, or to check whether something was already said, without keeping your own state.",
        sigs: &[
            "host.history() -> Array",
            "host.history(#{ kind?, prefix?, last? }) -> Array",
        ],
        arity: &[0, 1],
        callbacks: false,
        run: |h, a| {
            let empty = JsonMap::new();
            let filter = match a.first() {
                None => &empty,
                Some(_) => object(a, 0, "history", "filter")?,
            };
            h.history(filter).map(Value::Array)
        },
    },
    HostFn {
        name: "call_tool",
        doc: "Execute a live model tool (permissions still apply), on the page that triggered this script (in a timer or panel callback: the last session of this project the plugin dealt with — its cwd, its approval prompt). Any tool in the table works, MCP ones included (mcp_<server>__<tool>) — reach for a tool before asking for a new host function. call_tool returns the text; call_tool_result also says whether it failed (is_error: refused, blocked, errored, non-zero exit) and parses the text when it is JSON (json, else ()). name is the tool that actually ran; images is how many images it returned.",
        sigs: &["host.call_tool(name: String, args: Map | String) -> String"],
        arity: &[2],
        callbacks: false,
        run: |h, a| {
            let r = h.run_tool(&text(a, 0, "call_tool", "name")?, &a[1])?;
            Ok(Value::String(r.content))
        },
    },
    HostFn {
        name: "call_tool_result",
        doc: "",
        sigs: &["host.call_tool_result(name: String, args: Map | String) -> #{ name, text, json, is_error, images }"],
        arity: &[2],
        callbacks: false,
        run: |h, a| {
            let r = h.run_tool(&text(a, 0, "call_tool_result", "name")?, &a[1])?;
            Ok(tool_result_json(&r))
        },
    },
    HostFn {
        name: "followup",
        doc: "Send the agent a message from this plugin. It goes into a page's mailbox: a running turn picks it up before its next sample; an idle main page is woken to start a turn (at most once per 5 seconds per page — extra messages wait for the next turn). Without identity: the page that triggered this script, else the last session the plugin dealt with (the one it was loaded from counts). Returns \"woke\" or \"queued\". Runtime only.",
        sigs: &["host.followup(text: String) -> String", "host.followup(identity: String, text: String) -> String"],
        arity: &[1, 2],
        callbacks: false,
        run: |h, a| {
            let (identity, body) = match a.len() {
                1 => (None, text(a, 0, "followup", "text")?),
                _ => (
                    Some(text(a, 0, "followup", "identity")?),
                    text(a, 1, "followup", "text")?,
                ),
            };
            h.deliver_followup(identity, body).map(Value::String)
        },
    },
    HostFn {
        name: "goal_claim",
        doc: "A plugin goal (a platform's own flow, docs/SUBAGENT-FORK.md section 8) takes a session so the built-in /goal cannot run there at the same time — one goal per session. goal_claim fails if the built-in goal is running or paused there, or another plugin holds it; claiming again is fine. While held, /goal (and the gateway's goal start) is refused with a message naming this plugin. target is a session id or a page identity; without it, the page that triggered this script. Claims are released when this plugin stops: re-claim on start from saved state.",
        sigs: &["host.goal_claim() / host.goal_claim(target: String)"],
        arity: &[0, 1],
        callbacks: false,
        run: |h, a| {
            let target = optional_text(a, 0, "goal_claim", "target")?;
            h.claim_goal(target.as_deref()).map(|()| Value::Null)
        },
    },
    HostFn {
        name: "goal_release",
        doc: "",
        sigs: &["host.goal_release() / host.goal_release(target: String) -> bool"],
        arity: &[0, 1],
        callbacks: false,
        run: |h, a| {
            let target = optional_text(a, 0, "goal_release", "target")?;
            h.release_goal(target.as_deref()).map(Value::Bool)
        },
    },
    HostFn {
        name: "llm",
        doc: "Ask the current page's model one question and get its text back (no tools, not logged in the session, not counted in /usage). Blocks the caller: inside a hook it holds the turn. Throws on request failure. Runtime only.",
        sigs: &["host.llm(prompt: String) -> String", "host.llm(#{ system?, prompt }) -> String"],
        arity: &[1],
        callbacks: false,
        run: |h, a| {
            let reply = match &a[0] {
                Value::String(prompt) => h.ask_model(None, prompt.clone(), super::rhai_host::LLM_TIMEOUT)?,
                Value::Object(spec) => {
                    let prompt = trimmed(spec, "prompt").ok_or("host.llm needs prompt")?;
                    let timeout = match spec.get("timeout_secs").and_then(Value::as_i64).and_then(|n| i32::try_from(n).ok()) {
                        Some(secs) => std::time::Duration::from_secs(secs.clamp(1, 600) as u64),
                        None => super::rhai_host::LLM_TIMEOUT,
                    };
                    h.ask_model(trimmed(spec, "system"), prompt, timeout)?
                }
                other => return Err(wrong("llm", "prompt", "字符串或 map", other)),
            };
            Ok(Value::String(reply))
        },
    },
    HostFn {
        name: "load",
        doc: "Small persistent key-value store for this plugin, kept across restarts in $DOCK_HOME/plugin-state/ (≤1MiB in total, JSON values). Programmatic packages without a plugin directory keep it in memory only.",
        sigs: &["host.load(key: String) -> value | ()"],
        arity: &[1],
        callbacks: false,
        run: |h, a| {
            let key = text(a, 0, "load", "key")?;
            Ok(h.with_store(|m| m.get(&key).cloned().unwrap_or(Value::Null)))
        },
    },
    HostFn {
        name: "save",
        doc: "",
        sigs: &["host.save(key: String, value)"],
        arity: &[2],
        callbacks: false,
        run: |h, a| {
            let key = text(a, 0, "save", "key")?;
            let value = a[1].clone();
            h.write_store(|m| {
                m.insert(key, value);
            })
            .map(|()| Value::Null)
        },
    },
    HostFn {
        name: "forget",
        doc: "",
        sigs: &["host.forget(key: String)"],
        arity: &[1],
        callbacks: false,
        run: |h, a| {
            let key = text(a, 0, "forget", "key")?;
            h.write_store(|m| {
                m.remove(&key);
            })
            .map(|()| Value::Null)
        },
    },
    HostFn {
        name: "log",
        doc: "Tagged host log, also used by print(). The last 20 lines show up in cordis_inspect plugin \"<id>\".",
        sigs: &["host.log(message: String)"],
        arity: &[1],
        callbacks: false,
        run: |h, a| {
            let message = text(a, 0, "log", "message")?;
            eprintln!("[cordis:{}] {message}", h.plugin_id);
            h.note(|s| s.logged(&message));
            Ok(Value::Null)
        },
    },
    HostFn {
        name: "secret",
        doc: "Read a named secret for Authorization headers and signed requests. Looks up `$DOCK_HOME/secrets.json` first, then env `DOCK_SECRET_<NAME>` (NAME uppercased, non-alnum → `_`: `openai` → `DOCK_SECRET_OPENAI`, `aliyun-ak` → `DOCK_SECRET_ALIYUN_AK`). First use asks permission like `http_request` (gate `secret {name}`; summary never includes the value). Missing or denied throws — never returns empty. Host-only (run engine); not available during define-time preflight.",
        sigs: &["host.secret(\"openai\") -> String"],
        arity: &[1],
        callbacks: false,
        run: |h, a| {
            let name = text(a, 0, "secret", "name")?;
            dock_spine::host::secrets::resolve(&page_in_charge(&h.ctx), &h.plugin_id, &name)
                .map(Value::String)
        },
    },
    HostFn {
        name: "register_tool",
        doc: "Register a model-facing tool. execute is |args| -> String. parameters is a JSON-schema map (not a string). Stop unregisters it. Dynamic tools bypass the Agent preset allowlist.",
        sigs: &["host.register_tool(#{ name, description, parameters: #{ type: \"object\", properties: #{ ... }, required: [...] }, execute })"],
        arity: &[1],
        callbacks: true,
        run: |h, a| h.register_tool(object(a, 0, "register_tool", "spec")?, a).map(|()| Value::Null),
    },
    HostFn {
        name: "register_tool_view",
        doc: "Draw a tool's card as a dock.view.1 tree (docs/PLUGIN-VIEWS.md) in the terminal and the GUI instead of raw output. view(tc) gets #{ name, arguments, output, failed } (`call` is a reserved word in Rhai) and returns a view map, or () for the plain card. Also accepted as `view` on host.register_tool. UI only — never reaches the model.",
        sigs: &["host.register_tool_view(name: String, |tc| #{ type: \"kv\", items: [...] })"],
        arity: &[2],
        callbacks: true,
        run: |h, a| {
            let name = text(a, 0, "register_tool_view", "name")?;
            let view = a.callback(&a[1]).ok_or("host.register_tool_view 的第 2 个参数要是函数：|tc| #{ ... }")?;
            h.register_tool_view(&name, view).map(|()| Value::Null)
        },
    },
    HostFn {
        name: "register_slash",
        doc: "Append a prompt-bar command (prompt / overlay / slot / tool). tool: text=tool name; typed args → JSON. Reserved builtin names (/agents, /help, /quit, …) fail before the extra is inserted. A throw later in apply still rolls back earlier provide/register_*.",
        sigs: &["host.register_slash(#{ command, kind, text, title?, send?, description? })"],
        arity: &[1],
        callbacks: false,
        run: |h, a| h.register_slash(object(a, 0, "register_slash", "spec")?).map(|()| Value::Null),
    },
    HostFn {
        name: "register_settings",
        doc: "Declare this plugin's settings card (docs/PLUGIN-VIEWS.md): the GUI settings page and the terminal `/cordis set` build a form from it. Field types: string / text / number (min, max) / boolean / select (options) / secret (stored in secrets.json under the field key; read it with host.secret(key)). One card per plugin; removed when the package stops. `default` is a Rhai keyword — quote it: `\"default\": 10`.",
        sigs: &["host.register_settings(#{ title, fields: [#{ key, type, label?, description?, default?, required?, options?, min?, max? }] })"],
        arity: &[1],
        callbacks: false,
        run: |h, a| {
            object(a, 0, "register_settings", "spec")?;
            h.register_settings(&a[0]).map(|()| Value::Null)
        },
    },
    HostFn {
        name: "register_slot",
        doc: "Register a slot (terminal overlay, GUI panel): render() -> String, on_key(key) -> \"close\" | (). actions: buttons whose id is passed to on_key (GUI clicks, terminal keys). view() -> a dock.view.1 tree (docs/PLUGIN-VIEWS.md); when present both clients draw it instead of render(), and its buttons call on_key(action) too (terminal: digit keys 1–9). web: \"panel.html\" (disk plugins only, a file inside the plugin directory) gives the GUI a sandboxed HTML/JS panel instead; the terminal keeps drawing view() / render(). See docs/PLUGIN-VIEWS.md (web panels) for the bridge API.",
        sigs: &["host.register_slot(#{ id, title, hud?, render, on_key, actions?: [#{ id, label }], view?: || #{ type: \"stack\", children: [...] }, web?: \"panel.html\" })"],
        arity: &[1],
        callbacks: true,
        run: |h, a| h.register_slot(object(a, 0, "register_slot", "spec")?, a).map(|()| Value::Null),
    },
    HostFn {
        name: "register_app",
        doc: "Give this plugin its own web page (Dock App; disk plugins only, one per plugin): a folder inside the plugin directory with index.html plus any js/css/images, shown in the desktop app's side panel, sandboxed and offline. api: functions the page calls with `await dock.app.call(name, args)`; each takes one map and returns any JSON value, and `throw \"reason\"` reaches the page as the error message. They run for the conversation the page is open in, so host.call_tool still asks for permission. Share the same script functions with host.register_tool so the model and the page see one state. text: what the terminal shows instead. inject [\"tui.slots\"].",
        sigs: &["host.register_app(#{ title, page?: \"app/index.html\", text?: String | || String, api?: #{ name: |args| ... } })"],
        arity: &[1],
        callbacks: true,
        run: |h, a| h.register_app(object(a, 0, "register_app", "spec")?, a).map(|()| Value::Null),
    },
    HostFn {
        name: "every",
        doc: "Timers. every(seconds, || { ... }) repeats (min 5s); after(seconds, || { ... }) runs once (min 1s). At most 16 per plugin run; stopped with the plugin. Callbacks run off-turn: use host.followup to involve the agent.",
        sigs: &["host.every(seconds: i64 | f64, || { ... })"],
        arity: &[2],
        callbacks: true,
        run: |h, a| timer(h, a, "every", true),
    },
    HostFn {
        name: "after",
        doc: "",
        sigs: &["host.after(seconds: i64 | f64, || { ... })"],
        arity: &[2],
        callbacks: true,
        run: |h, a| timer(h, a, "after", false),
    },
    HostFn {
        name: "card",
        doc: "Hang a card under the current turn's answer (GUI; the terminal shows it once as a notice). spec: title, text?, tone? (default / muted / accent / success / warning / danger), view? (a dock.view.1 map, docs/PLUGIN-VIEWS.md), actions? [#{ id, label }], on_action? |action| { ... } — runs on the card's page (host.followup / call_tool land there); return a string to show the user a toast. Re-posting the same id in the same turn updates it; update_card / remove_card target the latest card with that id. Cards outlive the plugin run; their buttons stop working when it stops. Needs a main page: call from a tool or hook, or after one has run.",
        sigs: &["host.card(#{ id?, title, text?, tone?, view?, actions?, on_action? }) -> String"],
        arity: &[1],
        callbacks: true,
        run: |h, a| h.card(object(a, 0, "card", "spec")?, a).map(Value::String),
    },
    HostFn {
        name: "update_card",
        doc: "",
        sigs: &["host.update_card(id: String, #{ title?, text?, tone?, view?, actions? })"],
        arity: &[2],
        callbacks: false,
        run: |h, a| {
            let id = text(a, 0, "update_card", "id")?;
            h.update_card(&id, object(a, 1, "update_card", "spec")?).map(|()| Value::Null)
        },
    },
    HostFn {
        name: "remove_card",
        doc: "",
        sigs: &["host.remove_card(id: String)"],
        arity: &[1],
        callbacks: false,
        run: |h, a| h.remove_card(&text(a, 0, "remove_card", "id")?).map(|()| Value::Null),
    },
    HostFn {
        name: "on",
        doc: "Observe the session, or step into the agent loop. Two observers: \"session/event\" (a short line: user\\t… / assistant\\t… / tool\\tname / reminder\\t…) and \"session/entry\" (structured: #{ kind: user|assistant|tool|reminder|notice|turn-end, identity, main, replay, … }; assistant entries carry the final text, tool_calls, model, usage #{ prompt_tokens, completion_tokens, cached_prompt_tokens, … }, cache_hit, elapsed_ms, cost_usd; tool entries carry name, arguments, args, content, is_error), both handled after emit returns, one at a time in emit order. Every other name is a control point, listed below (generated from Dock's control-point table; the same list is in cordis_inspect what: \"events\"): the callback gets the payload as a map and returns () for no opinion or one of the shapes listed (written as JSON; in Rhai a map is #{ }). Points marked （插件目录装的） are only for plugins loaded from a plugins directory (.dock/plugins/<id>/ via cordis_plugin reload or autoload). suppress drops any item / vote with that id this step, Dock's included. Hooks run inline and block the turn, bounded by max_operations. A throw (or a wrong return shape) never breaks the turn: it counts as no opinion, is shown to the user as an alert and in cordis_inspect — except in tools/pre-execute, where a broken guard makes every call that would need permission ask the user. Built-in slots outrank a script. Stop unregisters the listener.",
        sigs: &["host.on(\"session/entry\", |e| { ... })", "host.on(\"agent/step-start\", |s| { #{ context: [#{ id: \"notes\", place: \"tail\", body: \"…\", refresh: \"changed\" }] } })", "host.on(\"tools/pre-execute\", |call| { if call.name == \"bash\" { #{ deny: \"no shell here\" } } else { () } })", "host.on(\"agent/request-error\", |e| { if e.kind == \"overloaded\" { #{ switch_model: \"deepseek-v4-flash\" } } else { () } })"],
        arity: &[2],
        callbacks: true,
        run: |h, a| {
            let name = text(a, 0, "on", "name")?;
            let handler = a.callback(&a[1]).ok_or("host.on 的第 2 个参数要是函数：|payload| { ... }")?;
            h.on(&name, handler).map(|()| Value::Null)
        },
    },
];

const VIEW_DOC: &str = "Read-only view of the harness state on the page that triggered this script (in a timer or panel callback: the last session of this project the plugin dealt with, starting with the one it was loaded from), as a map; () when that page has none. Views: session (#{ identity, main, session, cwd, root, home, preset: #{ id, name }, model, window, turns }), todos (#{ items: [#{ id, content, status, priority }], total, open, settled, revision }), goal (#{ active, paused, present, completed, objective, status, requests, elapsed_ms, owner }); and the material Dock's bundled `harness` plugin (source: $DOCK_HOME/bundled/plugins/harness/source.rhai) builds the context from — preset (#{ id, name, replace_prompt, persona, collab }), instructions (#{ marker, body, layers: [#{ label, path, text }], budget_chars }), memory (#{ marker, enabled, body }), chat (#{ marker, chat, home, body, projects }), skills / workflows (#{ allowed, body, retract, markers }), roster (#{ marker, body }), team (#{ marker, body, alone }); body is () when that item does not apply. An unknown name throws and lists the views. To change state, call a tool.";

/// 给 `cordis_inspect` 的 builtins 段：一段说明一条，签名缩进列在下面（同一段说明的几行合成一条）。
pub(crate) fn describe() -> Vec<(String, &'static str, Vec<&'static str>)> {
    let mut out: Vec<(String, &'static str, Vec<&'static str>)> = Vec::new();
    for f in HOST_FNS {
        match out.last_mut() {
            Some(last) if f.doc.is_empty() => {
                last.0.push_str(&format!(" / host.{}", f.name));
                last.2.extend(f.sigs.iter().copied());
            }
            _ => out.push((format!("host.{}", f.name), f.doc, f.sigs.to_vec())),
        }
    }
    out
}

// ---- 参数 ----

/// `every` / `after`：秒数（整数或小数）+ 回调。
fn timer(h: &HostCore, a: &Args, name: &str, repeat: bool) -> Result<Value, String> {
    let seconds = a[0]
        .as_f64()
        .ok_or_else(|| wrong(name, "seconds", "数字", &a[0]))?;
    let f = a
        .callback(&a[1])
        .ok_or_else(|| format!("host.{name} 的第 2 个参数要是函数：|| {{ ... }}"))?;
    h.timer(seconds, f, repeat).map(|()| Value::Null)
}

fn wrong(f: &str, what: &str, want: &str, got: &Value) -> String {
    let kind = match got {
        Value::Null => "()",
        Value::Bool(_) => "布尔",
        Value::Number(_) => "数字",
        Value::String(_) => "字符串",
        Value::Array(_) => "数组",
        Value::Object(_) => "map",
    };
    format!("host.{f} 的 {what} 要是{want}，收到{kind}")
}

/// 第 `i` 个参数，要是字符串（原样，不去空白）。
fn text(a: &[Value], i: usize, f: &str, what: &str) -> Result<String, String> {
    match &a[i] {
        Value::String(s) => Ok(s.clone()),
        other => Err(wrong(f, what, "字符串", other)),
    }
}

/// 可省的字符串参数：没给就是 `None`。
fn optional_text(a: &[Value], i: usize, f: &str, what: &str) -> Result<Option<String>, String> {
    match a.get(i) {
        None => Ok(None),
        Some(_) => text(a, i, f, what).map(Some),
    }
}

fn object<'a>(
    a: &'a [Value],
    i: usize,
    f: &str,
    what: &str,
) -> Result<&'a JsonMap<String, Value>, String> {
    match &a[i] {
        Value::Object(m) => Ok(m),
        other => Err(wrong(f, what, "map", other)),
    }
}

/// map 里的字符串字段，去掉首尾空白；空的、不是字符串的都算没给。
pub(crate) fn trimmed(map: &JsonMap<String, Value>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `host.call_tool_result` 交回脚本的 map。`name` 是实际跑的那颗（`tools/pre-execute`
/// 改道后就是新名字）；`images` 只给张数，像素脚本用不上。
fn tool_result_json(result: &ToolResult) -> Value {
    json!({
        "name": result.name,
        "text": result.content,
        "json": serde_json::from_str::<Value>(result.content.trim()).unwrap_or(Value::Null),
        "is_error": result.is_error,
        "images": result.images.len(),
    })
}

fn err<T>(msg: impl Into<String>) -> Result<T, String> {
    Err(msg.into())
}

fn eval_err(msg: String) -> String {
    msg
}

/// Index of live [`PluginBag`] names for inspect.
#[derive(Clone, Default)]
pub struct PluginBags {
    names: Arc<Mutex<Vec<(String, String)>>>,
}

impl PluginBags {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn list(&self) -> Vec<(String, String)> {
        self.names.lock().unwrap().clone()
    }

    pub(crate) fn insert(&self, name: String, plugin_id: String) -> cordis::Disposable {
        self.names.lock().unwrap().push((name.clone(), plugin_id));
        let names = self.names.clone();
        cordis::Disposable::from_fn(move || {
            names.lock().unwrap().retain(|(n, _)| n != &name);
        })
    }
}

/// 这个服务名现在活着吗（`host.get`、`cordis_inspect` 的 waiting_for 用）。
pub fn name_live(ctx: &Context, name: &str) -> bool {
    match name {
        TOOLS => ctx.get::<Tools>(TOOLS).is_some(),
        SLASH => ctx.get::<Slash>(SLASH).is_some(),
        TUI_SLOTS => ctx.get::<TuiSlots>(TUI_SLOTS).is_some(),
        _ => ctx.get::<PluginBag>(name).is_some(),
    }
}

// ---- 实现：和语言无关，只碰 HostCore ----

impl HostCore {
    fn provide(&self, name: &str, value: &Value) -> Result<(), String> {
        if name.is_empty() {
            return err("provide needs a non-empty name");
        }
        let provided = self
            .ctx
            .provide(name, PluginBag::new(value.clone()))
            .map_err(|e| e.to_string())?;
        self.own(provided)?;
        self.note(|s| super::registry::Surface::push(&mut s.provides, name));
        if let Some(bags) = self.ctx.get::<PluginBags>(PLUGIN_BAGS) {
            self.own(bags.insert(name.to_string(), self.plugin_id.clone()))?;
        }
        Ok(())
    }

    fn get(&self, name: &str) -> Value {
        if let Some(bag) = self.ctx.get::<PluginBag>(name) {
            return bag.get();
        }
        if name_live(&self.ctx, name) {
            return Value::Bool(true);
        }
        Value::Null
    }

    fn tui_slots(&self) -> Result<Arc<TuiSlots>, String> {
        self.ctx
            .get::<TuiSlots>(TUI_SLOTS)
            .ok_or_else(|| "tui.slots is not mounted".to_string())
    }

    fn set_status(&self, spec: &JsonMap<String, Value>) -> Result<(), String> {
        let status = self.status_items()?;
        let session = match trimmed(spec, "scope").as_deref() {
            None => self.current_session(),
            Some("all") => None,
            Some(other) => {
                return err(format!(
                    "set_status scope can only be \"all\" (or left out), got {other:?}"
                ))
            }
        };
        let id = trimmed(spec, "id").ok_or("set_status needs id")?;
        let text = trimmed(spec, "text").ok_or("set_status needs text")?;
        self.note(|s| super::registry::Surface::push(&mut s.statuses, &id));
        let item = StatusItem {
            tone: dock_base::view::Tone::from_name(&trimmed(spec, "tone").unwrap_or_default()),
            tooltip: trimmed(spec, "tooltip"),
            surface: trimmed(spec, "surface"),
            ..StatusItem::new(id.clone(), text)
        };
        let owned = self.statuses.lock().unwrap().get(&id).copied();
        if let Some(token) = owned {
            if status.update_in(session.as_deref(), token, item.clone()) {
                return Ok(());
            }
        }
        // 第一次（或自己那项被清掉了）：登记一项，随包卸下注销。
        let (token, d) = status
            .register_in(session.as_deref(), item)
            .map_err(|e| format!("{e}（别的插件占用了这个 id？换个带包名前缀的 id）"))?;
        self.statuses.lock().unwrap().insert(id, token);
        self.own(d)
    }

    /// 在某个会话的回合里只去掉那个会话看到的那份（[`StatusItems::clear_in`]），别处去掉整项。
    fn clear_status(&self, id: &str) -> Result<(), String> {
        if let Some(session) = self.current_session() {
            let token = self.statuses.lock().unwrap().get(id).copied();
            if let Some(token) = token {
                self.status_items()?.clear_in(&session, token, id);
            }
            return Ok(());
        }
        let token = self.statuses.lock().unwrap().remove(id);
        if let Some(token) = token {
            self.status_items()?.remove(token, id);
        }
        Ok(())
    }

    fn app_emit(&self, name: &str, data: Value) -> Result<(), String> {
        let slots = self.app_slots()?;
        let id = &self.plugin_id;
        if slots.app(id).is_none() {
            return err("先 host.register_app，再往网页推");
        }
        if data.to_string().len() > dock_spine::host::apps::MAX_EVENT_BYTES {
            return err(format!(
                "推给网页的一条最多 {} KB：推个信号，让网页自己 dock.app.call 来取",
                dock_spine::host::apps::MAX_EVENT_BYTES / 1024
            ));
        }
        slots.emit_app(id, name, data);
        Ok(())
    }

    /// `host.open_app()`：请桌面端打开它，在正看着这个会话的窗口里。
    fn open_app(&self) -> Result<(), String> {
        let slots = self.app_slots()?;
        let id = &self.plugin_id;
        if slots.app(id).is_none() {
            return err("先 host.register_app，再打开");
        }
        let page = main_exec_page().or_else(|| self.page_behind());
        slots.open_app(id, page);
        Ok(())
    }

    pub(crate) fn app_slots(&self) -> Result<Arc<TuiSlots>, String> {
        self.ctx
            .get::<TuiSlots>(TUI_SLOTS)
            .ok_or_else(|| "tui.slots is not mounted; inject [\"tui.slots\"]".to_string())
    }

    /// `host.view(name)`：harness 状态的只读投影（docs/HARNESS-POLICY.md 第 4 节），按
    /// 这段代码替哪一页跑取那一页的；这一页没有就是 `null`。没有这份视图直接报错，
    /// 并列出有哪些——写错名字不该悄悄变成「没有」。
    fn view(&self, name: &str) -> Result<Value, String> {
        let views = self
            .ctx
            .get::<dock_spine::host::views::Views>(dock_spine::names::VIEWS)
            .ok_or("views is not mounted")?;
        if !views.has(name) {
            return err(format!(
                "没有视图 {name:?}；有：{}",
                views.names().join("、")
            ));
        }
        Ok(self
            .page_to_read()
            .and_then(|page| views.read(name, &page))
            .unwrap_or(Value::Null))
    }

    /// `host.history(filter)`：这一页**模型看得到的**历史（压缩、撤回之后就是新的那份），
    /// 每条一个 map，形状同 `session/entry`。`filter`：`kind`（字符串或数组）、`prefix`
    /// （`text` 以它开头）、`last`（只要过滤后的最后几条）。页的认法同 `host.view`。
    fn history(&self, filter: &JsonMap<String, Value>) -> Result<Vec<Value>, String> {
        let kinds = match filter.get("kind") {
            None => Vec::new(),
            Some(Value::String(one)) => vec![one.clone()],
            Some(Value::Array(values)) => {
                let mut kinds = Vec::with_capacity(values.len());
                for value in values {
                    let Value::String(kind) = value else {
                        return err("history 的 kind 数组只能包含字符串");
                    };
                    kinds.push(kind.clone());
                }
                if kinds.is_empty() {
                    return err("history 的 kind 不能为空");
                }
                kinds
            }
            Some(_) => return err("history 的 kind 必须是字符串或字符串数组"),
        };
        for kind in &kinds {
            if !matches!(kind.as_str(), "user" | "assistant" | "tool" | "reminder") {
                return err(format!(
                    "history 的 kind 只能是 user / assistant / tool / reminder，收到 {kind:?}"
                ));
            }
        }
        let prefix = match filter.get("prefix") {
            None => None,
            Some(Value::String(p)) => Some(p.clone()),
            Some(_) => return err("history 的 prefix 必须是字符串"),
        };
        let last = match filter.get("last") {
            None => None,
            Some(value) => match value.as_i64().and_then(|n| usize::try_from(n).ok()) {
                Some(n) => Some(n),
                None => return err("history 的 last 必须是非负整数"),
            },
        };
        let Some(sessions) = self.page_to_read().and_then(|page| {
            page.get::<dock_spine::session::log::Sessions>(dock_spine::names::SESSIONS)
        }) else {
            return Ok(Vec::new());
        };
        // 只要提醒：不拷整份历史，只拷命中的那几条。
        let entries: Vec<Value> = if kinds.len() == 1 && kinds[0] == "reminder" {
            sessions
                .model_reminders(|t| prefix.as_deref().is_none_or(|p| t.starts_with(p)))
                .into_iter()
                .map(|text| json!({ "kind": "reminder", "text": text }))
                .collect()
        } else {
            sessions
                .model_history()
                .iter()
                .filter_map(history_json)
                .filter(|e| {
                    kinds.is_empty()
                        || e["kind"]
                            .as_str()
                            .is_some_and(|k| kinds.iter().any(|w| w == k))
                })
                .filter(|e| {
                    prefix
                        .as_deref()
                        .is_none_or(|p| e["text"].as_str().is_some_and(|t| t.starts_with(p)))
                })
                .collect()
        };
        let skip = last.map_or(0, |n| entries.len().saturating_sub(n));
        Ok(entries.into_iter().skip(skip).collect())
    }
    pub(crate) fn plugin_settings(&self) -> Result<Arc<PluginSettings>, String> {
        self.ctx
            .get::<PluginSettings>(PLUGIN_SETTINGS)
            .ok_or_else(|| eval_err("plugin.settings is not mounted".into()))
    }

    pub(crate) fn status_items(&self) -> Result<Arc<StatusItems>, String> {
        self.ctx
            .get::<StatusItems>(STATUS_ITEMS)
            .ok_or_else(|| eval_err("status.items is not mounted".into()))
    }

    /// 这段代码**此刻**在替哪个会话跑（子代理算它所属的主会话）。和 [`Self::anchor_ctx`] 不同，
    /// 不用「最近一次」兜底：启动时、定时器、面板按钮里回 `None`。
    pub(crate) fn current_session(&self) -> Option<String> {
        use dock_spine::session::log::Sessions;
        let running = dock_spine::tools::registry::exec_ctx();
        let identity = match running
            .as_ref()
            .and_then(|c| c.get::<Sessions>(dock_spine::names::SESSIONS))
        {
            Some(s) => s.identity().to_string(),
            None => entry_identity()?,
        };
        let root = main_identity(&self.ctx, &identity)?;
        // 正在跑的就是主会话页：不用回头找。
        let page = running
            .filter(|_| root == identity)
            .or_else(|| self.page_by(&root))?;
        let id = page
            .get::<Sessions>(dock_spine::names::SESSIONS)?
            .live_session_id();
        (!id.is_empty()).then_some(id)
    }

    /// `host.view` / `host.history` 读哪一页：发起调用的那一页；在处理 `session/entry` 就是
    /// 那一条的页；定时器、面板按钮里是最近打过交道的那一页（[`LastPage`]）；都不是就是插件挂着的
    /// 那一页。`None` = 那一条是子代理的，它没有自己的页。
    pub(crate) fn page_to_read(&self) -> Option<Context> {
        dock_spine::tools::registry::exec_ctx().or_else(|| match entry_identity() {
            Some(id) => find_page(&self.ctx, &id),
            None => Some(idle_page().unwrap_or_else(|| self.ctx.clone())),
        })
    }

    pub(crate) fn run_tool(&self, name: &str, args: &Value) -> Result<ToolResult, String> {
        let tools = self
            .ctx
            .get::<Tools>(TOOLS)
            .ok_or_else(|| eval_err("tools is not mounted".into()))?;
        let arguments = match args {
            Value::String(s) => s.clone(),
            v => v.to_string(),
        };
        let call = ToolCall {
            id: dock_spine::tools::registry::script_call_id(&self.plugin_id),
            name: name.to_string(),
            arguments,
        };
        let page = page_in_charge(&self.ctx);
        let what = format!("工具 {}", call.name);
        wait::block(&page, &what, None, tools.execute_on(&page, call))
    }

    /// 送进那一页的信箱（和后台任务跑完通知同一个信箱）：那一页在跑就在下一步带上，
    /// 闲着的主会话页就叫醒它开一轮。一页 5 秒内最多叫醒一次，多出来的排着等下一轮——
    /// 一颗写坏的插件不能把一个会话叫成连轴转。用户点的按钮不受这个限制（[`CLICKED`]）：
    /// 人点了「让 AI 改」，不能因为插件刚说过话就没动静。
    pub(crate) fn deliver_followup(
        &self,
        identity: Option<String>,
        text: String,
    ) -> Result<String, String> {
        const WAKE_GAP: std::time::Duration = std::time::Duration::from_secs(5);
        const MAX_CHARS: usize = 16_000;
        let text = text.trim();
        if text.is_empty() {
            return err("host.followup needs non-empty text".to_string());
        }
        if text.chars().count() > MAX_CHARS {
            return err(format!("host.followup text is over {MAX_CHARS} characters"));
        }
        let subs = self
            .ctx
            .get::<dock_spine::tools::task::Subagents>(dock_spine::names::SUBAGENTS)
            .ok_or_else(|| {
                eval_err("subagents is not mounted; host.followup has no mailbox".into())
            })?;
        let anchor = self.anchor_page();
        // 指定了 identity 也只能落在 `anchor` 那棵会话树里（这一页和它的子代理）：插件是
        // 进程级装的，钩子载荷里带着各页的 identity，不收住的话一张卡片 / 一个定时器就能
        // 往同一进程里别的会话塞话并叫醒它；拼错、过期的 id 也会一直留在信箱里。
        let page = match identity
            .map(|i| i.trim().to_string())
            .filter(|i| !i.is_empty())
        {
            None => anchor.ok_or_else(|| {
                eval_err(
                    "host.followup: no page to send to — call it from a tool, hook or card \
                     action, or from a timer after one of those has run on a page"
                        .into(),
                )
            })?,
            Some(target) => {
                let parent = |id: &str| subs.snapshot(id).map(|s| s.parent);
                let same_tree = anchor.as_deref().is_some_and(|a| {
                    a == target || {
                        let root = session_root(a, parent);
                        root.is_some() && root == session_root(&target, parent)
                    }
                });
                if !same_tree {
                    return err(format!(
                        "host.followup can only reach the session tree it is running for ({}): \
                         that page and its subagents. {target:?} is not in it",
                        anchor.as_deref().unwrap_or("no page")
                    ));
                }
                target
            }
        };
        let wakes = dock_base::types::is_main_identity(&page) && {
            let mut last = self.last_wake.lock().unwrap();
            let now = std::time::Instant::now();
            let clicked = CLICKED.with(|c| c.borrow().is_some());
            match last.get(&page) {
                Some(at) if !clicked && now.duration_since(*at) < WAKE_GAP => false,
                _ => {
                    last.insert(page.clone(), now);
                    true
                }
            }
        };
        subs.notify_from_plugin(&page, &self.plugin_id, text.to_string(), wakes);
        Ok(if wakes { "woke" } else { "queued" }.to_string())
    }

    /// 这段插件代码正在替哪一页跑（同 [`Self::anchor_page`]），回那一页的 ctx；都没有就是根页。
    pub(crate) fn anchor_ctx(&self) -> Context {
        if let Some(ctx) = dock_spine::tools::registry::exec_ctx() {
            return ctx;
        }
        if let Some(page) = entry_identity().and_then(|id| find_page(&self.ctx, &id)) {
            return page;
        }
        self.page_behind().unwrap_or_else(|| self.ctx.clone())
    }

    /// 不在任何会话里跑的代码（定时器、面板）算在哪一页头上：这次回调带着的那一页
    /// （[`IDLE_PAGE`]），没带就是最近打过交道的。
    pub(crate) fn page_behind(&self) -> Option<Context> {
        idle_page().or_else(|| self.last_page.get())
    }

    pub(crate) fn page_by(&self, target: &str) -> Option<Context> {
        find_page(&self.ctx, target)
    }

    pub(crate) fn goal_page(&self, target: Option<&str>) -> Result<Context, String> {
        match target {
            None => Ok(self.anchor_ctx()),
            Some(t) => self
                .page_by(t)
                .ok_or_else(|| eval_err(format!("no open session or page {t:?}"))),
        }
    }

    pub(crate) fn claim_goal(&self, target: Option<&str>) -> Result<(), String> {
        let page = self.goal_page(target)?;
        let goal = page
            .get::<dock_spine::tools::goal::Goal>(dock_spine::names::GOAL)
            .ok_or_else(|| eval_err("that page has no goal service".into()))?;
        let owner = self.plugin_id.clone();
        let fresh = goal.external_owner().as_deref() != Some(owner.as_str());
        goal.claim_external(&owner)
            .map_err(|e| eval_err(format!("host.goal_claim: {e}")))?;
        if fresh {
            // 插件停了就放掉：不然内部 /goal 在这一页上永远起不来。
            self.own(cordis::Disposable::from_fn(move || {
                if let Some(goal) =
                    page.get::<dock_spine::tools::goal::Goal>(dock_spine::names::GOAL)
                {
                    goal.release_external(&owner);
                }
            }))?;
        }
        Ok(())
    }

    pub(crate) fn release_goal(&self, target: Option<&str>) -> Result<bool, String> {
        let page = self.goal_page(target)?;
        Ok(page
            .get::<dock_spine::tools::goal::Goal>(dock_spine::names::GOAL)
            .is_some_and(|g| g.release_external(&self.plugin_id)))
    }

    /// 这段插件代码正在替哪一页跑：发起调用的那一页（工具、钩子、卡片按钮）；正在处理的
    /// 那条 `session/entry` 的页；都不是（定时器）就是最近一次跑过钩子的那一页。
    pub(crate) fn anchor_page(&self) -> Option<String> {
        let (id, _) = control::exec_identity();
        if !id.is_empty() {
            return Some(id);
        }
        if let Some(id) = entry_identity() {
            return Some(id);
        }
        self.page_behind()
            .and_then(|c| c.get::<dock_spine::session::log::Sessions>(dock_spine::names::SESSIONS))
            .map(|s| s.identity().to_string())
    }

    /// 用**这一页**的模型问一句（同侧记结论那条路：隔离出一份不落日志的会话）。
    /// 不带工具；阻塞调用方，等多久见 [`wait::block`]。
    pub(crate) fn ask_model(
        &self,
        system: Option<String>,
        prompt: String,
        timeout: std::time::Duration,
    ) -> Result<String, String> {
        const MAX_PROMPT: usize = 256 * 1024;
        if prompt.trim().is_empty() {
            return err("host.llm needs a non-empty prompt".to_string());
        }
        if prompt.len() + system.as_deref().map_or(0, str::len) > MAX_PROMPT {
            return err("host.llm prompt is over 256KiB".to_string());
        }
        let llm = self
            .ctx
            .get::<dock_spine::llm::sampler::Llm>(dock_spine::names::LLM)
            .ok_or_else(|| eval_err("llm is not mounted".into()))?;
        let page = page_in_charge(&self.ctx);
        let iso = page.isolate(dock_spine::names::SESSIONS);
        let request = dock_base::types::PromptRequest {
            system: system.unwrap_or_else(|| "You are a precise assistant. Answer briefly.".into()),
            history: vec![LogEvent::User(prompt.into())],
            tools: Vec::new(),
        };
        let output = wait::block(
            &page,
            "host.llm",
            Some(timeout),
            llm.stream_observed(&iso, request, |_| {}),
        )
        .map_err(eval_err)?;
        if let Some(error) = output.error {
            return err(format!("host.llm: {error}"));
        }
        Ok(output.text.trim().to_string())
    }

    pub(crate) fn with_store<R>(
        &self,
        f: impl FnOnce(&mut serde_json::Map<String, Value>) -> R,
    ) -> R {
        let mut guard = self.store.lock().unwrap();
        let map = guard.get_or_insert_with(|| {
            self.store_path
                .as_ref()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default()
        });
        f(map)
    }

    /// 改完整份写回（先写临时文件再改名，写一半崩了也不留半截 JSON）。超过 1MiB 拒绝，
    /// 内存里的也不改。
    pub(crate) fn write_store(
        &self,
        change: impl FnOnce(&mut serde_json::Map<String, Value>),
    ) -> Result<(), String> {
        const MAX_STATE: usize = 1024 * 1024;
        self.with_store(|map| {
            let mut next = map.clone();
            change(&mut next);
            let text = serde_json::to_string(&next).map_err(|e| eval_err(e.to_string()))?;
            if text.len() > MAX_STATE {
                return err("plugin state is over 1MiB; store less (or write a file)".to_string());
            }
            let kept = self.trial.is_none();
            if let Some(path) = self.store_path.as_ref().filter(|_| kept) {
                write_atomic(path, &text).map_err(eval_err)?;
            }
            *map = next;
            Ok(())
        })
    }

    /// 记一笔「这次运行登记了什么」。
    pub(crate) fn note(&self, f: impl FnOnce(&mut super::registry::Surface)) {
        f(&mut self.surface.lock().unwrap());
    }

    pub(crate) fn own(&self, d: cordis::Disposable) -> Result<(), String> {
        let fallback = d.clone();
        match self.ctx.effect("host.register", move |scope| {
            scope.own(d);
            Ok(())
        }) {
            Ok(_) => Ok(()),
            Err(e) => {
                self.disposers.lock().unwrap().push(fallback);
                Err(eval_err(e.to_string()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANUAL: &[&str] = &[
        include_str!("../../../dock-spine/src/tools/skills/builtin/dock-harness/references/plugins/host-api.md"),
        include_str!("../../../dock-spine/src/tools/skills/builtin/dock-harness/references/plugins/ui.md"),
        include_str!("../../../dock-spine/src/tools/skills/builtin/dock-harness/references/plugins/app.md"),
        include_str!("../../../dock-spine/src/tools/skills/builtin/dock-harness/references/plugins/agents.md"),
        include_str!("../../../dock-spine/src/tools/skills/builtin/dock-harness/references/plugins/http.md"),
    ];

    /// 表里加了函数，写插件的手册里得有它（`host.<name>`），`cordis_inspect builtins` 里也得有
    /// 它的说明和签名：两边都从这张表看得出来，漏了就挡住。
    #[test]
    fn every_table_function_is_in_the_manual_and_in_builtins() {
        let manual = MANUAL.concat();
        let builtins = super::super::builtins_lines().join("\n");
        for f in HOST_FNS {
            let call = format!("host.{}", f.name);
            assert!(manual.contains(&call), "手册里没写 {call}");
            assert!(builtins.contains(&call), "builtins 里没有 {call}");
            assert!(!f.arity.is_empty(), "{call} 没写收几个参数");
            assert!(!f.sigs.is_empty(), "{call} 没写签名");
        }
        assert!(
            !HOST_FNS[0].doc.is_empty(),
            "第一行要有说明（空说明 = 和上一行同一段）"
        );
    }

    /// 同名只能有一行（重载写在 `arity` 里），不然 Rhai 那边登记两遍、后一行盖住前一行。
    #[test]
    fn names_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for f in HOST_FNS {
            assert!(seen.insert(f.name), "host.{} 出现了两次", f.name);
        }
    }
}
