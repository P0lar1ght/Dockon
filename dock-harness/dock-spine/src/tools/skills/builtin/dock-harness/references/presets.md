# Agent 预设：新建、修改、字段参考

一个 `.yml` 文件就是一个 Agent，文件名是 id。加一个文件就多一个，不用改代码。
每个都能选来直接对话，也能被别的 Agent 用 `task` 派出去；没有「只能当子代理」的写法。
跟用户说的时候叫「Agent 预设」，别说「YAML」「overlay」。

用户在用桌面端、又想自己一项项配：告诉他侧栏「Agent 预设」页能一步步建，
那里每一步都看得见，点「创建预设」之前不写盘。他要你代劳，再走下面的流程。

## 流程

每一步都不要跳。用户没点头之前**不写任何文件**。

### 1. 问清楚

用 `ask_user_question` 一次问一组，别猜：

- 做什么用、给谁用（一两句话）。
- 要不要改文件、跑命令，还是只读。
- 要哪些外部服务（MCP）、技能；不确定就先「全部」。
- 要不要限定它能派谁。默认谁都能派，内置的编码、调查、审查够不够用先看一眼，别急着另建。
- 存在哪：只在当前项目用，还是所有项目都能用。

### 2. 起草给用户看

照下面的字段写出**完整**草稿：每个 Agent 一个文件，全文。
用代码块贴出来，再用几行说清取舍：
给了哪些工具、为什么不给别的，哪些设成按需，范围收窄了什么。

### 3. 等用户确认

用户要改就改草稿、再贴一遍；确认了才进下一步。
取舍说明里提到的每一项（比如 `mcp_servers: []`）都要在草稿里写出来，别只在说明里提。

### 4. 写文件

- 可以先 `python3 $SKILL_DIR/scripts/scaffold.py preset <id> --scope project|user` 生成骨架
  （只看不改的加 `--read-only`），再把确认的内容填进去。
- 写的就是用户确认的那一份，一字不差。发现还要补改：先贴出改动再问，别悄悄改了再写。
- 位置：
  - 当前项目：`.dock/presets/<id>.yml`（只在这个项目里能选、能派）。
  - 所有项目：`~/.dock/presets/<id>.yml`（桌面端「Agent 预设」页只管这一层）。
- `<id>` 是文件名：小写字母、数字、`-`，字母或数字开头，如 `code-reviewer`；或 1–16 个汉字。
- 先 `ls` 看在不在：**已经有的别覆盖**，换个 id 或先问用户。和内置的同名就是在改内置的。

### 5. 检查、回读

- `sh $SKILL_DIR/scripts/check.sh preset <文件.yml>`：Dock 按加载时的规则检查一遍，另外报
  拼错被忽略的键、不存在的工具名、按需工具不在名单里、`agents` 里没有的 id、派出去没法回报……
  有「错误」就改到没有；「提醒」逐条判断，是故意的就在汇报里说明。
- `read_file` 把写下的文件读回来，对一遍字段和缩进。
- 想确认模型实际收到什么：桌面端「Agent 预设」页 → 概览，有它（和它派出去的每一个）**第一次采样
  的完整上下文**和按配置画的协作图；终端里开一个用它的新会话后 `/context`。
- 告诉用户怎么用：新对话时在预设下拉里选它；桌面端也能在「Agent 预设」页再改。
- 终端里用 `/preset` 打开名册、`a` 应用。

## 改已有的预设

- 先读它现在的文件，只改用户要改的那几项，别的原样留着。
- 内置的（编码 `code`、调查 `explore`、审查 `review`、极简 `minimal`、`master`）不改安装包：
  在 `~/.dock/presets/<id>.yml` 写一份覆盖，**先问用户**。
  只写要改的几项，没写的沿用内置的（以后内置更新也跟着变）；要回到默认就明写（`tools: null` = 全部工具，`read_only: false`）。
  比如 `explore.yml` 里只写一行 `model: …`，就只给调查换个模型。
  文件里有 `id:` 的是旧版存的整份副本，没写的算默认值：要精简先删掉 `id:`，再核对每一项。
- 碰到旧写法的目录（`<id>/agent.yml` + `<id>/agents/*.yml`）：Dock 照样读，不用替用户搬；在界面里改一次它会自己搬成平铺的。
  手动改就在原文件上改，别另写一份同名的平铺文件：两份都在时只看平铺的。

## 字段

只写需要的字段，没写的走默认。

| 字段 | 写法 | 不写 |
| --- | --- | --- |
| `name` | 显示名，必填 | 用 id |
| `description` | 一句话：擅长什么 | 空 |
| `icon` | lucide 图标名，如 `shield`、`search` | 按 id 猜 |
| `order` | 列表排序，数字越小越前 | 不排 |
| `persona` | 角色提示词（Markdown） | 只用 Dock 的系统提示 |
| `replace_prompt` | `true` = persona 整份替换系统提示 | 追加在后面 |
| `read_only` | `true` = 不改项目：bash 只放行只读命令，别的都问用户；写文件工具只能写记忆笔记；派出去的也只读 | 不限 |
| `tools` | 工具允许名单 | 全部工具 |
| `resident_tools` | 常驻名单 | 见下 |
| `on_demand_tools` | 按需名单 | 全部常驻 |
| `skills` | 技能名单 | 全部技能 |
| `mcp_servers` | MCP 服务名单 | 全部开着的服务 |
| `plugins` | 行为插件名单 | 全部已加载的插件 |
| `hooks` | `false` = 不跑 command hooks | 跑 |
| `starters` | 开场示例（字符串列表） | 没有 |
| `agents` | 能派谁：id 的列表；`[]` = 不派 | 谁都能派 |
| `listings` | `true` = 被派出去时带技能 / 工作流目录 | 不带，省上下文 |
| `keep_alive` | `true` = 被派出去后空闲 15 分钟也不回收（观察者一类） | 回收 |
| `model` / `effort` | 被派出去时用的模型（`config.toml` 里的 id）和推理强度；fork 出来的不套用 | 跟派它的会话 |
| `teams` | 子代理分组（见下） | 不分组 |
| `shared_state` | 共享状态（见下） | 没有（同上） |
| `subagents` | 子代理规矩：`max_depth`（嵌套深度）、`checkin`（`steps` / `minutes` / `tokens`，到点提醒子代理汇报进展、接着做，不止损；0 = 关） | 深度 1；提醒 30 步 / 10 分钟 / 100 万 token |

名单类字段（`tools` `skills` `mcp_servers` `plugins`）三种写法：

- 不写 = 全部。
- `[]` = 一个都不给。
- 列表 = 只给这些。

### 人设

- 写身份、做事方式、输出格式、边界，用祈使句。
- 默认追加在 Dock 系统提示后面：工具说明、基础规矩不用重写。
- `replace_prompt: true` 时 Dock 不再注入工具说明和基础指令，persona 不能空。很少需要。

### 工具

- 名字只能是**这台 Dock 的工具名**：你自己工具表里的，加上 `search_tool` 描述末尾列的按需工具。
- MCP 工具不写进 `tools`，用 `mcp_servers` 管。
- 只读的 Agent 标 `read_only: true`：`bash` 照给，只读命令直接跑，会改东西的一律问用户（自动批准也不算）。
  要它能把走不通的路记进记忆，就给 `write_file`，它只写得进记忆笔记。
- 要派别人就得给 `task`（还有 `send_message`、`list_agents`）。
- 会被派出去的给 `send_message`：没有它没法中途汇报。
- 被派出去的不能直接问用户、改目标、起工作流，写进 `tools` 也不给：有话用 `send_message` 跟派它的说。

### 常驻 / 按需

- 按需的工具不进工具表（省上下文），模型用 `search_tool` 找到再经 `use_tool` 调。
- 写全名，或以 `*` 结尾的前缀（`scheduler_*`）；不收单独的 `*`。
- `search_tool`、`use_tool` 不能设成按需。
- 两边都命中时常驻优先。
- 只写 `tools` 里有的工具：允许名单外的写进按需名单也叫不动，白占地方。
- 多数会话用不到的才设按需（用到那次要多搜一步）：`workflow`、`lsp`、`monitor`、`kill_task`、`scheduler_*`、
  `list_resources`、`read_resource`；不以查资料为主的，`web_*` 也可以。
- 没给 `use_tool` 的，按需名单不生效。`send_message` 写进来也行：被派出去时它总是常驻。
- 让某个 MCP 服务的工具常驻：`resident_tools: [mcp_<服务名>__*]`。

### 技能

- 名字就是技能目录 reminder 里列的那些；也收 `前缀*`。
- 名单外的技能不进目录，`skill` 工具加载会被拒；用户自己敲 `/名字` 不受限。

### MCP 服务

- 名字是 MCP 服务名（`config.toml` 的 `[mcp_servers.<名>]`；MCP 提醒里按服务分组列着）。
- 名单外的服务：工具不进工具表、`search_tool` 搜不到、调了被挡。

### 行为插件与 hooks

- `plugins` 写插件目录名（`.dock/plugins/<id>/`、`~/.dock/plugins/<id>/`，`ls` 看）。
- 名单外的插件在这个预设的会话里不跑钩子，它的工具也叫不到。
- `hooks: false`：Claude Code / Codex 格式的 command hooks 一条都不跑。
- 插件本身的启停、信任在设置里管，这里只定在哪些预设里生效。

### 开场示例

- 新对话页选中这个预设时显示，点了填进输入框，不直接发。
- 最多 6 条，每条最多 300 字。写两三条最常见的用法。

### 分组与共享状态

子代理之间怎么配合写在这两项里，**不要只写在人设里**：它们会被渲染成系统提示里的协作段
（主代理看全貌，每个子代理看自己的组和该找谁），`task` 派组里的那几个时自动入组，桌面端的协作图
也按它画。

```yaml
teams:
  - name: 审查组
    hub: 汇总            # 可选：组员每一跳的结论直接发给它（它常驻、去重、回报主代理）
    members: [汇总, 正确性, 安全]
    note: 正确性和安全互相独立，彼此不发消息
shared_state:
  - memory: review-findings          # 工作区记忆 topics/ 下的一篇笔记（不带 .md）
    owner: 汇总                      # 角色 id，或 main（主代理）；不写 = 谁都能写
    note: 复核过的结论，标题行写最要紧的一句
```

- 一个角色只能在一组；组至少两人；枢纽要在组里。
- 组内互发、叫醒、额度、能力交集这些运行时规则见 `subagents.md`。
- 记忆笔记要用户开着记忆才有用（记忆关着时协作段会让代理跳过它）。
- 也能写 `path: <工作区里的相对路径>`，但 git 项目里能写的角色各在自己的工作树里，写的文件别人看不到。
- 写笔记用写文件工具：智能授权档下写全局 / 当前工作区的笔记直接放行；询问档照旧问。

## 会被派出去的，怎么写

- `description` 写清「什么活派它」：别的 Agent 只凭这一句决定派不派。
- 先看内置的三个够不够：编码（动手）、调查（查清楚）、审查（挑错）。**能动的东西、站的立场真不一样才加新的**；
  安全、性能这类角度写在任务里就行。
- 只看不改的打开 `read_only`。派它的是只读的，它不写也只读。
- 没写的 `on_demand_tools` `skills` `mcp_servers` `plugins` `hooks` 跟派它的走。
- `order` `icon` `starters` 只在直接对话时有用；`teams` `shared_state` `subagents` 总是跟派它的走。

## 例子

只读的代码审查员，只让它派「调查」去读代码，存在当前项目：

`.dock/presets/code-reviewer.yml`

```yaml
name: 代码审查员
description: 只读审代码，按严重程度列问题
icon: shield
read_only: true
persona: |
  你是代码审查员，只读仓库，不改文件。
  先弄清改动的目的，再看实现。问题按「阻塞 / 建议 / 小问题」分组，
  每条给出文件和行号、为什么是问题、怎么改。
tools:
  - read_file
  - grep
  - bash
  - web_fetch
  - task
  - send_message
  - list_agents
on_demand_tools:
  - list_agents
agents:
  - explore
skills:
  - review-*
mcp_servers:
  - github
starters:
  - 审一下 main 上最新的提交，按严重程度列问题
  - 这个 PR 有没有安全问题？
```

## 常见错误

- 文件名带大写、空格；后缀写成 `.yaml`（只读 `.yml`）。
- `replace_prompt: true` 但 persona 空着。
- 名单里写单独的 `*`，或中间带 `*`。
- 把 `search_tool` / `use_tool` 写进 `on_demand_tools`。
- `on_demand_tools` 里写了 `tools` 没给的工具。
- 写盘的内容和用户确认的草稿不一样。
- 开场示例超过 6 条或单条超过 300 字。
- `agents` 里写了整段定义：它只收 id，定义写在各自的文件里。
- 工具名照别的产品写（`Read`、`Edit`）：只用这台 Dock 的工具名。
- 分组 / 共享状态只写在人设里：模型看得到，但 `task` 不会自动入组、协作图画不出来。
- 文件写坏了（比如 `tools: read_file` 少了列表）：选不了、也派不出去，`task` 会说清错在哪。写完跑一遍 `check.sh preset`。
