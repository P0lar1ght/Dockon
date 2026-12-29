//! 一条 run 落在盘上的东西，断了以后接着跑用。
//!
//! 在起它的那个会话的目录下：`workflows/<run id>/` 里的 `run.json`（脚本、参数、额度、结局）、
//! `calls.jsonl`（做完的调用，引擎写）、`view.json`（走到哪了，重启后界面照它画）。跟着会话走：
//! 会话删了它也没了。会话不落盘（旁问页）就不记，那条 run 断了接不上。

use std::path::{Path, PathBuf};

use dock_workflow::{WorkflowMeta, WorkflowOutcome};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use super::drain::{WorkflowAgentRow, WorkflowPhaseRun};

const DIR: &str = "workflows";
const RUN_FILE: &str = "run.json";
const CALLS_FILE: &str = "calls.jsonl";
const VIEW_FILE: &str = "view.json";
const LOCK_FILE: &str = "lock";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct RunRecord {
    pub run_id: String,
    /// 给用户看的名字，续跑时沿用。
    pub name: String,
    /// 脚本里的 `meta`：列出来时不用再跑一遍脚本。
    pub meta: WorkflowMeta,
    /// 启动那一刻的脚本：续跑只认它，磁盘上后来改过的不算。
    pub script: String,
    pub args: serde_json::Value,
    pub agent_budget: u64,
    pub token_budget: u64,
    pub scratch: PathBuf,
    /// 没点名模型的 agent 用哪个。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub builtin: bool,
    /// 起它（或最后一次让它接着跑）的那次 `workflow` 调用：重启后卡片还挂在原处。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// 怎么结束的。`None` 而进程里没有它 = Dock 没等它跑完就退出了。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<WorkflowOutcome>,
    /// 接着跑过几次。
    #[serde(default)]
    pub resumes: u32,
    pub started_ms: u64,
}

/// 一条 run 走到哪了：每有一个子代理做完、以及收尾时各写一次。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct RunView {
    pub current_phase: Option<String>,
    pub phase_runs: Vec<WorkflowPhaseRun>,
    pub agents: Vec<WorkflowAgentRow>,
    pub logs: Vec<String>,
    pub agents_used: u64,
    pub tokens_used: u64,
    pub elapsed_ms: u64,
}

impl RunView {
    pub fn load(session: &Path, run_id: &str) -> Self {
        read(&run_dir(session, run_id).join(VIEW_FILE)).unwrap_or_default()
    }

    pub fn save(&self, session: &Path, run_id: &str) -> std::io::Result<()> {
        write(&run_dir(session, run_id), VIEW_FILE, self)
    }
}

impl RunRecord {
    pub fn finished(&self) -> bool {
        matches!(self.outcome, Some(WorkflowOutcome::Completed { .. }))
    }

    pub fn calls_path(&self, session: &Path) -> PathBuf {
        run_dir(session, &self.run_id).join(CALLS_FILE)
    }

    pub fn save(&self, session: &Path) -> std::io::Result<()> {
        write(&run_dir(session, &self.run_id), RUN_FILE, self)
    }
}

/// 先写临时文件再改名：写一半断电也不留半截。
fn write(dir: &Path, name: &str, value: &impl Serialize) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let temp = dir.join(format!("{name}.tmp"));
    std::fs::write(&temp, serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(&temp, dir.join(name))
}

fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// 跑着的时候一直拿着这把锁，进程没了系统会放开。`None`：别的 Dock（终端和桌面端可以同时
/// 开着）正在跑它。不支持文件锁的盘当没人在跑。
pub(super) fn lock(session: &Path, run_id: &str) -> Option<RunLock> {
    let dir = run_dir(session, run_id);
    let _ = std::fs::create_dir_all(&dir);
    let file = std::fs::File::create(dir.join(LOCK_FILE)).ok();
    match file.as_ref().map(std::fs::File::try_lock) {
        Some(Err(std::fs::TryLockError::WouldBlock)) => None,
        _ => Some(RunLock(file)),
    }
}

pub(super) struct RunLock(#[allow(dead_code)] Option<std::fs::File>);

fn run_dir(session: &Path, run_id: &str) -> PathBuf {
    session.join(DIR).join(run_id)
}

/// 这个会话记着的 run，新起的在前。
pub(super) fn list(session: &Path) -> Vec<RunRecord> {
    let mut runs: Vec<RunRecord> = std::fs::read_dir(session.join(DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| read(&entry.path().join(RUN_FILE)))
        .collect();
    runs.sort_by_key(|run| std::cmp::Reverse(run.started_ms));
    runs
}

/// 按 run id 或名字找一条能接着跑的。名字对上几条时取最近没做完的那条。
pub(super) fn find(session: &Path, needle: &str) -> Result<RunRecord, String> {
    let runs = list(session);
    let hit = runs.iter().find(|run| run.run_id == needle).or_else(|| {
        let mut named = runs.iter().filter(|run| run.name == needle);
        let latest = named.clone().next();
        named.find(|run| !run.finished()).or(latest)
    });
    match hit {
        Some(run) if run.finished() => Err(format!("工作流 {} 已经做完了，不用接着跑", run.name)),
        Some(run) => Ok(run.clone()),
        None => {
            let open: Vec<String> = runs
                .iter()
                .filter(|run| !run.finished())
                .map(|run| format!("{}（{}）", run.name, run.run_id))
                .collect();
            Err(if open.is_empty() {
                format!("这个会话里没有 {needle} 这条 run，也没有别的能接着跑")
            } else {
                format!(
                    "这个会话里没有 {needle} 这条 run；能接着跑的：{}",
                    open.join("、")
                )
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(
        id: &str,
        name: &str,
        outcome: Option<WorkflowOutcome>,
        started_ms: u64,
    ) -> RunRecord {
        RunRecord {
            run_id: id.into(),
            name: name.into(),
            meta: serde_json::from_value(serde_json::json!({ "name": "x", "description": "d" }))
                .unwrap(),
            script: String::new(),
            args: serde_json::Value::Null,
            agent_budget: 1,
            token_budget: 1,
            scratch: PathBuf::new(),
            model: None,
            builtin: false,
            tool_call_id: None,
            outcome,
            resumes: 0,
            started_ms,
        }
    }

    #[test]
    fn a_name_picks_the_latest_run_that_is_not_done() {
        let dir = tempfile::tempdir().unwrap();
        let done = WorkflowOutcome::Completed {
            result: "好了".into(),
        };
        for run in [
            record("wf_a", "审", Some(WorkflowOutcome::Cancelled), 1),
            record("wf_b", "审", None, 2),
            record("wf_c", "审", Some(done), 3),
        ] {
            run.save(dir.path()).unwrap();
        }
        assert_eq!(find(dir.path(), "审").unwrap().run_id, "wf_b");
        assert_eq!(find(dir.path(), "wf_a").unwrap().run_id, "wf_a");
        assert!(find(dir.path(), "wf_c").unwrap_err().contains("已经做完"));
        let missing = find(dir.path(), "nope").unwrap_err();
        assert!(missing.contains("wf_a") && missing.contains("wf_b") && !missing.contains("wf_c"));
    }
}
