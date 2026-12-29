//! 一条 run 落在盘上的东西，断了以后接着跑用。
//!
//! 在起它的那个会话的目录下：`workflows/<run id>/run.json`（脚本、参数、额度、结局）和
//! `calls.jsonl`（做完的调用，引擎写）。跟着会话走：会话删了它也没了。会话不落盘
//! （旁问页）就不记，那条 run 断了接不上。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const DIR: &str = "workflows";
const RUN_FILE: &str = "run.json";
const CALLS_FILE: &str = "calls.jsonl";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct RunRecord {
    pub run_id: String,
    /// 给用户看的名字，续跑时沿用。
    pub name: String,
    /// 启动那一刻的脚本：续跑只认它，磁盘上后来改过的不算。
    pub script: String,
    pub args: serde_json::Value,
    pub agent_budget: u64,
    pub scratch: PathBuf,
    /// 没点名模型的 agent 用哪个。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub builtin: bool,
    /// 同快照的 `status`；`active` 而进程里没有它 = Dock 没等它跑完就退出了。
    pub status: String,
    /// 接着跑过几次。
    #[serde(default)]
    pub resumes: u32,
    pub started_ms: u64,
}

impl RunRecord {
    pub fn finished(&self) -> bool {
        self.status == "complete"
    }

    pub fn calls_path(&self, session: &Path) -> PathBuf {
        run_dir(session, &self.run_id).join(CALLS_FILE)
    }

    /// 先写临时文件再改名：写一半断电也不留半截。
    pub fn save(&self, session: &Path) -> std::io::Result<()> {
        let dir = run_dir(session, &self.run_id);
        std::fs::create_dir_all(&dir)?;
        let temp = dir.join(format!("{RUN_FILE}.tmp"));
        std::fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&temp, dir.join(RUN_FILE))
    }
}

fn run_dir(session: &Path, run_id: &str) -> PathBuf {
    session.join(DIR).join(run_id)
}

/// 这个会话记着的 run，新起的在前。
pub(super) fn list(session: &Path) -> Vec<RunRecord> {
    let mut runs: Vec<RunRecord> = std::fs::read_dir(session.join(DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| std::fs::read(entry.path().join(RUN_FILE)).ok())
        .filter_map(|raw| serde_json::from_slice(&raw).ok())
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

    fn record(id: &str, name: &str, status: &str, started_ms: u64) -> RunRecord {
        RunRecord {
            run_id: id.into(),
            name: name.into(),
            script: String::new(),
            args: serde_json::Value::Null,
            agent_budget: 1,
            scratch: PathBuf::new(),
            model: None,
            builtin: false,
            status: status.into(),
            resumes: 0,
            started_ms,
        }
    }

    #[test]
    fn a_name_picks_the_latest_run_that_is_not_done() {
        let dir = tempfile::tempdir().unwrap();
        for run in [
            record("wf_a", "审", "failed", 1),
            record("wf_b", "审", "active", 2),
            record("wf_c", "审", "complete", 3),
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
