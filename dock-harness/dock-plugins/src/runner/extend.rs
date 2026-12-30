//! 宿主扩展点：插件宿主之外的 crate（如 `dock-orchestrator` 的多会话原语）往插件的 `host` 上加
//! 函数。形状和函数表（`host_fns`）一样、和脚本语言无关：参数是 JSON，回一个 JSON。依赖方向
//! 不变——扩展方依赖这里，这里不知道扩展方是谁，只在每次跑插件时 live-lookup
//! `"hostExtensions"`，把登记的函数注册进那个插件。

use std::sync::{Arc, Mutex};

use cordis::{Context, Disposable};
use serde_json::Value;

use super::host_core::HostCore;

/// 扩展函数拿到的「这颗插件」：插件 id、插件 ctx、这段代码在替哪一页跑、跟着插件生命周期走的清理。
pub struct PluginHost<'a>(pub(crate) &'a HostCore);

impl PluginHost<'_> {
    /// 这颗插件的 id。
    pub fn plugin_id(&self) -> &str {
        &self.0.plugin_id
    }

    /// 插件挂在哪个 ctx 上（一般是根）。
    pub fn plugin_ctx(&self) -> Context {
        self.0.ctx.clone()
    }

    /// 这段插件代码正在替哪一页跑（发起调用的那一页 / 正在处理的 `session/entry` 那一页 /
    /// 最近一次跑过钩子的那一页），都没有就是插件 ctx。
    pub fn page(&self) -> Context {
        self.0.anchor_ctx()
    }

    /// 跟着这次插件运行走的清理（插件停了就跑）。
    pub fn own(&self, d: Disposable) -> Result<(), String> {
        self.0.own(d)
    }
}

/// 扩展函数的实现：参数一串 JSON，回一个 JSON（`null` = 没有）；错误原话抛给脚本。
pub type ExtFn = Arc<dyn Fn(&PluginHost<'_>, &[Value]) -> Result<Value, String> + Send + Sync>;

/// 一个扩展函数。脚本里写 `host.<name>(…)`。
#[derive(Clone)]
pub struct HostExtension {
    pub name: String,
    /// `cordis_inspect builtins` 里的说明。空 = 和上一个同一段。
    pub doc: String,
    pub sigs: Vec<String>,
    /// 收几个参数；重载就写几个。
    pub arity: Vec<usize>,
    pub run: ExtFn,
}

/// 一次 `add` 登记的那组：编号 + 函数。
type Group = (u64, Vec<HostExtension>);

/// Named `"hostExtensions"`：登记过的扩展函数。挂在根上，扩展方 `add`，跑插件时读。
#[derive(Clone, Default)]
pub struct HostExtensions {
    inner: Arc<Mutex<Vec<Group>>>,
    next: Arc<std::sync::atomic::AtomicU64>,
}

impl HostExtensions {
    /// 登记一组函数；回的 Disposable 撤掉它们（之后新跑的插件就没有这些函数了）。
    pub fn add(&self, fns: Vec<HostExtension>) -> Disposable {
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.lock().unwrap().push((id, fns));
        let inner = self.inner.clone();
        Disposable::from_fn(move || {
            inner.lock().unwrap().retain(|(i, _)| *i != id);
        })
    }

    pub(crate) fn list(&self) -> Vec<HostExtension> {
        self.inner
            .lock()
            .unwrap()
            .iter()
            .flat_map(|(_, fns)| fns.clone())
            .collect()
    }
}

/// 挂 `"hostExtensions"`（空的）。
pub fn host_extensions() -> cordis::Plugin {
    cordis::plugin("host-extensions", cordis::Inject::new(), |ctx, _: &()| {
        Ok(Some(ctx.provide(
            dock_spine::names::HOST_EXTENSIONS,
            HostExtensions::default(),
        )?))
    })
}

/// 这棵树上登记过的扩展说明（`cordis_inspect builtins` 用），同一段说明的几个合成一条。
pub fn extension_builtins(ctx: &Context) -> Vec<String> {
    let fns = ctx
        .get::<HostExtensions>(dock_spine::names::HOST_EXTENSIONS)
        .map(|e| e.list())
        .unwrap_or_default();
    let mut groups: Vec<(String, String, Vec<String>)> = Vec::new();
    for f in fns {
        match groups.last_mut() {
            Some(last) if f.doc.is_empty() => {
                last.0.push_str(&format!(" / host.{}", f.name));
                last.2.extend(f.sigs);
            }
            _ => groups.push((format!("host.{}", f.name), f.doc, f.sigs)),
        }
    }
    groups
        .into_iter()
        .flat_map(|(name, purpose, sigs)| {
            let mut lines = vec![format!("- {name} — {purpose}")];
            lines.extend(sigs.into_iter().map(|s| format!("    {s}")));
            lines
        })
        .collect()
}
