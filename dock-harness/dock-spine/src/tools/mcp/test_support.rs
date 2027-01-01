//! 测试用的 MCP 假服务器：不起进程，直接往 [`Mcp`] 里塞一台「已连上」的服务器。
//! spine 自己的单元测试和 `tests/` 下的集成测试共用（集成测试经 `test-util` 特性拿到）。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use dock_base::config::{McpServer, McpTransport};

use super::{protocol, public_tool_name, sync_listed, Elicitation, Mcp, RpcFn, Slot};
use crate::tools::registry::Tools;

/// 一张空的 [`Mcp`]（不读配置、不连任何服务器）。
pub fn new_mcp(tools: Option<Tools>, elicit: Elicitation) -> Mcp {
    Mcp::new(tools, elicit)
}

/// 给服务器 `server` 设上它握手时报的 instructions。
pub fn set_instructions(mcp: &Mcp, server: &str, instructions: Option<String>) {
    let mut inner = mcp.inner.lock().unwrap();
    let slot = inner
        .slots
        .iter_mut()
        .find(|s| s.config.name == server)
        .expect("没有这台服务器");
    slot.profile.instructions = instructions;
}

/// 按服务器名给每一台设 instructions。
pub fn set_every_instructions(mcp: &Mcp, f: impl Fn(&str) -> Option<String>) {
    let mut inner = mcp.inner.lock().unwrap();
    for slot in inner.slots.iter_mut() {
        slot.profile.instructions = f(&slot.config.name);
    }
}

/// 服务器 `server` 有没有 resources 能力。
pub fn set_resources(mcp: &Mcp, server: &str, resources: bool) {
    let mut inner = mcp.inner.lock().unwrap();
    let slot = inner
        .slots
        .iter_mut()
        .find(|s| s.config.name == server)
        .expect("没有这台服务器");
    slot.profile.resources = resources;
}

/// 换掉服务器 `server` 的 RPC（假的服务器端）。
pub fn set_rpc(mcp: &Mcp, server: &str, rpc: RpcFn) {
    let mut inner = mcp.inner.lock().unwrap();
    let slot = inner
        .slots
        .iter_mut()
        .find(|s| s.config.name == server)
        .expect("没有这台服务器");
    slot.rpc = Some(rpc);
}

/// 拔掉一台服务器（同设置页里关掉它）。
pub fn unplug(mcp: &Mcp, server: &str) -> Result<(), String> {
    mcp.unplug_server(server)
}

/// 开 / 关一台服务器上的一颗工具。
pub fn set_tool_enabled(mcp: &Mcp, server: &str, tool: &str, enabled: bool) -> Result<(), String> {
    mcp.apply_tool_enabled(server, tool, enabled)
}

pub fn fake_config(name: &str) -> McpServer {
    McpServer {
        name: name.into(),
        transport: McpTransport::Stdio {
            command: "true".into(),
            args: Vec::new(),
            env: Default::default(),
            framing: dock_base::config::McpStdioFraming::Auto,
        },
        startup_timeout_sec: 1,
        enabled: true,
        oauth: dock_base::config::McpOAuthConfig {
            client_id: None,
            client_secret: None,
            scopes: Vec::new(),
            callback_port: None,
        },
    }
}

pub fn attach_fake(mcp: &Mcp, name: &str, raw_tools: &[(&str, &str)]) {
    let listed: Vec<protocol::ListedTool> = raw_tools
        .iter()
        .map(|(raw, desc)| protocol::ListedTool {
            public: public_tool_name(name, raw),
            description: (*desc).to_string(),
            schema: r#"{"type":"object"}"#.into(),
            ui: protocol::ToolUi::default(),
        })
        .collect();
    let mut inner = mcp.inner.lock().unwrap();
    if !inner.slots.iter().any(|s| s.config.name == name) {
        inner.slots.push(Slot {
            config: fake_config(name),
            elicit: mcp.elicit.clone(),
            rpc: None,
            relist: None,
            stop: None,
            listed: Vec::new(),
            disabled_tools: HashSet::new(),
            registered: HashMap::new(),
            last_error: None,
            profile: protocol::ServerProfile::default(),
            attempt: 0,
            page: None,
            page_name: None,
        });
    }
    let tools = inner.tools.clone();
    let slot = inner
        .slots
        .iter_mut()
        .find(|s| s.config.name == name)
        .unwrap();
    slot.listed = listed;
    slot.rpc = Some(stub_rpc());
    slot.config.enabled = true;
    if let Some(tools) = tools {
        sync_listed(slot, &tools);
    }
    drop(inner);
}

/// 一台有 `n` 颗工具的服务器（`tool_00` …）：清单够长，增量才比整份短。
pub fn attach_wide(mcp: &Mcp, name: &str, n: usize) {
    let raw: Vec<String> = (0..n).map(|i| format!("tool_{i:02}")).collect();
    let pairs: Vec<(&str, &str)> = raw.iter().map(|r| (r.as_str(), "a tool")).collect();
    attach_fake(mcp, name, &pairs);
}

pub fn slot_rpc(mcp: &Mcp, name: &str) -> Option<RpcFn> {
    mcp.inner
        .lock()
        .unwrap()
        .slots
        .iter()
        .find(|s| s.config.name == name)
        .and_then(|s| s.rpc.clone())
}

/// `tools/call` 一律回 `ok`。
pub fn stub_rpc() -> RpcFn {
    Arc::new(|_, _| {
        Box::pin(async move {
            Ok(serde_json::json!({ "result": { "content": [{ "type": "text", "text": "ok" }] } }))
        })
    })
}

pub fn skill_rpc() -> RpcFn {
    Arc::new(|method, params| {
        Box::pin(async move {
            match method.as_str() {
                "resources/list" => Ok(serde_json::json!({
                    "result": {
                        "resources": [
                            {
                                "uri": "skill://sungods-mcp/SKILL.md",
                                "name": "SKILL.md",
                                "description": "SunGods skill",
                                "mimeType": "text/markdown"
                            },
                            {
                                "uri": "skill://sungods-mcp/references/api.md",
                                "name": "api.md"
                            }
                        ]
                    }
                })),
                "resources/read" => {
                    let uri = params.get("uri").and_then(|u| u.as_str()).unwrap_or("");
                    let text = if uri.ends_with("SKILL.md") {
                        "---\nname: sungods-mcp\ndescription: Use the SunGods tools.\n---\n# Skill\n"
                    } else {
                        "# api\n"
                    };
                    Ok(serde_json::json!({
                        "result": {
                            "contents": [{
                                "uri": uri,
                                "mimeType": "text/markdown",
                                "text": text
                            }]
                        }
                    }))
                }
                "skills/list" => Ok(serde_json::json!({
                    "result": {
                        "skills": [{
                            "uri": "skill://sungods-mcp/SKILL.md",
                            "frontmatter": {
                                "name": "sungods-mcp",
                                "description": "Use the SunGods tools."
                            },
                            "resources": [{
                                "uri": "skill://sungods-mcp/SKILL.md",
                                "digest": super::resources::sha256_digest(
                                    b"---\nname: sungods-mcp\ndescription: Use the SunGods tools.\n---\n# Skill\n"
                                ),
                                "size": 70
                            }]
                        }]
                    }
                })),
                "skills/get" => Ok(serde_json::json!({
                    "result": {
                        "uri": "skill://sungods-mcp/SKILL.md",
                        "frontmatter": {
                            "name": "sungods-mcp",
                            "description": "Use the SunGods tools."
                        },
                        "resources": [{
                            "uri": "skill://sungods-mcp/SKILL.md",
                            "digest": super::resources::sha256_digest(
                                b"---\nname: sungods-mcp\ndescription: Use the SunGods tools.\n---\n# Skill\n"
                            ),
                            "size": 70
                        }]
                    }
                })),
                _ => Ok(serde_json::json!({"error": {"code": -32601, "message": method}})),
            }
        })
    })
}
