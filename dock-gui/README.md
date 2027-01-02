# dock-gui

Dock 的桌面 GUI（Tauri 2 + React + Tailwind v4）。
已接真 Dock（`dock serve` + dock.1）。进度见 `docs/PROGRESS.md`。

## 与 Dock 的关系

- 独立工程，`src-tauri/` 自带 `[workspace]`。
- 启动时拉起一个 `dock serve`（headless）。
- ticket 经 Dock 的 stdout 交给 Tauri。
- 前端经 loopback WS 走 dock.1。
- 一个 Dock 进程，跨目录列会话。
- 每个会话用自己的 cwd。

## 目录

- `wonder-ui/`：设计稿源码，按组件分目录，只读。
- `docs/`：进度、设计对照、动效规范、设计任务书规则（`DESIGN-BRIEF.md`）。
- `src-tauri/src/dock.rs`：拉起并看管 Dock。
- `src/dock/client.ts`：dock.1 客户端。
- `src/dock/project.ts`：事件 → 界面条目。
- `src/dock/store.ts`：`useDock()` 全部状态。
- `src/components/`：界面组件。

## 开发

```bash
cd dock-gui
npm install
npm run tauri dev      # 起窗口
npm run build          # tsc + vite
```

先在仓库根 `cargo build -p dock-cli`。
开发构建默认用 `../target/debug/dock`。

可执行文件叫 `Dock`（`target/debug/Dock`）。

## 打包

```bash
npm run bundle                         # release：编 dock，装进 Dock.app，tauri build
npm run bundle -- --debug --bundles app  # 快速自测
```

- `Dock.app` 内置 dock（`Contents/MacOS/dock-cli`）：拖进「应用程序」就能用，不用另装。
- 不叫 `dock`：macOS 默认不分大小写，会和主程序 `Dock` 撞成同一个文件。
- 找 dock 的顺序：`DOCK_BIN` → 开发构建用 `../target/debug/dock` → 内置的 → PATH。
- 图标源文件是 `src-tauri/icons/Dock.icon`（Xcode 的 Icon Composer 打开改）：打包时 actool 编成 `Assets.car`，
  浅色 / 深色两套；App 开着时程序坞图标跟白天 / 黑夜换（`app_icon.rs`），没开着时由系统按「图标和小组件样式」定。改了它要重新导出 `icons/dev-light.png`、`dev-dark.png`
  （开发版用）和 `icon.icns` 等（`ictool … --rendition Default|Dark`，再 `npx tauri icon`）。
- 还没签名公证：别的机器上打开会被 Gatekeeper 拦（右键「打开」或 `xattr -dr com.apple.quarantine`）。
- `npm run bundle -- --upload`：打完把 dmg 和自动升级的包传到 `v<版本>` 那个 Release（见下节）。
- `npm run release`：一条命令发版（打 tag → 等工作流 → 打包上传 → 签终端版 → 写发布说明 → 核对），见 `docs/DEVELOPMENT.md`「版本号」。

## 自动升级

- `src-tauri/src/updater.rs`，用 Tauri 官方的 `tauri-plugin-updater`：启动 15 秒后查一次，之后每 4 小时；
  端点是 `https://github.com/P0lar1ght/Dockon/releases/latest/download/latest.json`（`tauri.conf.json` 的 `plugins.updater`）。
- 查到新版先在后台下好、校验签名，存到 `~/Library/Caches/com.p0lar1ght.dock/updates/`（包 + `pending.json`），内存里不留；
  App 重开时从这里认回来，不重下，已经不比当前新的就删掉。侧栏左下出「重启更新」（本机有会话在跑要再点一次确认），
  设置 → 关于有状态和「检查更新」。
- 空闲提示：新版下好后，本机没会话在跑 / 在等人、主窗口 10 分钟没人动，弹「退出并安装」；「稍后」2 小时内不再问，
  中途有会话跑起来就自己收起（判断在 `src/dock/idleUpdate.ts`）。
- 没点、直接退出 App 也会在退出时装上（Dock 进程收掉之后），下次打开就是新版。整个 `.app` 一起换，内置的 `dock-cli` 跟着新。
- `requireSignedVersion`：签名里带的版本要和 `latest.json` 一致，拿旧版的合法包冒充新版装不上。
- 包要用 `~/.tauri/dock-updater.key` 签名，公钥在 `tauri.conf.json`；签名对不上 App 拒装。`npm run bundle` 自动读这把私钥
  （`DOCK_UPDATER_KEY` 换路径），没有就只打 App / dmg、不出更新包。**私钥丢了已装的 App 就收不到更新了**，要备份。
- 产物在 `src-tauri/target/release/bundle/updater/`：`Dock_aarch64.app.tar.gz`、`.sig`、`latest.json`。上传时先包后 `latest.json`。
- debug 构建和 `DOCK_DISABLE_AUTOUPDATE=1` 不跑。
- 更新内容：`latest.json` 的 `notes` 是打包时从 `CHANGELOG.md` 这一版提炼的几行（`scripts/release-notes.mjs`：每条新增的
  粗体标题，最多 6 条，修复、变更只报个数），显示在空闲弹窗、「重启更新」的悬停说明和「关于」页；完整的链到 Release 页。
- 撤回：正在跑的版本在 GitHub 上被改成了预发布（见 `docs/DEVELOPMENT.md`「撤回一个版本」），远端 `latest.json` 退回上一版。
  查到远端比自己旧时，用系统的 curl 问一句 GitHub 自己那版是不是预发布（测试可设 `DOCK_UPGRADE_YANKED=0.4.2`），
  是就放行装旧版（`version_comparator`），照常下载、落盘（`pending.json` 记 `downgrade`，重开也认得），
  侧栏变成「重启换回」。这是唯一会装旧版的情况。

## 环境变量

- `DOCK_BIN`：Dock 可执行文件路径。
- `DOCK_GUI_CWD`：Dock 启动目录（开发用）。
- `DOCK_GUI_ORIGIN`：覆盖 webview Origin。
- `DOCK_HOME`：Dock 数据目录（测试用临时目录）。

## 快捷键

- `⌘B`：折叠侧栏。
- `` ^` ``：开关底部终端。
- 全部快捷键：设置 › 快捷键（定义在 `src/dock/shortcuts.ts`）。
