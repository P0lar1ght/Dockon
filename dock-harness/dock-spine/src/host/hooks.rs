//! Claude Code / Codex / Dock 格式的 command hook 引擎（配置、执行、信任记录，在
//! `dock-guardrail`）。把它们挂到控制点上的是 `dock-plugins` 的 `hooks-bridge`，项目插件的
//! 信任记录也用这里的 `trust`。
pub use dock_guardrail::hooks::{config, run, trust};
