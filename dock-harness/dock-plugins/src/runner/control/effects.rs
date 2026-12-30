//! 各个控制点的效果里共用的几块：都是从 JSON 里读。规则和 Dock 自己的注入一样
//! （docs/HARNESS-POLICY.md 第 5 节）。

use dock_base::types::{ContextItem, ContextPlace, Refresh};
use serde_json::Value;

use super::Who;

/// 去首尾空白，空的不算。
pub(super) fn non_blank(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// 字符串字段，去首尾空白，空的不算（`id`、`place`、`ask`…）。
pub(super) fn trimmed(effect: &Value, key: &str) -> Option<String> {
    non_blank(effect.get(key)?.as_str()?)
}

/// 正文字段，原样（不去空白），但全是空白的不算（`body`、`reason`）。
pub(super) fn body(effect: &Value, key: &str) -> Option<String> {
    let text = effect.get(key)?.as_str()?;
    (!text.trim().is_empty()).then(|| text.to_string())
}

/// 整数字段，放得进 i32 才算（`order`）。
pub(super) fn int(effect: &Value, key: &str) -> Option<i32> {
    effect
        .get(key)?
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
}

/// 回的是一段非空白的正文（旧形状：一个字符串就是一条提醒 / 一段系统提示）。
pub(super) fn text(effect: &Value) -> Option<String> {
    let text = effect.as_str()?;
    (!text.trim().is_empty()).then(|| text.to_string())
}

/// `"理由"` 或 `{ deny: "理由" }`。
pub(super) fn deny(effect: &Value) -> Option<String> {
    match effect {
        Value::String(text) => non_blank(text),
        _ => trimmed(effect, "deny"),
    }
}

/// 字符串或字符串数组 → 列表（`suppress`、`marker`、`only_tools`）。单个字符串原样收；
/// 数组里空白的去掉。
pub(super) fn str_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(one)) => vec![one.clone()],
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// `suppress`：要压掉的 id（全名或 `前缀*`）。
pub(super) fn suppress(effect: &Value) -> Vec<String> {
    str_list(effect.get("suppress"))
        .into_iter()
        .map(|s| s.trim().to_string())
        .collect()
}

/// `context`：上下文条目。写错的条目跳过并记一笔，不连累别的。
pub(super) fn context_items(
    effect: &Value,
    default_id: &str,
    default_order: i32,
    who: &Who,
) -> Vec<ContextItem> {
    let Some(arr) = effect.get("context").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|entry| {
            if !entry.is_object() {
                who.note("context 条目要是 map");
                return None;
            }
            match context_item(entry, default_id, default_order) {
                Ok(item) => Some(item),
                Err(e) => {
                    who.note(&format!("context 条目：{e}"));
                    None
                }
            }
        })
        .collect()
}

/// 一条 `{ id, place, order, body, refresh, marker }`。
fn context_item(m: &Value, default_id: &str, default_order: i32) -> Result<ContextItem, String> {
    let body = m.get("body").and_then(Value::as_str).ok_or("缺 body")?;
    let id = trimmed(m, "id").unwrap_or_else(|| default_id.to_string());
    let place = match trimmed(m, "place").as_deref() {
        None | Some("tail") => ContextPlace::Tail,
        Some("preamble") => ContextPlace::Preamble,
        Some(other) => return Err(format!("place 只能是 preamble / tail，收到 {other:?}")),
    };
    let refresh = match trimmed(m, "refresh").as_deref() {
        None | Some("every") => Refresh::Every,
        Some("changed") => Refresh::Changed,
        Some("replace") => Refresh::Replace,
        Some("once") => Refresh::Once,
        Some(other) => {
            return Err(format!(
                "refresh 只能是 every / changed / replace / once，收到 {other:?}"
            ))
        }
    };
    let order = int(m, "order").unwrap_or(default_order);
    let mut item = ContextItem::new(id, place, order, body.to_string()).refresh(refresh);
    for marker in str_list(m.get("marker")) {
        item = item.marker(marker);
    }
    Ok(item)
}

/// `"理由"` 或 `{ reason, id, order, … }`：投票类的效果（`stop`、`keep_working`）。
pub(super) struct Vote {
    pub id: String,
    pub order: i32,
    pub reason: String,
    /// 原样留着，读别的字段（`only_tools`）。
    pub raw: Value,
}

pub(super) fn vote(value: Option<&Value>, default_id: &str, default_order: i32) -> Option<Vote> {
    let value = value?;
    if let Some(reason) = text(value) {
        return Some(Vote {
            id: default_id.to_string(),
            order: default_order,
            reason,
            raw: Value::Null,
        });
    }
    if !value.is_object() {
        return None;
    }
    Some(Vote {
        reason: body(value, "reason")?,
        id: trimmed(value, "id").unwrap_or_else(|| default_id.to_string()),
        order: int(value, "order").unwrap_or(default_order),
        raw: value.clone(),
    })
}
