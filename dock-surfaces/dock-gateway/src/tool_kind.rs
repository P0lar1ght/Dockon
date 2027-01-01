//! 工具调用的归一描述：`item/tool_started` 上的 `kind` / `label` / `locations` / `diff`。
//!
//! 宿主（Apellea、编辑器）不用认 Dock 的每颗工具：看 `kind` 画成命令、读、改、搜、取网页，
//! `label` 是一行给人看的话，`locations` 是涉及的文件（和行），编辑类带改动前后。
//! 类别照 ACP 的 `ToolKind`（read / edit / delete / move / search / execute / think / fetch / other）。

use serde_json::{json, Map, Value};

/// 参数里放路径的键（不同工具叫法不同）。
const PATH_KEYS: &[&str] = &["target_file", "file_path", "path"];

pub(crate) fn describe(name: &str, args: &Value) -> Map<String, Value> {
    let text = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let path = PATH_KEYS.iter().find_map(|k| text(k));
    let kind = kind_of(name);
    let label = match name {
        "bash" | "monitor" => text("description")
            .or_else(|| text("command").map(first_line))
            .map(str::to_string),
        "grep" => text("pattern").map(|p| match path {
            Some(path) => format!("{p} · {path}"),
            None => p.to_string(),
        }),
        "web_fetch" => text("url").map(str::to_string),
        "web_search" | "search_tool" => text("query").map(str::to_string),
        "task" => text("description")
            .or_else(|| text("prompt").map(first_line))
            .map(str::to_string),
        _ if name.starts_with("mcp_") => dock_spine::split_mcp_public_name(name)
            .map(|(server, tool)| format!("{server} · {tool}")),
        _ => None,
    }
    .or_else(|| path.map(str::to_string))
    .unwrap_or_else(|| name.to_string());
    let mut out = Map::new();
    out.insert("kind".into(), json!(kind));
    out.insert("label".into(), json!(clip(&label, 200)));
    let locations: Vec<Value> = path
        .map(|p| {
            let mut at = json!({ "path": p });
            if let Some(line) = args.get("offset").and_then(Value::as_u64) {
                at["line"] = json!(line);
            }
            vec![at]
        })
        .unwrap_or_default();
    out.insert("locations".into(), Value::Array(locations));
    let diff = match (name, path) {
        ("search_replace", Some(p)) => Some(json!([{
            "path": p,
            "oldText": text_raw(args, "old_string"),
            "newText": text_raw(args, "new_string"),
        }])),
        // 写之前文件里是什么这里不知道：`oldText` 为空，客户端当整份新写。
        ("write_file", Some(p)) => Some(json!([{
            "path": p,
            "oldText": Value::Null,
            "newText": text_raw(args, "contents"),
        }])),
        _ => None,
    };
    if let Some(diff) = diff {
        out.insert("diff".into(), diff);
    }
    out
}

fn kind_of(name: &str) -> &'static str {
    match name {
        "read_file" | "read_resource" | "list_resources" => "read",
        "write_file" | "search_replace" => "edit",
        "grep" | "search_tool" | "web_search" | "lsp" => "search",
        "bash" | "monitor" => "execute",
        "web_fetch" => "fetch",
        _ => "other",
    }
}

fn text_raw(args: &Value, key: &str) -> Value {
    args.get(key).cloned().unwrap_or(Value::Null)
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("").trim()
}

fn clip(s: &str, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        flat.chars().take(max).collect::<String>() + "…"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_reads_and_edits_are_named_for_people() {
        let bash = describe(
            "bash",
            &json!({ "command": "cargo test\n--all", "description": "跑测试" }),
        );
        assert_eq!(bash["kind"], "execute");
        assert_eq!(bash["label"], "跑测试");
        let read = describe(
            "read_file",
            &json!({ "target_file": "src/a.rs", "offset": 40 }),
        );
        assert_eq!(read["kind"], "read");
        assert_eq!(
            read["locations"],
            json!([{ "path": "src/a.rs", "line": 40 }])
        );
        let edit = describe(
            "search_replace",
            &json!({ "file_path": "a.rs", "old_string": "x", "new_string": "y" }),
        );
        assert_eq!(edit["kind"], "edit");
        assert_eq!(
            edit["diff"],
            json!([{ "path": "a.rs", "oldText": "x", "newText": "y" }])
        );
        let mcp = describe(
            "mcp_apellea__browse",
            &json!({ "url": "https://example.com" }),
        );
        assert_eq!(mcp["kind"], "other");
        assert_eq!(mcp["label"], "apellea · browse");
        let unknown = describe("todo_write", &json!({}));
        assert_eq!(unknown["label"], "todo_write");
        assert_eq!(unknown["locations"], json!([]));
    }
}
