# Dock App

插件自己的网页界面。网页是普通的 HTML / JS，直接找自己的插件办事；
给 AI 的工具和给网页的函数写在同一份脚本里，状态天然共用。

```
网页 app/index.html ──dock.app.call("restart", …)──▶ source.rhai ◀──工具 deploy_restart── AI
        ▲                                               │
        └────────────host.app_emit("status", …)─────────┘
```

## 和 MCP Apps 的分工

两套不混：

| | Dock App | MCP Apps |
|---|---|---|
| 界面来自 | Dock 插件 | MCP 服务器 |
| 协议 | 我们自己的（本文） | 公开标准（`docs/tools/mcp.md`） |
| 后台 | 插件脚本 | MCP 服务器进程 |

终端没有网页，只显示插件给的一段文字。iOS 和浏览器 UI 暂时不支持。

## 在哪打开

| 入口 | 什么时候用 |
|---|---|
| 侧栏「插件」里选中它 | 看看它长什么样。停在「界面」，切到「文件」能改 `app/` 里的网页，保存后切回来就是新的 |
| 会话右侧面板的「插件」，或插件登记的斜杠命令 | 边聊边用，能弹成独立窗 |
| 脚本里的 `host.open_app()` | AI 替你打开 |

几处可以同时开着，看到的是同一份。

## 目录

```
~/.dock/plugins/deploy/
  plugin.toml
  source.rhai      干活：给 AI 的工具、给网页的函数、钩子
  app/             长相：这个目录里的文件网页都能用
    index.html
    main.js  style.css  logo.png …
```

- 网页要放在插件目录的**子目录**里：整个子目录交给网页，脚本不在里面。
- 最多 500 个文件、单个 8 MB、一共 32 MB。
- 不给网页的：点开头的文件和目录，指到它们或指到目录外面的软链，管道这类不是文件的东西。
- 不用构建。用了打包器就把产物放进 `app/`。

## 脚本

```rhai
host.register_app(#{
    title: "部署看板",
    page: "app/index.html",            // 可省，默认就是它
    text: || "测试环境：正常",           // 可省，终端里显示的
    api: #{                            // 网页能调的函数
        status:  |args| host.load("status"),
        restart: |args| restart(host, args.env),
    },
});
host.open_app();                       // 在桌面端打开（正在看这个会话的那个窗口）
host.app_emit("status", #{ ok: true }); // 推给开着的网页
```

- 一颗插件一个 App，id 就是插件 id。停用、换版时跟着卸下、换新。
- `api` 的函数收一个参数（网页没传就是空 map），回什么网页就拿到什么；`throw "原因"` 网页收到的就是这句话。
- 函数替**网页所在的那个会话**跑：里面 `host.call_tool` 照样过权限门，确认框弹在那个会话里。
  那个会话关着就先打开；找不到就报错，不会换到别的会话里跑。独立窗里没有会话，按插件最近打过交道的那个算。
- `app_emit` 给小状态用，一条最多 64 KB。大的数据推个信号，让网页自己来取。

函数里能用插件的全部能力，所以网页上点一下就能：

| 想要 | 函数里写 |
|---|---|
| 让当前会话的 AI 接着干 | `host.followup("…")`：闲着就开一轮，在跑就下一步带上。AI 看到的是「插件送来的消息」。用户点出来的每次都叫醒；网页打开时、定时自己调的，5 秒内最多叫醒一次 |
| 问模型一句，不进对话 | `host.llm("…")` |
| 另开一个会话去跑 | `host.session_start(#{ prompt: "…", title: "…" })` |
| 跑命令、改文件、调 MCP | `host.call_tool("bash", #{ command: "…" })`，照样弹确认 |
| 联网 | `http_request(#{ url: "…" })`，域名写在 `plugin.toml` |

## 网页

桌面端把 `window.dock` 放进每个 HTML，不用引 SDK。

| 写法 | 作用 |
|---|---|
| `await dock.app.call("restart", { env })` | 调插件的函数，拿返回值 |
| `dock.app.on("status", fn)` | 收插件推来的，回取消函数 |
| `dock.onConnect(fn)` | 连上时跑：打开那一刻一次，断线重连后再跑一次 |
| `dock.connected`、`dock.on("connection", fn)` | 现在连没连着 |
| `dock.host` | `{ name, remote }`：连的是哪台 Dock |
| `dock.theme`、`dock.on("theme", fn)` | `light` / `dark`，颜色变量自动跟着变 |
| `dock.open(url)` | 用系统浏览器打开链接 |
| `dock.activeThread`、`dock.call("threads.…")` | 读会话，同 `docs/PLUGIN-VIEWS.md`「web 面板」 |

取数据写在 `dock.onConnect` 里，断线重连后页面自己就是新的：

```js
dock.app.on("status", render);
dock.onConnect(async () => render(await dock.app.call("status")));
```

调用失败抛 `Error`，带 `code`：

| `code` | 意思 |
|---|---|
| `app_error` | 插件抛的，`message` 是插件写的原文 |
| `offline` | 和 Dock 断开了；这次调用可能已经执行，别自动重试会改东西的操作 |
| `no_function` | 插件没登记这个函数 |
| `too_large` | 参数或结果超过 1 MB：分几次取 |
| `busy` | 这个界面已经有 64 次调用在排队（同时跑 8 次）：多半是网页在不停地调 |
| `unreachable` | `dock.open` 的地址在远程那台机器上，本机打不开 |

## 连着远程 Dock 时

桌面端在你的 Mac 上，插件在远程那台机器上。网页只经 Dock 那条连接说话，所以写法和本机完全一样，
不用开端口，也不用管地址：

```
Mac                                        远程机器
┌──────────────────────────┐               ┌────────────────────┐
│ 桌面端                    │   一条连接     │ dock serve --remote │
│  └ 网页（沙箱，独立的源）  │◀────────────▶│  └ 插件脚本          │
└──────────────────────────┘               └────────────────────┘
```

- **网页文件从远程取。** 先要一份清单（路径 + 内容哈希），只取本机没有的，分块取，不堵住聊天。
  取过的留在内存里，再打开不重取；插件换了版，只取变了的。
- **脚本动的是远程那台机器**：文件、命令、网络都在那边。网页里的 `dock.open`、剪贴板在 Mac 上。
  所以远程上的 `http://localhost:3000` 在 Mac 上打不开，`dock.open` 会直接报 `unreachable`。
- **断线**（合上盖子、换网络）：页面不关、不清空。等着的调用报 `offline`，连回来自动重跑 `dock.onConnect`。
- **每台 Dock 各是各的**：本机和远程装了同一个插件，是两个独立的页面，浏览器存储也不共用。
- **谁开着推给谁**：`app_emit` 只发给正开着这个 App 的连接，`open_app` 只在正看着那个会话的窗口里打开。
- 远程的 Dock 版本旧、不认识 Dock App 时，看不到这些界面，别的照常。

## 安全

- 网页在沙箱 iframe 里，每台 Dock 的每个插件一个独立的源：碰不到桌面端、碰不到别的 App。
  **Windows 上例外**：WebView2 的自定义协议只有一个主机名（`http://dockapp.localhost/<App>/…`），
  几个 App 同源，`localStorage` 是共用的，一个 App 理论上能读到另一个的。碰不到桌面端这一条不变。
  现在只发 macOS 版；要发 Windows 版，先把这个解决掉。
- **不许联网**，也不能把自己跳到外网去（主窗口只许 iframe 开我们自己的协议）。
  要联网由脚本做（`http_request`，域名写在 `plugin.toml`）。
- 网页只调得到自己插件登记的函数。会改东西的操作在脚本里过权限门，不在网页里。
- `app/*` 只认受信连接（桌面端、设备令牌）。

## 协议（dock.1）

能力位 `dockApps`。`surface/list` / `surface/get` 的面板带 `app: true`。都只给受信连接。

| 方法 | 作用 |
|---|---|
| `app/files { id }` | `{ entry, files: [{ path, size, hash, mime }] }` |
| `app/read { id, path, offset?, length? }` | `{ data, eof }`，base64，一块最多 1 MB |
| `app/call { id, name, args?, threadId?, clicked? }` | `{ result }`；插件抛错是 `app_error`。`clicked: false` 是网页自己调的，不是用户点的 |
| `app/watch { id, on }` | 这条连接要不要收这个 App 的推送；断开自动取消 |
| 推送 `app/events { id, events: [{ name, data }], dropped }` | 攒 100 毫秒一批；`dropped` 是攒太多丢掉的条数 |
| 推送 `app/open { id, threadId }` | 脚本要打开它 |

## 代码在哪

- 脚本侧 `dock-spine/src/host/apps.rs`（文件、调用）、`dock-plugins/src/runner/rhai_host/app.rs`（`host.*`）。
- 网关 `dock-gateway/src/handlers/app.rs`；桌面端 `dock-gui/src/features/plugins/`（`AppPage` 画、`appSite` 取文件、
  `bridge` 是 `window.dock`，`SurfaceBody` 是右侧面板和插件页共用的正文）；外壳 `dock-gui/src-tauri/src/dock_app.rs`（`dockapp://`）。
- 示例：`examples/plugins/deploy-board`（最小的一个）、`examples/plugins/trajectory`（图表、长列表、实时）；给模型看的写法 `dock-harness` 技能的 `references/plugins/app.md`。
- 端到端用 `dock-gui-e2e` 技能：能真的打开网页，也能模拟慢网和断线。

## 还没有的

- 往输入框填字、用你的名义发消息（`host.followup` 发的是插件的消息）。
- 从网页直接下载 / 另存为（脚本能写文件，写在 Dock 那台机器上）、控制窗口大小。
- 读子代理的记录（`threads.*` 只有主会话）；会话历史分段取（现在一次给整份）。
- 权限逐项开关。
- 带自己进程的 App（Node、Python、sqlite）。
