//! 跑一条 hook 命令、读懂它的回答、几条回答取最严。
//!
//! 和 Claude Code / Codex 一样：
//! - 退出码 0：stdout 能解析成 JSON 就按结构读（`decision`、`continue`、`systemMessage`、
//!   `hookSpecificOutput` 里的 `permissionDecision` / `decision` / `additionalContext` /
//!   `updatedInput` / `updatedToolOutput` / `sessionTitle`）；不是 JSON 时，
//!   `UserPromptSubmit` / `SessionStart` / `PreCompact` 的 stdout 当作附加上下文（PreCompact
//!   的是写摘要的说明），别的事件忽略。
//! - 退出码 2：拦下，stderr 是理由。
//! - 其它退出码、超时、起不来：不拦，只记一句（hook 坏了不该让 agent 停摆）。
//! - 多条回答合并：deny > ask > allow，上下文按顺序攒。

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

/// stdout / stderr 各收这么多，再多的丢掉。
const MAX_OUTPUT: usize = 1024 * 1024;

#[derive(Debug, Default)]
pub struct HookRun {
    pub exit: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub spawn_error: Option<String>,
}

/// 在 `cwd` 里用 `sh -c` 跑 `command`，stdin 喂 `input`。命令在自己的进程组里，超时
/// 连同它起的子进程一起杀掉。
pub fn run_command(
    command: &str,
    input: &Value,
    cwd: &Path,
    project: &Path,
    timeout: Duration,
) -> HookRun {
    run_command_env(command, input, cwd, project, timeout, &[], None)
}

/// 进程起来、结束时各报一次进程号（`true` = 起来了）。后台跑的 hook 靠它在 Dock 退出时
/// 被收掉（[`kill_group`]）。
pub type PidWatch<'a> = &'a (dyn Fn(u32, bool) + Sync);

/// 同 [`run_command`]，再多给几个环境变量（`SessionStart` 的 `CLAUDE_ENV_FILE`），可选地报
/// 进程号。
pub fn run_command_env(
    command: &str,
    input: &Value,
    cwd: &Path,
    project: &Path,
    timeout: Duration,
    env: &[(&str, &str)],
    watch: Option<PidWatch>,
) -> HookRun {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(command)
        .current_dir(cwd)
        .env("CLAUDE_PROJECT_DIR", project)
        .env("DOCK_PROJECT_DIR", project)
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // 自成一个会话（进程组），超时时 killpg 能把它起的子进程一起带走。
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return HookRun {
                spawn_error: Some(e.to_string()),
                ..HookRun::default()
            }
        }
    };
    let pid = child.id();
    if let Some(watch) = watch {
        watch(pid, true);
    }
    let stdin_text = input.to_string();
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = stdin.write_all(stdin_text.as_bytes());
        });
    }
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.by_ref().take(MAX_OUTPUT as u64).read_to_end(&mut buf);
                // 剩下的读掉丢弃，别让子进程卡在写满的管道上。
                let _ = std::io::copy(&mut p, &mut std::io::sink());
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    };
    let out = read(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = read(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= timeout => {
                timed_out = true;
                kill_group(pid);
                let _ = child.kill();
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break None,
        }
    };
    if let Some(watch) = watch {
        watch(pid, false);
    }
    HookRun {
        exit: if timed_out {
            None
        } else {
            status.and_then(|s| s.code())
        },
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
        timed_out,
        spawn_error: None,
    }
}

/// 连同它起的子进程一起杀掉（命令自成一个进程组）。
#[cfg(unix)]
pub fn kill_group(pid: u32) {
    unsafe {
        libc::killpg(pid as i32, libc::SIGKILL);
    }
}

#[cfg(not(unix))]
pub fn kill_group(_pid: u32) {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Decision {
    #[default]
    None,
    Allow,
    Ask(String),
    Deny(String),
}

impl Decision {
    fn rank(&self) -> u8 {
        match self {
            Self::None => 0,
            Self::Allow => 1,
            Self::Ask(_) => 2,
            Self::Deny(_) => 3,
        }
    }
}

/// 一个事件上所有匹配的 hook 合起来的结论。
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    /// 只有 `PreToolUse` 用：放行 / 要确认 / 拒绝。
    pub decision: Decision,
    /// 拦下（退出码 2，或 `"decision": "block"`）的理由。
    pub block: Option<String>,
    /// 要给模型看的附加上下文，按 hook 顺序。
    pub context: Vec<String>,
    /// `"continue": false` 的理由（记一句，Dock 不据此停掉整个会话）。
    pub stop: Option<String>,
    /// `hookSpecificOutput.updatedInput`：换掉这次调用的参数（`PreToolUse`）。先给的算数。
    pub updated_input: Option<Value>,
    /// `hookSpecificOutput.updatedToolOutput`（或旧的 `updatedMCPToolOutput`）：换掉模型看到的
    /// 结果（`PostToolUse`）。先给的算数。
    pub updated_output: Option<String>,
    /// `hookSpecificOutput.sessionTitle`：给会话起标题。先给的算数。
    pub title: Option<String>,
    /// `systemMessage`：给用户看的提醒，按 hook 顺序。
    pub messages: Vec<String>,
    /// 跑坏了的 hook（不拦，只报）。
    pub errors: Vec<String>,
}

impl Outcome {
    pub fn merge(&mut self, other: Outcome) {
        if other.decision.rank() > self.decision.rank() {
            self.decision = other.decision;
        }
        if self.block.is_none() {
            self.block = other.block;
        }
        self.context.extend(other.context);
        if self.stop.is_none() {
            self.stop = other.stop;
        }
        if self.updated_input.is_none() {
            self.updated_input = other.updated_input;
        }
        if self.updated_output.is_none() {
            self.updated_output = other.updated_output;
        }
        if self.title.is_none() {
            self.title = other.title;
        }
        self.messages.extend(other.messages);
        self.errors.extend(other.errors);
    }
}

/// 读一条 hook 的回答。`command` 只用来写报错。
pub fn decode(event: &str, command: &str, run: &HookRun) -> Outcome {
    let mut out = Outcome::default();
    if let Some(e) = &run.spawn_error {
        out.errors.push(format!("{command}: 起不来：{e}"));
        return out;
    }
    if run.timed_out {
        out.errors.push(format!("{command}: 超时，已停掉"));
        return out;
    }
    match run.exit {
        Some(2) => {
            let reason = run.stderr.trim();
            out.block = Some(if reason.is_empty() {
                format!("blocked by {event} hook")
            } else {
                reason.to_string()
            });
        }
        Some(0) => {
            let stdout = run.stdout.trim();
            match serde_json::from_str::<Value>(stdout) {
                Ok(Value::Object(json)) => read_json(event, &json, &mut out),
                _ if !stdout.is_empty()
                    && matches!(event, "UserPromptSubmit" | "SessionStart" | "PreCompact") =>
                {
                    out.context.push(stdout.to_string());
                }
                _ => {}
            }
        }
        code => {
            let reason = run.stderr.trim();
            out.errors.push(format!(
                "{command}: 退出码 {}{}",
                code.map_or("?".into(), |c| c.to_string()),
                if reason.is_empty() {
                    String::new()
                } else {
                    format!("：{reason}")
                }
            ));
        }
    }
    out
}

fn read_json(event: &str, json: &serde_json::Map<String, Value>, out: &mut Outcome) {
    let text = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let reason = text(json.get("reason"));
    match json.get("decision").and_then(Value::as_str) {
        Some("block") => {
            out.block = Some(
                reason
                    .clone()
                    .unwrap_or_else(|| format!("blocked by {event} hook")),
            );
        }
        Some("approve") => out.decision = Decision::Allow,
        _ => {}
    }
    if json.get("continue").and_then(Value::as_bool) == Some(false) {
        out.stop = Some(text(json.get("stopReason")).unwrap_or_default());
    }
    if let Some(message) = text(json.get("systemMessage")) {
        out.messages.push(message);
    }
    if let Some(specific) = json.get("hookSpecificOutput").and_then(Value::as_object) {
        let why = text(specific.get("permissionDecisionReason"))
            .or_else(|| reason.clone())
            .unwrap_or_else(|| format!("{event} hook"));
        match specific.get("permissionDecision").and_then(Value::as_str) {
            Some("deny") => out.decision = Decision::Deny(why),
            Some("ask") => out.decision = Decision::Ask(why),
            Some("allow") => out.decision = Decision::Allow,
            _ => {}
        }
        // `PermissionRequest`：`decision: { behavior: allow | deny, message }`。
        if let Some(decision) = specific.get("decision").and_then(Value::as_object) {
            match decision.get("behavior").and_then(Value::as_str) {
                Some("deny") => {
                    out.decision = Decision::Deny(
                        text(decision.get("message")).unwrap_or_else(|| format!("{event} hook")),
                    )
                }
                Some("allow") => out.decision = Decision::Allow,
                _ => {}
            }
        }
        if let Some(ctx) = text(specific.get("additionalContext")) {
            out.context.push(ctx);
        }
        if let Some(input) = specific.get("updatedInput").filter(|v| v.is_object()) {
            out.updated_input = Some(input.clone());
        }
        let output = specific
            .get("updatedToolOutput")
            .or_else(|| specific.get("updatedMCPToolOutput"));
        match output {
            None | Some(Value::Null) => {}
            Some(Value::String(t)) => out.updated_output = Some(t.clone()),
            Some(other) => out.updated_output = Some(other.to_string()),
        }
        if let Some(title) = text(specific.get("sessionTitle")) {
            out.title = Some(title);
        }
    }
}

/// 读 `CLAUDE_ENV_FILE`：只认一行一个的普通赋值（`export NAME=value`、`declare -x NAME=value`、
/// `NAME=value`；值不带引号、或单引号、或不含 `$` `` ` `` `\` 的双引号），空行和 `#` 注释跳过。
/// 别的行（`source`、带 `$PATH` 的值……）不执行、不认，原样报回去——Dock 不在每条命令前
/// 跑这个文件（同 Claude Code 给 PowerShell 的读法）。
pub fn parse_env_file(text: &str) -> (Vec<(String, String)>, Vec<String>) {
    let mut vars = Vec::new();
    let mut skipped = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let rest = line
            .strip_prefix("export ")
            .or_else(|| line.strip_prefix("declare -x "))
            .unwrap_or(line)
            .trim_start();
        match assignment(rest) {
            Some(pair) => vars.push(pair),
            None => skipped.push(raw.to_string()),
        }
    }
    (vars, skipped)
}

fn assignment(text: &str) -> Option<(String, String)> {
    let (name, value) = text.split_once('=')?;
    let mut chars = name.chars();
    let ok_name = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok_name {
        return None;
    }
    let value = if let Some(inner) = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
        if inner.contains('\'') {
            return None;
        }
        inner.to_string()
    } else if let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        if inner.contains(['$', '`', '\\', '"']) {
            return None;
        }
        inner.to_string()
    } else {
        let special = |c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '$' | '`'
                        | '\\'
                        | '"'
                        | '\''
                        | ';'
                        | '&'
                        | '|'
                        | '<'
                        | '>'
                        | '('
                        | ')'
                        | '*'
                        | '?'
                        | '['
                        | '#'
                        | '~'
                        | '{'
                        | '}'
                )
        };
        if value.chars().any(special) {
            return None;
        }
        value.to_string()
    };
    Some((name.to_string(), value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(cmd: &str) -> HookRun {
        let dir = std::env::temp_dir();
        run_command(
            cmd,
            &serde_json::json!({ "hook_event_name": "PreToolUse", "tool_name": "Bash" }),
            &dir,
            &dir,
            Duration::from_secs(5),
        )
    }

    #[test]
    fn exit_two_blocks_with_stderr_and_reads_stdin() {
        let r = run(r#"input=$(cat); case "$input" in *Bash*) echo "no shell" >&2; exit 2;; esac"#);
        let o = decode("PreToolUse", "x", &r);
        assert_eq!(o.block.as_deref(), Some("no shell"));
    }

    #[test]
    fn json_answers_are_read_and_merged_strictest_first() {
        let ask = decode(
            "PreToolUse",
            "x",
            &run(
                r#"echo '{"hookSpecificOutput":{"permissionDecision":"ask","permissionDecisionReason":"risky"}}'"#,
            ),
        );
        assert_eq!(ask.decision, Decision::Ask("risky".into()));
        let mut merged = decode(
            "PreToolUse",
            "x",
            &run(r#"echo '{"hookSpecificOutput":{"permissionDecision":"allow"}}'"#),
        );
        merged.merge(ask);
        merged.merge(decode("PreToolUse", "x", &run("exit 0")));
        assert_eq!(
            merged.decision,
            Decision::Ask("risky".into()),
            "ask 比 allow 严"
        );
        let ctx = decode("UserPromptSubmit", "x", &run("echo 'today is friday'"));
        assert_eq!(ctx.context, vec!["today is friday"]);
        let plain = decode("PreToolUse", "x", &run("echo 'just chatter'"));
        assert!(
            plain.context.is_empty(),
            "别的事件的纯文本 stdout 不当上下文"
        );
    }

    #[test]
    fn new_fields_are_read_first_one_wins() {
        let a = decode(
            "PostToolUse",
            "x",
            &run(
                r#"echo '{"systemMessage":"注意","hookSpecificOutput":{"updatedToolOutput":"换过的","sessionTitle":"标题","updatedInput":{"command":"ls"}}}'"#,
            ),
        );
        assert_eq!(a.updated_output.as_deref(), Some("换过的"));
        assert_eq!(a.title.as_deref(), Some("标题"));
        assert_eq!(a.updated_input, Some(serde_json::json!({"command":"ls"})));
        assert_eq!(a.messages, vec!["注意"]);
        let mut merged = a;
        merged.merge(decode(
            "PostToolUse",
            "x",
            &run(r#"echo '{"hookSpecificOutput":{"updatedMCPToolOutput":{"n":1}}}'"#),
        ));
        assert_eq!(
            merged.updated_output.as_deref(),
            Some("换过的"),
            "先给的算数"
        );
        let mcp = decode(
            "PostToolUse",
            "x",
            &run(r#"echo '{"hookSpecificOutput":{"updatedMCPToolOutput":{"n":1}}}'"#),
        );
        assert_eq!(mcp.updated_output.as_deref(), Some(r#"{"n":1}"#));
        let denied = decode(
            "PermissionRequest",
            "x",
            &run(
                r#"echo '{"hookSpecificOutput":{"decision":{"behavior":"deny","message":"不行"}}}'"#,
            ),
        );
        assert_eq!(denied.decision, Decision::Deny("不行".into()));
        let compact = decode("PreCompact", "x", &run("echo '只留结论'"));
        assert_eq!(compact.context, vec!["只留结论"]);
    }

    #[test]
    fn env_file_takes_plain_assignments_only() {
        let (vars, skipped) = parse_env_file(
            "# 注释\nexport A=1\ndeclare -x B='x y'\nC=\"plain\"\nexport PATH=\"$PATH:/x\"\nsource ~/.envrc\n\n",
        );
        assert_eq!(
            vars,
            vec![
                ("A".to_string(), "1".to_string()),
                ("B".to_string(), "x y".to_string()),
                ("C".to_string(), "plain".to_string()),
            ]
        );
        assert_eq!(skipped, vec!["export PATH=\"$PATH:/x\"", "source ~/.envrc"]);
    }

    #[test]
    fn a_broken_or_slow_hook_does_not_block() {
        let o = decode("Stop", "boom", &run("echo oops >&2; exit 1"));
        assert!(o.block.is_none());
        assert!(o.errors[0].contains("退出码 1"), "{:?}", o.errors);
        let dir = std::env::temp_dir();
        let slow = run_command(
            "sleep 5",
            &serde_json::json!({}),
            &dir,
            &dir,
            Duration::from_millis(200),
        );
        assert!(slow.timed_out);
        assert!(decode("Stop", "sleep", &slow).errors[0].contains("超时"));
    }
}
