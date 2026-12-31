//! hooks 引擎：找、读 hooks 配置（Dock / Claude Code / Codex 三种格式），跑命令、读回答，
//! 项目文件的信任记录。挂到控制点上的是 dock-plugins 的 `hooks_bridge` 插件。

pub mod config;
pub mod run;
pub mod trust;
