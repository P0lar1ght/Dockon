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
    for key in below.keys().filter(|key| !now.contains_key(*key)) {
        let default = match key.as_str() {
            Some("replace_prompt" | "listings" | "read_only") => false.into(),
            Some("description" | "persona") => "".into(),
            Some("resident_tools" | "starters") => Value::Sequence(Vec::new()),
            // 别的都是「没写」本身有意思的：`hooks` 没写 = 跑，写 `false` = 不跑。
            _ => Value::Null,
        };
        out.insert(key.clone(), default);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::collab::{SharedState, TeamDef};
    use crate::agent::presets::{CheckIn, PresetOrigin, SubagentPolicy};

    /// 每个字段都写了值的一份。故意不用 `..`：加了新字段，这里编译不过，补上才算测到它。
    fn everything() -> AgentPreset {
        let list = || Some(vec!["a".to_string()]);
        AgentPreset {
            id: "x".into(),
            name: "甲".into(),
            description: "说明".into(),
            persona: "人设".into(),
            tools: list(),
            resident_tools: vec!["r".into()],
            on_demand_tools: list(),
            replace_prompt: true,
            listings: true,
            read_only: true,
            keep_alive: Some(true),
            model: Some("m".into()),
            effort: Some("low".into()),
            order: Some(3),
            icon: Some("shield".into()),
            skills: list(),
            mcp_servers: list(),
            plugins: list(),
            hooks: Some(false),
            starters: vec!["问".into()],
            teams: Some(vec![TeamDef {
                name: "组".into(),
                members: vec!["a".into(), "b".into()],
                hub: None,
                note: String::new(),
            }]),
            shared_state: Some(vec![SharedState {
                path: None,
                memory: Some("n".into()),
                owner: None,
                note: String::new(),
            }]),
            subagents: Some(SubagentPolicy {
                max_depth: Some(2),
                checkin: Some(CheckIn::DEFAULT),
            }),
            delegates: list(),
            agents: Default::default(),
            broken: None,
            origin: PresetOrigin::User,
            old: None,
            is_role: false,
        }
    }

    /// 叠回去就是当时存的那份：上层写满、下层写满而上层全改回默认、只差一项，都一样。
    ///
    /// 回归：`hooks` / `keep_alive` 不写和写 `false` 不是一回事，改回默认时却写成了 `false`。
    #[test]
    fn laying_the_changes_back_gives_what_was_saved() {
        let (full, bare) = (everything(), AgentPreset::new("x"));
        let again = |below: &AgentPreset, now: &AgentPreset| {
            let changes = changes(below, now);
            // 走一遍文件：写得出、读得回、类型对。
            let raw = serde_yaml::to_string(&changes).unwrap();
            serde_yaml::from_str::<AgentPreset>(&raw).unwrap_or_else(|e| panic!("{e}\n{raw}"));
            let read: Mapping = serde_yaml::from_str(&raw).unwrap();
            let laid = onto(below, &read, false);
            fields(&serde_yaml::from_value(laid.into()).unwrap())
        };
        assert_eq!(again(&bare, &full), fields(&full));
        assert_eq!(again(&full, &bare), fields(&bare));
        for key in fields(&full).keys().filter(|k| k.as_str() != Some("name")) {
            let mut one = fields(&full);
            one.remove(key);
            let now: AgentPreset = serde_yaml::from_value(one.clone().into()).unwrap();
            assert_eq!(again(&full, &now), one, "只把 {key:?} 改回默认");
        }
        assert!(changes(&full, &full).is_empty());
    }
}
