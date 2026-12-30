//! 每个控制点一份 `impl ControlPoint`。

use dock_base::llm_error::LlmFailureKind;
use dock_base::types::{
    is_main_identity, ContextItem, LlmOutput, PreExecute, PreStep, RecoveryAction, RequestError,
    StepEnd, StepKind, StepStart, ToolResult, TurnEnd, ORDER_STEP_END_DYNAMIC,
    ORDER_STEP_START_DYNAMIC, ORDER_TURN_END_DYNAMIC,
};
use serde_json::{json, Value};

use super::effects;
use super::{ControlPoint, PointDoc, Who};
use crate::runner::is_bundled_id;
use dock_spine::names::{
    LLM_STREAM, PRE_STEP, PROMPT_ASSEMBLE, REQUEST_ERROR, SESSION_SPAWN, STEP_END, STEP_START,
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
    const EXPECTS: &'static str = "要回 { deny } 或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "用户的消息进来、这一轮第一次采样之前",
            payload: "user, identity, main",
            returns: "`{ deny: \"理由\" }`（或只回理由字符串）拒掉这一轮",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        json!({ "user": self.user, "identity": self.identity, "main": self.is_main_session() })
    }

    fn apply(&mut self, effect: &Value, _who: &Who) -> Result<(), ()> {
        let reason = effects::deny(effect).ok_or(())?;
        self.deny(reason);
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

impl ControlPoint for LlmOutput {
    const NAME: &'static str = LLM_STREAM;
    const DISK_ONLY: bool = true;
    const EXPECTS: &'static str = "要回字符串或 ()";

    fn doc() -> PointDoc {
        PointDoc {
            when: "一次采样的输出收齐之后",
            payload: "text, tool_calls（工具名）",
            returns: "字符串 = 换掉这次回答的正文",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        let calls: Vec<&str> = self.tool_calls.iter().map(|c| c.name.as_str()).collect();
        json!({ "text": self.text, "tool_calls": calls })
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
            when: "一次采样失败、还没出正文时（一轮最多自动恢复 4 次）",
            payload: "kind: rate_limit | quota_exceeded | context_window | payload_too_large | auth | unsupported | overloaded | timeout | transport | empty_response | circuit_open | invalid_request, retry_after_ms, error, model, primary_model, tried_models, has_images, attempt, decided（别的插件已经定了的办法，none 表示还没人管）, identity, main",
            returns: "`\"retry\"` 原样重发、`\"compact\"` 压缩后重发、`\"strip_images\"` 去掉图片重发、`{ switch_model: \"模型 id\" }` 换模型重发；插件先于 Dock 自带的恢复（轮换订阅账号、备用模型、上下文超了先压缩、413 去图）表态，回 () 才轮到自带的；先定的算数",
        }
    }

    fn payload(&self, _who: &Who) -> Value {
        let decided = match &self.action {
            RecoveryAction::Unhandled => json!("none"),
            RecoveryAction::Retry => json!("retry"),
            RecoveryAction::CompactAndRetry => json!("compact"),
            RecoveryAction::StripImagesAndRetry => json!("strip_images"),
            RecoveryAction::SwitchModelAndRetry(model) => json!({ "switch_model": model }),
        };
        json!({
            "kind": failure_kind(self.kind),
            "retry_after_ms": self.kind.retry_after().map(|d| d.as_millis() as i64),
            "error": self.error,
            "model": self.model,
            "primary_model": if self.primary_model.is_empty() { &self.model } else { &self.primary_model },
            "tried_models": self.tried_models,
            "has_images": self.has_images,
            "attempt": self.recovery_attempt as i64,
            "decided": decided,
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
