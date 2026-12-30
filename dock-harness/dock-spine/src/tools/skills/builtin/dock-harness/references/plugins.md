# 插件：写、改、调试（Rhai）

本文件只放流程和路由。细节在 `references/plugins/`，例子在 `examples/plugins/`，**用到哪块再读哪块**。

## 0. 先选对载体

| 用户要的 | 用什么 |
| --- | --- |
| 「以后 / 每次 / 不许 / 必须」：要 agent **一定**照做的规矩 | **行为插件**（钩子）。写进记忆或提示词只是建议，模型可能不照做 |
| 用户已经有 Claude Code / Codex 的 hooks 配置 | 不用写插件：在 `~/.dock/config.toml` 写 `[hooks] claude_code = true`（或 `codex = true`），`/hooks` 看生效了哪些 |
| 读写文件、跑命令、抓网页 | 现成工具（`bash` / `read_file` / `web_fetch`），不要包插件 |
| 一套可复用的做事说明 | 技能（`.dock/skills/<name>/SKILL.md`） |
| 多个子代理按阶段编排 | 工作流，见 `workflows-js.md` |
| 换人设、工具名单、子代理名册 | Agent 预设，见 `presets.md` |
| 别的语言写的重能力、要给别的客户端也用 | MCP 服务器，见 `config.md` |
| 新模型工具 / 斜杠 / 面板 / 状态栏 / 设置卡 | 插件，本技能 |
| 看板、图表、编辑器这种要自己画的界面 | 插件带网页（Dock App），见 `plugins/app.md` |

## 插件能做、MCP 做不到的

MCP 要等模型来调；插件包在模型外面，每一次调用、每一轮都会经过它：

| 想要 | 怎么做 | 例子 |
| --- | --- | --- |
| 规矩变成保证 | `tools/pre-execute` 返回 `deny` / `ask` | `examples/plugins/guard.rhai` |
| 完成标准 | `agent/turn-end` 返回字符串 = 不许收尾，接着干 | `examples/plugins/done-check.rhai` |
| 每一轮下面挂卡片和按钮 | `host.card`（`plugins/ui.md`） | `examples/plugins/done-check.rhai` |
| 盯着外面的事，出事了叫醒 agent | `host.every` + 只读命令或 `http_request` + `host.followup`（`plugins/host-api.md`「定时器」有整段例子） | — |
| 省 token / 保缓存 | `tools/execute` 改写结果 | `examples/plugins/trim-output.rhai` |
| 成本、缓存命中、每一步复盘 | `session/entry` 的 `assistant` 条目带用量（`plugins/hooks.md`） | — |
| 让模型复审 / 分类；换个模型来审、另起会话 | `host.llm`、派子代理（`plugins/agents.md`） | — |
| 跨重启的计数和状态 | `host.load` / `host.save` | — |
| 只发变了的、或看这段对话里说过没有 | `host.history`（`plugins/host-api.md`）。别自己记「上次发了什么」 | 自带 `harness` 的 `memory` 部分 |

## 1. 插件就是一个目录

```
.dock/plugins/<id>/source.rhai    项目级（覆盖同名的用户级）
.dock/plugins/<id>/plugin.toml    可选：名字、用途、开关、免确认的 HTTP host
<…>/<id>/app/index.html           可选：网页界面（`plugins/app.md`）
~/.dock/plugins/<id>/…            用户级，所有项目都加载
```

- 目录名就是插件 id（2–32 位，小写字母开头，`a-z0-9-`）。一个用途一个目录。
- 写在这里就是永久的：启动时自动装上，所有会话可见。
- 没有「会话插件」「版本号」要管：改文件、reload，就这样。

## 2. 标准流程

1. `cordis_inspect`（不带参数）：看现在有哪些插件、各自状态。
   改已有插件：`cordis_inspect` 带 `plugin: "<id>"`，再 `read_file` 它的 `source.rhai`。
2. 问清楚（`ask_user_question`）：规矩的边界（拦什么、放什么、要不要用户点头）、放项目还是用户级、
   要访问哪些外部域名、密钥从哪来。会影响所有会话的钩子（拦工具、改系统提示）先说清楚再写。
3. **贴草稿、等确认**（规矩在 `SKILL.md` 第 2 节）：另外说清拦什么、放什么、怎么判断、已知漏网的写法。
4. 写文件：`python3 $SKILL_DIR/scripts/scaffold.py plugin <id> --scope project|user` 生成骨架，
   再填进确认过的内容；或从 `examples/plugins/` 里挑最近的一份抄进 `.dock/plugins/<id>/source.rhai`。
   要包 HTTP API 就在 `plugin.toml` 写 `[permissions] http = ["api.example.com"]`。
5. **先离线检查**：`sh $SKILL_DIR/scripts/check.sh plugin <插件目录>`——和 reload 同一条路编译、
   跑 `apply`，报错带行号，但装在一棵一次性的树上，不碰用户的会话、不弹确认框。
   有工具就再 `--call <工具名> '<JSON 参数>'` 真调一次：工具体里的运行期错误（`Function not found`、
   取错字段）只有调到才会出现；里面有要用户确认的命令时会停下来说是哪一条，那种装进会话再试。
   `--api <函数> '<JSON 参数>'` 调网页用的函数，`--tick` 不等时间让定时器各跑一次，`--action <卡片 id> <按钮 id>`
   点前面挂出来的卡片；这几样能连着写、按顺序跑，跑完列出卡片、要送给 AI 的话、状态项和日志。
   `--set <设置>=<值>` 当用户在设置卡里填了它（`secret` 字段也行）：**别把测试用的密钥、时间写死在源码里**。
   插件存的数据和设置都不落盘，但**请求和命令是真的执行**：地址、密钥填测试用的。挂了 `tools/pre-execute` 钩子会自动拿
   命令、读、写、改、MCP 几种调用各试跑一次，出错就不通过；拦得对不对再用
   `--pre-execute <工具名> '<JSON 参数>'`（可以写多次）看它对每次调用的裁决——放行 / 要用户点头 /
   拒绝 / 改写——**工具本身不会执行**，所以拦 `rm -rf` 的插件不用真跑 `rm -rf` 来试；把该拦的、
   不该拦的（容易误报的）各列几条。反复改到通过，省得在用户会话里一次次 reload 失败。
6. `cordis_plugin` `action: "reload"`、`id: "<id>"`：装进用户的会话。
   每次都要用户点头，自动批准也不算数；他选「始终允许」的话，同一个插件改代码再装就不问了
   （多挂一个钩子、多声明一个域名还会问）。用户拒了就别再要。
   它平时按需：工具表里看不到就用 `search_tool` 按名字找，再经 `use_tool` 调。你是被派出去的就装不了，
   把目录告诉派你的那个。当前预设真没给它（比如「极简」）：告诉用户换「编码」预设，或者在这个项目里开
   一个新会话（项目插件开页时自动装，会先弹一次确认）。
7. 看回执：`登记：` 那行列着装上的工具 / 斜杠 / 面板 / 钩子；`下一步：` 告诉你怎么验证。
8. 验证：用 `use_tool` 调刚登记的工具（`tool_name` + `tool_input`）；钩子就直接触发一次
   （比如调被拦的那个工具）；定时器等它跑过一次。然后 `cordis_inspect plugin: "<id>"`：面板和状态项此刻写着什么、
   最近的日志、没接住的错都在里面——你看不到屏幕，靠它确认用户看到的是对的。
9. 出错：回执里有原因和行号。**改同一个目录的文件，再检查、再 reload**。新版没起来时上一版
   照跑，用户手上的功能不会断。不要另起一个目录。

## 3. 两颗工具

| 工具 | 干什么 |
| --- | --- |
| `cordis_inspect` | 只读。不带参数 = 插件概览；`plugin` = 一个插件（目录、登记了什么、面板和状态项此刻的内容、最近的日志和错误）；`what` = 参考段（`services` / `tools` / `builtins` / `events` / `slots`） |
| `cordis_plugin` | `reload`：读目录、编译、装上（替换正在跑的那版）；`disable`：停掉并写 `enabled = false`，文件留着 |

## 4. 按需读参考

先读要用的那几份，别全读（一次读太多会被截断）。常见的几种这样就够，写的时候手边放着 `rhai-pitfalls.md`：

| 做什么 | 读 |
| --- | --- |
| 看板、小工具页面 | `app.md`；数据从命令来的，加 `host-api.md` 里 `bash` 那几节 |
| 盯着一件事：CI、日志、网页 | `host-api.md`「替哪个会话跑」「定时器」「盯一个日志文件」；`ui.md`「状态栏」 |
| 守规矩：拦命令、要点头、没测不许收尾 | `hooks.md`、`examples/plugins/guard.rhai` |
| 让另一个 AI 审、几个 AI 配合 | `agents.md`；要拦着等结果的加 `hooks.md` |
| 记账、统计 | `hooks.md`「`session/entry`」；`host-api.md`「跨重启的小存储」；`app.md` |

手册里写了的不用再查 `cordis_inspect what: "builtins"`（23 KB）；手册没写的才查。

全部的（路径可以直接给 `read_file`）：

| 要做的事 | 读 |
| --- | --- |
| 脚本外形、`plugin.toml`、`inject`、状态放哪 | `$SKILL_DIR/references/plugins/package.md` |
| `host.register_tool` / `call_tool` / `secret`、`followup`、定时器、存储；代码替哪个会话跑、**哪些命令会弹确认** | `$SKILL_DIR/references/plugins/host-api.md` |
| 问模型一句、派子代理审、另起会话并排跑、自己的目标流程 | `$SKILL_DIR/references/plugins/agents.md` |
| 斜杠、面板（slot）、视图树、工具卡、设置卡、状态栏、回答下面的卡片 | `$SKILL_DIR/references/plugins/ui.md` |
| 自己的网页界面（Dock App） | `$SKILL_DIR/references/plugins/app.md` |
| 回合开始 / 结束插提醒、观察会话（`session/entry`）、拦 / 要确认工具调用 | `$SKILL_DIR/references/plugins/hooks.md` |
| 调 HTTP API、上传文件、签名、正则、时间 | `$SKILL_DIR/references/plugins/http.md` |
| reload / disable / 回滚 / `@<id>` | `$SKILL_DIR/references/plugins/lifecycle.md` |
| Rhai 语法报错 / `Function not found` | `$SKILL_DIR/references/plugins/rhai-pitfalls.md` |
| 其它报错对照 | `$SKILL_DIR/references/plugins/troubleshooting.md` |

例子（拷进插件目录就能 reload）：

| 文件 | 演示 |
| --- | --- |
| `$SKILL_DIR/examples/plugins/plugin.toml` | 插件目录的元信息与 HTTP 声明 |
| `$SKILL_DIR/examples/plugins/ping.rhai` | 最小的一颗工具 |
| `$SKILL_DIR/examples/plugins/app/` | 带网页界面的整颗插件（`scaffold.py plugin <id> --app` 拷的就是它） |
| `$SKILL_DIR/examples/plugins/memo.rhai` | 状态 + 两颗工具 + 斜杠 + 面板 |
| `$SKILL_DIR/examples/plugins/api-tool.rhai` | HTTP API + 设置卡里的密钥 + 缺密钥时的提示 |
| `$SKILL_DIR/examples/plugins/guard.rhai` | 项目规约守门：不可回滚的命令拒、冻结目录不许改、`git push` 要点头 |
| `$SKILL_DIR/examples/plugins/done-check.rhai` | 完成标准：改了 `.rs` 没跑测试不许收尾 + 「跑测试」卡片 |
| `$SKILL_DIR/examples/plugins/trim-output.rhai` | 去掉 ANSI 颜色码、超长输出只留头尾 |

## 5. 交付规矩

- 先交付一个能跑的小版本，装上、验证，再按用户反馈改。不做猜测性的变体和样品页。
- 用真能力验证：装上 ≠ 能用。工具要真调一次，面板请用户打开看一眼。
- 密钥不写进源码：用设置卡的 `secret` 字段或 `host.secret`，缺了就**返回**一句告诉
  用户去哪填，别抛错让自己反复重试。
- Rhai 不是 JS：`try` 只能当语句、`fn` 只能写在顶层且不捕获外层变量、函数参数是
  值拷贝、没有 `null` / `slice`。报 `Function not found` 先读 `rhai-pitfalls.md`。
- 脚本只能用 `tools` / `slash` / `tui.slots` 等几个服务；`inject` 一个名字只是等它
  挂上，不等于能调它。见 `package.md`。

## 6. 汇报

告诉用户：插件 id 和目录、登记了哪些工具 / 命令 / 面板 / 钩子、实际验证到哪一步、
没验证到的是什么、要用户自己填的配置（比如密钥在设置页哪张卡）。
