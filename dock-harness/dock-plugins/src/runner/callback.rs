//! 脚本里的函数，交给宿主之后的样子：和语言无关的回调句柄。
//!
//! `host.register_tool(#{ execute: |args| … })`、`host.every(5, || …)`、`host.on("…", |e| …)` 这些
//! 把脚本函数交给宿主的地方，宿主拿到的都是一个 [`Callback`]：给它一个 JSON 值（或什么都不给），
//! 它回一个 JSON 值。函数在哪种语言里写的、怎么调，只有造它的那一层（`rhai_host`）知道。
//!
//! 参数里带函数的 host 函数（表里 `callbacks: true` 的）收到的是 [`Args`]：数据照常是 JSON，
//! 函数换成一个占位（[`FN_KEY`]），用 [`Args::callback`] 换回句柄。

use std::sync::Arc;

use serde_json::Value;

/// 回调出的错。
#[derive(Clone, Debug)]
pub(crate) struct CallbackError {
    /// 给日志、报错记录看的整句（带行号）。
    pub message: String,
    /// 脚本自己 `throw` 的那个值（业务上没成，不算插件坏了）。
    pub thrown: Option<String>,
    /// 撞了大小上限（字符串、数组太大）。
    pub too_large: bool,
}

impl CallbackError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            thrown: None,
            too_large: false,
        }
    }
}

impl std::fmt::Display for CallbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

type Run = dyn Fn(Option<Value>) -> Result<Value, CallbackError> + Send + Sync;

/// 一个脚本函数。`call(Value::Null)` = 不传参数；回 `Value::Null` = 函数什么都没回。
#[derive(Clone)]
pub(crate) struct Callback {
    run: Arc<Run>,
    /// 这个函数自己声明了几个参数（不算捕获的变量）；认不出来当 1。网页调的函数靠它决定传不传。
    pub params: usize,
}

impl Callback {
    pub(crate) fn new(
        params: usize,
        run: impl Fn(Option<Value>) -> Result<Value, CallbackError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            run: Arc::new(run),
            params,
        }
    }

    /// 传一个参数调；`Value::Null` 就不传。
    pub(crate) fn call(&self, arg: Value) -> Result<Value, CallbackError> {
        (self.run)((!arg.is_null()).then_some(arg))
    }

    /// 明说传不传。
    pub(crate) fn call_with(&self, arg: Option<Value>) -> Result<Value, CallbackError> {
        (self.run)(arg)
    }
}

/// 参数里一个函数的占位：`{ FN_KEY: 第几个 }`。
pub(crate) const FN_KEY: &str = "\u{1}dock.fn";

pub(crate) fn placeholder(index: usize) -> Value {
    let mut map = serde_json::Map::new();
    map.insert(FN_KEY.into(), Value::from(index));
    Value::Object(map)
}

/// 交给 host 函数的参数：数据是 JSON，函数是占位 + 句柄。
#[derive(Default)]
pub(crate) struct Args {
    pub values: Vec<Value>,
    pub fns: Vec<Callback>,
}

impl Args {
    /// 这个值是函数的占位就换回句柄。
    pub(crate) fn callback(&self, value: &Value) -> Option<Callback> {
        let index = value.as_object()?.get(FN_KEY)?.as_u64()?;
        self.fns.get(usize::try_from(index).ok()?).cloned()
    }

    /// map 里 `key` 那一项是函数就换回句柄。
    pub(crate) fn field_fn(
        &self,
        map: &serde_json::Map<String, Value>,
        key: &str,
    ) -> Option<Callback> {
        map.get(key).and_then(|v| self.callback(v))
    }
}

impl std::ops::Deref for Args {
    type Target = [Value];

    fn deref(&self) -> &[Value] {
        &self.values
    }
}

/// 回调回的值当文字用：字符串原样，`null` 是空，别的写成 JSON。
pub(crate) fn display(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
