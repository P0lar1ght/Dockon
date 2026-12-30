//! 插件用 `host.provide(name, map)` 挂出来的一份 JSON（命名服务）。
//!
//! 放在 spine 是因为 spine 里也有人读它（`lsp` 的诊断回灌读 `harness` 挂的策略）；
//! 谁挂、什么时候撤由插件宿主（crate `dock-plugins`）管。

use std::sync::{Arc, Mutex};

use serde_json::Value;

/// 挂在调用方取的服务名下的一份 JSON。
#[derive(Clone)]
pub struct PluginBag {
    data: Arc<Mutex<Value>>,
}

impl PluginBag {
    pub fn new(value: Value) -> Self {
        Self {
            data: Arc::new(Mutex::new(value)),
        }
    }

    pub fn get(&self) -> Value {
        self.data.lock().unwrap().clone()
    }
}
