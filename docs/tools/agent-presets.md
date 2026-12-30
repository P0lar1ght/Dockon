# Agent 预设与名册

> 属于 [TOOLS.md](../../TOOLS.md) 的一部分。改这一块只需要读本文件。

## `agent-presets`

- **ctx**：`"agentPresets"`
- **模型工具**：—

人设追加进系统提示时包在 `<agent-preset>` 里，不再写 `# Agent 预设：名字`。`minimal` 开着 `replace_prompt`：它自己那几句就是整份系统提示，默认的一段都不带。

一个 `.yml` 文件就是一个 agent：文件名是 id，里面写人设、工具名单、能派谁。选来直接对话的是它，被别的 agent 派出去的也是它。

- 运行时只过滤 live `"tools"`。正在跑的动态包登记的工具、开着的 MCP 工具（`mcp_{server}__{tool}`，经 `use_tool`）穿过允许名单。
- 省略 `tools` = 全部已注册工具。`icon` 是客户端图标名（lucide，如 `rocket`；TUI 不用）。
- id：小写字母、数字、`-`，或 1–16 个汉字。
- 新建默认写当前项目 `.dock/presets/<id>.yml`；用户明确要求全局才写 `~/.dock/presets/`。改 crate `presets/` 要重新编译。
- 会话里写完，`task` 校验立刻重读；这一轮就要派，用 `task`（`reload_roster: true`）刷新 enum。

### 谁能派谁

- 每个 agent 都能被派，`task` 的 `subagent_type` 就是它的 id。例外是 `master`：它只用在不绑项目的会话里。
- 文件里的 `agents:` 说它能派谁：不写 = 谁都能派（包括另起一个自己，以后新加的也算）；`[]` = 不派；列表 = 只派这几个。
  要派还得有 `task` 这颗工具。
- 发给模型的 `task` 把 `subagent_type` 收成这份名单。名册正文（id、名字、说明、新的写在哪、怎么刷新）走历史 `<system-reminder>`
  （槽位 `ORDER_STEP_START_ROSTER=13`，叫得动 `task` 才发），工具 description 保持静态。
- 没点名派谁时用编码；名单里没有它就用第一个。
- 改名会跟着改提到它的名单、分组和共享状态；从名单里去掉谁，那个 agent 还在。

**`master`（Master）**：不绑项目的全局会话（日常聊天 + 总控合一），和目录绑定（`session/chat.rs` 的 `bound_preset`）：`$DOCK_HOME/chats/*` 下新开的会话一律 Master（网关 `thread/start { chat: true }` 点名了别的也照 Master 开），只能用 Master；项目里的会话不能用 Master，从 Master 那一页继承来的（派活、定时任务新开）换回默认 `code`；恢复旧会话照它记下的预设。`project_task` 常驻。它能派别人，别人不能派它。

### 内置的几个

`presets/*.yml`，`presets.rs` 的 `SHIPPED`。前三个是基本的，按「能动什么」和「站在哪一边」分：

| id | 名字 | 站哪边 | 能动什么 |
| --- | --- | --- | --- |
| `code` | 编码 | 把事做成 | 能改项目 |
| `explore` | 调查 | 把一个问题查清，代码和网页都查 | 只读 |
| `review` | 审查 | 专门挑错：找问题、核对别人的结论 | 只读 |

另外两个是编码的变体：`minimal`（极简，五颗工具）、`master`（不绑项目）。

- 不按主题分。安全、性能这类角度写在任务里；先查再审这类步骤写成工作流；某件事怎么做写成技能。
- 「审查」站在对面这件事写死在定义里：派它的往往就是被检查的一方，临时写的检查要求容易偏向自己。
- 没有「计划」：计划要和用户商量，由主会话自己做。
- 没有「创造」：装插件、看插件的两颗工具「编码」里就有（按需），怎么写插件、搭预设是内置技能 `dock-harness` 的事。
- 人设里不提技能、插件、有哪些工具：那些各有各的目录，写进人设每轮都在付费（用例盯着）。
- 旧名 `general-purpose` 都还认（派活、名单、老会话），就是 `code`（`presets.rs` 的 `ALIASES`）。

### 一种定义

是主会话还是被派出去的不写在定义里，看它坐在哪。

- 有几项只在一头起作用，写着不碍事：
  - 当主会话时：`order` `icon` `starters`，还有 `teams` `shared_state` `subagents`（说的是它派出去的那一整组，被派的总是跟着派它的走）。
  - 被派出去时：`listings` `keep_alive` `model` `effort`。
- 被派出去的没写 `on_demand_tools` / `skills` / `mcp_servers` / `plugins` / `hooks`，就跟派它的走（`AgentPreset::inherit_scope`）；写了用自己的，**可以比派它的宽**（派它的 `hooks: false`，它写 `hooks: true` 就跑）：
  这几项管的是带上什么，不是权限。只往下收窄的是只读和能力档位。
- 跟位置有关的规矩由 Dock 加，不写进定义：
  - 第几层记在 agent 自己那份 `agentPresets` 上（`AgentPresets::depth`，主会话 0）。到了 `subagents.max_depth` 工具表里没有 `task`；
    也没有 `interrupt_agent`；被派出去的没有 `workflow`（`AgentPresets::offers`：不摆出来，`search_tool` 也搜不到）。
    `ask_user_question`、`update_goal`、`handoff_to_user`、`cordis_plugin` 只归主会话：名单里写了、硬调也拒，有话跟派它的说（`is_for_main_only`）。`self` 分出来的照抄父会话的工具表，看得见，调了被拒。
  - 结果怎么交、这次是不是只许读，接在第一条任务末尾（`format::append_position_notes`，见 [task](task.md)）。
- **只读往下传**：只读的 agent 派出去的也只读（`role_preset`）。

### 分层：只写改动

内置 < 用户（`~/.dock/presets`）< 项目（`.dock/presets`），同一个 id 逐项叠（`agent/preset_overlay.rs`）：

- 上层的文件**只写和下层不一样的几项**，没写的沿用下层。内置的以后更新了，没动过的那几项跟着变。
- 界面、`/preset` 保存时也只写改动：没动过的不留文件，改回和下层一样的就把那份文件收掉。
- 要回到默认就明写：`tools: null` = 全部工具，`read_only: false`，`description: ""`。
- 自己新建的（下面没有同名的）写整份。
- 名单（`tools` 等）是一整项：改过一个，这份名单就不再跟着内置的变；MCP 的发现工具例外，缺了会补上。
- 0.4.0 及以前存的是整份副本，文件里带着 `id:`：读的时候没写的仍算默认值，不沿用下层，不会变样。下次保存才换成只写改动。

### 旧目录

以前一个预设一个目录：`<id>/agent.yml` 加上只归它用的 `<id>/agents/*.yml`。照样读，拆成一个个 agent（`lay_old_dir`）：

- 内置那几个目录里的角色，叠到同名的 agent 上：`code/agents/review.yml` 改的就是 `review`。用显示名做的目录（`编码/`）也认。
- 自己建的预设里的角色各成一个 agent，预设自动只派它们，用起来和以前一样。和别的重名就叫 `<预设>-<角色>`；这个名字不合法（太长、掺汉字）或也有人占，就叫 `<预设>-<短码>`，显示名不变。
- 改到或删掉其中任何一个，整个目录一起搬成平铺的文件；写坏的那份原样搬过去。
- 平铺的和目录说的是同一个 id，只看平铺的。
- 角色以前叫 `general-purpose` 的，变成 `<预设>-general-purpose`，不会盖掉编码。
- 换成平铺写法后，0.4.0 还读得到这些文件，但不认 `agents:`：要退回旧版，它派不了子代理。

### 只读（`read_only`）

说的是**不改项目**（`tools/read_only.rs`）：

- `bash` / `monitor`：只读命令直接跑，别的一律问用户，自动批准也不算数。
- `write_file` / `search_replace`：只能写记忆笔记（[memory](memory.md)「写笔记的权限」认的那几处），写别处被拒。记忆关着时不进工具表。
- 工作流 `access: 'read-only'`、组员叫醒时的收窄（能力档位 `ReadOnly`）是同一套，另外还收掉 MCP、动态包、`use_tool`。

### 写坏的文件

- 选不了，也派不出去（`task` / 工作流都说清错在哪、是哪个文件），不列进 `subagent_type`；别的照常。
- 不会当成空的跑——那样 `read_only` 没了，工具也不限了。读不出来的（没权限、不是 UTF-8）一样算写坏，不拿下层同名的顶上。
- 改别的 agent 时它原样留着；桌面端标红，点「重写」才会换掉它。改名、复制它都会被拒。

### 按需工具（`on_demand_tools`）

- 哪些工具常驻、哪些按需，**只看预设 YAML**；改它不用改代码。
- 写法同 `resident_tools`：

  ```yaml
  on_demand_tools:
    - scheduler_*             # 以 * 结尾 = 前缀
    - workflow                # 全名
  ```

- 作用：列在这里的工具不进模型工具表，模型只在对话开头的「按需工具」提醒里看到名字，
  用时按精确名搜一次拿 schema，再经 `use_tool` 调。
  - 名单按**这一页**实际藏起来、又在允许名单里的本地工具生成（`Tools::on_demand_on`）。
  - 提醒是 `harness` 插件的 `on-demand` 部分发的（条目 `tools.on_demand`）；名单变了才重发。
  - 名单不写进 `search_tool` 的描述：工具表是整份请求的开头，那里每页不一样，后面就全都命不中前缀缓存。
- 不写 / `[]` = 全部常驻（MCP 与动态包照旧藏着）。
- 被派出去的没写就跟派它的走（`task` 开子代理时补上）。
- 上层没写这一项就沿用下层的名单。要全部常驻写 `[]`。
- 新建预设（GUI「新建」、TUI `n`）从 `code` 的名单抄一份写进自己的 YAML，
  另补 `code` 不准的 `scheduler_*`（新预设什么工具都准）。
- 允许名单外的工具写进来也叫不动：不藏、不列、`search_tool` 也不搜出来。
- `resident_tools` 优先：两边都命中时常驻。
- 守卫（代码里，不可配）：
  - `search_tool` / `use_tool` 不能写进来（`search_*`、`use_*` 这种会盖住它们的前缀也不行）。
  - 这一页的工具表上没有 `use_tool`（只读档子代理、`minimal`、`/btw`）时名单不生效：藏起来就等于拿走。
  - 坏掉的预设不藏任何东西。
- 内置：
  - `code`：workflow / kill_task / monitor / lsp / update_goal / list_agents / interrupt_agent / handoff_to_user / send_message /
    web_search / web_fetch / x_search / list_resources / read_resource / cordis_*。
  - `explore` `review` 自己写一份（lsp / send_message / list_resources / read_resource），不跟派它的走：查资料是主业，网页工具常驻。
  - `master` 同 `code`，但网页工具常驻，另有 scheduler_*。
- 判断标准：**多数会话用不到的**才放进来。用到的那次要多搜一步（整段上下文再过一遍），多数会话都用的放进来更慢更贵。
  列计划、派活、问用户、技能这几颗用得不算多也留常驻：藏起来模型就想不起来。
- `send_message` 看位置：主会话很少用，按需；被派出去的靠它汇报，总是常驻（`AgentPresets::is_on_demand`）。
- 请求头冻结之后（分出来的子代理、中途换预设），常驻不常驻以真发出去的那张工具表为准（`Tools::hidden_on`）。
- 能同时跑的，经 `use_tool` 调也能同时跑（`capability::parallel_safe` 看里面那颗）。
- 核对：`cargo test -p dock-spine --test round -- the_on_demand_reminder_names_every_builtin_on_demand_tool`。

### 常驻工具（`resident_tools`）

- 写法：

  ```yaml
  resident_tools:
    - mcp_browser__*          # 以 * 结尾 = 前缀
    - lsp                     # 全名
  ```

- 作用：本来藏在 `search_tool` 后面的工具直接进模型工具表（`specs_for_model`）。
  - 覆盖 MCP、按需本地工具（`on_demand_tools` 或第三方 `register_deferred`）、运行中的动态包。
- MCP 与动态包本来就绕过允许名单，命中就上表。
- 按需本地工具仍要在 `tools` 允许名单里，常驻不会把名单外的工具带进来。
- 子代理能力档位照样挡（只读档看得到 `mcp_browser__browser_snapshot`，看不到 `…_click`）。
- 坏掉的预设不常驻任何东西。
- 不收单独的 `*`（等于把整个按需目录塞回工具表），也不收中间带 `*` 的。
- 代价：常驻的工具每轮都随工具表发送；MCP 连上 / 断开时工具表会变。
- TUI `/preset` 画布暂不编辑它；改 yml 或走网关 `preset/update`。

### 常驻角色（`keep_alive`）

- 写法：

  ```yaml
  keep_alive: true
  ```

- 作用：这个角色空闲下来也不参与回收清扫。普通角色跑完一轮 park idle，**空闲满 15 分钟**
  就被回收（`list_agents` 不再列它，`send_message` 报 `is done`）；`keep_alive: true`
  的角色整场会话都留着，可以一直接着聊。
- 观察者一类的角色要的就是这个。
- 写错了也不要紧：被回收的角色还能用 `task`（`resume_from: "<agent_id>"`）从盘上的对话
  接着聊——复活后这份 `keep_alive` 仍然生效。
- **派活时定下**：改了预设只对**之后派出的**子代理生效，已经在跑的不跟着变。
- 同一场会话里要复用同一个常驻角色（观察者），用 `send_message` 接着聊，不要反复
  `task` 派新的——每次派都会多一个常驻实例。
- **有上限**：同一页最多留 8 个常驻孩子。常驻孩子不参与回收清扫，不封顶会一直涨；
  超过上限的那一个按普通孩子算（照常 15 分钟后回收）。

### 角色自己的模型（`model` / `effort`）

- 子代理文件可以写 `model: <config.toml 里的模型 id>` 和 `effort: low`：便宜的模型去探索，强的去动手。
- 谁说了算：派活时点名的（工作流 `agent()` 的 `model`）> 角色文件 > 派它的会话。点了别的模型时，角色的 `effort` 不套过去。
- 写错的 id 退回会话的模型并记一条 warn，`dock check preset` 会指出来。
- fork 出来的分支不套用：它沿用来源的请求头，换模型就打不中缓存。
- 桌面端保存预设时原样留着。

### 技能 / MCP 服务 / 行为插件 / hooks 的范围

- 四项范围，名单写法同 `tools`：不写 = 全部（角色是跟派它的走），`[]` = 都不给，列表 = 只这些。

  ```yaml
  skills: [review-*, dock-config]   # 名字或 `前缀*`
  mcp_servers: [github]             # [mcp_servers.<名>] 的名字
  plugins: [guard]                  # .dock/plugins/<id>/ 的 id
  hooks: false                      # 不写 = 跑
  ```

- `skills`：名单外的不进技能目录 reminder，`skill` 工具加载被拒。
  - 用户自己敲 `/名字` 不受限。
  - 目录按「项目 + 名单」各冻结一份（`Skills::listing_text_filtered`）。
- `mcp_servers`：名单外服务的工具不上工具表、`search_tool` 搜不到、调了被挡。
  - 每页的 MCP 提醒也只列名单里的服务。
  - 闸在 `Tools::outside_scope`：MCP 本来绕过允许名单，这里给它加了边界。
- `plugins`：名单外的插件（插件目录装的）在这一页不跑钩子，它登记的工具也叫不动。
  - 钩子按发起这一步的页判断（`exec_ctx`）；`session/entry` 按页身份找主会话页。
  - `session/event` 没带页身份：认不出页（不在一轮里）时照跑。
  - 工具归属记在登记时（`Tools::register_plugin_tool`）。
- `hooks: false`：`hooks-bridge`（Claude Code / Codex 格式的 command hook）在这一页一条都不跑，也不问项目 hooks 的信任。
- 角色没写的那几项，`task` 派它时照派它的那一页抄（`AgentPreset::inherit_scope`）。
- 坏掉的预设放行一切（同允许名单）。
- `tools/pre-execute` 在 `exec` 页的 scope 里跑：不在一轮里调工具（插件定时器、网关）也按发起页判断。

### 分组与共享状态（`teams` / `shared_state`）

它派出去的几个怎么配合写在它的文件里，不写死在人设里（实现 `agent::collab`）：

```yaml
teams:
  - name: 审查组
    hub: 汇总            # 可选：组员每一跳的结论直接发给它
    members: [汇总, 正确性, 安全]
    note: 一句话说这组怎么配合
shared_state:
  - memory: review-findings        # 工作区记忆 topics/ 下的一篇笔记（不带 .md）
    owner: 汇总                     # 角色 id 或 main；不写 = 谁都可以写
    note: 跨会话仍成立的关键结论
  - path: .dock/review/BOARD.md    # 工作区里的相对路径，目录以 / 结尾
    owner: 汇总
    note: 看板
```

- 一个角色只能在一组；组至少两人；枢纽要在组里。`owner` 只认名册里的角色或 `main`。
- 运行时两件事：
  - 渲染成系统提示里的 `<collaboration>` 段（`harness` 插件的 `system-prompt` 部分读视图 `preset` 放进去，槽位 22，紧跟人设）。主代理看全貌（自动入组、组员怎么交接）；组员看自己的组、枢纽是谁、共享状态归谁写。静态，只由预设决定，不影响前缀缓存。
  - `task` 派组里的角色时自动入那一组，不用传 `team`；传了别的组被拒（见 [task](task.md)「组员互发」）。
- **git 项目里别用 `path`**：能写的角色各自隔离在自己的工作树里，写的是自己那份文件，别人看不到（`dock check preset` 会提醒）。
  大家要看的放 `memory`。
- 记忆笔记：记忆开着时每一步开头的记忆索引会带上笔记的最新标题行，所以适合放「大家要及时知道」的结论；读全文用 `memory_get`。记忆关着时协作段让代理跳过它、只用文件。
  写笔记用写文件工具：智能授权档下写全局 / 当前工作区的笔记直接放行，见 [memory](memory.md)「写笔记的权限」。
- 子代理继承所属预设的这两项（`inherit_scope`）。
- 上层没写就沿用下层的；写 `[]` 才是不要。
- 编辑时名册里删了 / 改了角色而没同时传这两项：成员、枢纽、写入人按新名册修剪（`prune_collab`），成员不到两个的组整组去掉。

### 子代理规矩（`subagents`）

```yaml
subagents:
  max_depth: 1        # 嵌套深度：1 = 子代理不能再派（默认）；2 = 子代理还能派一层，派谁看它自己的 agents
  checkin:            # 到点提醒，不是止损；没写的项取默认，写 0 关掉这一项
    steps: 30         # 这一轮的采样步数，默认 30
    minutes: 10       # 这一轮的用时，默认 10
    tokens: 1000000   # 这一轮用掉的输入 + 输出 token，默认 100 万
```

- `checkin`：子代理一轮里任一项过了间隔，下一步前追加一条 `Check-in` 提醒（当前步数、用时、token），
  要它有进展先 `send_message` 汇报、没做完先简短汇报再接着做、做完把剩下的补上；之后每再过一个间隔提醒一次，
  每轮重新计。不停它、不收它（docs/SUBAGENT-FORK.md 第 5 节第 4 条）。拿不到 `send_message` 的角色只提醒接着做、最后写清做了什么。
- 间隔跟**派它的那一页**的预设走（出生时定）；`max_depth` 跟发起 `task` 的那一页走，子代理继承所属预设的。
- 界面上还不能编辑，写 YAML。

### 第一次采样预览（`preset/preview`）

GUI 预设编辑器「概览」里看「开新会话、用户说第一句话时模型收到的完整请求」，也能看任一子代理被派活时的第一次采样。

- 网关在选定项目（不选 = 日常聊天）挂一张看不见的临时页（`Tabs::mount_scratch`：不入册、`Sessions::detach_disk` 不落盘），套上要看的预设（可以是没保存的草稿，`AgentPreset::with_edit`），照真实一轮走到采样之前（`preview_first_request`）：系统提示按段、第 0 步 `agent/step-start` 的提醒（按真实位置插在第一句话前后）、这一页的工具表。用完拆掉。
- 子代理（`preview_role_request`）照 `task` 派它时搭：角色预设（`role_preset`，与派活共用）、组员挂自己那一档能力、`[角色] 描述` 和末尾跟位置有关的那几句。
- 不跑 `agent/pre-step`（`UserPromptSubmit` hooks）、`SessionStart` hooks，项目的行为插件不加载：预览不替用户执行命令。回包的 `notes` 写明这些差别。

### 开场示例（`starters`）

- 新对话页选中这个预设时给的几条示例提问。
- 客户端显示用，模型看不到。最多 6 条，每条最多 300 字（`MAX_STARTERS` / `MAX_STARTER_CHARS`）。
- `preset/list` 每项带 `starters`。

### 在会话里建预设

- 没有专门的模型工具（`propose_preset` 已删）。
- 内置技能 `dock-harness` 的 `references/presets.md`：问清用途 → 起草整份给用户看 → 确认后才写盘 → `dock check preset` 检查 → 回读核对。
- 名册提示（`subagent_role_hint`）和 `task` 的空名册报错都指着这个技能。

### GUI 预设编辑器

- 桌面端侧栏「Agent 预设」整页：左栏顶上切换预设 / 新建，下面是分区导航；右边整块是配置区。
- 新建：草稿只在界面里，一步步配，最后「检查并创建」一次 `preset/create { preset }` 写下整份。
  - `AgentPresets::create_from`：先校验、再占 id、再写盘；校验不过不留目录，写盘失败收回目录。
- 经网关 `preset/get` / `preset/update` / `tool/catalog` 编辑同一批文件。
- 每个工具（含各 MCP 服务下的）都能展开看完整描述和参数表：`tool/catalog` 带 `description` / `parameters`。
- `AgentPresets::update` 整份写下。名单（`agents`）没动就不传；传了，少了谁只是不再派它。
- 内置预设写成用户层覆盖，只写改动。
- 损坏的预设整份重写。
