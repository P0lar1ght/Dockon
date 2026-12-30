//! 只读场景里的命令和写文件。
//!
//! 只读场景 = 子会话的能力档位是只读，或当前的定义标了 `read_only`（explore、review、旁问页，
//! 以及只读的 agent 派出去的，见 `task` 的 `role_preset`）。只读说的是**不改项目**：
//!
//! - bash、monitor 照给——没有 shell 的只读代理查东西太笨——但不走普通的权限门：只读命令
//!   （[`dock_base::read_only_shell::is_read_only_command`]）直接跑，别的一律问用户
//!   （[`crate::Permissions::request_strict`]），自动批准也不算数；
//! - 写文件工具只能写记忆笔记：查到的死路得能告诉别的代理。记忆关着就不给。

use cordis::Context;

use crate::agent::capability::CapabilityMode;
use crate::agent::presets::AgentPresets;
use crate::names::{AGENT_PRESETS, CAPABILITY, MEMORY};
use crate::tools::memory::Memory;

/// 这个会话此刻是不是只读场景。
pub fn in_read_only_scene(exec: &Context) -> bool {
    exec.get::<CapabilityMode>(CAPABILITY)
        .is_some_and(|m| *m == CapabilityMode::ReadOnly)
        || exec
            .get::<AgentPresets>(AGENT_PRESETS)
            .is_some_and(|p| p.current().read_only)
}

/// 跑命令的工具：参数里都有一条 `command`。
pub fn runs_command(tool: &str) -> bool {
    matches!(tool, "bash" | "monitor")
}

/// 写项目文件的工具。
fn edits_files(tool: &str) -> bool {
    matches!(tool, "write_file" | "search_replace")
}

/// 只读场景里写文件工具给不给：记忆开着才给，用来写笔记。不是写文件工具、不在只读场景里
/// 是 `None`，按别的规矩来。
pub(crate) fn edit_tool_offered(exec: &Context, tool: &str) -> Option<bool> {
    (edits_files(tool) && in_read_only_scene(exec))
        .then(|| exec.get::<Memory>(MEMORY).is_some_and(|m| m.enabled()))
}

/// 这次写文件在只读场景里不许：写的不是记忆笔记。
pub(crate) fn refuses_edit(exec: &Context, tool: &str, arguments: &str) -> bool {
    edits_files(tool)
        && in_read_only_scene(exec)
        && !crate::tools::memory::is_note_write(exec, tool, arguments)
}

/// 只读场景里写了项目文件时回给模型的话。
pub const EDIT_DENIED: &str = "只读模式：不能改项目文件。写文件工具在这里只用来写记忆笔记\
（记忆目录的 topics/ 或 observations/_inbox/ 下的 .md）。要改的内容写进回复，交给派你的那一方。";

/// 参数里的命令文本；解不出来当空（空命令不算只读，会去问用户）。
pub fn bash_command(arguments: &str) -> String {
    serde_json::from_str::<serde_json::Value>(arguments)
        .ok()
        .and_then(|v| {
            v.get("command")
                .and_then(|c| c.as_str())
                .map(str::to_string)
        })
        .unwrap_or_default()
}

/// 这条 bash 调用不用问人：只读命令（同只读场景的判定），而且不在智能授权的硬清单上
/// （碰 `~/.ssh` / `.env` 这类，读也要问）。任何权限档位都适用——`ls` / `find` / `rg`
/// 弹窗问人只是打断；`glob` / `list_dir` 删掉之后，看目录就靠它们。
pub fn quiet_bash(arguments: &str) -> bool {
    let command = bash_command(arguments);
    dock_base::read_only_shell::is_read_only_command(&command)
        && dock_base::risky_shell::risky_reason(&command).is_none()
}

/// 用户没批准时回给模型的话：说清楚为什么，也告诉它哪些能直接跑。
pub const DENIED: &str = "只读模式：这条命令可能改动文件或环境，用户没有批准。\
只读命令（ls、cat、grep/rg、find、git status/log/diff/show 等，不带重定向）可以直接跑。";

#[cfg(test)]
mod tests {
    use super::quiet_bash;

    /// 插件手册（`references/plugins/host-api.md`「哪些命令不弹确认」）照着写的：说不弹的真不弹，
    /// 说要确认的真要。改了判定就去改手册。
    #[test]
    fn the_plugin_manual_is_right_about_which_commands_ask() {
        let args = |c: &str| serde_json::json!({ "command": c }).to_string();
        for quiet in [
            "cat a | head -5 | tail -1 | wc -l",
            "stat a && du -sh .",
            "find . -name '*.md'",
            "grep -n x a | sort | uniq | cut -f1 | tr a b",
            "rg x; jq . a.json; diff a b; date; ps; shasum a",
            "cd '/a b' && git -C sub diff --cached --name-only",
            "git branch --show-current && git log -1 && git rev-parse HEAD",
            "gh run list --limit 1 --json conclusion",
            "gh run view 1 --log-failed 2>&1 | tail -c 6000",
            "gh pr checks 1; gh issue view 2; gh release list",
            "docker ps; docker logs x; docker inspect x",
            "ls -i 'logs/app.log' && wc -l 'logs/app.log'",
            "tail -n +14 'logs/app.log' | head -n 20 | cut -b1-900",
            "git rev-parse --is-inside-work-tree >/dev/null",
            "git ls-files -z | tr '\\0' '\\n'; git grep -nz TODO | tr '\\0' '\\t'",
            "date '+%F %T %z'",
            "grep -h '^\\[model' \"${DOCK_HOME:-$HOME/.dock}/config.toml\"",
        ] {
            assert!(quiet_bash(&args(quiet)), "{quiet}");
        }
        for asks in [
            "python3 x.py",
            "node -e 1",
            "sqlite3 -readonly a.db .tables",
            "curl https://example.com",
            "npm run test",
            "echo hi > a",
            "echo $(date)",
            "echo `date`",
            "FOO=1 ls",
            "git -c core.quotepath=off diff",
            "cat .env",
            "ls ~/.ssh",
            "find . -exec ls {} +",
        ] {
            assert!(!quiet_bash(&args(asks)), "{asks}");
        }
    }

    /// 描述里教模型用的那几条看目录的命令都得免问；改东西、碰密钥的照问。
    #[test]
    fn listing_commands_are_quiet_and_the_rest_are_not() {
        let args = |c: &str| serde_json::json!({ "command": c }).to_string();
        for quiet in [
            "ls -la src",
            "rg --files -g '*.rs'",
            "git ls-files",
            "find . -name '*.toml' -not -path './target/*'",
            "git status",
        ] {
            assert!(quiet_bash(&args(quiet)), "{quiet}");
        }
        for loud in [
            "ls > out.txt",
            "find . -delete",
            "cat ~/.ssh/id_rsa",
            "rm -rf build",
            "",
        ] {
            assert!(!quiet_bash(&args(loud)), "{loud}");
        }
    }
}
