# dock-workflow

脚本驱动的工作流引擎：脚本里的 `agent()` / `parallel()` / `phase()` / `log()` / `pause()` 等
翻成宿主请求（`WorkflowHostRequest`），由 Dock 的工作流宿主（`dock-spine` 的 `tools/workflow`）执行。

脚本是 JS，跑在 QuickJS 里（经 `rquickjs`）：

- `src/js/prelude.js`：脚本看得到的全部接口；`src/js/mod.rs` 给它几个原语、跑事件循环、管停止和上限。
- `src/js/outline.rs`：让脚本对着假宿主走几遍，画出流程图。
- `src/saved.rs`：按内容认做完的调用，续跑直接用。
- `src/validate.rs`：冒烟——假结果照 `schema` 造，走一条路。

## 来源

派生自 grok-build 的 `xai-workflow`（Apache-2.0），2026-09-10 拷进本仓库的 `vendor/xai/workflow`
作为冻结副本，2026-12 收回成第一方 crate，在本仓库维护，不再跟上游同步。许可证仍是
Apache-2.0（本目录的 `LICENSE`），见仓库根目录的 `NOTICE`。

## 相对上游的改动

按 Apache-2.0 第 4(b) 条，改过的文件在这里列出：

- 包名 `xai-workflow` 改为 `dock-workflow`（crate 名 `dock_workflow`），版本跟随工作区。
- 上游的 Rhai 引擎和记录（`engine.rs`、`journal.rs`）已删，换成 `src/js/` 和 `src/saved.rs`，两者是本仓库写的。
- `src/meta.rs`：读 JS 的 `meta`；多认 `title`、`examples` 两个可选键，各有长度上限。
- `src/host.rs`：去掉名额预留、模板、埋点、取 diff 几种请求；`AgentOpts` 多 `title`、`fallback_models`；加了续跑回放和 token 用量。
- `src/run.rs`、`src/validate.rs`：跟着引擎改写。
