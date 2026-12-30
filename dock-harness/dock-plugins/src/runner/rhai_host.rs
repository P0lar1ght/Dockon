//! Rhai host-half evaluator. Compile at define; eval `apply` at run.
//! Engine setup copied from `dock-orchestration/dock-workflow` (DummyModuleResolver,
//! max ops, disable eval) — not the workflow agent-host channel.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use cordis::{plugin, Context, Inject, Plugin};
use rhai::{Array, Dynamic, Engine, FnPtr, ImmutableString, Map, AST};
use serde_json::Value;

use dock_spine::names::TOOLS;
use dock_spine::tools::registry::own_registered;

use super::callback::{Args, Callback, CallbackError};
use super::control;
use super::host_core::*;

/// 程序侧 inline 源码上限。
pub const MAX_INLINE_SOURCE: usize = 128 * 1024;
/// 磁盘插件 `source.rhai` 上限（reload 时读成快照）。
pub const MAX_FILE_SOURCE: usize = 1024 * 1024;
/// Over the inline ceiling the answer is never "shorten the script" — it is the
/// file route, which is the documented default for anything real anyway.
pub const INLINE_TOO_LARGE: &str = "rhai source exceeds 128KiB — write it to .dock/plugins/<id>/source.rhai (≤1MiB) and cordis_plugin reload that id.";
pub const FILE_TOO_LARGE: &str = "source.rhai exceeds 1MiB — move the bulk out of the script (read it at runtime with host.read_bytes) or split it into two plugins.";
const DEFINE_MAX_OPS: u64 = 100_000;
const RUN_MAX_OPS: u64 = 1_000_000;
/// `host.llm` 没写 `timeout_secs` 时等多久。
pub(crate) const LLM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

const SOURCE_SHAPE_HINT: &str = "source must be a map #{ inject: [...], apply: |host| { ... } }; define compiles and does not call apply.";

const READ_BYTES_BUILTIN: (&str, &str, &[&str]) = (
    "host.read_bytes",
    "Read a file into a Rhai Blob for http_request body/multipart. Path only (like read_file): relative to the session's cwd, absolute, or `~/…`. One file per call — no directory walks, globs or writes. First use gates `read_bytes {path}` (per path; the prompt shows the path, never the bytes). Empty files OK; over 16MiB throws. Bytes read here are the **only** way to send a request body over 1MiB — script-built payloads stay capped at 1MiB. Runtime Host only — not available at define-time preflight. Prefer this over embedding file content in tool args.",
    &[
        "host.read_bytes(\"data.csv\") -> Blob",
        "http_request(#{ method: \"POST\", url, multipart: [#{ name: \"file\", blob: host.read_bytes(args.path), filename: \"data.csv\" }] })",
    ],
);

/// 还没进函数表（[`super::host_fns::HOST_FNS`]）的、只在 Rhai 里有的：要传字节。
pub const HOST_BUILTINS: &[(&str, &str, &[&str])] =
    &[super::rhai_http::HTTP_BUILTIN, READ_BYTES_BUILTIN];

pub struct RhaiMeta {
    pub inject: Vec<String>,
}

pub fn sandboxed_engine(max_ops: u64) -> Engine {
    let mut engine = Engine::new();
    engine.set_max_operations(max_ops);
    engine.set_max_call_levels(64);
    engine.set_max_expr_depths(128, 64);
    // Strings stay at 1MiB — that is the ceiling for script-built request bodies.
    engine.set_max_string_size(1024 * 1024);
    // Rhai measures arrays and Blobs with the same knob, and a Blob element is
    // one byte, so this is also the ceiling on `host.read_bytes`. It has to clear
    // the file-upload limit or a file reference could never reach the script.
    // Script-built arrays stay bounded by `set_max_operations` above: growing one
    // costs an operation per element, so the ops cap bites long before this does.
    engine.set_max_array_size(super::path_bytes::MAX_READ_BYTES);
    engine.set_max_map_size(16_384);
    engine.set_module_resolver(rhai::module_resolvers::DummyModuleResolver::new());
    engine.disable_symbol("eval");
    // Rhai 自带的 `to_json` 只认 map；数组、字符串也这么写才顺手（`rows.to_json()`）。
    engine.register_fn(
        "to_json",
        |value: Dynamic| -> Result<String, Box<rhai::EvalAltResult>> {
            Ok(dynamic_to_json(&value).map_err(eval_err)?.to_string())
        },
    );
    // Rhai 自带的 `parse_json` 只收最外层是对象的（接口回列表就读不了），转义还按 Rhai 的规矩认
    // （`\/`、成对的 `\ud83d\ude00` 都报语法错）。这里按 JSON 的规矩读。
    engine.register_fn(
        "parse_json",
        |text: &str| -> Result<Dynamic, Box<rhai::EvalAltResult>> {
            let value = serde_json::from_str::<Value>(text).map_err(|e| {
                let head: String = text.trim_start().chars().take(60).collect();
                eval_err(format!("parse_json: 不是 JSON（{e}），开头是 {head:?}"))
            })?;
            Ok(json_to_dynamic(&value))
        },
    );
    engine
}

pub fn preflight(source: &str) -> Result<RhaiMeta, String> {
    preflight_limited(source, MAX_INLINE_SOURCE)
}

pub fn preflight_limited(source: &str, max_bytes: usize) -> Result<RhaiMeta, String> {
    let source = source.trim();
    if source.is_empty() {
        return Err("factory \"rhai\" needs non-empty `source`".into());
    }
    if source.len() > max_bytes {
        if max_bytes <= MAX_INLINE_SOURCE {
            return Err(INLINE_TOO_LARGE.into());
        }
        return Err(FILE_TOO_LARGE.into());
    }
    let engine = sandboxed_engine(DEFINE_MAX_OPS);
    engine
        .compile(source)
        .map_err(|e| format!("rhai syntax: {e}\n{SOURCE_SHAPE_HINT}"))?;
    let value: Dynamic = engine
        .eval(source)
        .map_err(|e| format!("rhai define: {e}"))?;
    let map = value.try_cast::<Map>().ok_or_else(|| {
        "rhai source must evaluate to a map #{ inject: [...], apply: |host| { ... } }".to_string()
    })?;
    if map
        .get("apply")
        .cloned()
        .and_then(|d| d.try_cast::<FnPtr>())
        .is_none()
    {
        return Err("rhai map needs `apply` as a function |host| { ... }".into());
    }
    Ok(RhaiMeta {
        inject: parse_inject(&map),
    })
}

/// 一次运行的外部条件。
#[derive(Clone, Default)]
pub struct RunScope {
    /// 磁盘插件的目录：`register_slot` 的 `web` 文件只能在这里面。
    pub plugin_dir: Option<PathBuf>,
    /// 从插件目录装载的（启动、开项目、设置启用、批准过的 reload）。只有这样的
    /// 包能挂那五个能否决流程的钩子。
    pub disk_backed: bool,
    /// `plugin.toml` 声明过的 HTTP host：请求它们不再逐次确认。
    pub http_allow: Vec<String>,
    /// 给人看的名字（报警的状态项用）；空就用 id。
    pub title: String,
    /// 这次运行登记了什么，每登记一样记一笔。
    pub surface: super::registry::SurfaceCell,
    /// 回调出的错记在这。
    pub fault: super::registry::FaultCell,
    /// 替哪个会话装的（在里面 reload，或者打开了这个项目）：见 [`LastPage`]。
    pub page: Option<Context>,
    /// 试跑（`dock check plugin`）时才有。
    pub trial: Option<Trial>,
}

pub fn build_rhai_limited(
    fiber_name: &str,
    source: &str,
    max_bytes: usize,
    scope: RunScope,
) -> Result<Plugin, String> {
    let meta = preflight_limited(source, max_bytes)?;
    let name = fiber_name.to_string();
    let source = source.to_string();
    let inject = if meta.inject.is_empty() {
        Inject::new()
    } else {
        Inject::from(meta.inject.clone())
    };
    Ok(plugin(name.clone(), inject, move |ctx, _: &()| {
        apply_rhai(ctx, &name, &source, scope.clone()).map_err(cordis::Error::plugin)?;
        Ok(None)
    }))
}

fn apply_rhai(ctx: &Context, plugin_id: &str, source: &str, scope: RunScope) -> Result<(), String> {
    let RunScope {
        plugin_dir,
        disk_backed,
        http_allow,
        title,
        surface,
        fault,
        page,
        trial,
    } = scope;
    let mut engine = sandboxed_engine(RUN_MAX_OPS);
    let tag = format!("[cordis:{plugin_id}]");
    let printed = surface.clone();
    engine.on_print(move |s| {
        eprintln!("{tag} {s}");
        printed.lock().unwrap().logged(s);
    });
    register_host(&mut engine);
    if let Some(ext) = ctx.get::<super::extend::HostExtensions>(dock_spine::names::HOST_EXTENSIONS)
    {
        register_extensions(&mut engine, &ext);
    }
    // 只挂在**运行期**引擎上。define 期的 `preflight` 会 eval 源码顶层，挂上去
    // 等于编译检查本身就能发请求——那是权限门够不着的时机。
    let http_params = ctx
        .get::<super::DynamicRunner>(dock_spine::names::DYNAMIC_CORDIS_RUNNER)
        .map(|r| r.http_params())
        .unwrap_or_else(dock_spine::tools::web::web_fetch_params);
    super::rhai_http::register(
        &mut engine,
        ctx.clone(),
        plugin_id.to_string(),
        http_params,
        http_allow,
    );
    // Codecs + HMAC: pure, no perms — still runtime-only so define-time preflight cannot call them.
    super::rhai_codec::register(&mut engine);
    super::rhai_regex::register(&mut engine);
    // Wall clock: SystemTime epoch helpers (timestamp() is Instant-only).
    super::rhai_time::register(&mut engine);
    // Pure ecosystem packages (rhai-url, rhai-rand): runtime-only like the codecs.
    super::rhai_packages::register(&mut engine);
    let ast = engine
        .compile(source)
        .map_err(|e| format!("rhai syntax: {e}"))?;
    let engine = Arc::new(engine);
    let plugin_dir_for_state = plugin_dir.clone();
    let inner = Arc::new(HostInner {
        core: HostCore {
            ctx: ctx.clone(),
            plugin_id: plugin_id.to_string(),
            plugin_dir,
            disk_backed,
            surface,
            faults: Faults {
                ctx: ctx.clone(),
                plugin_id: plugin_id.to_string(),
                title: if title.trim().is_empty() {
                    plugin_id.to_string()
                } else {
                    title
                },
                cell: fault,
                status: Arc::default(),
            },
            last_page: LastPage::new(ctx, plugin_dir_for_state.as_deref(), page),
            cards_owned: std::sync::atomic::AtomicBool::new(false),
            last_wake: Mutex::new(HashMap::new()),
            timers: Arc::default(),
            following: std::sync::atomic::AtomicBool::new(false),
            started: std::sync::atomic::AtomicBool::new(false),
            store_path: state_path(plugin_id, plugin_dir_for_state.as_deref()),
            trial,
            store: Mutex::new(None),
            disposers: Mutex::new(Vec::new()),
            statuses: Mutex::new(HashMap::new()),
        },
        engine: engine.clone(),
        ast: ast.clone(),
    });
    let host = Host {
        inner: inner.clone(),
    };
    let value: Dynamic = engine
        .eval_ast(&ast)
        .map_err(|e| format!("rhai eval: {e}"))?;
    let map = value
        .try_cast::<Map>()
        .ok_or_else(|| "rhai source must evaluate to a map #{ inject, apply }".to_string())?;
    let apply = map
        .get("apply")
        .cloned()
        .and_then(|d| d.try_cast::<FnPtr>())
        .ok_or("rhai map needs `apply` as a function")?;
    // Own whatever apply registered even when it throws. `register_*` mutates the
    // live tools/slash/slots maps immediately; the Disposable only lives on the
    // fiber after `own` / `own_registered`. Skipping that on error left orphans
    // that stopping the plugin could not see (`run` was never set).
    let apply_err = {
        // 启动时算在装上它的那个会话头上：在这里记下「我是哪个项目的」、先跑一条命令，都得对。
        let _page = Within::enter(&IDLE_PAGE, inner.last_page.get());
        apply
            .call::<Dynamic>(engine.as_ref(), &ast, (host,))
            .err()
            .map(|e| format!("rhai apply: {e}"))
    };
    inner
        .started
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let leftover: Vec<_> = inner.disposers.lock().unwrap().drain(..).collect();
    if !leftover.is_empty() {
        own_registered(ctx, leftover).map_err(|e| e.to_string())?;
    }
    if let Some(e) = apply_err {
        return Err(e);
    }
    Ok(())
}

fn parse_inject(map: &Map) -> Vec<String> {
    let Some(value) = map.get("inject") else {
        return vec![TOOLS.into()];
    };
    let Some(arr) = value.clone().try_cast::<Array>() else {
        return vec![TOOLS.into()];
    };
    arr.into_iter()
        .filter_map(|d| d.into_string().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn register_host(engine: &mut Engine) {
    engine.register_type_with_name::<Host>("Host");
    for f in super::host_fns::HOST_FNS {
        register_fn(engine, f.name, f.arity, f.callbacks, Arc::new(f.run));
    }
    engine.register_fn("read_bytes", Host::read_bytes);
}

/// 别的 crate 登记的 host 函数（[`super::extend::HostExtensions`]），只收数据。
fn register_extensions(engine: &mut Engine, ext: &super::extend::HostExtensions) {
    for e in ext.list() {
        let run = e.run.clone();
        register_fn(
            engine,
            &e.name,
            &e.arity,
            false,
            Arc::new(move |h, a| run(&super::extend::PluginHost(h), a)),
        );
    }
}

type TableFn = Arc<dyn Fn(&HostCore, &Args) -> Result<Value, String> + Send + Sync>;

/// 一个 host 函数登记进引擎：每种参数个数一个 `host.<name>(…)`。参数先转成 JSON（函数换成
/// 回调句柄，只有 `callbacks` 的才收），交给实现；回的 JSON 再转回脚本的值。
fn register_fn(engine: &mut Engine, name: &str, arity: &[usize], callbacks: bool, run: TableFn) {
    use std::any::TypeId;
    for &n in arity {
        let mut types = vec![TypeId::of::<Host>()];
        types.extend(std::iter::repeat_n(TypeId::of::<Dynamic>(), n));
        let (run, name_owned) = (run.clone(), name.to_string());
        engine.register_raw_fn(name, types, move |_, args| {
            let host = args[0].clone().cast::<Host>();
            let mut out = Args::default();
            for (i, arg) in args[1..].iter().enumerate() {
                let value = if callbacks {
                    lift(&host, arg, &mut out.fns)
                } else {
                    dynamic_to_json(arg)
                }
                .map_err(|e| {
                    eval_err(format!(
                        "host.{name_owned} 的第 {} 个参数不是数据：{e}",
                        i + 1
                    ))
                })?;
                out.values.push(value);
            }
            run(&host.inner.core, &out)
                .map(|v| json_to_dynamic(&v))
                .map_err(eval_err)
        });
    }
}

/// 脚本的值 → JSON，里面的函数换成占位、句柄放进 `fns`。
fn lift(host: &Host, value: &Dynamic, fns: &mut Vec<Callback>) -> Result<Value, String> {
    if let Some(f) = value.read_lock::<FnPtr>() {
        fns.push(callback(host, &f));
        return Ok(super::callback::placeholder(fns.len() - 1));
    }
    if let Some(map) = value.read_lock::<Map>() {
        let mut out = serde_json::Map::new();
        for (k, v) in map.iter() {
            out.insert(k.to_string(), lift(host, v, fns)?);
        }
        return Ok(Value::Object(out));
    }
    if let Some(items) = value.read_lock::<Array>() {
        return items
            .iter()
            .map(|v| lift(host, v, fns))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array);
    }
    dynamic_to_json(value)
}

/// 一个 Rhai 函数 → 语言无关的 [`Callback`]：参数 JSON → 脚本的值，回的值 → JSON。
fn callback(host: &Host, f: &FnPtr) -> Callback {
    let (engine, ast) = (host.inner.engine.clone(), host.inner.ast.clone());
    let params = declared_params(&ast, f);
    let f = f.clone();
    Callback::new(params, move |arg| {
        let out = match arg {
            None => run_closure(&engine, &ast, &f, ()),
            Some(v) => run_closure(&engine, &ast, &f, (json_to_dynamic(&v),)),
        };
        match out {
            Ok(v) => dynamic_to_json(&v)
                .map_err(|e| CallbackError::new(format!("回调返回的不是数据：{e}"))),
            Err(e) => Err(callback_error(*e)),
        }
    })
}

fn callback_error(e: rhai::EvalAltResult) -> CallbackError {
    let message = e.to_string();
    let mut out = CallbackError::new(message);
    match e.unwrap_inner() {
        rhai::EvalAltResult::ErrorRuntime(value, _) => {
            out.thrown = Some(dynamic_to_display(value.clone()));
        }
        rhai::EvalAltResult::ErrorDataTooLarge(..) => out.too_large = true,
        _ => {}
    }
    out
}

/// 闭包自己声明了几个参数（不算捕获进来的变量）。认不出来当 1。
fn declared_params(ast: &AST, f: &FnPtr) -> usize {
    ast.iter_functions()
        .find(|def| def.name == f.fn_name())
        .map_or(1, |def| def.params.len().saturating_sub(f.curry().len()))
}

/// Rhai 那一半：语言无关的状态在 [`HostCore`]，这里只多引擎和语法树（回调要它们）。
struct HostInner {
    core: HostCore,
    engine: Arc<Engine>,
    ast: AST,
}

impl std::ops::Deref for HostInner {
    type Target = HostCore;

    fn deref(&self) -> &HostCore {
        &self.core
    }
}

#[derive(Clone)]
pub struct Host {
    inner: Arc<HostInner>,
}

impl Host {
    fn read_bytes(
        &mut self,
        path: ImmutableString,
    ) -> Result<rhai::Blob, Box<rhai::EvalAltResult>> {
        let bytes = super::path_bytes::read_bytes_gated(
            &page_in_charge(&self.inner.ctx),
            &self.inner.plugin_id,
            path.as_str(),
        )
        .map_err(eval_err)?;
        Ok(bytes)
    }
}

/// 跑一个脚本闭包：先给它一份自己的 `host`，再调。
///
/// Rhai 把闭包捕获的变量放在一把锁里共享，方法调用从头到尾占着锁，别人抢 50 毫秒抢不到就报
/// `Data race detected`。一颗插件的闭包捕获的是同一个 `host`：一处在等命令（`host.call_tool`），
/// 网页的调用、别的会话里的钩子就全失败。`host` 只是个句柄，各拿一份是一回事；脚本自己的变量
/// 照旧共享。闭包里再调的闭包（`refresh.call()`）也一路换到底，不然锁还是那一把。
fn run_closure(
    engine: &Engine,
    ast: &AST,
    f: &FnPtr,
    args: impl rhai::FuncArgs,
) -> Result<Dynamic, Box<rhai::EvalAltResult>> {
    with_own_host(f, 0).call(engine, ast, args)
}

fn with_own_host(f: &FnPtr, depth: usize) -> FnPtr {
    // 闭包套闭包，脚本里写不了几层；防一个互相捕获的圈。
    const MAX_DEPTH: usize = 8;
    let own = |value: &Dynamic| {
        if let Some(host) = value.read_lock::<Host>() {
            return Dynamic::from(Host::clone(&host));
        }
        match value.read_lock::<FnPtr>() {
            Some(inner) if depth < MAX_DEPTH => Dynamic::from(with_own_host(&inner, depth + 1)),
            _ => value.clone(),
        }
    };
    let mut mine = f.clone();
    mine.set_curry(f.iter_curry().map(own).collect::<Vec<_>>());
    mine
}

fn dynamic_to_json(value: &Dynamic) -> Result<Value, String> {
    rhai::serde::from_dynamic(value).map_err(|e| e.to_string())
}

fn json_to_dynamic(value: &Value) -> Dynamic {
    rhai::serde::to_dynamic(value).unwrap_or(Dynamic::UNIT)
}

fn dynamic_to_display(value: Dynamic) -> String {
    if value.is_unit() {
        return String::new();
    }
    if let Ok(s) = value.clone().into_string() {
        return s;
    }
    match dynamic_to_json(&value) {
        Ok(Value::String(s)) => s,
        Ok(v) => v.to_string(),
        Err(_) => value.to_string(),
    }
}

fn eval_err(msg: String) -> Box<rhai::EvalAltResult> {
    Box::new(rhai::EvalAltResult::ErrorRuntime(
        msg.into(),
        rhai::Position::NONE,
    ))
}

pub fn builtins_lines() -> Vec<String> {
    let table: Vec<(String, &str, Vec<&str>)> = super::host_fns::describe();
    let table = table.iter().map(|(n, d, s)| (n.as_str(), *d, s.as_slice()));
    let hand = HOST_BUILTINS
        .iter()
        .chain(super::rhai_codec::BUILTINS.iter())
        .chain(super::rhai_regex::BUILTINS.iter())
        .chain(super::rhai_time::BUILTINS.iter())
        .chain(super::rhai_packages::BUILTINS.iter())
        .map(|(name, purpose, sigs)| (*name, *purpose, *sigs));
    table
        .chain(hand)
        .flat_map(|(name, purpose, sigs)| {
            let mut lines = vec![format!("- {name} — {purpose}")];
            for sig in sigs {
                lines.push(format!("    {sig}"));
            }
            // 观察者和控制点的载荷、返回不在这段说明里：从两张表生成，和代码一起变。
            if name == "host.on" {
                lines.extend(
                    super::host_observe::describe_lines()
                        .into_iter()
                        .chain(control::describe_lines())
                        .map(|l| format!("    {l}")),
                );
            }
            lines
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dock_base::types::LogEvent;
    use rhai::Engine;

    fn json_map(map: &Map) -> serde_json::Map<String, Value> {
        match dynamic_to_json(&Dynamic::from_map(map.clone())).unwrap() {
            Value::Object(m) => m,
            _ => unreachable!(),
        }
    }

    fn map_of(src: &str) -> Map {
        let engine = Engine::new();
        engine.eval::<Map>(src).unwrap()
    }

    /// 手册列的保留字真的不能当变量名（换了 Rhai 版本要重新对一遍）。
    #[test]
    fn the_manual_lists_real_reserved_words() {
        let manual =
            include_str!(
                "../../../dock-spine/src/tools/skills/builtin/dock-harness/references/plugins/rhai-pitfalls.md"
            );
        let words = manual.split_once("保留字：").unwrap().1;
        let words = words.split_once('|').unwrap().0;
        let words: Vec<&str> = words.split(['`', ' ']).filter(|w| !w.is_empty()).collect();
        assert!(words.len() > 30, "{words:?}");
        for word in words {
            let source = format!("#{{ apply: |host| {{ let {word} = 1; }} }}");
            assert!(preflight(&source).is_err(), "{word} 能用，不是保留字");
        }
    }

    fn timer_host() -> Host {
        Host {
            inner: Arc::new(HostInner {
                core: HostCore {
                    ctx: Context::new(),
                    plugin_id: "timer-test".into(),
                    plugin_dir: None,
                    disk_backed: false,
                    surface: Default::default(),
                    faults: Faults {
                        ctx: Context::new(),
                        plugin_id: "timer-test".into(),
                        title: "timer-test".into(),
                        cell: Default::default(),
                        status: Default::default(),
                    },
                    last_page: LastPage::new(&Context::new(), None, None),
                    cards_owned: Default::default(),
                    last_wake: Default::default(),
                    timers: Default::default(),
                    following: Default::default(),
                    started: Default::default(),
                    store_path: None,
                    trial: None,
                    store: Default::default(),
                    disposers: Default::default(),
                    statuses: Default::default(),
                },
                engine: Arc::new(Engine::new()),
                ast: AST::empty(),
            }),
        }
    }

    /// 跑一段脚本，脚本里有 `host`（走真的函数表绑定）。
    fn eval(host: &Host, code: &str) -> Result<Dynamic, Box<rhai::EvalAltResult>> {
        let mut engine = Engine::new();
        register_host(&mut engine);
        let mut scope = rhai::Scope::new();
        scope.push("host", host.clone());
        engine.eval_with_scope::<Dynamic>(&mut scope, code)
    }

    /// 调真正的宿主入口；旧版在超大 float 上 panic，integer 大值也会排一个无意义的任务。
    #[tokio::test]
    async fn timers_reject_huge_intervals_without_panicking_or_taking_slots() {
        let host = timer_host();
        for repeat in [false, true] {
            let name = if repeat { "every" } else { "after" };
            let expected = format!("host.{name} 的间隔不能超过 2592000 秒（30 天）");
            for seconds in ["1e20", "1e308", "2592000.001", "9223372036854775807"] {
                let error = eval(&host, &format!("host.{name}({seconds}, || 1)")).unwrap_err();
                match *error {
                    rhai::EvalAltResult::ErrorRuntime(value, _) => {
                        assert_eq!(value.into_string().unwrap(), expected);
                    }
                    other => panic!("expected a script error, got {other:?}"),
                }
            }
        }
        assert_eq!(
            host.inner.timers.load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert_eq!(host.inner.disposers.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn timers_accept_minimum_fractional_and_maximum_intervals() {
        let host = timer_host();
        for seconds in ["5", "5.25", "2592000.0"] {
            let _ = eval(&host, &format!("host.every({seconds}, || 1)")).unwrap();
        }
        for seconds in ["1", "1.25", "2592000"] {
            let _ = eval(&host, &format!("host.after({seconds}, || 1)")).unwrap();
        }
        assert_eq!(
            host.inner.timers.load(std::sync::atomic::Ordering::Relaxed),
            6
        );
        assert_eq!(host.inner.disposers.lock().unwrap().len(), 0);
        // 秒数不是数字、第二个参数不是函数：说清是哪个。
        let e = eval(&host, "host.every(\"5\", || 1)")
            .unwrap_err()
            .to_string();
        assert!(e.contains("host.every 的 seconds 要是数字"), "{e}");
        let e = eval(&host, "host.after(1, 2)").unwrap_err().to_string();
        assert!(e.contains("host.after 的第 2 个参数要是函数"), "{e}");
        host.inner.ctx.fiber().dispose().await.unwrap();
    }

    /// 原缺陷：`after` 触发完不还名额，把慢活挪到后台跑的插件用到第 17 次就报「最多 16 个」。
    #[tokio::test(flavor = "multi_thread")]
    async fn a_fired_timer_gives_its_slot_back() {
        let host = timer_host();
        let taken = |host: &Host| host.inner.timers.load(std::sync::atomic::Ordering::Relaxed);
        for _ in 0..super::super::host_callbacks::TimerSlot::MAX {
            let _ = eval(&host, "host.after(1, || 1)").unwrap();
        }
        let full = eval(&host, "host.after(1, || 1)").unwrap_err();
        assert!(full.to_string().contains("at most 16"), "{full}");
        assert_eq!(taken(&host), 16, "没起成的那个不占名额");
        for _ in 0..200 {
            if taken(&host) == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(taken(&host), 0, "触发完都还了");
        let _ = eval(&host, "host.after(1, || 1)").unwrap();
        host.inner.ctx.fiber().dispose().await.unwrap();
    }

    /// `host.followup(identity, …)` 认的会话树：子代理（含套娃的）归到派它的主会话页；
    /// 认不得的、parent 链转圈的都不算在任何一棵树里。
    #[test]
    fn session_root_follows_subagent_parents_to_the_page() {
        let parents: std::collections::HashMap<&str, &str> = [
            ("a1", "main#2"),
            ("a2", "a1"),
            ("loop1", "loop2"),
            ("loop2", "loop1"),
        ]
        .into();
        let parent = |id: &str| parents.get(id).map(|p| p.to_string());
        assert_eq!(session_root("main#2", parent).as_deref(), Some("main#2"));
        assert_eq!(session_root("main", parent).as_deref(), Some("main"));
        assert_eq!(session_root("a1", parent).as_deref(), Some("main#2"));
        assert_eq!(session_root("a2", parent).as_deref(), Some("main#2"));
        assert_eq!(session_root("ghost", parent), None);
        assert_eq!(session_root("loop1", parent), None);
    }

    #[test]
    fn omitted_parameters_are_empty_object_schema() {
        let spec = map_of("#{ name: \"x\" }");
        assert_eq!(
            super::super::host_callbacks::tool_parameters_json(&json_map(&spec)).unwrap(),
            r#"{"type":"object","properties":{}}"#
        );
    }

    #[test]
    fn json_string_parameters_fail_loud() {
        let spec = map_of(r#"#{ parameters: "{\"type\":\"object\"}" }"#);
        let err = super::super::host_callbacks::tool_parameters_json(&json_map(&spec)).unwrap_err();
        assert!(err.contains("must be a map"), "{err}");
        assert!(err.contains("not a JSON string"), "{err}");
    }

    #[test]
    fn map_parameters_round_trip() {
        let spec = map_of(
            "#{ parameters: #{ type: \"object\", properties: #{ text: #{ type: \"string\" } }, required: [\"text\"] } }",
        );
        let json = super::super::host_callbacks::tool_parameters_json(&json_map(&spec)).unwrap();
        let v: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["type"], "object");
        assert_eq!(v["required"][0], "text");
        assert_eq!(v["properties"]["text"]["type"], "string");
    }

    #[test]
    fn required_unknown_field_fails() {
        let spec =
            map_of("#{ parameters: #{ type: \"object\", properties: #{}, required: [\"nope\"] } }");
        let err = super::super::host_callbacks::tool_parameters_json(&json_map(&spec)).unwrap_err();
        assert!(err.contains("undeclared property"), "{err}");
        assert!(err.contains("nope"), "{err}");
    }

    #[test]
    fn build_rhai_limited_honors_inline_ceiling() {
        let oversized = "x".repeat(MAX_INLINE_SOURCE + 1);
        match build_rhai_limited("t", &oversized, MAX_INLINE_SOURCE, RunScope::default()) {
            Err(err) => assert!(err.contains("128KiB"), "{err}"),
            Ok(_) => panic!("expected oversized inline source to fail"),
        }
    }

    const FLOW_HOOK_SOURCE: &str =
        r#"#{ inject: [], apply: |host| { host.on("tools/pre-execute", |c| { () }); } }"#;

    /// 五个流程钩子只给**从插件目录装载**的包：程序侧 define 的会话包挂上去要报错。
    #[tokio::test]
    async fn flow_hooks_are_refused_for_a_session_package() {
        let ctx = Context::new();
        let plugin = build_rhai_limited(
            "t",
            FLOW_HOOK_SOURCE,
            MAX_INLINE_SOURCE,
            RunScope::default(),
        )
        .expect("source compiles");
        let err = ctx
            .plugin(plugin, ())
            .unwrap()
            .wait()
            .await
            .expect_err("会话包不该挂上流程钩子");
        assert!(err.to_string().contains("plugins directory"), "{err}");
    }

    /// `host.history` 的过滤条件写错类型就报错，不悄悄当成「不过滤」。走真的 Rhai 绑定
    /// （脚本的值先转 JSON 再交给函数表），和插件里写的一样。
    #[tokio::test]
    async fn history_rejects_malformed_filters_instead_of_widening() {
        let host = timer_host();
        let page = host.inner.ctx.clone();
        let sessions = dock_spine::session::log::Sessions::new(page.clone());
        sessions.append(LogEvent::User("sentinel".into()));
        let _sessions = page.provide(dock_spine::names::SESSIONS, sessions).unwrap();
        let mut engine = Engine::new();
        register_host(&mut engine);
        let run = |filter: &str| {
            let mut scope = rhai::Scope::new();
            scope.push("host", host.clone());
            engine.eval_with_scope::<Dynamic>(&mut scope, &format!("host.history({filter})"))
        };
        for bad in [
            "#{ kind: 42 }",
            "#{ kind: [\"user\", 42] }",
            "#{ kind: [] }",
            "#{ kind: \"bogus\" }",
            "#{ prefix: 42 }",
            "#{ last: \"5\" }",
            "#{ last: -1 }",
            "42",
        ] {
            assert!(run(bad).is_err(), "{bad} 该报错");
        }
        let all = run("").unwrap().cast::<Array>();
        assert_eq!(all.len(), 1);
        let users = run("#{ kind: \"user\", last: 1 }").unwrap().cast::<Array>();
        assert_eq!(users.len(), 1);
    }

    /// 函数表的重载按参数个数分：`followup(text)` 和 `followup(identity, text)` 都在，参数
    /// 类型不对报的是哪个参数、要什么。
    #[tokio::test]
    async fn table_functions_dispatch_by_arity_and_name_the_bad_argument() {
        let host = timer_host();
        let mut engine = Engine::new();
        register_host(&mut engine);
        let run = |code: &str| {
            let mut scope = rhai::Scope::new();
            scope.push("host", host.clone());
            engine.eval_with_scope::<Dynamic>(&mut scope, code)
        };
        // 存取：JSON 值原样回来，没有的键是 ()。
        let _ = run("host.save(\"k\", #{ n: 3, xs: [1, 2.5, \"a\"] })").unwrap();
        assert_eq!(run("host.load(\"k\").n").unwrap().as_int().unwrap(), 3);
        assert_eq!(
            run("host.load(\"k\").xs[1]").unwrap().as_float().unwrap(),
            2.5
        );
        assert!(run("host.load(\"missing\")").unwrap().is_unit());
        let _ = run("host.forget(\"k\")").unwrap();
        assert!(run("host.load(\"k\")").unwrap().is_unit());
        // 参数类型不对：说清是哪个参数。
        let e = run("host.load(42)").unwrap_err().to_string();
        assert!(e.contains("host.load 的 key 要是字符串"), "{e}");
        // 函数不是数据。
        let e = run("host.save(\"k\", || 1)").unwrap_err().to_string();
        assert!(e.contains("host.save 的第 2 个参数不是数据"), "{e}");
        // 两种参数个数都登记了；没有的个数照旧是「找不到函数」。
        let one = run("host.followup(\"hi\")").unwrap_err().to_string();
        let two = run("host.followup(\"main\", \"hi\")")
            .unwrap_err()
            .to_string();
        assert!(one.contains("subagents is not mounted"), "{one}");
        assert!(two.contains("subagents is not mounted"), "{two}");
        assert!(run("host.followup(1, 2, 3)").is_err());
    }

    /// 从插件目录装载的包挂得上，而且账本上记着这个钩子。
    #[tokio::test]
    async fn flow_hooks_are_open_for_a_disk_package() {
        let ctx = Context::new();
        let scope = RunScope {
            disk_backed: true,
            ..RunScope::default()
        };
        let surface = scope.surface.clone();
        let plugin = build_rhai_limited("t", FLOW_HOOK_SOURCE, MAX_INLINE_SOURCE, scope)
            .expect("source compiles");
        ctx.plugin(plugin, ()).unwrap().wait().await.unwrap();
        assert_eq!(surface.lock().unwrap().hooks, vec!["tools/pre-execute"]);
    }
}
