# dock-plugins

Dock 的插件宿主。插件就是 `.dock/plugins/<id>/` 一个目录（`source.rhai` + 可选 `plugin.toml`），用来接管 harness：
什么时候往对话里放什么、系统提示怎么拼、工具调用前后拦不拦、回合结束算不算完、请求失败怎么恢复。

| 模块 | 是什么 |
|---|---|
| `runner` | `"dynamicCordisRunner"` 服务：装载、热重载、停用、落盘、报错记录 |
| `runner/control` | 控制点表：每个能拦流程的 waterfall 一行，载荷和返回都是 JSON，和脚本语言无关 |
| `runner/host_core` | 一次插件运行的状态（`HostCore`）、出错记录、「替哪一页跑」的认法，和语言无关 |
| `runner/host_fns` | host 函数表：一行一个 `host.<name>`，JSON 进、JSON 出，各语言的宿主按表登记 |
| `runner/callback` | 脚本函数交给宿主后的样子：语言无关的回调句柄（JSON 进、JSON 出） |
| `runner/host_callbacks`、`runner/host_observe` | 带回调的 host 函数（`register_*`、`card`、定时器）和 `host.on`（控制点 + 观察者表） |
| `runner/extend` | `"hostExtensions"`：别的 crate 按同样的形状往 `host` 上加函数（`dock-orchestrator` 的 `session_*`） |
| `runner/rhai_*` | Rhai 宿主：把表登记进引擎、把 Rhai 函数包成回调句柄，外加要字节的 `read_bytes` / `http_request` 和只做计算的包 |
| `runner/builtin/harness` | 自带插件 `harness`（系统提示、规约、记忆、目录、循环守卫……，docs/HARNESS-POLICY.md） |
| `cordis_tool` | 模型工具 `cordis_plugin`（装 / 重载 / 停用）和 `cordis_inspect`（只读） |
| `hooks_bridge` | 插件 `hooks-bridge` + `/hooks`：Claude Code / Codex / Dock 格式的 command hook，每个事件包成一个 `ScriptFn` 挂到控制点表上（docs/HOOKS.md） |

```rust
let root = cordis::Context::new();
dock_plugins::install_app(&root).await?; // spine 的 install_services + 插件宿主
```

依赖方向：这里依赖 `dock-spine`，spine 不认识这里。别的测试树要产品同款的行为调 `install_policies`。
接一种新脚本语言：给控制点表一个 `control::ScriptFn`（JSON 进、JSON 出，见 `runner/control/mod.rs`），
再按 `runner/host_fns.rs` 的表把 `host.*` 登记进去、把那门语言的函数包成 `callback::Callback`。
