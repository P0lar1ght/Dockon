//! 流程脚本的 JS 引擎（QuickJS）。和 Rhai 引擎说同一套宿主话（[`WorkflowHostRequest`]），
//! 宿主分不出一条 run 是哪种语言写的。
//!
//! 脚本里能用的函数全在 `prelude.js`；这里只给它几个原语（起 agent、问宿主、发进度、暂停）。
//! 脚本碰不到文件、命令、网络、时钟和随机数：正因为它只会指挥 agent，断了才能照着重走一遍、
//! 做完的直接用存下的结果（[`SavedCalls`]）。
//!
//! 引擎跑在调用方给的阻塞线程上，自己起一个单线程运行时；`agent()` 是真的 Promise，几条链
//! 可以并着走，互不等。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rquickjs::prelude::{Async, Func};
use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, CaughtError, Ctx, Function, Value};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::host::{AgentOpts, AgentResult, HostError, WorkflowHostRequest};
use crate::meta::{MetaError, WorkflowMeta};
use crate::run::{PauseKind, WorkflowOutcome};
use crate::saved::SavedCalls;
use crate::{MAX_HOST_CALLS, with_js_hint};

pub(crate) mod outline;

const PRELUDE: &str = include_str!("prelude.js");
const SCRIPT_NAME: &str = "workflow.js";
const MEMORY_LIMIT: usize = 256 * 1024 * 1024;
/// 跑引擎的是 tokio 的阻塞线程（2 MiB 栈），给 Rust 那半留一半。
const STACK_LIMIT: usize = 1024 * 1024;
/// QuickJS 大约每走这么多步问一次中断处理器。
const OPS_PER_TICK: u64 = 10_000;
const META_MAX_OPS: u64 = 1_000_000;
/// 被停掉时，最多等在跑的 agent 这么久：刚做完的那个，结果可能还在路上。
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// 第一条语句（跳过注释）是不是 `export const meta`。JS 流程脚本靠它和 Rhai 区分。
pub(crate) fn is_js(script: &str) -> bool {
    let mut words = crate::meta::skip_comments(script)
        .unwrap_or_default()
        .split_whitespace();
    ["export", "const", "meta"].into_iter().all(|word| {
        words
            .next()
            .is_some_and(|got| got == word || (word == "meta" && got.starts_with("meta=")))
    })
}

/// `export` 只在模块里合法，而脚本要能用顶层 `return`：包进一个 async 函数里跑，把
/// `export` 换成等长的空格，行号列号都不变。
fn wrap(script: &str, head: &str) -> String {
    let at = script.find("export").unwrap_or(0);
    format!(
        "(async()=>{{{}{head}{}\n}})()",
        &script[..at],
        &script[at + "export".len()..]
    )
}

struct Run {
    host: mpsc::UnboundedSender<WorkflowHostRequest>,
    saved: RefCell<SavedCalls>,
    cancel: CancellationToken,
    calls: Cell<u64>,
    /// 要名额、起跑时拿着：一起起的几个照脚本里的先后一个个来，不然谁先要到名额谁先起跑，
    /// 界面上的先后就乱了。
    starting: tokio::sync::Mutex<()>,
    /// 已经发出去、还没回来的 agent。
    live: Cell<usize>,
    /// 脚本自己不能接着跑下去的原因（暂停、额度用完……）。脚本 catch 不到。
    end: RefCell<Option<WorkflowOutcome>>,
    ended: Notify,
}

impl Run {
    /// 就此收尾。交回的 future 永远不完成：脚本停在这一句，外层看到 `ended` 就收场。
    async fn stop<T>(&self, outcome: WorkflowOutcome) -> T {
        self.end.borrow_mut().get_or_insert(outcome);
        self.settle();
        std::future::pending().await
    }

    /// 不是出错停下的，先等已经起跑的都交回、存下，再收场：它们的钱已经花了，续跑时用得上。
    /// 被停掉时宿主会叫停它们，很快就都回来。
    fn settle(&self) {
        let ready = match &*self.end.borrow() {
            None => false,
            Some(WorkflowOutcome::Failed { .. }) => true,
            Some(_) => self.live.get() == 0,
        };
        if ready {
            self.ended.notify_one();
        }
    }

    async fn ask<T>(
        &self,
        build: impl FnOnce(oneshot::Sender<Result<T, HostError>>) -> WorkflowHostRequest,
    ) -> Result<T, HostError> {
        let reply = self.send(build).await;
        self.wait(reply).await
    }

    async fn send<T>(
        &self,
        build: impl FnOnce(oneshot::Sender<Result<T, HostError>>) -> WorkflowHostRequest,
    ) -> oneshot::Receiver<Result<T, HostError>> {
        let (tx, rx) = oneshot::channel();
        if self.host.send(build(tx)).is_err() {
            return self.stop(self.lost("workflow host channel closed")).await;
        }
        rx
    }

    async fn wait<T>(
        &self,
        reply: oneshot::Receiver<Result<T, HostError>>,
    ) -> Result<T, HostError> {
        match reply.await {
            Ok(reply) => reply,
            Err(_) => self.stop(self.lost("workflow host dropped reply")).await,
        }
    }

    fn lost(&self, what: &str) -> WorkflowOutcome {
        if self.cancel.is_cancelled() {
            WorkflowOutcome::Cancelled
        } else {
            WorkflowOutcome::Failed { error: what.into() }
        }
    }

    async fn count_call(&self) {
        self.calls.set(self.calls.get() + 1);
        if self.calls.get() > MAX_HOST_CALLS {
            self.stop::<()>(WorkflowOutcome::Failed {
                error: format!("脚本向宿主发起的调用超过 {MAX_HOST_CALLS} 次"),
            })
            .await;
        }
    }

    async fn save(&self, key: String, kind: &str, outcome: Result<serde_json::Value, String>) {
        let saved = self.saved.borrow_mut().finish(key, kind, outcome);
        if let Err(e) = saved {
            self.stop::<()>(WorkflowOutcome::Failed {
                error: e.to_string(),
            })
            .await;
        }
    }

    /// `host.agent(json)`：交回 `{ result }` 或 `{ error }`。
    async fn agent(self: Rc<Self>, request: String) -> String {
        self.count_call().await;
        let opts: AgentOpts = match serde_json::from_str(&request) {
            Ok(opts) => opts,
            Err(e) => return failed(format!("agent() 的选项不对：{e}")),
        };
        let payload = serde_json::to_value(&opts).unwrap_or_default();
        let (key, saved) = self.saved.borrow_mut().begin("spawn_agent", &payload);
        if let Some(result) =
            saved.and_then(|saved| serde_json::from_value::<AgentResult>(saved).ok())
        {
            let reply = done(&result);
            let _ = self
                .host
                .send(WorkflowHostRequest::AgentReplayed { opts, result });
            return reply;
        }

        let starting = self.starting.lock().await;
        match self
            .ask(|reply| WorkflowHostRequest::ReserveAgentCalls { count: 1, reply })
            .await
        {
            Ok(()) => {}
            Err(HostError::AgentCallQuotaExceeded { maximum, .. }) => {
                return self
                    .stop(WorkflowOutcome::BudgetExceeded {
                        message: format!("子代理调用次数用完了（上限 {maximum}）"),
                    })
                    .await;
            }
            Err(e) => return self.host_error(e, None).await,
        }
        self.live.set(self.live.get() + 1);
        let reply = self
            .send(|reply| WorkflowHostRequest::SpawnAgent { opts, reply })
            .await;
        drop(starting);
        let reply = self.wait(reply).await;
        self.live.set(self.live.get() - 1);
        let answer = match reply {
            Ok(result) => {
                let outcome = if result.success {
                    serde_json::to_value(&result).map_err(|e| e.to_string())
                } else {
                    Err(match &result.output {
                        serde_json::Value::String(reason) => reason.clone(),
                        other => other.to_string(),
                    })
                };
                self.save(key, "spawn_agent", outcome).await;
                done(&result)
            }
            Err(e) => self.host_error(e, Some(key)).await,
        };
        self.settle();
        answer
    }

    /// 宿主回的错：脚本能处理的交回去，不能处理的就此收尾。
    async fn host_error(&self, error: HostError, key: Option<String>) -> String {
        match error {
            HostError::Cancelled => self.stop(WorkflowOutcome::Cancelled).await,
            HostError::BudgetExceeded => {
                self.stop(WorkflowOutcome::BudgetExceeded {
                    message: "token 用量到上限了".into(),
                })
                .await
            }
            HostError::Unsupported(reason) | HostError::Failed(reason) => {
                if let Some(key) = key {
                    self.save(key, "spawn_agent", Err(reason.clone())).await;
                }
                failed(reason)
            }
            quota @ HostError::AgentCallQuotaExceeded { .. } => failed(quota.to_string()),
        }
    }

    /// `host.call(kind, json)`：回一段文字，或者出错的说明。
    async fn call(self: Rc<Self>, kind: String, payload: String) -> Result<String, String> {
        self.count_call().await;
        let payload: serde_json::Value = serde_json::from_str(&payload).unwrap_or_default();
        let field = |name: &str| payload[name].as_str().unwrap_or_default().to_string();
        // 写文件重做一遍没有坏处（同名同内容），文件被清掉过还能补回来，所以不存。
        if kind == "write_scratch_file" {
            let (name, content) = (field("name"), field("content"));
            return self
                .ask(|reply| WorkflowHostRequest::WriteScratchFile {
                    name,
                    content,
                    reply,
                })
                .await
                .map_err(|e| e.to_string());
        }
        let (key, saved) = self.saved.borrow_mut().begin(&kind, &payload);
        if let Some(serde_json::Value::String(saved)) = saved {
            return Ok(saved);
        }
        let answer = match kind.as_str() {
            "budget" => self
                .ask(|reply| WorkflowHostRequest::BudgetQuery { reply })
                .await
                .map(|state| serde_json::to_string(&state).unwrap_or_default()),
            "read_scratch_file" => {
                let name = field("name");
                self.ask(|reply| WorkflowHostRequest::ReadScratchFile { name, reply })
                    .await
            }
            other => Err(HostError::Unsupported(format!("没有这个宿主调用：{other}"))),
        };
        match answer {
            Ok(text) => {
                self.save(key, &kind, Ok(text.clone().into())).await;
                Ok(text)
            }
            Err(HostError::Cancelled) => self.stop(WorkflowOutcome::Cancelled).await,
            Err(e) => Err(e.to_string()),
        }
    }

    /// `pause()`：第一次走到这里停下，续跑时放行。
    async fn pause(self: Rc<Self>, kind: String, message: String) {
        self.count_call().await;
        let payload = serde_json::json!({ "kind": kind, "message": message });
        let (key, passed) = self.saved.borrow_mut().begin("pause", &payload);
        if passed.is_some() {
            return;
        }
        self.save(key, "pause", Ok(true.into())).await;
        let kind = kind.parse().unwrap_or(PauseKind::User);
        self.stop(WorkflowOutcome::Paused { kind, message }).await
    }
}

fn done(result: &AgentResult) -> String {
    serde_json::json!({ "result": result }).to_string()
}

fn failed(reason: String) -> String {
    serde_json::json!({ "error": reason }).to_string()
}

pub(crate) struct JsRun {
    pub script: String,
    pub args: serde_json::Value,
    pub saved: SavedCalls,
    pub host_tx: mpsc::UnboundedSender<WorkflowHostRequest>,
    pub cancel: CancellationToken,
    pub max_ops: u64,
}

pub(crate) fn run(params: JsRun) -> WorkflowOutcome {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            return WorkflowOutcome::Failed {
                error: format!("起不了脚本运行时：{e}"),
            };
        }
    };
    runtime.block_on(drive(params))
}

async fn drive(params: JsRun) -> WorkflowOutcome {
    let engine = match Engine::new(params.max_ops, Some(params.cancel.clone())).await {
        Ok(engine) => engine,
        Err(e) => {
            return WorkflowOutcome::Failed {
                error: format!("起不了 JS 引擎：{e}"),
            };
        }
    };
    let run = Rc::new(Run {
        host: params.host_tx,
        saved: RefCell::new(params.saved),
        cancel: params.cancel.clone(),
        calls: Cell::new(0),
        starting: Default::default(),
        live: Cell::new(0),
        end: RefCell::new(None),
        ended: Notify::new(),
    });
    let source = wrap(&params.script, "      ");
    let args = params.args.to_string();
    let result = engine
        .context
        .async_with(async |ctx| {
            install(&ctx, &run, &args).catch(&ctx).map_err(explain)?;
            let promise = eval(&ctx, source).catch(&ctx).map_err(explain)?;
            tokio::select! {
                biased;
                _ = params.cancel.cancelled() => {
                    run.end.borrow_mut().get_or_insert(WorkflowOutcome::Cancelled);
                    let _ = tokio::time::timeout(STOP_GRACE, async {
                        while run.live.get() > 0 {
                            run.ended.notified().await;
                        }
                    })
                    .await;
                    Ok(WorkflowOutcome::Cancelled)
                }
                _ = run.ended.notified() => Ok(run
                    .end
                    .borrow_mut()
                    .take()
                    .unwrap_or(WorkflowOutcome::Cancelled)),
                value = promise.into_future::<Value>() => {
                    let value = value.catch(&ctx).map_err(explain)?;
                    Ok(WorkflowOutcome::Completed {
                        result: to_json(&ctx, value).catch(&ctx).map_err(explain)?,
                    })
                }
            }
        })
        .await
        // 排队的 JS 任务自己崩了（基本就是被中断处理器叫停）。
        .unwrap_or_else(|e| Err(format!("脚本中断：{e:?}")));
    match result {
        // 忘了 `await`：脚本先结束，那几个 agent 会被收掉，结果多半也不对。
        Ok(WorkflowOutcome::Completed { .. }) if run.live.get() > 0 => WorkflowOutcome::Failed {
            error: format!(
                "脚本结束时还有 {} 个 agent 在跑，它们的结果没人等：给 agent() / parallel() / pipeline() 前面加上 await",
                run.live.get()
            ),
        },
        Ok(outcome) => outcome,
        Err(_) if params.cancel.is_cancelled() => WorkflowOutcome::Cancelled,
        Err(_) if engine.exhausted.get() => WorkflowOutcome::Failed {
            error: "脚本自己算得太久，停掉了：检查有没有不会结束的循环；重的计算交给 agent 去做"
                .into(),
        },
        Err(error) => WorkflowOutcome::Failed {
            error: with_js_hint(error),
        },
    }
}

struct Engine {
    context: AsyncContext,
    /// 是中断处理器叫停的：异常里只有一句 `interrupted`，要靠它说清原因。
    exhausted: Rc<Cell<bool>>,
}

impl Engine {
    async fn new(max_ops: u64, cancel: Option<CancellationToken>) -> rquickjs::Result<Self> {
        let runtime = AsyncRuntime::new()?;
        runtime.set_memory_limit(MEMORY_LIMIT).await;
        runtime.set_max_stack_size(STACK_LIMIT).await;
        let exhausted = Rc::new(Cell::new(false));
        let mut left = (max_ops / OPS_PER_TICK).max(1);
        let flag = exhausted.clone();
        runtime
            .set_interrupt_handler(Some(Box::new(move || {
                left = left.saturating_sub(1);
                flag.set(flag.get() || left == 0);
                left == 0 || cancel.as_ref().is_some_and(|c| c.is_cancelled())
            })))
            .await;
        Ok(Self {
            context: AsyncContext::full(&runtime).await?,
            exhausted,
        })
    }
}

/// 只读一遍脚本用的：同样的上限，不起 agent，也就用不着异步。
fn sync_context(max_ops: u64) -> rquickjs::Result<rquickjs::Context> {
    let runtime = rquickjs::Runtime::new()?;
    runtime.set_memory_limit(MEMORY_LIMIT);
    runtime.set_max_stack_size(STACK_LIMIT);
    let mut left = (max_ops / OPS_PER_TICK).max(1);
    runtime.set_interrupt_handler(Some(Box::new(move || {
        left = left.saturating_sub(1);
        left == 0
    })));
    rquickjs::Context::full(&runtime)
}

fn install<'js>(ctx: &Ctx<'js>, run: &Rc<Run>, args: &str) -> rquickjs::Result<()> {
    let host = rquickjs::Object::new(ctx.clone())?;
    let r = run.clone();
    host.set(
        "agent",
        Func::from(Async(move |request: String| r.clone().agent(request))),
    )?;
    let r = run.clone();
    host.set(
        "call",
        Func::from(Async(
            move |ctx: Ctx<'js>, kind: String, payload: String| {
                let r = r.clone();
                async move {
                    r.call(kind, payload)
                        .await
                        .map_err(|e| rquickjs::Exception::throw_message(&ctx, &e))
                }
            },
        )),
    )?;
    let r = run.clone();
    host.set(
        "pause",
        Func::from(Async(move |kind: String, message: String| {
            r.clone().pause(kind, message)
        })),
    )?;
    let tx = run.host.clone();
    host.set(
        "phase",
        Func::from(move |title: String| {
            let _ = tx.send(WorkflowHostRequest::Phase {
                title,
                replayed: false,
            });
        }),
    )?;
    let tx = run.host.clone();
    host.set(
        "log",
        Func::from(move |message: String| {
            let _ = tx.send(WorkflowHostRequest::Log {
                message,
                replayed: false,
            });
        }),
    )?;
    let prelude: Function = ctx.eval_with_options(PRELUDE, options("dock-prelude.js"))?;
    prelude.call::<_, ()>((host,))?;
    ctx.globals().set("args", ctx.json_parse(args)?)
}

fn options(name: &str) -> rquickjs::context::EvalOptions {
    let mut options = rquickjs::context::EvalOptions::default();
    options.filename = Some(name.to_string());
    options
}

fn eval<'js>(ctx: &Ctx<'js>, source: String) -> rquickjs::Result<rquickjs::Promise<'js>> {
    ctx.eval_with_options(source, options(SCRIPT_NAME))
}

/// `return` 交回来的值。什么都没 `return` 是 `null`。
fn to_json<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> rquickjs::Result<serde_json::Value> {
    let Some(text) = ctx.json_stringify(value)? else {
        return Ok(serde_json::Value::Null);
    };
    Ok(serde_json::from_str(&text.to_string()?).unwrap_or(serde_json::Value::Null))
}

/// 异常写成一行原因加脚本里的位置。引擎自带的那几层栈不给人看。
fn explain(error: CaughtError<'_>) -> String {
    let CaughtError::Exception(exception) = &error else {
        return match error {
            CaughtError::Value(value) => format!(
                "脚本抛出了一个值：{}",
                value
                    .as_string()
                    .and_then(|s| s.to_string().ok())
                    .unwrap_or_else(|| format!("{value:?}"))
            ),
            other => other.to_string(),
        };
    };
    let name = exception
        .get::<_, String>("name")
        .unwrap_or_else(|_| "Error".into());
    let message = exception.message().unwrap_or_default();
    let line = exception
        .stack()
        .and_then(|stack| script_line(&stack))
        .map(|line| format!("（第 {line} 行）"))
        .unwrap_or_default();
    format!("{name}: {message}{line}")
}

/// 栈里第一处落在脚本自己身上的行号（`workflow.js:12:5`）。
fn script_line(stack: &str) -> Option<u32> {
    let (_, rest) = stack.split_once(&format!("{SCRIPT_NAME}:"))?;
    rest.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// 整份编译一遍，执行到 `meta` 那一句就停。
///
/// 单独起一个线程：扫目录、起 run 都在异步任务里，那儿既不能 `block_on`，也不能丢掉一个
/// 运行时。
pub(crate) fn extract_meta(script: &str) -> Result<WorkflowMeta, MetaError> {
    // `const meta=globalThis.__meta = {…}`：赋值触发 setter，记下就抛，后面的不执行。
    let source = wrap(script, "").replacen("meta", "meta=globalThis.__meta", 1);
    let json = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .map_err(|e| MetaError::Parse(e.to_string()))?
                    .block_on(read_meta(source))
            })
            .join()
            .unwrap_or_else(|_| Err(MetaError::Parse("读 meta 的线程崩了".into())))
    })?;
    serde_json::from_str(&json).map_err(|e| MetaError::InvalidShape(e.to_string()))
}

async fn read_meta(source: String) -> Result<String, MetaError> {
    let engine = Engine::new(META_MAX_OPS, None)
        .await
        .map_err(|e| MetaError::Parse(e.to_string()))?;
    let found = Rc::new(RefCell::new(None));
    let slot = found.clone();
    let failure = engine
        .context
        .async_with(async |ctx| {
            let attempt = async {
                ctx.globals().set(
                    "__found",
                    Func::from(move |json: String| *slot.borrow_mut() = Some(json)),
                )?;
                ctx.eval::<(), _>(
                    "Object.defineProperty(globalThis,'__meta',{set(v){__found(JSON.stringify(v)??'null');throw 0}})",
                )?;
                eval(&ctx, source)?.into_future::<Value>().await
            };
            attempt.await.catch(&ctx).map(drop).map_err(explain).err()
        })
        .await
        .unwrap_or_else(|e| Some(format!("{e:?}")));
    let json = found.borrow_mut().take();
    json.ok_or_else(|| MetaError::Parse(with_js_hint(failure.unwrap_or_default())))
}

#[cfg(test)]
mod tests;
