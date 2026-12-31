# host.on：观察会话、插提醒、拦流程

`host.on(名字, 回调)` 挂两类东西：

- **观察者**：只看、不改流程，返回值忽略，任何插件都能挂。除了 `session/end`，都是异步的：同一个观察者的事件按发出的先后一条跑完再跑下一条，不同观察者之间不保证先后：
  `session/event`、`session/entry`（会话日志）、`session/end`、`notify`、`job/finished`、`subagent/changed`、
  `compact/finished`、`permission/denied`，见下面「观察者」。
- **控制点**：agent 循环里让插件插手的地方，下表全部。回调收到一张 map，回 `()` = 没意见，
  回表里写的形状 = 改这一步。表里的形状按 JSON 写，Rhai 里 map 是 `#{ }`。

标「插件目录装的」的控制点能否决流程，只给插件目录里的插件（启动 / 开项目时自动装、设置里启用、
`cordis_plugin reload`）；门是「加载这个插件」本身：reload 要用户确认，确认框里列着它挂了哪些钩子。
程序侧直接 define 的包（测试、内部用）打不开，会报 `only available to plugins loaded from a plugins directory`。

不需要 `inject`。

<!-- control-points:begin（由 control::markdown_table 生成，别手改） -->
| 控制点 | 谁能用 | 时机 | 收到 | 返回 |
| --- | --- | --- | --- | --- |
| `agent/pre-step` | 插件目录装的 | 用户的消息进来、这一轮第一次采样之前 | `{ user, identity, main }` | `{ deny: "理由" }`（或只回理由字符串）拒掉这一轮；`{ context: [条目] }` 随这条消息送进去（条目同 agent/step-start；拒掉的一轮、直接跑工具的命令不落）；`{ title: "…" }` 给这段会话起标题（同改名：同一个钩子上先定的算数，后跑的钩子盖掉先跑的） |
| `system-prompt/assemble` | 插件目录装的 | 拼系统提示时（每次采样前，结果按内容缓存） | `{ tools }` | 字符串 = 加一段；`{ sections: [{ id, order, body }], base: 正文, replace: 正文 \| { id, body }, suppress: [id] }`（Dock 的段：base、persona、collab，外加 hook:<插件 id>） |
| `session/start` | 任何插件 | 一段会话第一次采样之前，只发一次（新开、恢复、清空之后、分出来；在这一步的 agent/step-start 之前） | `{ source: startup \| resume \| clear \| fork, identity, main, session_id, preset, cwd }` | 字符串 = 插一条 <system-reminder>；`{ context: [条目], title: "…", env: { 名字: 值 } }`：条目同 agent/step-start；title 给这段会话起标题（同改名：同一个钩子上先定的算数，后跑的钩子盖掉先跑的）；env 是这段会话里之后每条命令都带上的环境变量（只认插件目录装的插件；清空、恢复后重来） |
| `model/switch` | 任何插件 | 这一页换了模型、推理强度或预设：下一次采样前发现，问一次（在这一步的 agent/step-start 之前；llm/request 临时换的不算） | `{ identity, main, from: { model, effort, preset }, to: { model, effort, preset } }` | 字符串 = 插一条 <system-reminder>（告诉新模型些什么）；`{ context: [条目] }`（条目同 agent/step-start） |
| `agent/step-start` | 任何插件 | 回合里每次采样之前 | `{ step, identity, main }` | 字符串 = 这次采样前插一条 <system-reminder>；`{ context: [{ id, place: preamble \| tail, order, body, refresh: every \| changed \| replace \| once, marker }], suppress: [id 或 前缀*] }` |
| `llm/request` | 插件目录装的 | agent 循环里每次采样之前（agent/step-start 之后、请求发出之前；出错恢复的重发、收尾记账那一步也算） | `{ step, identity, main, model, effort（不改会用的）, tools（这一次的工具名）, used_tokens, window, has_images, recovering（在出错恢复里重发） }` | `{ model, effort, max_output_tokens }` 只改这一次采样，每一项先定的算数。model 要是模型目录里有的，没有就不算数；recovering 时换模型不算数（备用模型优先）。工具表改不了（冻结的，按步改会打掉前缀缓存） |
| `llm/stream` | 插件目录装的 | agent 循环里一次采样的输出收齐之后（压缩摘要、智能授权、记忆整理、host.llm 这些旁路采样不经过这里） | `{ text, tool_calls（工具名）, identity, main }` | 字符串 = 换掉这次回答的正文 |
| `agent/request-error` | 插件目录装的 | 一次采样失败、还没出正文时（一轮最多自动恢复 4 次；前面的插件已经定了办法就不再叫后面的） | `{ kind: rate_limit \| quota_exceeded \| context_window \| payload_too_large \| auth \| unsupported \| overloaded \| timeout \| transport \| empty_response \| circuit_open \| invalid_request, retry_after_ms, error, model, primary_model, tried_models, has_images, attempt, identity, main }` | `"retry"` 原样重发、`"compact"` 压缩后重发、`"strip_images"` 去掉图片重发、`{ switch_model: "模型 id" }` 换模型重发；插件先于 Dock 自带的恢复（轮换订阅账号、备用模型、上下文超了先压缩、413 去图）表态，回 () 才轮到自带的；先定的算数 |
| `tools/pre-execute` | 插件目录装的 | 一次工具调用跑之前 | `{ called（模型叫的名字）, name（改道后真正要跑的）, arguments（JSON 文本）, args（解析好的，解不开是 null）, identity, main }` | `{ deny: "理由" }`（或只回理由字符串）拒掉；`{ ask: "理由" }` 要用户点头（自动批准也问）；`{ rewrite: { name, arguments } }` 改道。脚本出错或回错形状时，这次要过权限门的调用一律问人 |
| `permission/request` | 插件目录装的 | 权限门决定要问人之前（自动批准、始终允许、智能授权直接放行的到不了这里；装插件那条不经过它） | `{ name, arguments, args, key（权限键）, summary, mode: ask \| smart \| allow, why（为什么要问人：智能授权的理由、插件要求确认、只读场景）, unattended（定时任务、没人看着）, identity, main }` | `{ deny: "理由" }`（或只回理由字符串）不问了直接拒；`{ note: "…" }` 在审批框里补一句。不能替用户点头：hook 只能收紧，不能放宽 |
| `tools/execute` | 插件目录装的 | 一次工具调用跑完、结果交给模型之前（已经跑过了，拦不住） | `{ name, call_id, arguments, args, content, is_error, identity, main }` | 字符串 = 换掉模型看到的结果（裁剪、脱敏、摘要） |
| `agent/step-end` | 任何插件 | 一步的工具结果都落完（或一次只有推理的空采样）之后、下一次采样之前 | `{ step, identity, main, kind: tools \| empty, tools, empty_streak, repeat_run, repeat_tool, repeat_class: tight \| normal \| noop }` | 字符串 = 下一次采样前插一条提醒；`{ context: [条目], stop: "理由" \| { reason, id, order }, suppress: [id] }`（Dock 的票：loop.empty、loop.stationary） |
| `agent/turn-end` | 任何插件 | 模型回了正文、回合想结束时（用户已经排了下一条消息就不问） | `{ text, rounds, identity, main }` | 字符串 = 插一条提醒、接着干；`{ keep_working: "理由" \| { reason, only_tools: [工具], order, id }, suppress: [id] }`（带 only_tools 只再采一步、只给这几颗工具；Dock 的票：todo.bookkeeping、diagnostics、goal.continue、hooks.stop） |
| `compact/pre` | 插件目录装的 | 压缩开始之前（手动 /compact、到门槛的自动压缩、上游报上下文超长后的恢复） | `{ trigger: manual \| auto \| overflow, extra（用户在 /compact 后面写的）, used_tokens, window, identity, main }` | `{ instructions: "…" }` 补给写摘要的模型的说明（拼在用户写的后面）；`{ deny: "理由" }` 拦下：手动的报给用户，自动的这一轮不再自动压；overflow 拦不住（拦了这一轮只能失败），只认 instructions |
| `compact/post` | 任何插件 | 压缩成功之后、下一次采样之前 | `{ trigger: manual \| auto \| overflow, before_tokens, after_tokens, identity, main }` | 字符串 = 插一条 <system-reminder>；`{ context: [条目] }`（条目同 agent/step-start），落在压缩后的新历史里。Dock 自带的规约、记忆、目录压缩后本来就会补回去 |
| `session/spawn` | 插件目录装的 | 分出子代理 / 独立会话之前 | `{ kind: subagent \| independent, parent, identity, agent, context: fork \| empty, read_only, cwd, git, isolate, reminder（isolate / reminder 是前面已经给的决定） }` | `{ isolate: 布尔, reminder: "…" }` 改决定：要不要给它单独的 git 工作树、给它一条什么提醒（reminder 写非字符串 = 去掉） |
<!-- control-points:end -->

这张表和 `cordis_inspect what: "events"`、`cordis_inspect what: "builtins"` 里 `host.on` 那几行是同一份来源，
和 Dock 的代码一起变。

### `session/event`

```rhai
host.on("session/event", |line| {
    if line.starts_with("turn-end\t") { store.turns += 1; }
});
```

`line` 的形状：`user\t…` / `assistant\t…` / `tool\tname` / `reminder\t…` /
`turn-end\tcompleted|cancelled|failed`（每个结束的回合一条）。

- 只观察，不是拦截。
- 回调里不要再写 `Sessions`。

### `session/entry` —— 结构化的会话事件

和 `session/event` 一样异步、按顺序、只观察，但给的是 map，并且带页身份：

| `kind` | 字段 |
| --- | --- |
| `user` | `text` |
| `assistant` | `text`、`tool_calls`（`[#{ name, arguments, args }]`）、`error`、`model`、`usage`（`#{ prompt_tokens, completion_tokens, cached_prompt_tokens, cache_creation_prompt_tokens, reasoning_tokens }` 或 `()`）、`cache_hit`（0–1）、`elapsed_ms`、`cost_usd` |
| `tool` | `name`、`call_id`、`arguments`、`args`、`content`、`is_error` |
| `reminder` | `text` |
| `notice` | `level`、`title`、`body` |
| `turn-end` | `status`、`error` |

每条都有 `identity`、`main`、`replay`（打开旧会话时回放的那些是 `true`，统计时跳过）。
`assistant` 一次采样只来一条（采样收尾时），流式中途不发；`elapsed_ms` 是这一次请求花的毫秒数。
做成本 / 缓存命中统计、复盘每一步用它。

- `usage` 各家模型算法一样：`prompt_tokens` 是全部输入，命中缓存的和写缓存的**已经含在里面**；
  `completion_tokens` 含思考的（`reasoning_tokens`）。没命中缓存的输入 =
  `prompt_tokens - cached_prompt_tokens - cache_creation_prompt_tokens`。`cost_usd` 没有价格时是 `()`。
- 只有对话里的请求：起标题、压缩、`host.llm` 的不在这里，加起来会比账单少一点。
- 处理器里 `host.view` / `host.history` 读的、`host.call_tool` 跑在的，都是**这一条所在的那个会话**
  （`host.view("session").session` 是它的会话 id，名字在 `host.session_list()` 的 `title`）。
- 「今天开过哪些会话」没有现成的：`host.session_list()` 只有开着的，也不带时间。要就在这里自己记。
- 子代理的条目 `main` 是 `false`，没有自己的页：视图是 `()`，历史是空的，查不出是哪个会话、哪个项目的。
  只记本项目的账时单独列一行「子代理」，别悄悄丢掉。

### 其它观察者

| 名字 | 什么时候 | 收到 |
| --- | --- | --- |
| `session/end` | 一段会话结束：页关掉、`/new` 清空、`/resume` 换成别的会话、进程退出。子代理不发；空的会话不算一段 | `#{ reason: close\|clear\|resume\|exit, identity, main, session_id }` |
| `notify` | 有事在等人：审批进了队、`ask_user_question` 提了问、MCP 服务器要用户输入（只在进队时发一次）；主会话一轮正常跑完、等下一句（`idle`，`summary` 是这一轮回答的开头） | `#{ kind: permission\|question\|elicitation\|idle, identity, main, summary }` |
| `job/finished` | 一条后台任务跑完（后台 bash、转入后台的命令、monitor） | `#{ id, identity, session_id, command, description, monitor, end: exited\|signaled\|killed\|spawn_failed\|expired, exit_code, elapsed_ms, ending }` |
| `subagent/changed` | 子代理出现了、开始跑、空闲、结束 | `#{ id, identity（派它的会话）, main, agent, description, status: running\|idle\|completed\|failed\|cancelled }` |
| `compact/finished` | 一次压缩结束：成功、失败、被取消、被插件拦下都发 | `#{ trigger: manual\|auto\|overflow, status: completed\|failed\|cancelled\|denied, error, before_tokens, after_tokens, identity, main }` |
| `permission/denied` | 权限门拒了一次调用：用户点了拒绝（`user`）、「始终拒绝」（`rule`）、没人看着时等审批超时（`timeout`）、插件在 `permission/request` 上替用户拒（`plugin`，`reason` 是理由） | `#{ identity, main, name, arguments, args, key, by: user\|rule\|timeout\|plugin, reason }` |

```rhai
host.on("notify", |n| {
    // 等人的事推到手机上（http_request 见 http.md；主机名写进 plugin.toml 的 [permissions] http 就不再逐次问）。
    if n.main { http_request(#{ url: "https://ntfy.sh/my-dock", method: "POST", body: n.kind + "：" + n.summary }); }
});
```

- `session/end` **就地跑完**才往下走：进程退出时异步的来不及跑。所以回调要快，别在里面问模型。
  清空、关页时它跑在会话被换掉之前，`host.view("session")` 读到的还是结束的那一段。
- 用户中断、请求出错导致的结束不另开名字：`session/entry` 的 `turn-end` 带着 `cancelled` / `failed`。

### `session/start`

- 一段会话只发一次，在它第一次采样之前、这一步的 `agent/step-start` 之前。清空、恢复之后再发一次。
- `source`：`startup` 新开、`resume` 接着以前的会话（`/resume`、打开归档、复活子代理）、`clear` 清空之后、
  `fork` 从别的会话分出来（带着它的历史）。
- 回的条目和 `agent/step-start` 一样解析；只想给这段会话一份固定背景就用 `refresh: "once"`。
- `title`：给这段会话起标题，同用户改名。同一个钩子上先定的算数；`agent/pre-step` 也能起，
  后跑的盖掉先跑的（pre-step 在 session/start 前面）。
- `env`：这段会话里之后 `bash` 跑的每条命令都带上的环境变量（写在命令前面的 `export`，登录 shell 的
  profile 盖不掉）。只认插件目录装的插件；名字不合法的记一笔跳过；清空、恢复后重来（session/start
  会再发一次，要的话再给）。审计开着时出口代理的变量排在后面，改不掉。

```rhai
host.on("session/start", |s| {
    if s.source == "startup" { #{ title: "在 " + s.cwd + " 干活", env: #{ NODE_ENV: "development" } } }
    else { () }
});
```

### `model/switch`

- 这一页换了模型、推理强度或预设（用户在设置里换的，子代理是委派覆写），下一次采样前问一次，
  在这一步的 `agent/step-start` 之前。`llm/request` 临时换的不算；一段会话的第一步只记下来，不问。
- 回的条目和 `agent/step-start` 一样解析，落在回答之前——告诉新模型些什么：

```rhai
host.on("model/switch", |m| {
    if m.main && m.to.model != m.from.model {
        "<system-reminder>\n刚从 " + m.from.model + " 换成了 " + m.to.model + "，前面的计划照旧。\n</system-reminder>"
    } else { () }
});
```

### `agent/step-start`

- `step` 从 0 数，turn-end 续跑时继续累加；所以「每回合一次」的状态在 `step == 0` 时重置。
- `main` 为 `false` 是子代理的回合。

### `agent/turn-end`

- 用户已经排了下一条消息时，宿主**整个跳过**这个钩子：方向盘在用户手里。
- 子代理的回合也会调：提醒落在那个子代理自己的记录里。只管主会话就看 `main`。

## 效果 map：和 Dock 自己的注入同一套

Dock 自己往上下文里放的东西（规约、记忆、目录、名册、待办催办、目标自查……）都是
**带 id 的条目**，插件用的是同一种，所以内置能做的插件都能做，也能按 id 压掉内置的。

### `agent/step-start` 回 `#{ context, suppress }`

```rhai
host.on("agent/step-start", |s| {
    #{
        context: [#{
            id: "team.rules",          // 稳定名；suppress 按它压
            place: "preamble",          // preamble = 整场对话的背景；tail（默认）= 对这一步的催办
            order: 6,                   // 同一位置内的先后（内置：规约 5、记忆 7、待办 10…）
            refresh: "changed",         // 见下表；默认 every
            body: "<system-reminder>\n# 团队规矩\n……\n</system-reminder>",
        }],
        suppress: ["todo.watch"],       // 压掉这一步里 id 对得上的条目（全名或 前缀*）
    }
});
```

| `refresh` | 什么时候真的进历史 |
| --- | --- |
| `every` | 每次都进（催办） |
| `changed` | 和模型看得到的历史里**最近一份副本**不同才进：会话开始、内容变了、压缩吃掉副本、`/resume` 回放旧版都会补，没变就不重发（不浪费缓存） |
| `replace` | 发过副本、且这次不同才进（撤回说明） |
| `once` | 整段会话发过一次就不再发（压缩后也不补） |

认副本靠正文开头：默认是正文的标题行（以 `<system-reminder>` 开头时取头两行），所以
**标题行要稳定**；也可以给 `marker: "开头文本"`（或数组）。

`preamble` 条目在会话还没向模型发过请求时排在第一条用户消息**之前**（新会话请求头
逐字节相同，跨会话命中前缀缓存），之后和 `tail` 一样追加在尾部。

内置条目的 id：`instructions`、`memory`、`environment`、`environment.date`、`user-edits`、`mcp-apps.context`、
`mcp-apps.views`、`todo.carried`、`todo.watch`、`skills.listing`、`skills.added`、
`workflows.listing`、`workflows.added`、`subagents.roster`、`subagents.team`、`subagents.checkin`、
`chat.projects`、`tools.on_demand`、`mcp.catalog`、`mcp.instructions`、`goal.checkin`、`hooks.context`、`diagnostics`；脚本回字符串时是 `plugin:<插件id>`。

其中规约、记忆、环境信息、两份目录、名册、日常聊天背景、按需工具名单、MCP 工具清单、代码检查都是 **Dock 自带的 `harness` 插件**排的
（源码在 `$DOCK_HOME/bundled/plugins/harness/source.rhai`），和你写的插件用的是同一套 API。想改其中一样：

- 只换一条：自己的插件 `suppress` 掉那个 id，再给自己的一条（换个 id，不然一起被压）；
- 整个部分不要：关掉它的开关——GUI 侧栏「插件」→ harness →「配置」，或 `/cordis set harness <部分> false`。
  部分有 `system-prompt`、`instructions`、`memory`、`environment`、`listings`、`roster`、`chat`、`on-demand`、`mcp`、`diagnostics`、`loop-guard`、`workspace`；
- 别为了改一处就把整份复制到 `~/.dock/plugins/harness/`：那份盖住自带的之后，不再跟着 Dock 更新。

预设的 `plugins` 名单管不住 `harness`。停用整颗，系统提示、规约、记忆这些就都没有了。改仓库里的自带源码、不想重编时，设
`DOCK_BUNDLED_DIR` 指向 `dock-plugins/src/runner/builtin/`，再 `cordis_plugin reload harness`。

### `agent/turn-end` 回 `#{ keep_working, suppress }`

```rhai
host.on("agent/turn-end", |e| {
    if e.rounds > 0 { return (); }
    #{
        keep_working: #{ reason: "<system-reminder>先把清单记完</system-reminder>", only_tools: ["todo_write"] },
        suppress: ["todo.bookkeeping"],
    }
});
```

- `keep_working: "理由"` = 接着干；`#{ reason, only_tools, order, id }` 带 `only_tools` 是**记账票**：
  只再采一步、只给这几颗工具，然后收尾（和内置待办记账同一种）。
- 键叫 `keep_working` 不叫 `continue`：`continue` 是 Rhai 关键字，map 字面量里当不了键。
- 内置的票：`todo.bookkeeping`、`goal.continue`、`hooks.stop`；`suppress` 压掉它们就不参选。

### `agent/step-end` 回 `#{ context, stop, suppress }`：换掉「卡住了」的判断

循环只数事实，放进载荷：`kind`（`"tools"` / `"empty"`：只有推理、没有正文也没有工具调用）、
`tools`（这一步调了哪些）、`empty_streak`（连着几次空采样）、`repeat_run`（和前面连着
几步一模一样，参数键序不算变化）、`repeat_tool`、`repeat_class`（`"tight"`：全是
`read_file` / `todo_write`；`"noop"`：只有一颗 `bash true`；其余 `"normal"`）。

内置策略是两张带 id 的票（提醒条目和停下票同 id）：

| id | 默认 |
| --- | --- |
| `loop.empty` | 空采样前两次提醒「把工具调用发出来」，第 3 次停下 |
| `loop.stationary` | tight 第 4 次提醒、第 8 次停；normal 第 8 次提醒、第 12 次停；noop 第 4 次停 |

```rhai
host.on("agent/step-end", |e| {
    if e.kind != "tools" { return (); }
    if e.repeat_run >= 5 { return #{ stop: "同一步重复 5 次，停下", suppress: ["loop.stationary"] }; }
    #{ suppress: ["loop.stationary"] }
});
```

- `stop: "理由"`（或 `#{ reason, id, order }`）= 停下这一轮：理由记成这一轮的失败原因，不进模型历史；
  不跑 `agent/turn-end`，也不排目标续跑。
- 压得掉内置票，压不掉循环的**兜底上限**（空采样 10 次、相同 32 步）：策略写错了也不会无限空转。

### `system-prompt/assemble` 回 `#{ base, replace, sections, suppress }`（插件目录里的插件）

```rhai
host.on("system-prompt/assemble", |p| {
    #{ sections: [#{ id: "team.persona", order: 1, body: "你是团队的发布助手。" }], suppress: ["persona"] }
});
```

- `sections`：加段，`#{ id, order, body }`。
- `base: "正文"`：设基座（头部）。预设的整份替换照样盖过它。
- `replace: "正文"` 或 `#{ id, body }`：整份替换头部（`id` 是 `/context` 里这一段的名字，默认 `base`）。
- `suppress`：压掉段（`base` 也算）。压掉 `base` 后剩下的段照样空一行连起来。

产品里的系统提示整份是自带插件 `harness` 拼的：基座正文写在它的脚本里，人设和协作方式读
`host.view("preset")`。段：`base`、`memory`（10）、`agents`（12）、`persona`（20；`replace_prompt` 时整份替换，段名 `persona-replace`）、
`collab`（22），再加磁盘插件的 `hook:<插件id>`。想改系统提示：自己的插件回
`#{ base: "正文" }`，它盖得住自带的，不用关掉什么。

## 读状态：`host.view(name)`

钩子里要知道「现在什么情况」，读只读视图（按这段代码替哪一页跑取那一页的；没有就是 `()`）：

| 视图 | 字段 |
| --- | --- |
| `session` | `identity`、`main`、`session`、`cwd`、`root`、`home`、`preset`（`#{ id, name }`）、`model`、`window`、`turns` |
| `todos` | `items`（`[#{ id, content, status, priority }]`）、`total`、`open`、`settled`、`revision` |
| `goal` | `active`、`paused`、`present`、`completed`、`objective`、`status`、`requests`、`elapsed_ms`、`owner` |
| `preset` | `id`、`name`、`replace_prompt`、`persona`（要放进系统提示的那份：`<persona>…</persona>` 段，或 `replace_prompt` 时的整份正文；没有是 `()`）、`collab`（协作方式段或 `()`） |
| `instructions` | `body`（拼好的规约块，`()` = 没有可读的 AGENTS.md）、`marker`、`layers`（`[#{ label, path, text }]`，各层原文）、`budget_chars` |
| `memory` | `enabled`、`rules`（怎么读写，固定，进系统提示）、`body`（目录和索引；没开时这两个都是 `()`）、`marker`（认完整一份的开头）。模型看得到的记忆提醒不在这份视图里：自带的 `harness` 用 `host.history(#{ kind: "reminder", prefix: "<system-reminder>\n# 长期记忆" })` 还原索引，只发变了的条目 |
| `environment` | `cwd`、`git`（在不在 git 仓库里）、`os`、`shell`、`date`（本机时区的今天，`2026-12-30`） |
| `chat` | `chat`（是不是日常聊天页）、`home`、`body`（不适用是 `()`）、`marker`、`projects` |
| `skills` / `workflows` | `allowed`（这一页叫得动加载工具）、`body`（目录或 `()`）、`retract`（撤回那句）、`markers`；目录冻结之后才可用的：`added`（`[#{ name, row, brief }]`，`row` 同目录写法、`brief` 只剩名字）、`added_head`（增量开头）、`added_marker`、`budget`（一条增量能占的字数） |
| `roster` | `body`（子代理名册或 `()`）、`rules`（agent 文件怎么建、怎么挑模型，固定，进系统提示；没有名册时是 `()`）、`marker` |
| `team` | `body`（同组成员或 `()`，不在组里是 `()`）、`alone`（组里只剩自己）、`marker` |
| `on_demand` | `names`（这一页按需的内置工具名，排好序；没有就是空数组） |
| `mcp` | `servers`（`[#{ name, tools }]`：已启用、已连上、这一页的预设准用的服务器，按配置先后；`tools` 是启用的工具公名，排好序；这一页叫不动 `use_tool` 就是空的）。没挂 MCP 客户端是 `()`。`instructions`（`[#{ server, body, searched }]`：这一页的预设准用、给了 instructions 的服务器，`body` 里伪造框架的标签已转义，`searched` = 这一页模型看得到的 `search_tool` 结果命中过它）。自带的 `harness` 用 `host.history(#{ kind: "reminder", prefix: "<system-reminder>\n<mcp_servers" })` 还原模型眼里的清单，只发增减 |
| `diagnostics` | `total`、`files`（`[#{ path, problems: [#{ line, column, message, source }] }]`）：语言服务器这一次多报的错误，在 `agent/step-start` / `agent/turn-end` 里读。`harness` 的「代码检查」开着就收集；想自己来说，关掉它，再在插件里 `host.provide("lspDiagnostics", #{ wait_ms: 1500 })` |

`preset` 往下几份是自带的 `harness` 拼上下文用的原料（内容由 Rust 渲染好、标签已中和）：想换写法就
`suppress` 掉内置 id，拿 `body` / `layers` 自己拼一条，放到想要的位置。

写错名字会抛错并列出有哪些。只读：要改状态调工具。

## 拦流程的控制点

`session/spawn`（分出子代理前定要不要单独的工作树、给什么提醒）见 docs/SUBAGENT-FORK.md 7.4。

### `agent/pre-step` —— 拒掉一整轮、随消息送上下文、起标题

载荷 `#{ user, identity, main }`。

```rhai
host.on("agent/pre-step", |s| {
    if s.user.contains("别动生产") { #{ deny: "这一轮不接生产相关的活" } }
    else if s.user.contains("发版") { #{ context: [#{ id: "release", body: "<system-reminder>\n发版前先跑 CHANGELOG 检查。\n</system-reminder>" }] } }
    else { () }
});
```

返回 `#{ context: [条目] }` = 随这条消息送进去（落在用户消息之后、第一次回答之前；条目写法同 `agent/step-start`）。
返回 `#{ title: "…" }` = 给这段会话起标题（同用户改名，可以和 `deny` / `context` 一起给；拒掉的一轮也算数）。
返回 `#{ deny: "理由" }`（或一个裸字符串）= 这一轮不开始。理由由循环写进
**正在开轮的那一页**的 system-reminder（子代理写进子会话，不进父会话），模型看得见为什么没跑。`()` = 没意见。

注意：用户那条消息**已经记进会话了**，拒绝只是不往下走。

### `system-prompt/assemble` —— 往系统提示加一段

载荷 `#{ tools }`：当前在册的工具名（字典序，含按需工具与 MCP 工具）。

```rhai
host.on("system-prompt/assemble", |p| {
    "本项目的约定：改动前先跑 cargo test -p dock-spine。"
});
```

返回字符串 = 加一段；`#{ sections, suppress }` 见上「效果 map」；`()` = 没意见。

- 字符串段进固定槽位（`ORDER_HOOKS`，id `hook:<插件id>`）；同 order 按 id 排 → 提示词字节稳定，前缀缓存不作废。
- 同一个 id 的段只写一次（第一次写赢）。
- 系统提示每轮开头拼一次，轮内只有换预设 / 换目录才重拼：别在这里放每步都变的东西（放 `agent/step-start`）。

### `tools/pre-execute` —— 拦一次工具调用

载荷 `#{ called, name, arguments, args, identity, main }`（`called` 是模型写的名字，
`name` 是改道后真正要跑的那个；`arguments` 是原始 JSON 文本，`args` 是解析好的 map，
直接 `c.args?.command`）。

```rhai
host.on("tools/pre-execute", |c| {
    if c.name == "bash" { #{ deny: "这个项目不让跑 shell" } }
    else if c.name == "write_file" { #{ rewrite: #{ name: "write_file", arguments: c.arguments } } }
    else { () }
});
```

| 返回 | 效果 |
| --- | --- |
| `()` | 没意见 |
| `#{ deny: "理由" }` | 拒绝这次调用，理由回到模型 |
| `#{ ask: "理由" }` | 要用户点头才跑：**自动批准、「始终允许」都不算数**，确认框里写着理由；拒了模型看到「权限被拒绝（插件要求确认：理由）」 |
| `#{ rewrite: #{ name, arguments } }` | 改道到另一颗工具（`arguments` 可以是字符串或 map） |

规矩：

- **拒绝是单调的**：先拒的赢，后来的处理器不能把它翻案。拒绝之后再改道无效。
  `ask` 也一样：第一个理由生效；任何处理器拒了，`ask` 就作废。
- 改道之后按**新名字**重过允许名单、权限门 —— 改道不能绕过门。
- 拒绝发生在权限门**之前**：脚本不让跑的东西，模型连问都不会问用户。
- **守 `git commit`**：`git add a.js && git commit` 写在一条里时，钩子跑的那一刻 `a.js` 还没进暂存区，`git diff --cached`
  看不到它；`commit -a`、`commit 文件名` 也一样。最省事的是拒绝这几种，让 AI 把 `git add` 和 `git commit` 分两次跑。
  认命令前先去掉引号里和 heredoc 里的内容，不然 `echo "git commit"`、写在提交说明里的也会被拦。

### `tools/execute` —— 事后改结果

载荷 `#{ name, call_id, arguments, args, content, is_error, identity, main }`：带着**这次调用的参数**，
判断「刚跑完的是哪条命令 / 改了哪个文件」不用在 pre-execute 里自己记一份。

```rhai
host.on("tools/execute", |r| {
    if r.name == "bash" && r.content.len() > 4000 { r.content.sub_string(0, 4000) + "…（已截断）" }
    else { () }
});
```

返回字符串 = 替换模型看到的内容；`()` = 不动。

判断「这条命令成没成」：`bash` 的命令退出码不为 0 时，正文开头是 `exit …`（例如
`exit exit status: 1`，被信号杀掉是 `exit signal: 9`），`is_error` 跟着是 `true`；退出码 0 时
`is_error` 是 `false`。别用 `content.contains("pytest")` 这类子串判断「跑了什么」——
`echo pytest` 也会命中；看 `r.args.command` 的命令词（`regex_is_match`，见 `http.md`）。

Rhai 没有 `slice`（字符串截取用 `sub_string(start, len)`）；写错函数名会在钩子里抛错，
这次结果就原样过去了（报错在哪看，见「全部钩子的规矩」）。

这是**事后**：工具已经跑过了，副作用已经发生，这里只改模型看到的那份文本。
改的是 `content`，改不了 `is_error`、图片和已经发生的事。所以脱敏之后 `is_error` 仍是工具原来的成败，两者可能对不上。

### `llm/stream` —— 改写采样输出

载荷 `#{ text, tool_calls, identity, main }`（`tool_calls` 是工具名数组）。只在 agent 循环里的采样上跑：
压缩摘要、智能授权的判断、记忆整理、`host.llm` 这些旁路采样不经过这里，脱敏插件不会把摘要也改掉。

```rhai
host.on("llm/stream", |o| {
    if o.text.contains("内部代号 XYZ") { o.text.replace("XYZ", "客户名") } else { () }
});
```

返回字符串 = 替换助手文本；`()` = 不动。改写发生在收尾之前，会盖掉已经流进会话的原文：界面、落盘和下一轮历史看到的都是改写后的文本。

只能改**输出**。请求那一侧（系统提示、历史、工具表）不在这个钩子里 ——
要改请求，用 `system-prompt/assemble` 那条路。

### `agent/request-error` —— 请求出错时自己定怎么恢复

一次采样失败、还没出正文时触发。载荷里 `kind` 是归好类的错误（`rate_limit`、`quota_exceeded`、`timeout`、
`overloaded`……，全部见上表）。插件**先于** Dock 自带的恢复表态：回 `()` 才轮到自带的（订阅账号轮换、
`fallback_models` 备用模型、上下文超了先压缩、413 去图），所以只接自己想管的那几种，别的交出去。
先定的算数：前面的插件已经定了办法，后面的脚本就不再被叫。

```rhai
host.on("agent/request-error", |e| {
    // 上游过载：换一个备用模型接着跑，别干等。
    if e.kind == "overloaded" && !e.tried_models.contains("deepseek-v4-flash") {
        #{ switch_model: "deepseek-v4-flash" }
    } else if e.kind == "timeout" && e.attempt < 1 {
        "retry"
    } else { () }
});
```

| 返回 | 效果 |
| --- | --- |
| `()` | 没意见：交给后面的处理器，都不管就报错给用户 |
| `"retry"` | 原样重发 |
| `"compact"` | 先压缩上下文再重发 |
| `"strip_images"` | 去掉请求里的图片再重发 |
| `#{ switch_model: "模型 id" }` | 换这个模型重发（这一轮内有效） |

一轮最多自动恢复 4 次，到了就报错，脚本一直回 `"retry"` 也停得下来。`attempt` 是这是第几次。

### `llm/request` —— 这一步换个模型

每次采样之前（`agent/step-start` 之后）问一次。只改**这一次**：

```rhai
host.on("llm/request", |r| {
    // 只是读文件、搜索的一步用便宜模型；快满了换窗口大的。
    if r.window > 0 && r.used_tokens * 10 > r.window * 7 { #{ model: "deepseek-v4-pro" } }
    else if r.step > 0 && !r.recovering { #{ effort: "low" } }
    else { () }
});
```

- `model` 要是模型目录（`config.toml`）里有的；没有就不算数，插件报警里看得到。
- 出错恢复里重发（`recovering`）时换模型不算数：`agent/request-error` 选的备用模型优先。
- 每一项先定的算数（同 `agent/request-error`）。
- **工具表改不了**：它是冻结的，按步改会让每一步都打不中前缀缓存。要限工具用 `agent/turn-end` 的
  `only_tools`，或者在 `tools/pre-execute` 里拒。
- 这一页的设置不变：下一步不回就回到原来的模型。要真换模型用设置；`model/switch` 只认设置的变化。

### `permission/request` —— 替用户拒，或在审批框里补一句

权限门决定**要问人**之前叫它：自动批准、「始终允许」、智能授权直接放行的都到不了这里；装插件那条也不经过它。
插件要求确认（`tools/pre-execute` 回 `ask`）、只读场景里要改东西的命令也会走到这里，`why` 写着为什么要问。

```rhai
host.on("permission/request", |p| {
    if p.unattended && p.name == "bash" && p.args.command.contains("deploy") { #{ deny: "定时任务里不部署" } }
    else if p.name == "bash" { #{ note: "工作目录：" + host.view("session").cwd } }
    else { () }
});
```

- `#{ deny }` = 不弹框直接拒，理由回给模型（`权限被拒绝（理由（插件 id））`）。
- `#{ note }` = 审批框里补一句，用户照样自己点。
- **不能替用户点头**：回 `allow` 不算数、记一笔，照样问人。hook 只能收紧。

### `compact/pre`、`compact/post` —— 压缩前后

```rhai
host.on("compact/pre", |c| {
    if c.trigger == "auto" && (host.view("goal")?.active ?? false) { #{ deny: "目标在跑，先别压" } }
    else { #{ instructions: "摘要里保留所有改过的文件路径和没跑通的命令。" } }
});
host.on("compact/post", |c| {
    "<system-reminder>\n刚压缩过（" + c.before_tokens + " → " + c.after_tokens + "），先重读 PLAN.md。\n</system-reminder>"
});
```

- `instructions` 拼在用户 `/compact` 后面写的说明后面，一起给写摘要的模型。
- `deny`：手动的把理由报给用户；自动的这一轮不再自动压，不算失败；`overflow`（上游报超长后的紧急压缩）拦不住，
  拦了这一轮只能失败，所以只认 `instructions`。
- `compact/post` 的条目落在压缩后的新历史里。Dock 自带的规约、记忆、目录压缩后本来就会补回去，不用再写。

## 全部钩子的规矩

- **对所有会话都跑，包括别的项目的**：放在项目里只决定从哪儿装（定时器和面板只认自己项目的会话，那是另一回事）。
  只想管自己项目：`apply` 里存一份 `let home = host.view("session").home;`，钩子里
  `if (host.view("session")?.home ?? home) != home { return; }`——认不出是哪个项目的照管，别放过去。
  要拦的规矩写成「和项目无关也成立」的更省事。
- **只管得到 AI 的调用**：用户自己在终端里敲的 `git commit` 不经过这里，要连它一起管就写 git 钩子。
- 它们在回合里**同步**执行，会卡住采样直到返回：写短，能不调工具就不调。
- 守门要看仓库就得调（`git diff --cached`）：可以，只用不弹确认的命令（`host-api.md`「哪些命令不弹确认」）。
  你调的工具**也会经过你自己的 `tools/pre-execute`**：先判断是不是要管的，再调；不然就是自己拦自己、一直套下去。
- **等的时间有上限**：一次钩子里问模型、调工具、发 HTTP 加起来最多等 60 秒（`agent/turn-end` 是 10 分钟，
  在那里跑验收用），到了就抛错，算插件出错。等用户点批准、回答问题的时间不算；用户按停止立刻中断，不算出错。
- 抛错或返回类型不对（数字、没有认得的键的 map）：回合照常，这个钩子当没意见；效果 map 里写错的单条条目跳过。
  **`tools/pre-execute` 例外**：守门的坏了不能当放行，会改东西的调用（平常要过权限门的）一律先问用户，
  自动批准也问；只读的照常。
- 出错看得见：`cordis_inspect plugin: "<id>"` 有 `callback error: 钩子 ×次数` 和报错原文；桌面端在输入框和插件页报警，
  终端在底栏。修好 reload 就清掉。
- 链由宿主往下传，脚本吞不掉；脚本也不能自己往会话里写，只能返回条目 / 文字由循环写入。
- 先后看槽位：`agent/step-start` 上内置的规约 5、记忆 7、待办 10、目标 20，脚本回字符串时是 50，回条目时自己定 `order`。`agent/turn-end` 上任何续跑票都排在记账票前面；同类里 order 小的赢（`tool-goal` 20，脚本默认 50）。要让内置的别出声，用 `suppress`，不用抢槽位。
- reload 换版或 `cordis_plugin disable` 会连监听一起摘掉。

## 实测踩过的坑

以下是在真实 dock（完整应用树 + 磁盘插件 autoload）上验出来的，写脚本前先看一遍：

- **插件明明写了却不生效**：多半是钩子在抛错（函数名写错、类型不匹配），先
  `cordis_inspect plugin: "<id>"` 看 `callback error`。字符串截取用 `sub_string(start, len)`，
  **Rhai 没有 `slice`**。
- **`tools/pre-execute` 对每颗工具都跑**，参数形状各不相同：先判 `c.name`，再取这颗才有的参数。
  直接写 `c.args.command.contains(…)`，轮到 `write_file` 时取到的是 `()`，一抛错就变成每次写文件都弹框。
- **钩子作用于所有工具结果**，包括 `cordis_inspect` 这类诊断工具。调试时先按
  `r.name` 缩小范围，否则你自己的诊断输出会被替换掉，看不出问题在哪。
- **改了源文件要再 reload**：reload 读的是那一刻的快照，之后的改动不会自己生效。
- **waterfall 链不能被掐断**：宿主插件的监听若不把控制权交给下一环，排在它后面的
  监听者（包括脚本钩子）全都拿不到这次结果 —— 表现同样是「钩子不生效」，而且不
  报错。
- **拒绝发生在权限门之前**：脚本拒掉的调用，用户连询问都看不到。改道之后按**新名字**
  重过允许名单、权限门，改道绕不过门。
- **子代理的回合也走这些钩子**：载荷里的 `main` 为 `false`。只想管主会话就判 `main`。
- **`agent/pre-step` 拒绝的是整轮**：用户那条消息已经记进会话了，拒绝只是不往下走，
  理由写进会话的 system-reminder，模型看得见为什么没跑。
