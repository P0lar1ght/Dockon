//! Dock 的插件宿主：把 `.dock/plugins/<id>/` 跑起来，让插件接管 harness 的各个控制点。
//!
//! - [`runner`]：`"dynamicCordisRunner"` 服务——装载、热重载、停用、落盘、报错记录。
//! - [`runner::control`]：控制点表。和脚本语言无关（载荷 / 返回都是 JSON），接一种新语言只要
//!   给出 [`runner::control::ScriptFn`]。
//! - `runner::rhai_*`：今天唯一的脚本语言 Rhai 的宿主（`host.*` 函数、计算用的包）。
//! - [`cordis_tool`]：模型用的 `cordis_plugin`（装 / 重载 / 停用）和 `cordis_inspect`（只读）。
//! - `runner/builtin/harness/`：自带插件 `harness`（系统提示、规约、记忆、循环守卫……）。
//!
//! 依赖方向：这里依赖 `dock-spine`，spine 不认识这里。产品那棵树是 [`install_app`]：
//! spine 的 [`dock_spine::install_services`] 再挂上插件宿主。

pub mod cordis_tool;
pub mod hooks_bridge;
pub mod runner;

use cordis::{Context, Result};
use dock_spine::host::plugin_settings::plugin_settings;
use dock_spine::names::{DYNAMIC_CORDIS_RUNNER, HOST_EXTENSIONS, PLUGIN_SETTINGS};
use dock_spine::PluginSettings;

pub use cordis_tool::{check_plugin_dir, tool_cordis, PluginCheck};
pub use hooks_bridge::{describe as describe_hooks, hooks_bridge, hooks_command};
pub use runner::extend::{host_extensions, ExtFn, HostExtension, HostExtensions, PluginHost};
pub use runner::{
    builtins_lines, bundled_root, dynamic_runner, find_disk, is_bundled_dir, is_bundled_id,
    persist_root, plugin_roots, project_root, DisableReceipt, DiskPluginView, DiskSpec, DynEcho,
    DynNote, DynamicRunner, PersistScope, PluginBags, PluginOrigin, PluginReference, PluginSel,
    ReloadReceipt, ReloadStatus, RunMode, SourceInput, Surface, DYN_ECHO, DYN_ECHO_TOOL, DYN_NOTE,
    RHAI_FACTORY,
};

/// 往插件的 `host` 上加函数的扩展点（别的 crate 在插件宿主之外登记 `host.*`）。没挂就挂上。
async fn ensure_extensions(ctx: &Context) -> Result<()> {
    if ctx.get::<HostExtensions>(HOST_EXTENSIONS).is_none() {
        ctx.plugin(host_extensions(), ())?.wait().await?;
    }
    Ok(())
}

/// 装上 Dock 的默认行为：自带插件 `harness`（系统提示、规约、记忆、目录、名册、循环守卫、
/// 工作区，docs/HARNESS-POLICY.md）。它要的插件设置和插件运行器没挂就先挂上。[`install_app`]
/// 自己会装；别的树（测试、精简的 harness）要产品同款的行为就调它。
pub async fn install_policies(ctx: &Context) -> Result<()> {
    ensure_extensions(ctx).await?;
    if ctx.get::<PluginSettings>(PLUGIN_SETTINGS).is_none() {
        ctx.plugin(plugin_settings(), ())?.wait().await?;
    }
    if ctx.get::<DynamicRunner>(DYNAMIC_CORDIS_RUNNER).is_none() {
        ctx.plugin(dynamic_runner(), ())?.wait().await?;
    }
    if let Some(runner) = ctx.get::<DynamicRunner>(DYNAMIC_CORDIS_RUNNER) {
        runner.boot_bundled().await;
    }
    Ok(())
}

/// 产品那棵树：spine 的服务和工具（[`dock_spine::install_services`]）+ 插件宿主。自带插件
/// `harness` 装好才返回（第一轮之前系统提示一定就位），磁盘上的插件在后台装。
pub async fn install_app(ctx: &Context) -> Result<()> {
    dock_spine::install_services(ctx).await?;
    // Claude Code / Codex / Dock 格式的 command hook（没有配置就什么都不做）。
    ctx.plugin(hooks_bridge(), ())?.wait().await?;
    ctx.plugin(hooks_command(), ())?.wait().await?;
    ensure_extensions(ctx).await?;
    ctx.plugin(dynamic_runner(), ())?.wait().await?;
    if let Some(runner) = ctx.get::<DynamicRunner>(DYNAMIC_CORDIS_RUNNER) {
        runner.boot_bundled().await;
        tokio::spawn(async move {
            runner.boot_disk().await;
        });
    }
    ctx.plugin(tool_cordis(), ())?.wait().await?;
    Ok(())
}

/// `dock check` 用的离线树（[`dock_spine::install_offline_services`]）+ 插件宿主：不装磁盘插件、
/// 不碰外部。
pub async fn install_offline(ctx: &Context) -> Result<()> {
    dock_spine::install_offline_services(ctx).await?;
    ensure_extensions(ctx).await?;
    ctx.plugin(dynamic_runner(), ())?.wait().await?;
    ctx.plugin(tool_cordis(), ())?.wait().await?;
    Ok(())
}
