# hooks 桥接（Claude Code / Codex 格式）

已经写好的 Claude Code / Codex command hook 拿来就能在 Dock 里跑，不用学 Rhai。
引擎（配置、执行、信任记录）在 `dock-bus/dock-guardrail/src/hooks/`，插件在
`dock-harness/dock-plugins/src/hooks_bridge/`（`hooks-bridge` + `/hooks` 命令 `command-hooks`），语义照 DSH 的 `hooks-claude-code` / `hooks-codex` 对齐。
它是插件控制点表的又一种「脚本语言」：每个 hook 事件挂在一个控制点或观察者上，和 Rhai 插件
用的是同一套效果（见技能 `dock-harness` 的 `references/plugins/hooks.md`）。要 Dock
独有的东西（卡片、定时器、叫醒 agent、问模型）就写 Rhai 插件，见技能
`dock-harness`（`references/plugins.md`）。

## 读哪些文件

| 文件 | 格式 | 什么时候读 |
| --- | --- | --- |
| `~/.dock/hooks.json` | Dock | 一直 |
| `<项目>/.dock/hooks.json` | Dock | 一直（第一次跑之前要点头） |
| `~/.claude/settings.json` 的 `hooks` | Claude Code | `[hooks] claude_code = true` |
| `<项目>/.claude/settings.json`、`settings.local.json` | Claude Code | 同上（第一次跑之前要点头） |
| `~/.codex/hooks.json` | Codex | `[hooks] codex = true` |
| `<项目>/.codex/hooks.json` | Codex | 同上（第一次跑之前要点头） |

- 开关只认**用户级** `~/.dock/config.toml`：项目配置能打开的话，克隆来的仓库就能让自己
  的 hooks 在本机跑起来。
- `<项目>` 是这一页会话的工作目录。文件每次触发时现读，改了马上生效。
- 三家外形一样：`{ "hooks": { "<事件>": [ { "matcher": "…", "hooks": [ { "type":
  "command", "command": "…", "timeout": 秒 } ] } ] } }`。Dock 的 `hooks.json` 也可以
  直接是事件表。
- 只跑 `command` 类型；`http` / `prompt` / `agent` / `mcp_tool` 跳过，`/hooks` 里列出来。
  `async: true` / `asyncRewake: true` 的放后台跑，见下面「后台跑」。Dock 没有对应时机的事件（`PreModelSwitch`、`Elicitation`、`TaskCreated`、
  `WorktreeCreate`、`FileChanged`、`Setup`……）也跳过并列出来。

## 项目文件要点头

项目里的 hooks 文件就是一串会在本机跑的 shell 命令。第一次有命令要跑时，在这一页弹确认
（列出要跑的命令），**自动批准和「始终允许」都不算数**。点了头按「路径 + 内容指纹」记在
`$DOCK_HOME/hooks-trust.json`，文件内容一改就重新问；这个进程里拒过的不再问。用户目录下
的文件不问。确认框里每条命令后面写着它的超时（没写 `timeout` 的是默认 600 秒），一条卡住会
挡这一轮那么久。项目自带的插件（`.dock/plugins/<id>/`）同样要先点头，见
[`docs/tools/cordis.md`](tools/cordis.md)；项目自带的 `config.toml` 和 `lsp.json` 也是，见
[`docs/PROJECT-TRUST.md`](PROJECT-TRUST.md)。

## 时机

| hook | Dock 的时机 | matcher 对着什么 | 能做什么 |
| --- | --- | --- | --- |
| `SessionStart` | 一段会话第一次采样前（`session/start`）；压缩成功后再跑一次 | `startup` / `resume` / `clear` / `fork` / `compact` | stdout / `additionalContext` 作为上下文；`sessionTitle` 起标题；`CLAUDE_ENV_FILE` 定之后命令的环境变量 |
| `UserPromptSubmit` | 用户消息进来、第一次采样前（`agent/pre-step`） | 不看 | 退出码 2 / `decision: block` 拦下这一轮；stdout / `additionalContext` 作为上下文；`sessionTitle` 起标题 |
| `PreToolUse` | 工具跑之前（`tools/pre-execute`） | 工具名 | 退出码 2 / `deny` 拒绝；`ask` 要用户点头（自动批准下也问）；`updatedInput` 改参数；`additionalContext` 下一次采样前送进去 |
| `PermissionRequest` | 权限门要问人之前（`permission/request`） | 工具名 | 退出码 2 / `decision.behavior: deny` 替用户拒，不弹框，`message` 回给模型 |
| `PermissionDenied` | 「始终拒绝」或没人看着时等审批超时（`permission/denied`） | 工具名 | 只报 |
| `PostToolUse` | 工具跑完、没出错（`tools/execute`） | 工具名 | `updatedToolOutput`（或 `updatedMCPToolOutput`）换掉结果；退出码 2 / `block` 的理由和 `additionalContext` 补在结果后面 |
| `PostToolUseFailure` | 工具跑完、出错了（`tools/execute`） | 工具名 | 退出码 2 / `block` 的理由和 `additionalContext` 补在结果后面 |
| `PostToolBatch` | 一步的工具都跑完、下一次采样前（`agent/step-end`） | 不看 | 退出码 2 / `block` 停下这一轮；`additionalContext` 下一次采样前送进去 |
| `Stop` / `SubagentStop` | 回合想结束时（`agent/turn-end`） | 不看 | 退出码 2 / `block`，或给 `additionalContext`：接着干，理由给模型看 |
| `SubagentStart` | 分出子代理之前（`session/spawn`） | 子代理类型 | `additionalContext` 进子代理的提醒 |
| `PreCompact` | 压缩开始之前（`compact/pre`） | `manual` / `auto` | 退出码 2 / `block` 拦下（上游报超长后的恢复拦不住）；stdout / `additionalContext` 补给写摘要的模型 |
| `PostCompact` | 压缩成功之后（`compact/post`） | `manual` / `auto` | 只报 |
| `PostModelSwitch` | 这一页换了模型 / 强度 / 预设，下一次采样前（`model/switch`） | 新模型 | `additionalContext` 送进去 |
| `Notification` | 审批进了队、`ask_user_question` 提了问、MCP 要用户输入、主会话一轮跑完（`notify`） | `permission_prompt` / `question` / `elicitation_dialog` / `idle_prompt` | 只报，后台跑 |
| `StopFailure` / `Interrupt` | 主会话一轮失败 / 被用户停了 | `unknown` / `user` | 只报，后台跑 |
| `SessionEnd` | 一段会话结束：清空、换成别的会话、关页、退出（`session/end`） | `clear` / `resume` / `other` / `prompt_input_exit` | 只报；就地跑，所有命令一共最多 1.5 秒 |

- **工具名**两种都认：Claude 的叫法（`Bash` `Read` `Write` `Edit` `Glob` `Grep` `LS`
  `WebFetch` `WebSearch` `Task` `TodoWrite`，MCP 工具 `mcp__<server>__<tool>`）和 Dock 的
  （`bash` `read_file` …）。`tool_input` 里照 Claude 的键名补一份（`file_path`、`content`）；
  `updatedInput` 交回来的按 Claude 键名写也认，改回 Dock 的键名。
- **matcher**：Claude Code / Dock 是整串匹配（`Edit|Write`、`mcp__github__.*`），Codex 是不
  锚定的正则。空或 `*` = 全部。
- **合并**：同一个事件上的命令按配置顺序一条条跑，结论取最严（deny > ask > allow），上下文
  按顺序攒，`updatedInput` / `updatedToolOutput` / `sessionTitle` 先给的算数。`allow` 不会绕过
  Dock 的权限门——hook 只能收紧，不能放宽。`PreToolUse` 一次只落一个结论：拒 > 问人 > 改参数
  （要问人时不悄悄改掉用户要批准的东西）。
- **标题**：同用户改名。`UserPromptSubmit` 每一轮都能改，`SessionStart` 在会话开始时改，
  后改的盖掉先改的。
- **Stop 防转圈**：stdin 里有 `stop_hook_active`（上一次就是被 Stop hook 拦回去的）；
  hook 自己该据此放行。宿主兜底：一轮最多续 8 次。

## stdin 与环境

```json
{ "session_id": "…", "transcript_path": "", "cwd": "<项目>", "hook_event_name": "PreToolUse",
  "tool_name": "Bash", "tool_input": { "command": "…" } }
```

各事件另有的字段：

| hook | stdin 里另有 |
| --- | --- |
| `PreToolUse` / `PermissionRequest` | `tool_name`、`tool_input` |
| `PostToolUse` | `tool_name`、`tool_input`、`tool_response: { output, is_error }` |
| `PostToolUseFailure` | `tool_name`、`tool_input`、`error`（工具的输出） |
| `PermissionDenied` | `tool_name`、`tool_input`、`reason`（`始终拒绝` / `等审批超时`） |
| `PostToolBatch` | `tool_calls`（这一步跑了的工具名） |
| `UserPromptSubmit` | `prompt` |
| `SessionStart` | `source` |
| `Stop` / `SubagentStop` | `stop_hook_active`、`last_assistant_message`（`SubagentStop` 另有 `agent_id`） |
| `SubagentStart` | `agent_id`、`agent_type` |
| `PreCompact` / `PostCompact` | `trigger`（`PreCompact` 另有 `custom_instructions`：用户在 `/compact` 后面写的） |
| `PostModelSwitch` | `model`、`previous_model`、`effort`、`previous_effort`、`preset` |
| `Notification` | `message`、`notification_type`、`title` |
| `StopFailure` | `error` |
| `SessionEnd` | `reason` |

`transcript_path` 是空串（Dock 的会话日志不是 Claude 的 transcript 格式，DSH 也这样）。
环境变量 `CLAUDE_PROJECT_DIR` / `DOCK_PROJECT_DIR` 都是项目目录，进程在项目目录里跑。

`timeout` 支持小数秒，最多 86400 秒（24 小时，避免阻塞一轮无限等待），最小可表示值为
1 纳秒。正数超限或换算后为 0 时，只跳过那条命令并记警告，不回退到默认值执行。
未填、非数字或非正数仍沿用默认 600 秒。

## 失败

- 退出码 2：拦下，stderr 是理由。
- 其它非零退出码、起不来、超时（默认 10 分钟，`timeout` 改；超时连同子进程一起杀）：不拦，
  记一行 `[hooks] …` 到 stderr。hook 坏了不该让 agent 停摆。
- `{"continue": false}`：记一句，不据此停掉会话（和 DSH 一样）。
- `systemMessage`：记成这一页的一条通知给人看（不进模型上下文）。

## 后台跑（`async` / `asyncRewake`）

命令后面写 `"async": true`，它就在后台跑，不挡这一步；回答一律不看（拦不住、改不了结果）。
写 `"asyncRewake": true` 也在后台跑，但**退出码 2** 时把 stderr（没有就 stdout）交给模型：
正在跑的一轮下一次采样前带上，空闲的主会话被叫醒开一轮（一页 5 秒内最多叫醒一次，多的
等下一轮）。通过了什么都不发生，不花 token。

```json
"PostToolUse": [ { "matcher": "Edit|Write", "hooks": [
  { "type": "command", "command": "npx tsc --noEmit >&2 || exit 2", "asyncRewake": true } ] } ]
```

- **不堆积**：同一页、同一个事件、同一条命令同时只跑一份。还在跑时又触发的，只记最新的
  那一次，跑完补一次——连改十个文件只多跑一次检查，查的是最后的样子。
- **不留尾巴**：Dock 退出、插件卸下时，还在跑的连同子进程一起杀掉。`timeout` 照常算。
- **例外**：`Interrupt` 上的 async 不算数（同 Claude Code）；`SessionEnd` 上的照常在那 1.5 秒里
  同步跑（进程马上要退了，放后台也跑不完）。后台跑的拿不到 `CLAUDE_ENV_FILE`。
- 确认框和 `/hooks` 里标着哪几条是后台跑的。

## `CLAUDE_ENV_FILE`

`SessionStart` 的命令拿得到环境变量 `CLAUDE_ENV_FILE`：一个文件路径，往里追加
`export NAME=value` 行，这段会话里之后 `bash` 跑的每条命令都带上这些变量（清空、恢复后
重来，`SessionStart` 会再跑一次）。

```bash
echo 'export NODE_ENV=production' >> "$CLAUDE_ENV_FILE"
```

和 Claude Code 不同：Dock **不在每条命令前执行这个文件**，只读一行一个的普通赋值——
`export NAME=value`、`declare -x NAME=value`、`NAME=value`，值不带引号、单引号、或不含
`$` `` ` `` `\` 的双引号（同 Claude Code 给 PowerShell 的读法）。`source …`、
`export PATH="$PATH:…"`、`direnv export bash` 的输出这类行不认，每行记一句警告。审计开着时
它的代理变量排在后面，同名的以审计为准。

## 看生效了哪些

`/hooks`：每个文件、格式、命令数、信任状态、警告，以及 Claude Code / Codex 开关怎么打开。
