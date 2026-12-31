//! 后台跑的 hook（`async: true` / `asyncRewake: true`）。
//!
//! - 不挡这一步：命令在自己的线程里跑，回答不看；`asyncRewake` 的退出码 2 例外——stderr
//!   （没有就 stdout）进那一页的信箱，正在跑的一轮下一次采样前带上，空闲的主会话被叫醒
//!   （同 `host.followup`，一页 5 秒内最多叫醒一次，多的等下一轮）。
//! - 不堆积：同一页、同一个事件、同一条命令同时只跑一份。还在跑时又触发的，记下最新的
//!   那一次，跑完再补一次——连改十个文件只多跑一次检查，查的是最后的样子。
//! - 不留尾巴：Dock 退出（`session/end` 的 exit）、插件卸下时，还在跑的连同子进程一起杀掉。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cordis::Context;
use serde_json::Value;

use super::config::{CommandHook, HookMode};
use super::{run, PLUGIN_ID};

/// 一页最多多久叫醒一次（同 `host.followup`）。
const WAKE_GAP: Duration = Duration::from_secs(5);
/// 交给模型的话最多这么长，长了截掉尾巴。
const MAX_CHARS: usize = 16_000;

/// 一次要跑的：哪一页、哪个事件、命令、stdin、在哪跑。
pub(crate) struct Job {
    pub identity: String,
    pub event: String,
    pub hook: CommandHook,
    pub input: Value,
    pub project: PathBuf,
}

type Key = (String, String, String);

#[derive(Default)]
struct Slot {
    running: bool,
    /// 跑着的时候又触发了：最新的那一次。
    next: Option<Job>,
}

pub(crate) struct Background {
    root: Context,
    slots: Mutex<HashMap<Key, Slot>>,
    pids: Mutex<HashSet<u32>>,
    last_wake: Mutex<HashMap<String, Instant>>,
    closed: AtomicBool,
}

impl Background {
    pub fn new(root: Context) -> Arc<Self> {
        Arc::new(Self {
            root,
            slots: Mutex::default(),
            pids: Mutex::default(),
            last_wake: Mutex::default(),
            closed: AtomicBool::new(false),
        })
    }

    /// 排一次。同一页同一事件同一条命令还在跑：替换掉等着的那一次，跑完再补。
    pub fn launch(self: &Arc<Self>, job: Job) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let key = (
            job.identity.clone(),
            job.event.clone(),
            job.hook.command.clone(),
        );
        {
            let mut slots = self.slots.lock().unwrap();
            let slot = slots.entry(key.clone()).or_default();
            if slot.running {
                slot.next = Some(job);
                return;
            }
            slot.running = true;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let mut job = job;
            loop {
                me.run(&job);
                let mut slots = me.slots.lock().unwrap();
                let next = slots.get_mut(&key).and_then(|s| s.next.take());
                match next {
                    Some(n) if !me.closed.load(Ordering::SeqCst) => job = n,
                    _ => {
                        slots.remove(&key);
                        break;
                    }
                }
            }
        });
    }

    /// 进程起来 / 结束时登记、注销它的进程号（[`Self::close`] 按这张表杀）。
    ///
    /// `close()` 先置 `closed`、再拿这把锁清表：拿到锁时已经关了的，表已经清过（或马上要清
    /// 的是别的），这里自己杀掉、不登记——不然这个进程会一直活到超时。
    fn track(&self, pid: u32, started: bool) {
        let mut pids = self.pids.lock().unwrap();
        if !started {
            pids.remove(&pid);
            return;
        }
        if self.closed.load(Ordering::SeqCst) {
            drop(pids);
            run::kill_group(pid);
            return;
        }
        pids.insert(pid);
    }

    fn run(&self, job: &Job) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let watch = |pid: u32, started: bool| self.track(pid, started);
        let r = run::run_command_env(
            &job.hook.command,
            &job.input,
            &job.project,
            &job.project,
            job.hook.timeout,
            &[],
            Some(&watch),
        );
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let out = run::decode(&job.event, &job.hook.command, &r);
        for e in &out.errors {
            eprintln!("[hooks] {}（后台）: {e}", job.event);
        }
        if job.hook.mode != HookMode::Rewake || r.exit != Some(2) {
            return;
        }
        let said = match r.stderr.trim() {
            "" => r.stdout.trim(),
            err => err,
        };
        let mut text = format!(
            "{} hook（后台）报告：\n{}",
            job.event,
            if said.is_empty() {
                "（没有输出）"
            } else {
                said
            }
        );
        if text.chars().count() > MAX_CHARS {
            text = text.chars().take(MAX_CHARS).collect::<String>() + "\n…（截断）";
        }
        self.wake(&job.identity, text);
    }

    /// 交给那一页：页已经关了就丢掉（关页时信箱一起清了，再塞会一直留着）。
    fn wake(&self, identity: &str, text: String) {
        let Some(subs) = self
            .root
            .get::<dock_spine::tools::task::Subagents>(dock_spine::names::SUBAGENTS)
        else {
            eprintln!("[hooks] 没挂子代理服务，后台 hook 的报告送不出去：{text}");
            return;
        };
        let alive = crate::runner::host_core::main_identity(&self.root, identity)
            .and_then(|main| crate::runner::host_core::find_page(&self.root, &main))
            .is_some();
        if !alive {
            return;
        }
        let wakes = dock_base::types::is_main_identity(identity) && {
            let mut last = self.last_wake.lock().unwrap();
            let now = Instant::now();
            match last.get(identity) {
                Some(at) if now.duration_since(*at) < WAKE_GAP => false,
                _ => {
                    last.insert(identity.to_string(), now);
                    true
                }
            }
        };
        subs.notify_from_plugin(identity, PLUGIN_ID, text, wakes);
    }

    /// 不再接新的，还在跑的连同子进程一起杀掉。
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        for pid in self.pids.lock().unwrap().drain() {
            run::kill_group(pid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `close()` 落在「进程起来」和「登记进程号」之间：登记时已经关了，要当场杀掉，
    /// 不能塞进已经清过的表里一直活到超时。
    #[cfg(unix)]
    #[tokio::test]
    async fn a_process_that_starts_after_close_is_killed_not_tracked() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let bg = Background::new(Context::new());
        bg.close();
        bg.track(child.id(), true);
        let mut exited = false;
        for _ in 0..100 {
            if child.try_wait().unwrap().is_some() {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if !exited {
            let _ = child.kill();
        }
        assert!(exited, "关了之后才起来的进程没被杀");
        assert!(bg.pids.lock().unwrap().is_empty(), "关了之后不该再登记");
    }
}
