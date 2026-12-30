//! `app/*`：Dock App，插件自己的网页界面（docs/DOCK-APP.md）。
//!
//! 桌面端可能连着远程的 Dock，所以网页要的一切都走这条连接：文件按清单取、分块读，函数经
//! `app/call` 调，没有端口、没有路径。
//!
//! - `app/files { id }` → `{ entry, files: [{ path, size, hash, mime }] }`：带内容哈希，没变的不用再取。
//! - `app/read { id, path, offset?, length? }` → `{ data, eof }`：base64，一块默认 256 KB。分块是为了
//!   慢网下不让一个大文件堵住同一条连接上的聊天。
//! - `app/call { id, name, args?, threadId?, clicked? }` → `{ result }`：替 `threadId` 那个会话跑（关着就先
//!   打开，找不到就报错），脚本里的工具照样过那一页的权限门。`clicked: false` = 不是用户点出来的，
//!   叫醒 AI 照样限次数。一个 App 同时跑 8 个、最多排 64 个，再多回 `busy`。
//! - `app/watch { id, on }`：这条连接要不要收这个 App 的推送；断开自动取消。
//! - 推送 `app/events { id, events: [{ name, data }], dropped }`：攒一小会儿一批，只给开着它的连接。
//! - 推送 `app/open { id, threadId }`：插件请桌面端打开它，正看着那个会话的窗口认领。
//!
//! 都只认受信连接：函数是插件脚本，能动这台机器。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use cordis::{plugin, Context, Inject, Plugin};
use dock_spine::{AppEvent, AppHandler, AppOpen, TuiSlots, APP_EVENT, APP_OPEN, TUI_SLOTS};
use serde_json::{json, Value};
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::handle::GatewayHandle;
use crate::methods::{method, register_methods, GatewayMethods, MethodPolicy, GATEWAY_METHODS};
use crate::protocol::{self, RpcError};
use crate::threads;

/// `app/read` 一块默认 / 最多多大。
const CHUNK: usize = 256 * 1024;
const MAX_CHUNK: usize = 1024 * 1024;
/// 推送攒多久发一批。
const BATCH: Duration = Duration::from_millis(100);
/// 一批最多几条、最多多少字节：再多就丢最早的，网页收到 `dropped` 自己来取。
const MAX_BATCH: usize = 100;
const MAX_BATCH_BYTES: usize = 256 * 1024;
/// 一个 App 同时跑几次调用：多的排队，排到这么多就不收了（写坏的网页会一直调）。
const MAX_RUNNING: usize = 8;
const MAX_WAITING: usize = 64;

#[derive(Default)]
struct Apps {
    /// 连接（`connectionLeaseId`）→ 它开着哪几个 App。
    watching: Mutex<HashMap<String, HashSet<String>>>,
    /// App → 还没发出去的推送。
    waiting: Mutex<HashMap<String, Batch>>,
    lanes: Mutex<HashMap<String, Arc<Lane>>>,
}

/// 一个 App 的调用：几个在跑，后面的排着。
struct Lane {
    running: Semaphore,
    waiting: AtomicUsize,
}

impl Default for Lane {
    fn default() -> Self {
        Self {
            running: Semaphore::new(MAX_RUNNING),
            waiting: AtomicUsize::new(0),
        }
    }
}

impl Lane {
    /// 轮到了才回；排满了是 `None`。
    async fn enter(&self) -> Option<SemaphorePermit<'_>> {
        /// 不管是轮到了还是不等了，都从队里出来。
        struct Queued<'a>(&'a AtomicUsize);
        impl Drop for Queued<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Relaxed);
            }
        }
        if let Ok(now) = self.running.try_acquire() {
            return Some(now);
        }
        let ahead = self.waiting.fetch_add(1, Ordering::Relaxed);
        let _queued = Queued(&self.waiting);
        if ahead >= MAX_WAITING {
            return None;
        }
        self.running.acquire().await.ok()
    }
}

#[derive(Default)]
struct Batch {
    events: VecDeque<(Value, usize)>,
    bytes: usize,
    dropped: usize,
}

impl Batch {
    fn push(&mut self, event: &AppEvent) {
        let value = json!({ "name": event.name, "data": event.data });
        let size = value.to_string().len();
        self.events.push_back((value, size));
        self.bytes += size;
        while self.events.len() > MAX_BATCH || self.bytes > MAX_BATCH_BYTES {
            let Some((_, size)) = self.events.pop_front() else {
                break;
            };
            self.bytes -= size;
            self.dropped += 1;
        }
    }
}

impl Apps {
    fn watch(&self, lease: &str, id: &str, on: bool) {
        let mut watching = self.watching.lock().unwrap();
        let mine = watching.entry(lease.to_string()).or_default();
        if on {
            mine.insert(id.to_string());
        } else {
            mine.remove(id);
        }
        if mine.is_empty() {
            watching.remove(lease);
        }
    }

    fn watchers(&self, id: &str) -> Vec<String> {
        let watching = self.watching.lock().unwrap();
        watching
            .iter()
            .filter(|(_, ids)| ids.contains(id))
            .map(|(lease, _)| lease.clone())
            .collect()
    }

    /// 攒进这个 App 的那一批。回 `true` = 这一批刚开始攒，要排一次发送。没人开着就不攒。
    fn queue(&self, event: &AppEvent) -> bool {
        if self.watchers(&event.id).is_empty() {
            return false;
        }
        let mut waiting = self.waiting.lock().unwrap();
        let first = !waiting.contains_key(&event.id);
        waiting.entry(event.id.clone()).or_default().push(event);
        first
    }

    fn flush(&self, table: &GatewayMethods, id: &str) {
        let Some(batch) = self.waiting.lock().unwrap().remove(id) else {
            return;
        };
        let events: Vec<Value> = batch.events.into_iter().map(|(v, _)| v).collect();
        table.notify_connections(
            protocol::APP_EVENTS,
            json!({ "id": id, "events": events, "dropped": batch.dropped }),
            &self.watchers(id),
        );
    }

    fn lane(&self, id: &str) -> Arc<Lane> {
        let mut lanes = self.lanes.lock().unwrap();
        lanes.entry(id.to_string()).or_default().clone()
    }
}

/// Dock App 这一块：`app/*` 与推送 `app/events`、`app/open`。
pub fn gateway_apps() -> Plugin {
    plugin(
        "gateway.apps",
        Inject::from([GATEWAY_METHODS]),
        |ctx, _: &()| {
            let apps = Arc::new(Apps::default());
            // 读盘、跑脚本都放到连接锁外：不卡这条连接上的聊天。
            let slow = MethodPolicy {
                trusted_only: true,
                ..MethodPolicy::detached()
            };
            let quick = MethodPolicy {
                trusted_only: true,
                ..MethodPolicy::default()
            };
            // 替哪个会话跑写在参数里：关着的先打开。
            let in_thread = MethodPolicy {
                opens_thread: true,
                ..slow
            };
            let (for_call, for_watch) = (apps.clone(), apps.clone());
            register_methods(
                ctx,
                vec![
                    (
                        protocol::APP_FILES,
                        slow,
                        method(|gw, params| async move { files(&gw, params).await }),
                    ),
                    (
                        protocol::APP_READ,
                        slow,
                        method(|gw, params| async move { read(&gw, params).await }),
                    ),
                    (
                        protocol::APP_CALL,
                        in_thread,
                        method(move |gw, params| {
                            let apps = for_call.clone();
                            async move { call(&gw, &apps, params).await }
                        }),
                    ),
                    (
                        protocol::APP_WATCH,
                        quick,
                        method(move |_, params| {
                            let apps = for_watch.clone();
                            async move { watch(&apps, &params) }
                        }),
                    ),
                ],
            )?;
            let mut owned = vec![on_open(ctx)?, on_event(ctx, apps.clone())?];
            if let Some(table) = ctx.get::<GatewayMethods>(GATEWAY_METHODS) {
                owned.push(table.on_disconnect(move |lease| {
                    apps.watching.lock().unwrap().remove(lease);
                }));
            }
            ctx.effect("gateway.apps.push", |scope| {
                for d in owned {
                    scope.own(d);
                }
                Ok(())
            })?;
            Ok(None)
        },
    )
}

fn on_open(ctx: &Context) -> cordis::Result<cordis::Disposable> {
    let live = ctx.clone();
    ctx.on(APP_OPEN, move |open: &AppOpen| {
        // 不替任何会话跑（定时器里、谁也没用过它）：没有哪个窗口该弹出来。
        let (Some(page), Some(table)) = (&open.page, live.get::<GatewayMethods>(GATEWAY_METHODS))
        else {
            return;
        };
        let thread_id = threads::Page::thread_id_of(page);
        table.notify_trusted(
            protocol::APP_OPEN,
            json!({ "id": open.id, "threadId": thread_id }),
        );
    })
}

fn on_event(ctx: &Context, apps: Arc<Apps>) -> cordis::Result<cordis::Disposable> {
    let live = ctx.clone();
    // 脚本可能在别的线程上推：先拿好运行时，排发送用。
    let runtime = tokio::runtime::Handle::current();
    ctx.on(APP_EVENT, move |event: &AppEvent| {
        if !apps.queue(event) {
            return;
        }
        let (apps, live, id) = (apps.clone(), live.clone(), event.id.clone());
        runtime.spawn(async move {
            tokio::time::sleep(BATCH).await;
            if let Some(table) = live.get::<GatewayMethods>(GATEWAY_METHODS) {
                apps.flush(&table, &id);
            }
        });
    })
}

fn str_param<'a>(params: &'a Value, key: &str) -> Result<&'a str, RpcError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RpcError::invalid_params(format!("{key} is required")))
}

fn app(gateway: &GatewayHandle, params: &Value) -> Result<Arc<dyn AppHandler>, RpcError> {
    let id = str_param(params, "id")?;
    gateway
        .ctx()
        .get::<TuiSlots>(TUI_SLOTS)
        .and_then(|slots| slots.app(id))
        .ok_or_else(|| RpcError::app("not_found", format!("没有 App {id}")))
}

/// 读盘放到阻塞线程上。
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| RpcError::app("internal", format!("读网页文件没跑完：{e}")))?
        .map_err(|e| RpcError::app("unavailable", e))
}

async fn files(gateway: &GatewayHandle, params: Value) -> Result<Value, RpcError> {
    let app = app(gateway, &params)?;
    let entry = app.entry();
    let files = blocking(move || app.dir().files()).await?;
    let files: Vec<Value> = files
        .into_iter()
        .map(|f| json!({ "path": f.path, "size": f.size, "hash": f.hash, "mime": f.mime }))
        .collect();
    Ok(json!({ "entry": entry, "files": files }))
}

async fn read(gateway: &GatewayHandle, params: Value) -> Result<Value, RpcError> {
    let app = app(gateway, &params)?;
    let path = str_param(&params, "path")?.to_string();
    let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let length = params
        .get("length")
        .and_then(Value::as_u64)
        .map_or(CHUNK, |n| (n as usize).clamp(1, MAX_CHUNK));
    let (bytes, eof) = blocking(move || app.dir().read(&path, offset, length)).await?;
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(json!({ "data": data, "eof": eof }))
}

async fn call(gateway: &GatewayHandle, apps: &Apps, params: Value) -> Result<Value, RpcError> {
    let app = app(gateway, &params)?;
    let name = str_param(&params, "name")?.to_string();
    let args = params.get("args").cloned().unwrap_or(Value::Null);
    // 说了是哪个会话就替它跑，找不到就报错：悄悄换成别的，命令会跑到别人的目录里。
    // 没说的（独立窗里没有会话）由插件按最近打过交道的那一页算。
    let page = match params.get("threadId") {
        None | Some(Value::Null) => None,
        Some(_) => Some(threads::resolve(gateway, str_param(&params, "threadId")?)?.ctx),
    };
    // 老的桌面端不说是不是用户点的：当成是。
    let clicked = params
        .get("clicked")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let lane = apps.lane(str_param(&params, "id")?);
    let Some(_running) = lane.enter().await else {
        let message = format!("这个界面有 {MAX_WAITING} 次调用在排队，等前面的跑完再试");
        return Err(RpcError::app("busy", message));
    };
    let result = dock_spine::call_app(app, name, args, page, clicked)
        .await
        .map_err(|e| RpcError::app(e.code, e.message))?;
    Ok(json!({ "result": result }))
}

fn watch(apps: &Apps, params: &Value) -> Result<Value, RpcError> {
    let id = str_param(params, "id")?;
    let lease = str_param(params, "connectionLeaseId")?;
    let on = params.get("on").and_then(Value::as_bool).unwrap_or(true);
    apps.watch(lease, id, on);
    Ok(json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: &str, n: usize, pad: usize) -> AppEvent {
        AppEvent {
            id: id.into(),
            name: "n".into(),
            data: json!({ "n": n, "pad": "x".repeat(pad) }),
        }
    }

    #[test]
    fn only_watched_apps_are_queued_and_watching_ends_with_the_connection() {
        let apps = Apps::default();
        assert!(!apps.queue(&event("a", 0, 0)), "没人开着就不攒");
        apps.watch("c1", "a", true);
        apps.watch("c2", "b", true);
        assert_eq!(apps.watchers("a"), ["c1"]);
        assert!(apps.queue(&event("a", 1, 0)), "第一条要排发送");
        assert!(!apps.queue(&event("a", 2, 0)), "后面的跟着同一批");
        apps.watch("c1", "a", false);
        assert!(apps.watchers("a").is_empty());
        assert!(!apps.watching.lock().unwrap().contains_key("c1"));
    }

    /// 写坏的网页一直调：跑着 8 个、排着 64 个，再来的当场拒绝；跑完一个，后面的接上。
    #[tokio::test]
    async fn a_runaway_page_is_refused_instead_of_piling_up() {
        let lane = Arc::new(Lane::default());
        let mut running = Vec::new();
        for _ in 0..MAX_RUNNING {
            running.push(lane.enter().await.expect("有空位"));
        }
        let waiting: Vec<_> = (0..MAX_WAITING)
            .map(|_| {
                let lane = lane.clone();
                tokio::spawn(async move { lane.enter().await.is_some() })
            })
            .collect();
        while lane.waiting.load(Ordering::Relaxed) < MAX_WAITING {
            tokio::task::yield_now().await;
        }
        assert!(lane.enter().await.is_none(), "排满了");
        assert_eq!(lane.waiting.load(Ordering::Relaxed), MAX_WAITING);
        drop(running);
        for call in waiting {
            assert!(call.await.unwrap(), "排着的都轮得到");
        }
        assert_eq!(lane.waiting.load(Ordering::Relaxed), 0);
        assert!(lane.enter().await.is_some());
    }

    /// 攒太多丢最早的，条数、字节两道线都算，丢了几条说得出来。
    #[test]
    fn a_batch_keeps_the_newest_and_counts_what_it_dropped() {
        let mut many = Batch::default();
        (0..MAX_BATCH + 5).for_each(|n| many.push(&event("a", n, 0)));
        assert_eq!((many.events.len(), many.dropped), (MAX_BATCH, 5));
        assert_eq!(many.events[0].0["data"]["n"], 5);
        let mut big = Batch::default();
        (0..6).for_each(|n| big.push(&event("a", n, 60 * 1024)));
        assert!(
            big.bytes <= MAX_BATCH_BYTES && big.dropped == 2,
            "{}",
            big.dropped
        );
        assert_eq!(big.events.back().unwrap().0["data"]["n"], 5);
    }
}
