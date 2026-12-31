# dock-guardrail

Dock 的 guardrail 引擎：权限门、智能授权、hooks。**不含插件**，不依赖内核 `cordis`；
spine 的 `host/permissions`、`host/approval` 和 dock-plugins 的 `hooks_bridge` 把它们接成插件。

| 模块 | 内容 | 接在哪 |
|---|---|---|
| `permissions` | 按页一份的审批队列：始终允许 / 拒绝、子代理单独档位、无人值守超时、等的一方没了就撤出队列；`PermissionMode` | spine `permissions_on(ctx)` 填 `GateHost`（发事件、现查档位与无人值守运行），插件 `permissions` |
| `approval` | 智能授权：`rules`（固定规则 + 硬清单）、`judge`（给判断模型的请求、解读回答）、`ApprovalJudge<X>`（按页记住结论） | spine `LlmJudge` 实现 `Judge<Context>`，插件 `approval-judge`；`smart_verdict` 走三层 |
| `hooks` | Claude Code / Codex / Dock 三种格式的配置、跑命令读回答、项目文件信任记录 | dock-plugins 的插件 `hooks-bridge`、`/hooks`（见 docs/HOOKS.md）；spine 的 `host::hooks` 转出给插件宿主用 |

```bash
cargo test -p dock-guardrail
```
