//! 同一个 agent 的定义分几层：内置 < 用户 < 项目。上层的文件只写和下层不一样的几项，没写的
//! 沿用下层——内置的以后改了，没动过的那几项跟着变。
//!
//! 逐项按 YAML 的键合并，不逐个字段写：以后加字段这里不用动。

use serde_yaml::{Mapping, Value};

use super::presets::AgentPreset;

/// 一份定义写成 YAML 是哪几项（等于默认值的不写）。
pub(super) fn fields(preset: &AgentPreset) -> Mapping {
    match serde_yaml::to_value(preset) {
        Ok(Value::Mapping(map)) => map,
        // `AgentPreset` 的字段都是字符串键的普通值，到不了这里。
        _ => Mapping::new(),
    }
}

/// 0.4.0 及以前存的是整份副本：没写的一项就是默认值（没写 `tools` = 全部工具），不是沿用下层。
/// 那时每份都带着 `id`，靠它认。
pub(super) fn is_whole_copy(agent: &Mapping) -> bool {
    agent.contains_key("id")
}

/// 整份副本里没写也沿用下层的几项：它们是后来才有的，旧文件不该把下层的抹掉。
const NEWER_THAN_COPIES: [&str; 7] = [
    "on_demand_tools",
    "teams",
    "shared_state",
    "subagents",
    "keep_alive",
    "model",
    "effort",
];

/// `over` 叠到 `below` 上。写成 `null` 的那项回到默认值（`tools: null` = 全部工具）。
pub(super) fn onto(below: &AgentPreset, over: &Mapping, whole_copy: bool) -> Mapping {
    let mut out = fields(below);
    if whole_copy {
        out.retain(|key, _| key.as_str().is_some_and(|k| NEWER_THAN_COPIES.contains(&k)));
    }
    for (key, value) in over {
        if value.is_null() {
            out.remove(key);
        } else {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

/// `now` 和 `below` 不一样的几项，[`onto`] 叠回去就是 `now`。
pub(super) fn changes(below: &AgentPreset, now: &AgentPreset) -> Mapping {
    let (below, now) = (fields(below), fields(now));
    let mut out = Mapping::new();
    for (key, value) in &now {
        // 两边都等于没有的，写法不同也不算改（界面传回来的是 `[]` / `false`）。
        let nothing = match key.as_str() {
            Some("teams" | "shared_state") => value.as_sequence().is_some_and(Vec::is_empty),
            Some("keep_alive") => value.as_bool() == Some(false),
            _ => false,
        };
        let same = match below.get(key) {
            Some(below) => below == value,
            None => nothing,
        };
        if !same {
            out.insert(key.clone(), value.clone());
        }
    }
    // 下层写了、这里回到默认值的：明写出来，不然就成了沿用下层。
    for (key, value) in below.iter().filter(|(key, _)| !now.contains_key(*key)) {
        let default = match (key.as_str(), value) {
            (_, Value::Bool(_)) => false.into(),
            (Some("description" | "persona"), _) => "".into(),
            (Some("resident_tools" | "starters"), _) => Value::Sequence(Vec::new()),
            _ => Value::Null,
        };
        out.insert(key.clone(), default);
    }
    out
}
