//! 每个控制点一份 `impl ControlPoint`。

use dock_base::llm_error::LlmFailureKind;
use dock_base::types::{
    is_main_identity, CompactPost, CompactPre, ContextItem, LlmOutput, LlmRequest, ModelSwitch,
    PermissionAsk, PreExecute, PreStep, RequestError, Sampling, SessionStart, StepEnd, StepKind,
    StepStart, ToolResult, TurnEnd, ORDER_STEP_END_DYNAMIC, ORDER_STEP_START_DYNAMIC,
    ORDER_TURN_END_DYNAMIC,
};
use serde_json::{json, Value};

use super::effects;
use super::{ControlPoint, PointDoc, Who};
use crate::runner::is_bundled_id;
use dock_spine::names::{
    COMPACT_POST, COMPACT_PRE, LLM_REQUEST, LLM_STREAM, MODEL_SWITCH, PERMISSION_REQUEST, PRE_STEP,
    PROMPT_ASSEMBLE, REQUEST_ERROR, SESSION_SPAWN, SESSION_START, STEP_END, STEP_START,
    TOOLS_EXECUTE, TOOLS_PRE_EXECUTE, TURN_END,
};
use dock_spine::prompt::assemble::{PromptAssembly, PromptWriter, ORDER_HOOKS};
use dock_spine::session::lineage::Seed;
use dock_spine::session::spawn_plan::SpawnPlan;
use dock_spine::tools::registry::Tools;

/// 正在跑的这一轮是哪一页：`(identity, main)`。不在任何一轮里是 `("", false)`。
pub(crate) fn exec_identity() -> (String, bool) {
    dock_spine::tools::registry::exec_ctx()
        .and_then(|c| c.get::<dock_spine::session::log::Sessions>(dock_spine::names::SESSIONS))
        .map(|s| (s.identity().to_string(), s.is_main()))
        .unwrap_or_default()
}

/// 解不开的 JSON 文本给 null。
fn parsed(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or(Value::Null)
}

/// 效果里的 `title`：给这段会话起标题。不是字符串记一笔；别人先定了不算数。
fn title_of(effect: &Value, who: &Who, set: impl FnOnce(&str) -> bool) {
    match effect.get("title") {
        None | Some(Value::Null) => {}
        Some(Value::String(t)) => {
            if !t.trim().is_empty() && !set(t) {
                who.note("标题已经被别的插件定了，这个不算数");
            }
        }
        Some(_) => who.note("title 要是字符串"),
    }
}

/// 插件自己那一条上下文 / 那一票的默认 id。
fn plugin_item_id(who: &Who) -> String {
    format!("plugin:{}", who.plugin_id())
}

/// `system-prompt/assemble` 上谁说了算看写者，不看挂载 / 重载先后：别的插件盖得住 Dock
/// 自带的，同类按插件 id。
fn writer(who: &Who) -> PromptWriter {
    (is_bundled_id(who.plugin_id()), who.plugin_id().to_string())
}

impl ControlPoint for PreStep {
    const NAME: &'static str = PRE_STEP;
    const DISK_ONLY: bool = true;
    const EXPECTS: &'static str = "要回 { deny }、{ context }、{ title } 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "用户的消息进来、这一轮第一次采样之前",
            payload: "user, identity, main",
            returns: "`{ deny: \"理由\" }`（或只回理由字符串）拒掉这一轮；`{ context: [条目] }` 随这条消息送进去（条目同 agent/step-start；拒掉的一轮、直接跑工具的命令不落）；`{ title: \"…\" }` 给这段会话起标题（同改名：同一个钩子上先定的算数，后跑的钩子盖掉先跑的）",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({ "user": self.user, "identity": self.identity, "main": self.is_main_session() })
    }

    fn apply(&mut self, effect: &Value, who: &Who) -> Result<(), ()> {
        title_of(effect, who, |t| self.set_title(t));
        if let Some(reason) = effects::deny(effect) {
            self.deny(reason);
            return Ok(());
        }
        if effect.get("context").is_none() {
            return if effect.get("title").is_some() {
                Ok(())
            } else {
                Err(())
            };
        }
        let id = plugin_item_id(who);
        for item in effects::context_items(effect, &id, ORDER_STEP_START_DYNAMIC, who) {
            self.put(item);
        }
        Ok(())
    }
}

impl ControlPoint for PromptAssembly {
    const NAME: &'static str = PROMPT_ASSEMBLE;
    const DISK_ONLY: bool = true;
    const EXPECTS: &'static str = "要回字符串、效果 map 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "拼系统提示时（每次采样前，结果按内容缓存）",
            payload: "tools",
            returns: "字符串 = 加一段；`{ sections: [{ id, order, body }], base: 正文, replace: 正文 | { id, body }, suppress: [id] }`（Dock 的段：base、persona、collab，外加 hook:<插件 id>）",
        }
    }

    fn payload(&self, who: &Who) -> Value {
        // 排好序、去重：自己拼工具说明的插件，拼出来的段每次都一字不差。
        let mut names: Vec<String> = who
            .ctx()
            .get::<Tools>(dock_spine::names::TOOLS)
            .map(|t| t.specs().into_iter().map(|s| s.name).collect())
            .unwrap_or_default();
        names.sort();
        names.dedup();
        json!({ "tools": names })
    }

    fn apply(&mut self, effect: &Value, who: &Who) -> Result<(), ()> {
        let section_id = format!("hook:{}", who.plugin_id());
        let by = writer(who);
        if effect.is_string() {
            if let Some(text) = effects::text(effect) {
                self.section_by(by, ORDER_HOOKS, &section_id, text);
            }
            return Ok(());
        }
        if !effect.is_object() {
            return Err(());
        }
        if let Some(base) = effect.get("base").and_then(Value::as_str) {
            self.set_base_by(by.clone(), base);
        }
        // `replace` 整份替换头部，同一个插件先给 `base` 再给 `replace`，替换的那份算数。
        match effect.get("replace") {
            Some(Value::String(_)) => {
                if let Some(body) = effects::text(&effect["replace"]) {
                    self.replace_base_by(by.clone(), "base", body);
                }
            }
            Some(m @ Value::Object(_)) => {
                if let Some(body) = m.get("body").and_then(Value::as_str) {
                    let id = effects::trimmed(m, "id").unwrap_or_else(|| "base".into());
                    self.replace_base_by(by.clone(), &id, body);
                }
            }
            _ => {}
        }
        if let Some(sections) = effect.get("sections").and_then(Value::as_array) {
            for section in sections {
                if !section.is_object() {
                    who.note("sections 的每一段要是 map");
                    continue;
                }
                let Some(body) = effects::body(section, "body") else {
                    who.note("sections：缺 body");
                    continue;
                };
                let id = effects::trimmed(section, "id").unwrap_or_else(|| section_id.clone());
                let order = effects::int(section, "order").unwrap_or(ORDER_HOOKS);
                self.section_by(by.clone(), order, &id, body);
            }
        }
        for pattern in effects::suppress(effect) {
            self.suppress(pattern);
        }
        Ok(())
    }
}

impl ControlPoint for SessionStart {
    const NAME: &'static str = SESSION_START;
    const DISK_ONLY: bool = false;
    const EXPECTS: &'static str = "要回字符串、{ context, title, env } 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "一段会话第一次采样之前，只发一次（新开、恢复、清空之后、分出来；在这一步的 agent/step-start 之前）",
            payload: "source: startup | resume | clear | fork, identity, main, session_id, preset, cwd",
            returns: "字符串 = 插一条 <system-reminder>；`{ context: [条目], title: \"…\", env: { 名字: 值 } }`：条目同 agent/step-start；title 给这段会话起标题（同改名：同一个钩子上先定的算数，后跑的钩子盖掉先跑的）；env 是这段会话里之后每条命令都带上的环境变量（只认插件目录装的插件；清空、恢复后重来）",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({
            "source": self.source.as_str(),
            "identity": self.identity,
            "main": self.is_main_session(),
            "session_id": self.session_id,
            "preset": self.preset,
            "cwd": self.cwd,
        })
    }

    fn apply(&mut self, effect: &Value, who: &Who) -> Result<(), ()> {
        let id = plugin_item_id(who);
        if effect.is_string() {
            if let Some(body) = effects::text(effect) {
                self.put(ContextItem::tail(id, ORDER_STEP_START_DYNAMIC, body));
            }
            return Ok(());
        }
        if !effect.is_object()
            || ["context", "title", "env"]
                .iter()
                .all(|k| effect.get(k).is_none())
        {
            return Err(());
        }
        for item in effects::context_items(effect, &id, ORDER_STEP_START_DYNAMIC, who) {
            self.put(item);
        }
        title_of(effect, who, |t| self.set_title(t));
        match effect.get("env") {
            None | Some(Value::Null) => {}
            Some(Value::Object(vars)) if who.trusted() => {
                for (name, value) in vars {
                    let value = match value {
                        Value::String(v) => v.clone(),
                        Value::Number(n) => n.to_string(),
                        Value::Bool(b) => b.to_string(),
                        _ => {
                            who.note(&format!("env.{name} 要是字符串"));
                            continue;
                        }
                    };
                    if let Err(e) = self.set_env(name, &value) {
                        who.note(&e);
                    }
                }
            }
            Some(Value::Object(_)) => {
                who.note("env 只认插件目录装的插件，这次不算数");
            }
            Some(_) => who.note("env 要是 { 名字: 值 }"),
        }
        Ok(())
    }
}

/// `(模型, 强度, 预设)` 给脚本看的样子。
fn sampling_json((model, effort, preset): &Sampling) -> Value {
    json!({ "model": model, "effort": effort, "preset": preset })
}

impl ControlPoint for ModelSwitch {
    const NAME: &'static str = MODEL_SWITCH;
    const DISK_ONLY: bool = false;
    const EXPECTS: &'static str = "要回字符串、{ context } 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "这一页换了模型、推理强度或预设：下一次采样前发现，问一次（在这一步的 agent/step-start 之前；llm/request 临时换的不算）",
            payload: "identity, main, from: { model, effort, preset }, to: { model, effort, preset }",
            returns: "字符串 = 插一条 <system-reminder>（告诉新模型些什么）；`{ context: [条目] }`（条目同 agent/step-start）",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({
            "identity": self.identity,
            "main": self.is_main_session(),
            "from": sampling_json(&self.from),
            "to": sampling_json(&self.to),
        })
    }

    fn apply(&mut self, effect: &Value, who: &Who) -> Result<(), ()> {
        let id = plugin_item_id(who);
        if effect.is_string() {
            if let Some(body) = effects::text(effect) {
                self.put(ContextItem::tail(id, ORDER_STEP_START_DYNAMIC, body));
            }
            return Ok(());
        }
        if effect.get("context").is_none() {
            return Err(());
        }
        for item in effects::context_items(effect, &id, ORDER_STEP_START_DYNAMIC, who) {
            self.put(item);
        }
        Ok(())
    }
}

impl ControlPoint for StepStart {
    const NAME: &'static str = STEP_START;
    const DISK_ONLY: bool = false;
    const EXPECTS: &'static str = "要回字符串、效果 map 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "回合里每次采样之前",
            payload: "step, identity, main",
            returns: "字符串 = 这次采样前插一条 <system-reminder>；`{ context: [{ id, place: preamble | tail, order, body, refresh: every | changed | replace | once, marker }], suppress: [id 或 前缀*] }`",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({ "step": self.step as i64, "identity": self.identity, "main": self.is_main_session() })
    }

    fn apply(&mut self, effect: &Value, who: &Who) -> Result<(), ()> {
        let id = plugin_item_id(who);
        if effect.is_string() {
            if let Some(body) = effects::text(effect) {
                self.put(ContextItem::tail(id, ORDER_STEP_START_DYNAMIC, body));
            }
            return Ok(());
        }
        if !effect.is_object() {
            return Err(());
        }
        for item in effects::context_items(effect, &id, ORDER_STEP_START_DYNAMIC, who) {
            self.put(item);
        }
        for pattern in effects::suppress(effect) {
            self.suppress(pattern);
        }
        Ok(())
    }
}

impl ControlPoint for LlmRequest {
    const NAME: &'static str = LLM_REQUEST;
    const DISK_ONLY: bool = true;
    const EXPECTS: &'static str = "要回 { model, effort, max_output_tokens } 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "agent 循环里每次采样之前（agent/step-start 之后、请求发出之前；出错恢复的重发、收尾记账那一步也算）",
            payload: "step, identity, main, model, effort（不改会用的）, tools（这一次的工具名）, used_tokens, window, has_images, recovering（在出错恢复里重发）",
            returns: "`{ model, effort, max_output_tokens }` 只改这一次采样，每一项先定的算数。model 要是模型目录里有的，没有就不算数；recovering 时换模型不算数（备用模型优先）。工具表改不了（冻结的，按步改会打掉前缀缓存）",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({
            "step": self.step as i64,
            "identity": self.identity,
            "main": self.is_main_session(),
            "model": self.model,
            "effort": self.effort,
            "tools": self.tools,
            "used_tokens": self.used_tokens as i64,
            "window": self.window as i64,
            "has_images": self.has_images,
            "recovering": self.recovering,
        })
    }

    fn apply(&mut self, effect: &Value, who: &Who) -> Result<(), ()> {
        if !effect.is_object() {
            return Err(());
        }
        let model = effects::trimmed(effect, "model");
        let effort = effects::trimmed(effect, "effort");
        let tokens = effect.get("max_output_tokens");
        if model.is_none() && effort.is_none() && tokens.is_none() {
            return Err(());
        }
        if let Some(model) = model {
            if dock_base::config::lookup_model(&model).is_none() {
                who.note(&format!("模型目录里没有 {model}，这一次照原样"));
            } else if !self.set_model(model) {
                who.note("出错恢复里重发，换模型不算数（备用模型优先）");
            }
        }
        if let Some(effort) = effort {
            self.set_effort(effort);
        }
        if let Some(tokens) = tokens {
            match tokens.as_u64().and_then(|n| u32::try_from(n).ok()) {
                Some(n) if n > 0 => self.set_max_output_tokens(n),
                _ => who.note("max_output_tokens 要是正整数"),
            }
        }
        Ok(())
    }
}

impl ControlPoint for LlmOutput {
    const NAME: &'static str = LLM_STREAM;
    const DISK_ONLY: bool = true;
    const EXPECTS: &'static str = "要回字符串或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "agent 循环里一次采样的输出收齐之后（压缩摘要、智能授权、记忆整理、host.llm 这些旁路采样不经过这里）",
            payload: "text, tool_calls（工具名）, identity, main",
            returns: "字符串 = 换掉这次回答的正文",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        let calls: Vec<&str> = self.tool_calls.iter().map(|c| c.name.as_str()).collect();
        let (identity, main) = exec_identity();
        json!({ "text": self.text, "tool_calls": calls, "identity": identity, "main": main })
    }

    fn apply(&mut self, effect: &Value, _who: &Who) -> Result<(), ()> {
        self.text = effect.as_str().ok_or(())?.to_string();
        Ok(())
    }
}

fn failure_kind(kind: LlmFailureKind) -> &'static str {
    match kind {
        LlmFailureKind::RateLimit { .. } => "rate_limit",
        LlmFailureKind::QuotaExceeded => "quota_exceeded",
        LlmFailureKind::ContextWindowExceeded => "context_window",
        LlmFailureKind::PayloadTooLarge => "payload_too_large",
        LlmFailureKind::Auth => "auth",
        LlmFailureKind::UnsupportedCapability => "unsupported",
        LlmFailureKind::ServerOverloaded => "overloaded",
        LlmFailureKind::Timeout => "timeout",
        LlmFailureKind::Transport => "transport",
        LlmFailureKind::EmptyResponse => "empty_response",
        LlmFailureKind::CircuitOpen => "circuit_open",
        LlmFailureKind::InvalidRequest => "invalid_request",
    }
}

impl ControlPoint for RequestError {
    const NAME: &'static str = REQUEST_ERROR;
    const DISK_ONLY: bool = true;
    const EXPECTS: &'static str =
        "要回 \"retry\" / \"compact\" / \"strip_images\"、{ switch_model: 模型 id } 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "一次采样失败、还没出正文时（一轮最多自动恢复 4 次；前面的插件已经定了办法就不再叫后面的）",
            payload: "kind: rate_limit | quota_exceeded | context_window | payload_too_large | auth | unsupported | overloaded | timeout | transport | empty_response | circuit_open | invalid_request, retry_after_ms, error, model, primary_model, tried_models, has_images, attempt, identity, main",
            returns: "`\"retry\"` 原样重发、`\"compact\"` 压缩后重发、`\"strip_images\"` 去掉图片重发、`{ switch_model: \"模型 id\" }` 换模型重发；插件先于 Dock 自带的恢复（轮换订阅账号、备用模型、上下文超了先压缩、413 去图）表态，回 () 才轮到自带的；先定的算数",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({
            "kind": failure_kind(self.kind),
            "retry_after_ms": self.kind.retry_after().map(|d| d.as_millis() as i64),
            "error": self.error,
            "model": self.model,
            "primary_model": if self.primary_model.is_empty() { &self.model } else { &self.primary_model },
            "tried_models": self.tried_models,
            "has_images": self.has_images,
            "attempt": self.recovery_attempt as i64,
            "identity": self.identity,
            "main": is_main_identity(&self.identity),
        })
    }

    fn skip(&self) -> bool {
        // 先定的算数：别的插件已经管了，这个脚本说什么都不会生效，就不打扰它。
        self.is_handled()
    }

    fn apply(&mut self, effect: &Value, _who: &Who) -> Result<(), ()> {
        match effect {
            Value::String(action) => match action.trim() {
                "retry" => self.retry(),
                "compact" => self.compact_and_retry(),
                "strip_images" => self.strip_images_and_retry(),
                _ => return Err(()),
            },
            Value::Object(_) => {
                let model = effects::trimmed(effect, "switch_model").ok_or(())?;
                self.switch_model(model);
            }
            _ => return Err(()),
        }
        Ok(())
    }
}

impl ControlPoint for PreExecute {
    const NAME: &'static str = TOOLS_PRE_EXECUTE;
    const DISK_ONLY: bool = true;
    const EXPECTS: &'static str = "要回 { deny }、{ ask }、{ rewrite } 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "一次工具调用跑之前",
            payload: "called（模型叫的名字）, name（改道后真正要跑的）, arguments（JSON 文本）, args（解析好的，解不开是 null）, identity, main",
            returns: "`{ deny: \"理由\" }`（或只回理由字符串）拒掉；`{ ask: \"理由\" }` 要用户点头（自动批准也问）；`{ rewrite: { name, arguments } }` 改道。脚本出错或回错形状时，这次要过权限门的调用一律问人",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({
            "called": self.called,
            "name": self.name(),
            "arguments": self.arguments(),
            "args": parsed(self.arguments()),
            "identity": self.identity,
            "main": self.is_main_session(),
        })
    }

    fn apply(&mut self, effect: &Value, who: &Who) -> Result<(), ()> {
        if let Some(reason) = effects::deny(effect) {
            self.deny(reason);
        } else if let Some((name, arguments)) = rewrite(effect) {
            self.rewrite(name, arguments);
        } else if let Some(reason) = effects::trimmed(effect, "ask") {
            self.ask(format!("{reason}（插件 {}）", who.plugin_id()));
        } else {
            return Err(());
        }
        Ok(())
    }

    /// 拦截的脚本坏了不能当放行。
    fn broke(&mut self, error: &str, who: &Who) {
        let line = error.lines().next().unwrap_or_default();
        self.guard_broke(format!("{line}（插件 {}）", who.plugin_id()));
    }

    /// 停了的一轮不该再弹确认框，这次调用也别跑。
    fn stopped(&mut self) {
        self.deny(dock_spine::host::hook_wait::STOPPED);
    }
}

impl ControlPoint for PermissionAsk {
    const NAME: &'static str = PERMISSION_REQUEST;
    const DISK_ONLY: bool = true;
    const EXPECTS: &'static str = "要回 { deny }、{ note } 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "权限门决定要问人之前（自动批准、始终允许、智能授权直接放行的到不了这里；装插件那条不经过它）",
            payload: "name, arguments, args, key（权限键）, summary, mode: ask | smart | allow, why（为什么要问人：智能授权的理由、插件要求确认、只读场景）, unattended（定时任务、没人看着）, identity, main",
            returns: "`{ deny: \"理由\" }`（或只回理由字符串）不问了直接拒；`{ note: \"…\" }` 在审批框里补一句。不能替用户点头：hook 只能收紧，不能放宽",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({
            "name": self.name,
            "arguments": self.arguments,
            "args": parsed(&self.arguments),
            "key": self.key,
            "summary": self.summary,
            "mode": self.mode,
            "why": self.why,
            "unattended": self.unattended,
            "identity": self.identity,
            "main": self.is_main_session(),
        })
    }

    fn apply(&mut self, effect: &Value, who: &Who) -> Result<(), ()> {
        if let Some(reason) = effects::deny(effect) {
            self.deny(format!("{reason}（插件 {}）", who.plugin_id()));
            return Ok(());
        }
        if !effect.is_object() {
            return Err(());
        }
        if effect.get("allow").is_some() {
            who.note("permission/request 不能替用户点头，allow 不算数");
        }
        match effects::trimmed(effect, "note") {
            Some(text) => {
                self.note(format!("{text}（插件 {}）", who.plugin_id()));
                Ok(())
            }
            None if effect.get("allow").is_some() => Ok(()),
            None => Err(()),
        }
    }
}

/// `{ rewrite: { name, arguments } }`：`arguments` 是字符串就原样用，别的值转成 JSON 文本，
/// 没写是 `{}`。
fn rewrite(effect: &Value) -> Option<(String, String)> {
    let rewrite = effect.get("rewrite")?.as_object()?;
    let name = rewrite.get("name")?.as_str()?;
    if name.trim().is_empty() {
        return None;
    }
    let arguments = match rewrite.get("arguments") {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => "{}".to_string(),
    };
    Some((name.to_string(), arguments))
}

impl ControlPoint for ToolResult {
    const NAME: &'static str = TOOLS_EXECUTE;
    const DISK_ONLY: bool = true;
    const EXPECTS: &'static str = "要回字符串或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "一次工具调用跑完、结果交给模型之前（已经跑过了，拦不住）",
            payload: "name, call_id, arguments, args, content, is_error, identity, main",
            returns: "字符串 = 换掉模型看到的结果（裁剪、脱敏、摘要）",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        let arguments = dock_spine::tools::registry::call_arguments().unwrap_or_default();
        let (identity, main) = exec_identity();
        json!({
            "name": self.name,
            "call_id": self.call_id,
            "content": self.content,
            "is_error": self.is_error,
            "args": parsed(&arguments),
            "arguments": arguments,
            "identity": identity,
            "main": main,
        })
    }

    fn apply(&mut self, effect: &Value, _who: &Who) -> Result<(), ()> {
        self.content = effect.as_str().ok_or(())?.to_string();
        Ok(())
    }
}

impl ControlPoint for StepEnd {
    const NAME: &'static str = STEP_END;
    const DISK_ONLY: bool = false;
    const EXPECTS: &'static str = "要回字符串、效果 map 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "一步的工具结果都落完（或一次只有推理的空采样）之后、下一次采样之前",
            payload: "step, identity, main, kind: tools | empty, tools, empty_streak, repeat_run, repeat_tool, repeat_class: tight | normal | noop",
            returns: "字符串 = 下一次采样前插一条提醒；`{ context: [条目], stop: \"理由\" | { reason, id, order }, suppress: [id] }`（Dock 的票：loop.empty、loop.stationary）",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({
            "step": self.step as i64,
            "identity": self.identity,
            "main": self.is_main_session(),
            "kind": match self.kind {
                StepKind::Tools => "tools",
                StepKind::Empty => "empty",
            },
            "tools": self.tools,
            "empty_streak": self.empty_streak as i64,
            "repeat_run": self.repeat_run as i64,
            "repeat_tool": self.repeat_tool,
            "repeat_class": self.repeat_class.as_str(),
        })
    }

    fn apply(&mut self, effect: &Value, who: &Who) -> Result<(), ()> {
        let id = plugin_item_id(who);
        if effect.is_string() {
            if let Some(body) = effects::text(effect) {
                self.put(ContextItem::tail(id, ORDER_STEP_END_DYNAMIC, body));
            }
            return Ok(());
        }
        if !effect.is_object() {
            return Err(());
        }
        // 条目没写 order 时和 step-start 用同一个默认位（以前就是这样）。
        for item in effects::context_items(effect, &id, ORDER_STEP_START_DYNAMIC, who) {
            self.put(item);
        }
        if let Some(vote) = effects::vote(effect.get("stop"), &id, ORDER_STEP_END_DYNAMIC) {
            self.stop(vote.id, vote.order, vote.reason);
        }
        for pattern in effects::suppress(effect) {
            self.suppress(pattern);
        }
        Ok(())
    }
}

impl ControlPoint for TurnEnd {
    const NAME: &'static str = TURN_END;
    const DISK_ONLY: bool = false;
    const EXPECTS: &'static str = "要回字符串、效果 map 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "模型回了正文、回合想结束时（用户已经排了下一条消息就不问）",
            payload: "text, rounds, identity, main",
            returns: "字符串 = 插一条提醒、接着干；`{ keep_working: \"理由\" | { reason, only_tools: [工具], order, id }, suppress: [id] }`（带 only_tools 只再采一步、只给这几颗工具；Dock 的票：todo.bookkeeping、diagnostics、goal.continue、hooks.stop）",
        }
    }

    /// 用户已经排了下一条消息：方向盘在用户手里，脚本不用问。
    fn skip(&self) -> bool {
        self.queued_followups
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({
            "text": self.text,
            "rounds": self.rounds as i64,
            "identity": self.identity,
            "main": self.is_main_session(),
        })
    }

    fn apply(&mut self, effect: &Value, who: &Who) -> Result<(), ()> {
        let id = plugin_item_id(who);
        if effect.is_string() {
            if let Some(body) = effects::text(effect) {
                self.keep_working(id, ORDER_TURN_END_DYNAMIC, body);
            }
            return Ok(());
        }
        if !effect.is_object() {
            return Err(());
        }
        if let Some(vote) = effects::vote(effect.get("keep_working"), &id, ORDER_TURN_END_DYNAMIC) {
            let tools = effects::str_list(vote.raw.get("only_tools"));
            if tools.is_empty() {
                self.keep_working(vote.id, vote.order, vote.reason);
            } else {
                let tools: Vec<&str> = tools.iter().map(String::as_str).collect();
                self.bookkeep_with(vote.id, vote.order, vote.reason, &tools, || {});
            }
        }
        for pattern in effects::suppress(effect) {
            self.suppress(pattern);
        }
        Ok(())
    }
}

impl ControlPoint for CompactPre {
    const NAME: &'static str = COMPACT_PRE;
    const DISK_ONLY: bool = true;
    const EXPECTS: &'static str = "要回 { instructions }、{ deny } 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "压缩开始之前（手动 /compact、到门槛的自动压缩、上游报上下文超长后的恢复）",
            payload: "trigger: manual | auto | overflow, extra（用户在 /compact 后面写的）, used_tokens, window, identity, main",
            returns: "`{ instructions: \"…\" }` 补给写摘要的模型的说明（拼在用户写的后面）；`{ deny: \"理由\" }` 拦下：手动的报给用户，自动的这一轮不再自动压；overflow 拦不住（拦了这一轮只能失败），只认 instructions",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({
            "trigger": self.cause.as_str(),
            "extra": self.extra,
            "used_tokens": self.used_tokens as i64,
            "window": self.window as i64,
            "identity": self.identity,
            "main": self.is_main_session(),
        })
    }

    fn apply(&mut self, effect: &Value, who: &Who) -> Result<(), ()> {
        if !effect.is_object() {
            return Err(());
        }
        let instructions = effects::body(effect, "instructions");
        let deny = effects::trimmed(effect, "deny");
        if instructions.is_none() && deny.is_none() {
            return Err(());
        }
        if let Some(text) = instructions {
            self.instruct(text);
        }
        if let Some(reason) = deny {
            if !self.deny(format!("{reason}（插件 {}）", who.plugin_id())) {
                who.note("overflow 的压缩拦不住，deny 不算数");
            }
        }
        Ok(())
    }
}

impl ControlPoint for CompactPost {
    const NAME: &'static str = COMPACT_POST;
    const DISK_ONLY: bool = false;
    const EXPECTS: &'static str = "要回字符串、{ context } 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "压缩成功之后、下一次采样之前",
            payload: "trigger: manual | auto | overflow, before_tokens, after_tokens, identity, main",
            returns: "字符串 = 插一条 <system-reminder>；`{ context: [条目] }`（条目同 agent/step-start），落在压缩后的新历史里。Dock 自带的规约、记忆、目录压缩后本来就会补回去",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({
            "trigger": self.cause.as_str(),
            "before_tokens": self.before_tokens as i64,
            "after_tokens": self.after_tokens as i64,
            "identity": self.identity,
            "main": self.is_main_session(),
        })
    }

    fn apply(&mut self, effect: &Value, who: &Who) -> Result<(), ()> {
        let id = plugin_item_id(who);
        if effect.is_string() {
            if let Some(body) = effects::text(effect) {
                self.put(ContextItem::tail(id, ORDER_STEP_START_DYNAMIC, body));
            }
            return Ok(());
        }
        if effect.get("context").is_none() {
            return Err(());
        }
        for item in effects::context_items(effect, &id, ORDER_STEP_START_DYNAMIC, who) {
            self.put(item);
        }
        Ok(())
    }
}

impl ControlPoint for SpawnPlan {
    const NAME: &'static str = SESSION_SPAWN;
    const DISK_ONLY: bool = true;
    const EXPECTS: &'static str = "要回 { isolate, reminder } 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "分出子代理 / 独立会话之前",
            payload: "kind: subagent | independent, parent, identity, agent, context: fork | empty, read_only, cwd, git, isolate, reminder（isolate / reminder 是前面已经给的决定）",
            returns: "`{ isolate: 布尔, reminder: \"…\" }` 改决定：要不要给它单独的 git 工作树、给它一条什么提醒（reminder 写非字符串 = 去掉）",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({
            "kind": self.kind.as_str(),
            "parent": self.parent,
            "identity": self.identity,
            "agent": self.agent,
            "context": match self.context {
                Seed::Fork => "fork",
                Seed::Empty => "empty",
            },
            "read_only": self.read_only,
            "cwd": self.cwd.display().to_string(),
            "git": self.git,
            "isolate": self.isolate,
            "reminder": self.reminder,
        })
    }

    fn apply(&mut self, effect: &Value, _who: &Who) -> Result<(), ()> {
        if !effect.is_object() {
            return Err(());
        }
        if let Some(isolate) = effect.get("isolate").and_then(Value::as_bool) {
            self.isolate = isolate;
        }
        if let Some(reminder) = effect.get("reminder") {
            self.reminder = reminder.as_str().map(str::to_string);
        }
        Ok(())
    }
}
