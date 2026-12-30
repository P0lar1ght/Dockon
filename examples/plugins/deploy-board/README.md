# 部署看板（示例插件 · Dock App）

网页上看各环境的状态、点按钮重启；AI 用工具做同一件事。写法见 `docs/DOCK-APP.md`。

- `source.rhai`：工具 `deploy_status` / `deploy_restart`，和网页调的 `board` / `restart`，是同一份状态。
- `app/`：普通网页，没有构建。`main.js` 只用了 `dock.app.call`、`dock.app.on`、`dock.onConnect`。
- 重启是假的，只改存着的状态。

## 装上

```bash
mkdir -p ~/.dock/plugins
cp -R examples/plugins/deploy-board ~/.dock/plugins/deploy-board
```

重启 Dock，跟 AI 说「看看部署」，看板会在右侧打开；也可以自己从右侧面板的「插件」里开。
连着远程 Dock 时，装在远程那台机器上，看板照样在本机打开。

回归：`cargo test -p dock-spine --test dynamic -- example_deploy_board`。
