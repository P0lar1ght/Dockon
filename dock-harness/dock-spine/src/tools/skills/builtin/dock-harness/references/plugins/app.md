# 网页界面：Dock App — `inject: "tui.slots"`

插件自己的网页，开在桌面端右侧。网页是普通 HTML / JS，直接调插件脚本里的函数。
连着远程 Dock 也一样写：脚本在远程那台跑，网页在用户的电脑上开。

## 先看要不要

| 要的界面 | 用什么 |
| --- | --- |
| 一个状态、几个按钮、一张表、设置 | `ui.md` 里的状态栏、面板、卡片、设置卡：终端和桌面端都能看，不用写网页 |
| 图表、看板、拖拽、编辑器、实时刷新 | Dock App |
| 给别的 MCP 客户端也用 | MCP Apps，不是这个 |

终端里没有网页，只显示 `text` 那段文字。

## 从骨架开始

```
python3 $SKILL_DIR/scripts/scaffold.py plugin books --app
```

生成一颗能直接装的「读书清单」：网页能加、能勾，AI 用工具加的网页马上变。**先装上看它跑起来，再换成自己的内容。**

| 文件 | 管什么 |
| --- | --- |
| `source.rhai` | 状态、给网页的函数（`api`）、给 AI 的工具：都走同一个 `store()`，所以两边看到的是同一份 |
| `app/index.html` `app/main.js` | 页面。`call()` 把插件给的错误写出来；`render()` 用 `textContent` 放数据，别拼 HTML |
| `app/style.css` | 和桌面端一个样子的底子：按钮、输入框、表格、卡片、`.tag` 状态胶囊、`.empty` 空状态，留着直接用 |

## 脚本这边

- `host.register_app(#{ title, page?, text?, api? })`：一颗插件一个。`page` 默认 `app/index.html`，
  必须在子目录里；**那个目录里的文件全部交给网页**，密钥、脚本别放进去。
- `api` 的函数收一个 map（网页没传就是空的），返回什么网页拿到什么；`throw "原因"` 就是网页收到的错误。
  最多 1 MB，多的分几次取。经 `bash` 拿的数据一次只有 20 KB（`host-api.md`）。
- `host.app_emit(名字, 数据)`：推给开着的网页，一条最多 64 KB。没人开着就丢了，所以状态要存在脚本里。
- `host.open_app()`：在正看着这个会话的窗口里打开。一般放在 AI 的工具里。
- 函数里用 `host.call_tool` 照样过权限门，确认弹在网页所在的那个会话。**每点一下都要跑一条要确认的命令，这页面就
  没法用**：先看 `host-api.md`「哪些命令不弹确认」，能一次多取就多取，翻页、排序、搜索放在网页里做；
  躲不开的，动手前先告诉用户会问几次。
- 网页传来的值拼进命令前一律过 `quote()`（`host-api.md`「`bash` 回的是…」）；文件路径只认自己列出来过的那些。
- 函数可以跑很久（让 AI 审一遍要几分钟也行）：网页上先把按钮禁掉、写「正在审…」。
- 用户在网页上做了什么，AI 不会自己知道：记下来，用 `agent/step-start` 钩子告诉它（`hooks.md`）；
  要它马上就办（「问 AI」这种按钮），函数里 `host.followup("…")`。问模型一句用 `host.llm`，另开会话用
  `host.session_start`（`agents.md`）。
- 想给个命令：`host.register_slash(#{ command: "books", kind: "slot", text: "<插件 id>" })`。
  不给也找得到：桌面端侧栏「插件」里选中它，或会话右侧面板的「插件」。

## 网页这边

`window.dock` 是桌面端放进来的，不用引 SDK：

| 写法 | 作用 |
| --- | --- |
| `await dock.app.call(名字, 参数)` | 调 `api` 里的函数；失败抛错，`e.message` 是插件的原话，`e.code` 见下 |
| `dock.app.on(名字, fn)` | 收 `app_emit` |
| `dock.onConnect(fn)` | 打开时跑一次，断线重连后再跑一次：取数据写在这里 |
| `dock.host` | `{ name, remote }`，连的是哪台 Dock |
| `dock.theme`、`dock.on("theme", fn)` | `light` / `dark` |
| `dock.open(url)` | 用系统浏览器打开链接 |

- `e.code`：`app_error` 插件抛的；`offline` 断线了，这次调用**可能已经执行**，会改东西的别自动重试；
  `no_function` 没登记；`too_large` 超过 1 MB；`busy` 排队的调用太多，多半是页面在不停地调；
  `unreachable` 地址在远程那台机器上。
- 页面开在会话右侧（宽 400–900，用户能拖）、侧栏「插件」里、或单独一扇窗：别写死宽度，太宽的表在自己的框里横着滚。
- 读会话：`dock.activeThread` 是用户正在看的会话 id（独立窗里是 `null`），`dock.on("activeThread", fn)` 收它变；
  `await dock.call("threads.list")` 是全部会话，`dock.call("threads.history", { threadId })` 是一个会话从头到尾的事件，
  `dock.call("threads.watch", { threadId })` 之后实时的从 `dock.on("event", fn)` 来（一秒可能上百条，攒着画）。
- 收到推送、隔几秒重取时，**数据没变就别重画**（和上次的 `JSON.stringify` 比一下），变了也要把用户点开的、选中的
  按 id 记住再画回去：整段换掉的话，用户点到一半的东西就没了。
- 颜色用现成的变量，深浅主题自动跟着变：`--dock-bg` `--dock-surface` `--dock-fill` `--dock-line`
  `--dock-ink`（到 `-5` 越来越淡）`--dock-accent` `--dock-success` `--dock-warning` `--dock-danger`
  `--dock-font` `--dock-mono`。
- **不许联网**：CDN 的脚本、字体、图片都加载不了，库要下载下来放进 `app/`。要联网的事由脚本做
  （`http.md`）。
- 可以有多个文件、ES 模块、图片、字体；最多 500 个、一共 32 MB。`localStorage` 能用，只存看法
  （筛选、折叠），数据存在脚本里。

## 检查

1. `check.sh plugin <目录>`：能登记上就会写「网页界面（能调 …）」。它不打开网页，函数写错只有调到才知道：
   网页要调的每个函数都用 `--api <函数> '<JSON 参数>'` 真调一次。
2. 装上之后调一次会 `open_app` 的工具，再 `cordis_inspect plugin: "<id>"`：`log` 里有「网页调 list：好了」
   就是页面打开了、取到了数据；没成的带着原因。画面你看不到：请用户看一眼，说清哪些没看过。
3. 改了 `app/` 里的文件：再 `reload` 一次，开着的网页自己换成新的。

| 现象 | 原因 |
| --- | --- |
| 页面白的、没有数据 | `cordis_inspect plugin: "<id>"` 看 `log`：没有「网页调 …」是网页自己没跑起来（JS 写错、引了 CDN），有就看它的原因 |
| `'go' is a reserved keyword` | `api` 的名字撞了 Rhai 保留字（`go`、`call`、`new`、`default`…）：换一个，或加引号 `"go": |args| …` |
| 点了没反应 | `app/` 里引了 CDN；或者没 `catch`，错误没显示出来 |
| 状态没变 | `for e in list { e.x = 1 }` 改的是副本，见 `rhai-pitfalls.md` |
