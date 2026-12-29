//! workflow host：预算闸门与每 run 并发池。
//!
//! 引擎自己不记账（只看 host 回执），所以这两条都只能从 host 侧证明。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cordis::Context;
use dock_spine::{
    agent_loop, install_without_llm, tool_task, tool_workflow, turn, AgentPresets, BoxFuture, Llm,
    LlmOutput, LogEvent, PromptRequest, Sampler, Sessions, StreamDelta, ToolCall, Tools,
    WorkflowRunSnap, Workflows, AGENT_LOOP, AGENT_PRESETS, LLM, SESSIONS, TOOLS, WORKFLOWS,
};
use dock_spine::{jobs, tool_jobs, TaskConfig, WORKFLOW_TOOL_NAME};
use tokio::sync::Notify;

struct Harness {
    root: Context,
    _home: tempfile::TempDir,
    _env: dock_base::test_env::EnvScope,
}

/// 回显最后一条 user 消息，并记录自己被调用过几次 / 同时几个在跑。
struct Counting {
    live: Arc<AtomicU32>,
    peak: Arc<AtomicU32>,
    /// 每个子代理都等这个门放行，好把并发钉在一个可观测的状态上。
    gate: Arc<Notify>,
    hold: bool,
}

impl Sampler for Counting {
    fn sample<'a>(
        &'a self,
        request: PromptRequest,
        mut on_delta: Box<dyn FnMut(StreamDelta) + Send + 'a>,
    ) -> BoxFuture<'a, LlmOutput> {
        let live = self.live.clone();
        let peak = self.peak.clone();
        let gate = self.gate.clone();
        let hold = self.hold;
        Box::pin(async move {
            let now = live.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            if hold {
                gate.notified().await;
            }
            live.fetch_sub(1, Ordering::SeqCst);
            let text = last_user(&request.history);
            if !text.is_empty() {
                on_delta(StreamDelta::Text(text.clone()));
            }
            LlmOutput {
                text,
                ..LlmOutput::default()
            }
        })
    }
}

fn last_user(history: &[LogEvent]) -> String {
    history
        .iter()
        .rev()
        .find_map(|e| match e {
            LogEvent::User(text) => Some(text.text.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

async fn boot(sampler: Arc<dyn Sampler>, cfg: TaskConfig) -> Harness {
    let home = tempfile::tempdir().unwrap();
    // scratch 落在 `DOCK_HOME` 下；工作流目录扫描也读它。
    let env = dock_base::test_env::scoped().set("DOCK_HOME", home.path().join("dock-home"));
    std::fs::create_dir_all(home.path().join("dock-home")).unwrap();

    let root = Context::new();
    install_without_llm(&root).await.unwrap();
    root.plugin(turn(), ()).unwrap().wait().await.unwrap();
    root.provide(AGENT_PRESETS, AgentPresets::load(home.path().to_path_buf()))
        .unwrap();
    root.plugin(tool_task(), cfg).unwrap().wait().await.unwrap();
    // `kill_task`：执行类工具，下面几条能力档位断言拿它当探针。
    root.plugin(jobs(), ()).unwrap().wait().await.unwrap();
    root.plugin(tool_jobs(), ()).unwrap().wait().await.unwrap();
    root.provide(LLM, Llm::from_sampler(root.clone(), sampler))
        .unwrap();
    root.plugin(agent_loop(), ()).unwrap().wait().await.unwrap();
    let _ = root.require::<dock_spine::LoopHandle>(AGENT_LOOP).unwrap();
    root.plugin(tool_workflow(), ())
        .unwrap()
        .wait()
        .await
        .unwrap();
    Harness {
        root,
        _home: home,
        _env: env,
    }
}

/// 起一条内联脚本，返回 run id。
async fn launch(h: &Harness, script: &str, agent_budget: u64) -> String {
    let tools = h.root.require::<Tools>(TOOLS).unwrap();
    let out = tools
        .execute(ToolCall {
            id: "wf".into(),
            name: WORKFLOW_TOOL_NAME.into(),
            arguments: serde_json::json!({
                "source": { "type": "script", "script": script },
                "agent_budget": agent_budget,
            })
            .to_string(),
        })
        .await;
    let value: serde_json::Value = serde_json::from_str(&out.content)
        .unwrap_or_else(|_| panic!("launch was rejected: {}", out.content));
    value["run_id"].as_str().expect("run_id").to_string()
}

fn wf_run(h: &Harness, run_id: &str) -> Option<WorkflowRunSnap> {
    h.root
        .require::<Workflows>(WORKFLOWS)
        .unwrap()
        .list()
        .into_iter()
        .find(|r| r.run_id == run_id)
}

async fn wait_terminal(h: &Harness, run_id: &str) -> WorkflowRunSnap {
    let wf = h.root.require::<Workflows>(WORKFLOWS).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(run) = wf.list().into_iter().find(|r| r.run_id == run_id) {
            if run.status != "active" {
                return run;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            let got = wf.list().into_iter().find(|r| r.run_id == run_id);
            panic!("workflow {run_id} never finished: {got:?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn counting(hold: bool) -> (Arc<dyn Sampler>, Arc<AtomicU32>, Arc<Notify>) {
    let peak = Arc::new(AtomicU32::new(0));
    let gate = Arc::new(Notify::new());
    let sampler: Arc<dyn Sampler> = Arc::new(Counting {
        live: Arc::new(AtomicU32::new(0)),
        peak: peak.clone(),
        gate: gate.clone(),
        hold,
    });
    (sampler, peak, gate)
}

/// 记录子代理那一轮实际拿到的工具表。
struct Recording {
    seen: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Sampler for Recording {
    fn sample<'a>(
        &'a self,
        request: PromptRequest,
        mut on_delta: Box<dyn FnMut(StreamDelta) + Send + 'a>,
    ) -> BoxFuture<'a, LlmOutput> {
        *self.seen.lock().unwrap() = request.tools.iter().map(|t| t.name.clone()).collect();
        Box::pin(async move {
            let text = last_user(&request.history);
            if !text.is_empty() {
                on_delta(StreamDelta::Text(text.clone()));
            }
            LlmOutput {
                text,
                ..LlmOutput::default()
            }
        })
    }
}

fn recording() -> (Arc<dyn Sampler>, Arc<std::sync::Mutex<Vec<String>>>) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sampler: Arc<dyn Sampler> = Arc::new(Recording { seen: seen.clone() });
    (sampler, seen)
}

const TWO_AGENTS: &str = r#"
export const meta = { name: 'budget-probe', description: 'two sequential agents' }
await agent('first')
await agent('second')
return 'done'
"#;

/// `agent_budget` 必须真正拦住第二次 `agent()`。改动前它是死参数，这条会以
/// `complete` 收尾。
#[tokio::test]
async fn agent_budget_blocks_the_second_agent() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let run_id = launch(&h, TWO_AGENTS, 1).await;
    let run = wait_terminal(&h, &run_id).await;

    // 停下来问用户，不算失败。
    assert_eq!(
        run.status, "budget_paused",
        "预算耗尽的 run 不该跑完：{run:?}"
    );
    let message = run.pause_message.unwrap_or_default();
    assert!(
        message.contains("子代理次数到上限（1）"),
        "停下的原因要说清是预算：{message}"
    );
    assert_eq!(run.agent_budget, 1);
    assert_eq!(run.agents_used, 1, "被拒的那次不记账");
}

/// 预算够用时两个 agent 都该跑完，记账也要对得上。
#[tokio::test]
async fn a_sufficient_budget_runs_every_agent() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let run_id = launch(&h, TWO_AGENTS, 4).await;
    let run = wait_terminal(&h, &run_id).await;

    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(run.agents_used, 2);
}

const PARALLEL_FOUR: &str = r#"
export const meta = { name: 'fanout-probe', description: 'four parallel agents' }
const jobs = [
    { prompt: 'one', label: 'one' },
    { prompt: 'two', label: 'two' },
    { prompt: 'three', label: 'three' },
    { prompt: 'four', label: 'four' },
]
await parallel(jobs)
return 'done'
"#;

/// 跑一次 `parallel(4)`，返回（终态快照，观察到的最大同时在跑数）。
async fn fanout_peak(max_concurrent: usize) -> (WorkflowRunSnap, u32) {
    let (sampler, peak, gate) = counting(true);
    let cfg = TaskConfig {
        workflow_max_concurrent_agents: max_concurrent,
        ..TaskConfig::default()
    };
    let h = boot(sampler, cfg).await;
    let run_id = launch(&h, PARALLEL_FOUR, 8).await;

    // 稳定放行：每次只让一个子代理往下走，好让 peak 反映真实的同时在跑数。
    let pump = tokio::spawn(async move {
        loop {
            gate.notify_one();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    let run = wait_terminal(&h, &run_id).await;
    pump.abort();
    (run, peak.load(Ordering::SeqCst))
}

/// 一次 run 同时在跑的子代理不得超过池子大小。改动前 `parallel()` 有几个 job
/// 就同时起几个（`admission.rs` 对 workflow owner 直接放行，而 dock 没有池）。
#[tokio::test]
async fn a_run_keeps_at_most_max_concurrent_agents_live() {
    let (run, peak) = fanout_peak(1).await;
    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(peak, 1, "并发上限 1 时不能有两个子代理同时在跑");
    assert_eq!(run.agents_used, 4);
}

/// 反证：池子放开后同一个脚本确实会并发起来 —— 上一条的 `peak == 1` 是池子
/// 拦下来的，不是脚本本来就串行。
#[tokio::test]
async fn a_wide_pool_lets_the_same_fanout_run_concurrently() {
    let (run, peak) = fanout_peak(4).await;
    assert_eq!(run.status, "complete", "{run:?}");
    assert!(peak > 1, "池子放开后应当观察到并发，实际 peak={peak}");
    // 四个抢着起跑，界面上仍按脚本里的先后排。
    let labels: Vec<&str> = run
        .agents_in_order()
        .iter()
        .map(|row| row.label.as_str())
        .collect();
    assert_eq!(labels, ["one", "two", "three", "four"]);
}

/// 停掉一次在跑的 run：run 以 `cancelled` 收尾，它的子代理不许活下来。
///
/// 改动前 `RunSlot.cancel` 全仓没人调用，而且子代理 owner 的 run id 被写死成
/// `"host"`，`cancel_workflow_children` 按 run 一个也匹配不到。
#[tokio::test]
async fn stopping_a_run_cancels_it_and_its_children() {
    let (sampler, _peak, gate) = counting(true);
    let h = boot(sampler, TaskConfig::default()).await;
    let run_id = launch(&h, PARALLEL_FOUR, 8).await;
    let wf = h.root.require::<Workflows>(WORKFLOWS).unwrap();
    let sub = h
        .root
        .require::<dock_spine::Subagents>(dock_spine::SUBAGENTS)
        .unwrap();

    // 等孩子真的起来，再停 —— 否则测的是"还没开始就停了"。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while sub.list().is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "子代理没起来");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(
        wf.stop(&run_id).as_deref(),
        Some(run_id.as_str()),
        "停一次在跑的 run 应当命中"
    );
    // 放行卡住的子代理，让取消路径能走完。
    let pump = tokio::spawn(async move {
        loop {
            gate.notify_one();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    let run = wait_terminal(&h, &run_id).await;
    pump.abort();

    assert_eq!(run.status, "cancelled", "{run:?}");
    assert_eq!(run.agents_running, 0, "取消后不该还有孩子挂在账上");
    let alive: Vec<_> = sub.list().into_iter().filter(|s| !s.done).collect();
    assert!(alive.is_empty(), "取消后还有子代理在跑：{alive:?}");
}

/// 停一个不存在的 run 要如实说没命中，而不是假装停了。
#[tokio::test]
async fn stopping_an_unknown_run_reports_a_miss() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let wf = h.root.require::<Workflows>(WORKFLOWS).unwrap();
    assert_eq!(wf.stop("wf_nope"), None);
    assert_eq!(wf.stop(""), None);
}

/// run 也能按显示名点停，不必知道内部 run id。
#[tokio::test]
async fn a_run_can_be_stopped_by_display_name() {
    let (sampler, _peak, gate) = counting(true);
    let h = boot(sampler, TaskConfig::default()).await;
    let run_id = launch(&h, PARALLEL_FOUR, 8).await;
    let wf = h.root.require::<Workflows>(WORKFLOWS).unwrap();

    assert_eq!(wf.stop("fanout-probe").as_deref(), Some(run_id.as_str()));
    let pump = tokio::spawn(async move {
        loop {
            gate.notify_one();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    let run = wait_terminal(&h, &run_id).await;
    pump.abort();
    assert_eq!(run.status, "cancelled", "{run:?}");
}

/// 脚本的 `log()` 要能在快照里看到。改动前这条请求被直接丢弃，而
/// 深度研究的 `log()` 是那条长跑工作流唯一的进度输出。
#[tokio::test]
async fn script_logs_reach_the_snapshot() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = { name: 'log-probe', description: 'logs only' }
log('第一步')
log('第二步')
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;
    let run = wait_terminal(&h, &run_id).await;

    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(run.logs.as_slice(), ["第一步", "第二步"]);
    assert_eq!(run.latest_log(), Some("第二步"));
}

/// 脚本不能把任意长的字符串顶进 TUI。
#[tokio::test]
async fn oversized_phase_and_log_are_truncated() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = { name: 'flood-probe', description: 'oversized strings' }
const huge = 'x'.repeat(16384)
phase(huge)
log(huge)
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;
    let run = wait_terminal(&h, &run_id).await;

    assert_eq!(run.status, "complete", "{run:?}");
    let phase = run.current_phase.clone().expect("phase");
    assert!(
        phase.len() <= 256 + 4,
        "阶段标题没截断：{} 字节",
        phase.len()
    );
    let log = run.latest_log().expect("log");
    assert!(log.len() <= 4096 + 4, "日志没截断：{} 字节", log.len());
}

/// 环形缓冲要保住上限，留最近的。
#[tokio::test]
async fn the_log_ring_keeps_only_the_latest_lines() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = { name: 'ring-probe', description: 'many logs' }
for (let i = 0; i < 200; i++) log(`line-${i}`)
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;
    let run = wait_terminal(&h, &run_id).await;

    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(run.logs.len(), 50);
    assert_eq!(run.latest_log(), Some("line-199"));
    assert_eq!(run.logs.first().map(String::as_str), Some("line-150"));
}

/// 前 `bad_turns` 轮回散文，之后回一段合规 JSON。
struct Flaky {
    remaining_bad: AtomicU32,
    turns: Arc<AtomicU32>,
}

impl Sampler for Flaky {
    fn sample<'a>(
        &'a self,
        _request: PromptRequest,
        mut on_delta: Box<dyn FnMut(StreamDelta) + Send + 'a>,
    ) -> BoxFuture<'a, LlmOutput> {
        self.turns.fetch_add(1, Ordering::SeqCst);
        let bad = self
            .remaining_bad
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                n.checked_sub(1).or(Some(0))
            })
            .is_ok_and(|n| n > 0);
        let text = if bad {
            "我查完了，结论是可以。".to_string()
        } else {
            "```json\n{\"ok\": true}\n```".to_string()
        };
        Box::pin(async move {
            on_delta(StreamDelta::Text(text.clone()));
            LlmOutput {
                text,
                ..LlmOutput::default()
            }
        })
    }
}

fn flaky(bad_turns: u32) -> (Arc<dyn Sampler>, Arc<AtomicU32>) {
    let turns = Arc::new(AtomicU32::new(0));
    let sampler: Arc<dyn Sampler> = Arc::new(Flaky {
        remaining_bad: AtomicU32::new(bad_turns),
        turns: turns.clone(),
    });
    (sampler, turns)
}

const SCHEMA_AGENT: &str = r#"
export const meta = { name: 'contract-probe', description: 'one agent under contract' }
try {
  const output = await agent('请给结论', {
    schema: { type: 'object', required: ['ok'], properties: { ok: { type: 'boolean' } } },
  })
  return { success: true, output }
} catch (error) {
  return { success: false, output: error.reason }
}
"#;

/// 契约没满足时 resume 重试一次，第二次合规就算成功。
///
/// 改动前 `output_schema` 只是拼进 prompt 的一段文字，散文也会被当成成功产出
/// 交给脚本。
#[tokio::test]
async fn a_contract_miss_is_retried_once_and_then_succeeds() {
    let (sampler, turns) = flaky(1);
    let h = boot(sampler, TaskConfig::default()).await;
    let run_id = launch(&h, SCHEMA_AGENT, 4).await;
    let run = wait_terminal(&h, &run_id).await;

    assert_eq!(run.status, "complete", "{run:?}");
    let summary = run.result_summary.clone().unwrap_or_default();
    assert!(summary.contains("success: true"), "{summary}");
    assert!(summary.contains("ok: true"), "{summary}");
    assert_eq!(turns.load(Ordering::SeqCst), 2, "应当正好重试一次");
    // 重试不扣预算：预算算的是逻辑 agent 调用。
    assert_eq!(run.agents_used, 1);
}

/// 重试之后仍不合规，就要如实交代失败，而不是把散文当结果。
#[tokio::test]
async fn a_persistent_contract_miss_fails_the_agent() {
    let (sampler, turns) = flaky(99);
    let h = boot(sampler, TaskConfig::default()).await;
    let run_id = launch(&h, SCHEMA_AGENT, 4).await;
    let run = wait_terminal(&h, &run_id).await;

    assert_eq!(run.status, "complete", "脚本自己跑完了：{run:?}");
    let summary = run.result_summary.clone().unwrap_or_default();
    assert!(summary.contains("success: false"), "{summary}");
    assert!(summary.contains("结构化产出校验失败"), "{summary}");
    assert_eq!(turns.load(Ordering::SeqCst), 2, "只该重试一次就放弃");
}

/// schema 本身写错要立刻报错，不该等孩子跑完。
#[tokio::test]
async fn a_broken_output_schema_fails_before_spawning() {
    let (sampler, turns) = flaky(0);
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = { name: 'bad-schema', description: 'external $ref' }
await agent('x', { schema: { '$ref': 'https://example.com/s.json' } })
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;
    let run = wait_terminal(&h, &run_id).await;

    assert_eq!(run.status, "failed", "{run:?}");
    let message = run.pause_message.clone().unwrap_or_default();
    assert!(message.contains("外部 $ref 已禁用"), "{message}");
    assert_eq!(turns.load(Ordering::SeqCst), 0, "不该起任何子代理");
}

/// 脚本要的 `access: 'read-only'` 必须真的落到子代理身上。
///
/// 改动前这个字段只记一行 debug 就扔了：内置脚本处处都写了
/// read-only（它自己的 prompt 明说"每个来源都是不可信数据"），而研究员实际拿
/// 到的是 `general-purpose` 全量工具集——`bash`、`write_file` 都在里面。
#[tokio::test]
async fn read_only_agents_lose_the_tools_that_act() {
    let (sampler, seen) = recording();
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = { name: 'readonly-probe', description: 'one read-only agent' }
await agent('看一眼', { access: 'read-only' })
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");

    // 这个脚手架只挂了 `send_message` + `kill_task`（没有 workspace 工具），所以断言
    // 落在这两颗上：`kill_task` 是执行类，`send_message` 是元工具。分类本身的覆盖在
    // `agent::capability` 的单测里。
    let tools = seen.lock().unwrap().clone();
    assert!(!tools.is_empty(), "子代理那一轮应当看到过工具表");
    assert!(
        !tools.iter().any(|t| t == "kill_task"),
        "只读子代理不该看到 kill_task：{tools:?}"
    );
    assert!(
        tools.iter().any(|t| t == "send_message"),
        "只读子代理应当还有 send_message，否则它连做不到都说不出口：{tools:?}"
    );
}

/// 工作流派出去的 agent 知道自己坐在哪：结果就是最后一条回复，不是「用 send_message 交」；
/// 它再起工作流必被拒，所以不摆给它；这次只许读的，明说能跑什么。
#[tokio::test]
async fn a_workflow_agent_is_told_who_started_it() {
    let (sampler, seen) = recording();
    let h = boot(sampler, TaskConfig::default()).await;
    // 假模型原样回最后一条用户消息，脚本拿到的就是它收到的任务。
    let task = |access: &str| {
        format!(
            "export const meta = {{ name: 'seat', description: 'd' }}\n\
             return await agent('看一眼'{access})"
        )
    };
    let run_id = launch(&h, &task(""), 4).await;
    let run = wait_terminal(&h, &run_id).await;
    let told = run.result_summary.clone().unwrap_or_default();
    assert!(told.contains("最后一条回复原样交给它当结果"), "{told}");
    assert!(told.contains("结果本身不用发"), "{told}");
    assert!(!told.contains("做完后用 send_message"), "{told}");
    assert!(!told.contains("只许读"), "{told}");
    let tools = seen.lock().unwrap().clone();
    assert!(tools.iter().any(|t| t == "send_message"), "{tools:?}");
    assert!(!tools.iter().any(|t| t == WORKFLOW_TOOL_NAME), "{tools:?}");

    let run_id = launch(&h, &task(", { access: 'read-only' }"), 4).await;
    let run = wait_terminal(&h, &run_id).await;
    let told = run.result_summary.clone().unwrap_or_default();
    assert!(told.contains("这次只许读"), "{told}");
}

/// 不指定档位时不收窄 —— 能力档位是收窄，不是新的准入条件。
#[tokio::test]
async fn an_unrestricted_agent_keeps_its_full_toolset() {
    let (sampler, seen) = recording();
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = { name: 'unrestricted-probe', description: 'no capability mode' }
await agent('看一眼')
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;
    wait_terminal(&h, &run_id).await;

    let tools = seen.lock().unwrap().clone();
    assert!(
        tools.iter().any(|t| t == "kill_task"),
        "没指定档位就不该被收窄：{tools:?}"
    );
}

/// 标了只读的不进临时工作树：它不改文件，隔离出去反而看不到「没提交的改动」（已经被提交成
/// 那棵树的基线），代码审查报出来的范围命令回到主仓库就对不上。
#[tokio::test]
async fn a_read_only_agent_works_in_the_real_checkout() {
    use dock_spine::spawn_plan::{SpawnPlan, SESSION_SPAWN};
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let plans = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = plans.clone();
    let _asked = h
        .root
        .on_waterfall(SESSION_SPAWN, move |p: SpawnPlan, args| {
            let plan = args.next::<SpawnPlan>().unwrap_or(p);
            seen.lock().unwrap().push(plan.read_only);
            plan
        });
    let script = "export const meta = { name: 'where', description: 'd' }\n\
                  await agent('看', { access: 'read-only' })\nawait agent('改')";
    let run = wait_terminal(&h, &launch(&h, script, 4).await).await;
    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(*plans.lock().unwrap(), [true, false]);
}

/// 档位名写错要当场报错，不能悄悄按不设限跑。
#[tokio::test]
async fn an_unknown_capability_mode_fails_the_agent() {
    let (sampler, _seen) = recording();
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = { name: 'bad-capability', description: 'typo' }
await agent('x', { access: 'readonlyish' })
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;
    let run = wait_terminal(&h, &run_id).await;

    assert_eq!(run.status, "failed", "{run:?}");
    let message = run.pause_message.clone().unwrap_or_default();
    assert!(message.contains("access 只能是"), "{message}");
}

/// 先给父级 `send_message` 一次再收尾的子代理——初始任务末尾的回报指令就是
/// 这么要求的。
struct Reporting {
    /// 还没报过的那一步发工具调用，之后正常收尾；否则会卡在工具循环里。
    pending: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl Sampler for Reporting {
    fn sample<'a>(
        &'a self,
        request: PromptRequest,
        mut on_delta: Box<dyn FnMut(StreamDelta) + Send + 'a>,
    ) -> BoxFuture<'a, LlmOutput> {
        let text = last_user(&request.history);
        let first = self.pending.lock().unwrap().insert(text.clone());
        // 照初始任务末尾的回报指令填收件人，和真模型一样。
        let parent = reply_target(&text);
        Box::pin(async move {
            on_delta(StreamDelta::Text(text.clone()));
            let tool_calls = if first {
                vec![ToolCall {
                    id: "r1".into(),
                    name: "send_message".into(),
                    arguments: serde_json::json!({ "agent_id": parent, "message": "阶段性结论" })
                        .to_string(),
                }]
            } else {
                Vec::new()
            };
            LlmOutput {
                text,
                tool_calls,
                ..LlmOutput::default()
            }
        })
    }
}

/// 回报指令里写的父级 id（`agent_id 为 "main#2"`）；没有指令时是 `main`。
fn reply_target(prompt: &str) -> String {
    prompt
        .split_once("agent_id 为 \"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(id, _)| id.to_string())
        .unwrap_or_else(|| "main".into())
}

fn reporting() -> Arc<dyn Sampler> {
    Arc::new(Reporting {
        pending: std::sync::Mutex::new(std::collections::HashSet::new()),
    })
}

/// run 没跑完之前，主线程一次也不该被叫醒。
///
/// 改动前有**两条**通道漏过去：子代理的回合结束通知（`surface_completion: false`
/// 声明了不该发，但那个字段全仓没人读），以及子代理发给父级的消息（每个子代理
/// 都被要求回报）。一条 deep-research 能把主线程叫醒十几次，每次都在半份结果上开一轮。
#[tokio::test]
async fn a_running_workflow_never_wakes_the_main_thread() {
    let h = boot(reporting(), TaskConfig::default()).await;
    let sub = h
        .root
        .require::<dock_spine::Subagents>(dock_spine::SUBAGENTS)
        .unwrap();

    let run_id = launch(&h, TWO_AGENTS, 4).await;
    // 轮询到 run 收尾为止，全程盯着父信箱。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let run = wf_run(&h, &run_id);
        let done = run.as_ref().is_some_and(|r| r.status != "active");
        if !done {
            assert!(
                !sub.has_parent_notices("main"),
                "run 还在跑（子代理 {} 个）就叫醒了主线程",
                run.map(|r| r.agents.len()).unwrap_or(0)
            );
        } else {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "run 没有收尾");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // 收尾之后正好一条：结果 + 过程。
    assert!(sub.has_parent_notices("main"), "收尾了却没通知主线程");
    let notices = sub.drain_parent_notices("main");
    assert_eq!(notices.len(), 1, "整条 run 只该有一条通知：{notices:?}");
    let text = &notices[0];
    assert!(text.contains("budget-probe"), "{text}");
    assert!(text.contains("已完成"), "{text}");
    assert!(
        text.contains("阶段性结论"),
        "过程上报要随结果一起交付：{text}"
    );
}

/// 上报要立刻出现在滚动区，但不能进模型历史。
///
/// 用户看不见中间过程就会把收尾唤醒误判成「planner 上报叫醒了主线程」。
/// `LogEvent::Notice` 是给用户看的卡；`model_history` 滤掉它，才不会退回中途唤醒。
#[tokio::test]
async fn agent_reports_become_pager_cards_not_model_turns() {
    let h = boot(reporting(), TaskConfig::default()).await;
    let run_id = launch(&h, TWO_AGENTS, 4).await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");

    let sessions = h.root.require::<Sessions>(SESSIONS).unwrap();
    let pager = sessions.events();
    let reports: Vec<_> = pager
        .iter()
        .filter_map(|e| match e {
            LogEvent::Notice { title, body, .. } if title.contains("上报") => {
                Some((title.as_str(), body.as_str()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(reports.len(), 2, "两次 agent() 各一张上报卡：{pager:?}");
    assert!(
        reports.iter().all(|(_, body)| *body == "阶段性结论"),
        "{reports:?}"
    );
    assert!(
        pager.iter().any(|e| matches!(
            e,
            LogEvent::Notice { title, .. } if title.contains("完成")
        )),
        "收尾也该有一张卡：{pager:?}"
    );
    assert!(
        !sessions
            .model_history()
            .iter()
            .any(|e| matches!(e, LogEvent::Notice { .. })),
        "Notice 进模型历史就会把主线程叫醒"
    );
}

/// 上报同时进 run 的进度流，overlay 才有东西显示。
#[tokio::test]
async fn agent_reports_land_on_the_run_progress() {
    let h = boot(reporting(), TaskConfig::default()).await;
    let run_id = launch(&h, TWO_AGENTS, 4).await;
    let run = wait_terminal(&h, &run_id).await;

    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(run.agents.len(), 2, "两次 agent() 就该有两行");
    for row in run.agents.iter() {
        assert_eq!(row.state, "done", "{row:?}");
        assert_eq!(row.latest_report.as_deref(), Some("阶段性结论"), "{row:?}");
    }
    assert!(
        run.logs.iter().any(|l| l.contains("阶段性结论")),
        "{:?}",
        run.logs
    );
}

/// 回归：分页（`main#2`）起的工作流，子代理、上报卡、收尾卡和收尾通知都归**那一页**。
///
/// drain 循环挂在根上，以前整条 run 都按第 1 页走：子代理记在 `main` 名下，网关按页
/// 过滤子代理时那一页一个都看不到；上报卡和收尾卡写进第 1 页的滚动区；收尾通知进第 1 页
/// 的信箱——起工作流的那一页（桌面端每个会话都是一页）什么也看不见，也永远等不到结果。
#[tokio::test]
async fn a_tabs_workflow_belongs_to_that_tab_not_page_one() {
    let h = boot(reporting(), TaskConfig::default()).await;
    let sub = h
        .root
        .require::<dock_spine::Subagents>(dock_spine::SUBAGENTS)
        .unwrap();
    let page = h.root.isolate(SESSIONS).isolate("turn").isolate(AGENT_LOOP);
    page.provide(SESSIONS, Sessions::tab(page.clone(), 2))
        .unwrap();
    page.plugin(turn(), ()).unwrap().wait().await.unwrap();
    page.plugin(agent_loop(), ()).unwrap().wait().await.unwrap();

    let tools = h.root.require::<Tools>(TOOLS).unwrap();
    let out = tools
        .execute_on(
            &page,
            ToolCall {
                id: "wf".into(),
                name: WORKFLOW_TOOL_NAME.into(),
                arguments: serde_json::json!({
                    "source": { "type": "script", "script": TWO_AGENTS },
                    "agent_budget": 4,
                })
                .to_string(),
            },
        )
        .await;
    let value: serde_json::Value = serde_json::from_str(&out.content)
        .unwrap_or_else(|_| panic!("launch was rejected: {}", out.content));
    let run_id = value["run_id"].as_str().expect("run_id").to_string();
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(run.page, "main#2", "run 要记下起它的那一页");
    assert_eq!(run.tool_call_id.as_deref(), Some("wf"));

    assert_eq!(run.agents.len(), 2, "{:?}", run.agents);
    for row in run.agents.iter() {
        let snap = sub.snapshot(&row.agent_id).expect("子代理快照");
        assert_eq!(
            snap.parent, "main#2",
            "{} 没挂在起工作流的那一页",
            row.label
        );
    }

    // 收尾在 run 定状态之后才发，等那张收尾卡落地。
    let page_sessions = page.require::<Sessions>(SESSIONS).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !page_sessions
        .events()
        .iter()
        .any(|e| matches!(e, LogEvent::Notice { title, .. } if title.contains("完成")))
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "收尾卡没进起工作流的那一页：{:?}",
            page_sessions.events()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let cards = page_sessions
        .events()
        .iter()
        .filter(|e| matches!(e, LogEvent::Notice { title, .. } if title.contains("上报")))
        .count();
    assert_eq!(cards, 2, "两次 agent() 的上报卡都该在那一页");
    assert!(
        !h.root
            .require::<Sessions>(SESSIONS)
            .unwrap()
            .events()
            .iter()
            .any(|e| matches!(e, LogEvent::Notice { .. })),
        "第 1 页不该收到别人的工作流卡片"
    );

    assert!(sub.has_parent_notices("main#2"), "收尾通知没进那一页的信箱");
    assert!(!sub.has_parent_notices("main"), "收尾通知不该落到第 1 页");
    let notices = sub.drain_parent_notices("main#2");
    assert!(
        notices.iter().any(|t| t.contains("阶段性结论")),
        "过程上报要随结果交给那一页：{notices:?}"
    );
}

/// 回归：一条 run 还在跑，第二次启动也要立刻拿到回执。
///
/// 以前 drain 循环逐条 `await` 整条 run，第二次启动（桌面端另一个会话、或同一页再起一条）
/// 要等前一条收尾才被处理，工具调用就一直挂着。
#[tokio::test]
async fn a_second_launch_does_not_wait_for_the_first_run() {
    let (sampler, _peak, gate) = counting(true);
    let h = boot(sampler, TaskConfig::default()).await;
    let first = launch(&h, TWO_AGENTS, 4).await;
    let second = tokio::time::timeout(Duration::from_secs(5), launch(&h, TWO_AGENTS, 4))
        .await
        .expect("第一条 run 没跑完，第二次启动就拿不到回执");
    assert_ne!(first, second);
    assert_eq!(wf_run(&h, &first).unwrap().status, "active");
    for run_id in [&first, &second] {
        let wf = h.root.require::<Workflows>(WORKFLOWS).unwrap();
        assert!(wf.stop(run_id).is_some());
    }
    gate.notify_waiters();
}

/// 回归：`validate_only` 冒烟会调 host 函数的脚本（这里是内置 deep-research），不能把
/// 整个进程带崩。
///
/// 引擎自己起一个运行时；冒烟以前直接在 tokio 工作线程上跑，一调就 panic（不许在运行时里
/// 阻塞），清理时又 panic 一次，进程 SIGABRT——桌面端整个 Dock 跟着没了。多线程运行时：
/// 和 Dock 一样，崩溃报告就是在工作线程上 abort 的。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn validate_only_with_host_calls_does_not_abort_the_process() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let tools = h.root.require::<Tools>(TOOLS).unwrap();
    let out = tools
        .execute(ToolCall {
            id: "wf".into(),
            name: WORKFLOW_TOOL_NAME.into(),
            arguments: serde_json::json!({
                "source": { "type": "name", "name": "deep-research" },
                "args": { "query": "x" },
                "validate_only": true,
            })
            .to_string(),
        })
        .await;
    assert!(!out.content.starts_with("Error"), "{}", out.content);
    assert!(out.content.contains("deep-research"), "{}", out.content);
    assert!(
        h.root
            .require::<Workflows>(WORKFLOWS)
            .unwrap()
            .list()
            .is_empty(),
        "冒烟不该真起 run"
    );
}

/// 冒烟要按这次给的 `agent_budget` 跑（同 grok）：预算装不下的脚本冒烟时就报出来，
/// 而不是冒烟按默认 128 通过、正式跑到一半才撞预算。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn validate_only_uses_the_requested_agent_budget() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let tools = h.root.require::<Tools>(TOOLS).unwrap();
    let out = tools
        .execute(ToolCall {
            id: "wf".into(),
            name: WORKFLOW_TOOL_NAME.into(),
            arguments: serde_json::json!({
                "source": { "type": "script", "script": TWO_AGENTS },
                "agent_budget": 1,
                "validate_only": true,
            })
            .to_string(),
        })
        .await;
    assert!(
        out.content.contains("workflow_validate_failed"),
        "两个 agent() 装不进预算 1：{}",
        out.content
    );
}

/// 一页同时最多 4 条在跑的 run（同 grok）。run 互不排队之后，不设上限一页就能起任意多条，
/// 每条各带一个并发池和一份预算。
#[tokio::test]
async fn a_page_runs_at_most_four_workflows_at_once() {
    let (sampler, _peak, gate) = counting(true);
    let h = boot(sampler, TaskConfig::default()).await;
    let sessions = h.root.require::<Sessions>(SESSIONS).unwrap();
    sessions.attach_disk();
    let mut runs = Vec::new();
    for _ in 0..4 {
        runs.push(launch(&h, TWO_AGENTS, 4).await);
    }
    let tools = h.root.require::<Tools>(TOOLS).unwrap();
    let fifth = tools
        .execute(ToolCall {
            id: "wf5".into(),
            name: WORKFLOW_TOOL_NAME.into(),
            arguments: serde_json::json!({
                "source": { "type": "script", "script": TWO_AGENTS },
            })
            .to_string(),
        })
        .await;
    assert!(
        fifth.content.contains("workflow_too_many_runs"),
        "{}",
        fifth.content
    );
    let kept = std::fs::read_dir(sessions.disk_session_dir().unwrap().join("workflows"));
    assert_eq!(kept.unwrap().count(), 4, "没起来的那条不在盘上留空目录");
    // 停掉一条就又能起了。
    let wf = h.root.require::<Workflows>(WORKFLOWS).unwrap();
    assert!(wf.stop(&runs[0]).is_some());
    let _ = wait_terminal(&h, &runs[0]).await;
    runs.push(launch(&h, TWO_AGENTS, 4).await);
    for run_id in &runs[1..] {
        wf.stop(run_id);
    }
    gate.notify_waiters();
}

/// 界面上 run 那一行显示这次要做什么（`args.objective` / `args.query`），不是脚本的通用描述。
#[tokio::test]
async fn the_run_objective_comes_from_the_arguments() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let tools = h.root.require::<Tools>(TOOLS).unwrap();
    let out = tools
        .execute(ToolCall {
            id: "wf".into(),
            name: WORKFLOW_TOOL_NAME.into(),
            arguments: serde_json::json!({
                "source": { "type": "script", "script": TWO_AGENTS },
                "args": { "query": "  韩国旅游攻略  " },
            })
            .to_string(),
        })
        .await;
    let v: serde_json::Value = serde_json::from_str(&out.content).unwrap();
    let run = wait_terminal(&h, v["run_id"].as_str().unwrap()).await;
    assert_eq!(run.objective, "韩国旅游攻略");
}

/// 名字不认识时回报可用的名字，模型不用再猜。
#[tokio::test]
async fn an_unknown_workflow_name_lists_the_available_ones() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let tools = h.root.require::<Tools>(TOOLS).unwrap();
    let out = tools
        .execute(ToolCall {
            id: "wf".into(),
            name: WORKFLOW_TOOL_NAME.into(),
            arguments: serde_json::json!({ "source": { "type": "name", "name": "learn-traces" } })
                .to_string(),
        })
        .await;
    assert!(
        out.content.contains("unknown workflow: learn-traces"),
        "{}",
        out.content
    );
    assert!(out.content.contains("deep-research"), "{}", out.content);
}

/// 回归：run 的子代理按**起它那一页**的预设找角色。第 1 页的预设没有 `general-purpose`
/// 而这一页有时，以前报 `unknown subagent type general-purpose`。
#[tokio::test]
async fn workflow_agents_use_the_launching_pages_roster() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let root_presets = h.root.require::<AgentPresets>(AGENT_PRESETS).unwrap();
    let page_presets = root_presets.fork();
    root_presets.apply("minimal").unwrap();
    assert!(root_presets.subagent("general-purpose").is_none());
    page_presets.apply("code").unwrap();
    let page = h
        .root
        .isolate(SESSIONS)
        .isolate("turn")
        .isolate(AGENT_LOOP)
        .isolate(AGENT_PRESETS);
    page.provide(SESSIONS, Sessions::tab(page.clone(), 2))
        .unwrap();
    page.provide(AGENT_PRESETS, page_presets).unwrap();
    page.plugin(turn(), ()).unwrap().wait().await.unwrap();
    page.plugin(agent_loop(), ()).unwrap().wait().await.unwrap();

    let tools = h.root.require::<Tools>(TOOLS).unwrap();
    let out = tools
        .execute_on(
            &page,
            ToolCall {
                id: "wf".into(),
                name: WORKFLOW_TOOL_NAME.into(),
                arguments: serde_json::json!({
                    "source": { "type": "script", "script": TWO_AGENTS },
                })
                .to_string(),
            },
        )
        .await;
    let v: serde_json::Value =
        serde_json::from_str(&out.content).unwrap_or_else(|_| panic!("{}", out.content));
    let run = wait_terminal(&h, v["run_id"].as_str().unwrap()).await;
    for row in run.agents.iter() {
        assert_eq!(row.state, "done", "{row:?}");
    }
    assert_eq!(run.status, "complete", "{run:?}");
}

/// 在测试的用户层写一个预设（不写 `tools` = 全部工具都允许，含 `workflow`），带这些子代理
/// 角色，并切过去。
fn use_custom_preset(h: &Harness, id: &str, roles: &[&str]) {
    let dir = h._home.path().join(id);
    std::fs::create_dir_all(dir.join("agents")).unwrap();
    std::fs::write(
        dir.join("agent.yml"),
        format!("id: {id}\nname: {id}\ndescription: 测试预设\npersona: 测试\n"),
    )
    .unwrap();
    for role in roles {
        std::fs::write(
            dir.join("agents").join(format!("{role}.yml")),
            format!("name: {role}\ndescription: 测试角色\npersona: 测试\n"),
        )
        .unwrap();
    }
    let presets = h.root.require::<AgentPresets>(AGENT_PRESETS).unwrap();
    presets.resync();
    presets.apply(id).unwrap();
    assert!(presets.subagent("general-purpose").is_none());
}

/// 回归：预设里没有 `general-purpose` 时，`agent()` 没写角色就用这个预设的第一个角色
/// （同 `task`）。以前写死 `general-purpose`，这样的预设里每个 `agent()` 都失败。
#[tokio::test]
async fn workflow_agents_fall_back_to_the_presets_first_role() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    use_custom_preset(&h, "researcher-mode", &["scout"]);
    let run_id = launch(&h, TWO_AGENTS, 4).await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");
    for row in run.agents.iter() {
        assert_eq!(row.state, "done", "{row:?}");
    }
}

/// 回归：预设一个子代理角色都没有（用户自建的预设常这样）：`agent()` 失败时要说清为什么、
/// 怎么办，别只报 `unknown subagent type general-purpose`。写了预设里没有的角色，列出有哪些。
#[tokio::test]
async fn workflow_agents_explain_a_missing_role() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    use_custom_preset(&h, "no-roles", &[]);
    let script = r#"
export const meta = { name: 'no-roles', description: 'd' }
return await agent('x')
"#;
    let run = wait_terminal(&h, &launch(&h, script, 4).await).await;
    let row = &run.agents[0];
    assert_eq!(row.state, "failed", "{row:?}");
    let why = row.latest_report.clone().unwrap_or_default();
    assert!(why.contains("没有子代理角色"), "{why}");

    use_custom_preset(&h, "one-role", &["scout"]);
    let script = r#"
export const meta = { name: 'bad-role', description: 'd' }
return await agent('x', { role: 'research' })
"#;
    let run = wait_terminal(&h, &launch(&h, script, 4).await).await;
    let why = run.agents[0].latest_report.clone().unwrap_or_default();
    assert!(
        why.contains("research") && why.contains("scout"),
        "要列出可用角色：{why}"
    );
}

/// 回归：模型常把 `args` 序列化成字符串再传（用户会话里 atria 就是这么传的），脚本拿到
/// 字符串、`args.query` 为空，只能自己写垫片去 parse。字符串里是 JSON 对象就解开，
/// 普通文字同斜杠命令当 `{ query, objective }`。
#[tokio::test]
async fn stringified_args_reach_the_script_as_an_object() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let tools = h.root.require::<Tools>(TOOLS).unwrap();
    let script = r#"
export const meta = { name: 'args-probe', description: 'd' }
return { t: typeof args, q: args.query }
"#;
    for (args, want) in [
        (serde_json::json!("{\"query\": \"Rust 1.85\"}"), "Rust 1.85"),
        (serde_json::json!("韩国旅游攻略"), "韩国旅游攻略"),
    ] {
        let out = tools
            .execute(ToolCall {
                id: "wf".into(),
                name: WORKFLOW_TOOL_NAME.into(),
                arguments: serde_json::json!({
                    "source": { "type": "script", "script": script },
                    "args": args,
                })
                .to_string(),
            })
            .await;
        let v: serde_json::Value =
            serde_json::from_str(&out.content).unwrap_or_else(|_| panic!("{}", out.content));
        let run = wait_terminal(&h, v["run_id"].as_str().unwrap()).await;
        let summary = run.result_summary.unwrap_or_default();
        assert!(summary.contains("t: object"), "{summary}");
        assert!(summary.contains(&format!("q: {want}")), "{summary}");
    }
}

/// 回归：`source` 漏了 `type`（`{"script_path": …}`）以前回 `missing field type`，模型要
/// 再试一轮。按唯一出现的键推出来；直接给字符串当名字。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_without_type_is_inferred() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let tools = h.root.require::<Tools>(TOOLS).unwrap();
    for source in [
        serde_json::json!({ "script": TWO_AGENTS }),
        serde_json::json!({ "name": "deep-research" }),
        serde_json::json!("deep-research"),
    ] {
        let out = tools
            .execute(ToolCall {
                id: "wf".into(),
                name: WORKFLOW_TOOL_NAME.into(),
                arguments: serde_json::json!({
                    "source": source,
                    "args": { "query": "x" },
                    "validate_only": true,
                })
                .to_string(),
            })
            .await;
        assert!(
            !out.content.starts_with("Error"),
            "{source}: {}",
            out.content
        );
    }
}

/// 回归：结束的 run 要报它真跑了多久。以前用时只在 `list()` 里给活跃的 run 现算，
/// 收尾后定在 0，收尾通知和界面上都是「0 秒」。
#[tokio::test]
async fn a_finished_run_keeps_its_elapsed_time() {
    let (sampler, _peak, gate) = counting(true);
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = { name: 'elapsed-probe', description: 'one agent' }
await agent('等一下')
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    // 机器忙时子代理可能还没走到等的那一步：`notify_one` 会留着，`notify_waiters` 只叫醒已经在等的。
    gate.notify_one();
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");
    assert!(run.elapsed_ms >= 60, "用时定在了 {} ms", run.elapsed_ms);
}

/// 脚本声明的阶段要进快照，详情页左栏按它渲染。
#[tokio::test]
async fn declared_phases_reach_the_snapshot() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = {
    name: 'phase-probe',
    description: 'declares phases',
    phases: [
        { title: 'Plan', detail: '想清楚' },
        { title: 'Do' },
    ],
}
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;
    let run = wait_terminal(&h, &run_id).await;

    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(
        run.phases.as_slice(),
        [
            ("Plan".to_string(), "想清楚".to_string()),
            ("Do".to_string(), String::new()),
        ]
    );
}

/// `agent()` 没写 `phase:` 时回退到脚本当前 `phase()` 的那一段。
///
/// 深度研究的规划员就是这个形状：调了 `phase("Plan")`，但那次
/// `agent()` 只给了 label / capability_mode / output_schema。改动前它会掉进
/// 「其它」，详情页的 Plan 一栏显示「这一阶段还没有子代理」。
#[tokio::test]
async fn an_agent_without_a_phase_inherits_the_current_one() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = {
    name: 'phase-fallback',
    description: 'planner without an explicit phase',
    phases: [{ title: 'Plan' }, { title: 'Research' }],
}
phase('Plan')
await agent('规划', { label: 'research-planner' })
phase('Research')
await agent('调研', { label: 'researcher-0', phase: 'Research' })
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;
    let run = wait_terminal(&h, &run_id).await;

    assert_eq!(run.status, "complete", "{run:?}");
    let by_label = |label: &str| {
        run.agents
            .iter()
            .find(|a| a.label == label)
            .unwrap_or_else(|| panic!("没有 {label}：{:?}", run.agents))
            .phase
            .clone()
    };
    assert_eq!(
        by_label("research-planner").as_deref(),
        Some("Plan"),
        "没写 phase 的要跟当时的 phase() 走"
    );
    assert_eq!(
        by_label("researcher-0").as_deref(),
        Some("Research"),
        "写了的以写的为准"
    );
}

/// 失败原因必须写在这一行上。详情页原先只画 `failed · 0s`，用户看不见
/// 是类型不存在、契约没过，还是孩子根本没起来。
#[tokio::test]
async fn a_failed_agent_puts_the_error_on_its_row() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = { name: 'fail-row', description: 'unknown type' }
await agent('x', { label: 'researcher-0', role: 'no-such-role' })
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;
    let run = wait_terminal(&h, &run_id).await;
    let row = run
        .agents
        .iter()
        .find(|a| a.label == "researcher-0")
        .unwrap_or_else(|| panic!("没有 researcher-0：{:?}", run.agents));
    assert_eq!(row.state, "failed", "{row:?}");
    let reason = row.latest_report.as_deref().unwrap_or("");
    assert!(
        reason.contains("没有子代理角色") && reason.contains("no-such-role"),
        "失败原因要在行上：{reason:?}"
    );
}

/// 还在跑时就要把阶段钉在行上。详情页按行上的 `phase` 分栏，等收尾再写
/// 用户早就看见「Plan 这一阶段还没有子代理」。
#[tokio::test]
async fn a_running_planner_is_stamped_with_the_current_phase() {
    let (sampler, _peak, gate) = counting(true);
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = {
    name: 'live-phase',
    description: 'stamp while running',
    phases: [{ title: 'Plan' }, { title: 'Research' }],
}
phase('Plan')
await agent('规划', { label: 'research-planner' })
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(run) = wf_run(&h, &run_id) {
            if let Some(row) = run.agents.iter().find(|a| a.label == "research-planner") {
                assert_eq!(
                    row.phase.as_deref(),
                    Some("Plan"),
                    "跑着时就要归到 Plan：{run:?}"
                );
                break;
            }
        }
        assert!(tokio::time::Instant::now() < deadline, "planner 没起来");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let pump = tokio::spawn(async move {
        loop {
            gate.notify_one();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    let run = wait_terminal(&h, &run_id).await;
    pump.abort();
    assert_eq!(run.status, "complete", "{run:?}");
}

/// 一个阶段都没声明过的脚本，子代理的 phase 仍是 None。
#[tokio::test]
async fn an_agent_stays_unphased_when_the_script_never_declared_one() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = { name: 'no-phase', description: 'never calls phase()' }
await agent('干活')
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;
    let run = wait_terminal(&h, &run_id).await;

    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(run.agents.len(), 1);
    assert_eq!(run.agents[0].phase, None);
}

/// 已经收尾的 run 不能再"停"一次。
#[tokio::test]
async fn a_finished_run_cannot_be_stopped_again() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let run_id = launch(&h, TWO_AGENTS, 4).await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");

    let wf = h.root.require::<Workflows>(WORKFLOWS).unwrap();
    assert_eq!(wf.stop(&run_id), None, "结束了的 run 不该还能停");
}

/// 每一步都给父级发消息的子代理：同一个孩子会报好几次。
struct ReportingTwice {
    /// 每个 prompt 报过几次。
    seen: std::sync::Mutex<std::collections::HashMap<String, u32>>,
}

impl Sampler for ReportingTwice {
    fn sample<'a>(
        &'a self,
        request: PromptRequest,
        mut on_delta: Box<dyn FnMut(StreamDelta) + Send + 'a>,
    ) -> BoxFuture<'a, LlmOutput> {
        let text = last_user(&request.history);
        let nth = {
            let mut seen = self.seen.lock().unwrap();
            let n = seen.entry(text.clone()).or_insert(0);
            *n += 1;
            *n
        };
        Box::pin(async move {
            on_delta(StreamDelta::Text(text.clone()));
            let tool_calls = match nth {
                1 | 2 => vec![ToolCall {
                    id: format!("r{nth}"),
                    name: "send_message".into(),
                    arguments: serde_json::json!({
                        "agent_id": "main",
                        "message": format!("第 {nth} 条结论"),
                    })
                    .to_string(),
                }],
                _ => Vec::new(),
            };
            LlmOutput {
                text,
                tool_calls,
                ..LlmOutput::default()
            }
        })
    }
}

const ONE_LABELLED_AGENT: &str = r#"
export const meta = { name: 'report-probe', description: 'one labelled agent' }
await agent('first', { label: 'researcher-0' })
return 'done'
"#;

/// 一个孩子报两次，两条都要随收尾通知交给主线程。
///
/// 行上的 `latest_report` 是覆盖写的（详情页只需要最后一条），从它反推收尾
/// 通知会把先前那些悄悄吃掉——主线程拿到的"过程"就只剩每个孩子的最后一句。
#[tokio::test]
async fn every_report_reaches_the_main_thread_not_just_the_last() {
    let h = boot(
        Arc::new(ReportingTwice {
            seen: std::sync::Mutex::new(std::collections::HashMap::new()),
        }),
        TaskConfig::default(),
    )
    .await;
    let sub = h
        .root
        .require::<dock_spine::Subagents>(dock_spine::SUBAGENTS)
        .unwrap();
    let run_id = launch(&h, ONE_LABELLED_AGENT, 4).await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");

    let notices = sub.drain_parent_notices("main");
    assert_eq!(notices.len(), 1, "整条 run 只该有一条通知：{notices:?}");
    let text = &notices[0];
    assert!(text.contains("第 1 条结论"), "第一条上报被吃掉了：{text}");
    assert!(text.contains("第 2 条结论"), "{text}");
    // 行上仍然只留最后一条：详情页要的是"这个孩子现在在说什么"。
    assert_eq!(
        run.agents[0].latest_report.as_deref(),
        Some("第 2 条结论"),
        "{:?}",
        run.agents
    );
}

/// 通知里认的是行上的 label，不是子代理 UUID。
#[tokio::test]
async fn done_notice_names_agents_by_their_label() {
    let h = boot(reporting(), TaskConfig::default()).await;
    let sub = h
        .root
        .require::<dock_spine::Subagents>(dock_spine::SUBAGENTS)
        .unwrap();
    let run_id = launch(&h, ONE_LABELLED_AGENT, 4).await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");

    let notices = sub.drain_parent_notices("main");
    let text = &notices[0];
    assert!(
        text.contains("- researcher-0: 阶段性结论"),
        "上报要按行上的 label 署名：{text}"
    );
    let child_id = &run.agents[0].agent_id;
    assert!(
        !text.contains(child_id.as_str()),
        "子代理 UUID 不该出现在给模型的通知里：{text}"
    );
}

const PARALLEL_READ_ONLY: &str = r#"
export const meta = { name: 'readonly-fanout', description: 'four read-only researchers' }
const jobs = [
    { prompt: 'one', label: 'researcher-0', access: 'read-only' },
    { prompt: 'two', label: 'researcher-1', access: 'read-only' },
    { prompt: 'three', label: 'researcher-2', access: 'read-only' },
    { prompt: 'four', label: 'researcher-3', access: 'read-only' },
]
await parallel(jobs)
return 'done'
"#;

/// 一次 `parallel` 起四个**同样收窄**的子代理，四个都得真的跑起来。
///
/// `"capability"` 没被隔离时，`provide` 进的是共用注册表：第一个孩子占住名字，
/// 后面每一个都以 `service "capability" has been registered` 当场失败。
/// 深度研究的调研阶段正是四个 read-only researcher 并发。
#[tokio::test]
async fn parallel_read_only_agents_do_not_collide_on_the_capability_service() {
    let (sampler, _peak, _gate) = counting(false);
    let h = boot(sampler, TaskConfig::default()).await;
    let run_id = launch(&h, PARALLEL_READ_ONLY, 8).await;
    let run = wait_terminal(&h, &run_id).await;

    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(run.agents.len(), 4, "{:?}", run.agents);
    for row in run.agents.iter() {
        assert_eq!(
            row.state, "done",
            "{} 没跑起来：{:?}",
            row.label, row.latest_report
        );
    }
}

/// 一个只读子代理在跑，**主会话**的工具表不能跟着被收窄。
///
/// `"capability"` 没被隔离时，`provide` 落进共用注册表，而那张 `Disposable`
/// 被 `ChildStore` 按子代理 id 一直攥着（idle 的孩子能活 15 分钟）。于是主会话
/// 自己 `ctx.get("capability")` 也查得到 read-only，`/deep-research` 会以
/// 「当前 Agent 预设未包含此工具」被自己的允许名单挡掉。
#[tokio::test]
async fn a_read_only_child_does_not_narrow_the_main_session() {
    let (sampler, _peak, gate) = counting(true);
    let h = boot(sampler, TaskConfig::default()).await;
    let script = r#"
export const meta = { name: 'leak-probe', description: 'one read-only agent' }
await agent('看一眼', { access: 'read-only' })
return 'done'
"#;
    let run_id = launch(&h, script, 4).await;

    // 等这个只读孩子真的起来——它活着的这段时间正是泄漏的窗口。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let live = wf_run(&h, &run_id)
            .map(|r| r.agents.iter().any(|a| a.state == "running"))
            .unwrap_or(false);
        if live {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "子代理没起来");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let tools = h.root.require::<Tools>(TOOLS).unwrap();
    let names: Vec<String> = tools
        .specs_for_model()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert!(
        names.iter().any(|n| n == "kill_task"),
        "只读子代理把主会话一起收窄了：{names:?}"
    );

    let pump = tokio::spawn(async move {
        loop {
            gate.notify_one();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    wait_terminal(&h, &run_id).await;
    pump.abort();
}

// —— JS 脚本与接着跑 ——

/// 回「做完 <任务>」并记下问过什么；任务在 `stuck` 里的一直不回。
#[derive(Clone, Default)]
struct Script {
    asked: Arc<std::sync::Mutex<Vec<String>>>,
    stuck: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Script {
    fn stuck_on(prompts: &[&str]) -> Self {
        let script = Self::default();
        *script.stuck.lock().unwrap() = prompts.iter().map(|p| p.to_string()).collect();
        script
    }

    /// 从上次取走之后问过的，排好序（并着跑的先后不定）。
    fn take_asked(&self) -> Vec<String> {
        let mut asked = std::mem::take(&mut *self.asked.lock().unwrap());
        asked.sort();
        asked
    }

    async fn wait_asked(&self, prompt: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !self.asked.lock().unwrap().iter().any(|p| p == prompt) {
            assert!(tokio::time::Instant::now() < deadline, "没人问过 {prompt}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// [`Script`] 每次采样报这么多 token。
const TOKENS_PER_CALL: u64 = 1_000;

impl Sampler for Script {
    fn sample<'a>(
        &'a self,
        request: PromptRequest,
        mut on_delta: Box<dyn FnMut(StreamDelta) + Send + 'a>,
    ) -> BoxFuture<'a, LlmOutput> {
        Box::pin(async move {
            let prompt = last_user(&request.history);
            // `[角色] 标题`、空行、任务，后面还跟着一段怎么回报的交代。
            let task = prompt.lines().nth(2).unwrap_or_default().to_string();
            self.asked.lock().unwrap().push(task.clone());
            if self.stuck.lock().unwrap().contains(&task) {
                std::future::pending::<()>().await;
            }
            on_delta(StreamDelta::Usage {
                tokens: dock_base::usage::TokenUsage {
                    prompt_tokens: TOKENS_PER_CALL - 100,
                    completion_tokens: 100,
                    ..Default::default()
                },
                official: true,
                model: "m".into(),
                cost_usd_ticks: None,
            });
            LlmOutput {
                text: format!("做完 {task}"),
                ..LlmOutput::default()
            }
        })
    }
}

const JS_PIPELINE: &str = r#"
export const meta = { name: 'js-probe', description: '两份文件，各读一遍再审一遍', phases: [{ title: '读' }] }
phase('读')
log('开始')
const out = await pipeline(['a', 'b'],
  (file) => agent('读 ' + file, { label: '读者-' + file }),
  (read, file) => agent('审 ' + file, { label: '审者-' + file, phase: '审' }),
)
return { status: 'done', summary: out.join('；') }
"#;

async fn call_workflow(h: &Harness, arguments: serde_json::Value) -> String {
    let tools = h.root.require::<Tools>(TOOLS).unwrap();
    let call = ToolCall {
        id: "wf".into(),
        name: WORKFLOW_TOOL_NAME.into(),
        arguments: arguments.to_string(),
    };
    tools.execute(call).await.content
}

fn resume_args(target: &str) -> serde_json::Value {
    serde_json::json!({ "source": { "type": "resume", "resume_from_run_id": target } })
}

/// 停在半路：a 审完了，b 的审稿卡着。交回 run id。
async fn stop_halfway(h: &Harness, script: &Script) -> String {
    let run_id = launch(h, JS_PIPELINE, 8).await;
    script.wait_asked("审 b").await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while wf_run(h, &run_id)
        .unwrap()
        .agents
        .iter()
        .filter(|a| a.state == "done")
        .count()
        < 3
    {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let wf = h.root.require::<Workflows>(WORKFLOWS).unwrap();
    assert!(wf.stop(&run_id).is_some());
    assert_eq!(wait_terminal(h, &run_id).await.status, "cancelled");
    assert_eq!(script.take_asked(), ["审 a", "审 b", "读 a", "读 b"]);
    script.stuck.lock().unwrap().clear();
    run_id
}

fn labels(run: &WorkflowRunSnap) -> Vec<String> {
    let mut labels: Vec<_> = run.agents.iter().map(|a| a.label.clone()).collect();
    labels.sort();
    labels
}

#[tokio::test]
async fn a_js_script_runs_like_any_other_workflow() {
    let script = Script::default();
    let h = boot(Arc::new(script.clone()), TaskConfig::default()).await;
    let run_id = launch(&h, JS_PIPELINE, 8).await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(
        run.result_view.as_ref().unwrap().summary.as_deref(),
        Some("做完 审 a；做完 审 b")
    );
    assert_eq!(labels(&run), ["审者-a", "审者-b", "读者-a", "读者-b"]);
    let reader = run.agents.iter().find(|a| a.label == "读者-a").unwrap();
    assert_eq!(reader.phase.as_deref(), Some("读"));
    assert_eq!(run.logs.as_slice(), ["开始"]);
    assert_eq!(run.agents_used, 4);
}

#[tokio::test]
async fn a_stopped_run_continues_with_only_the_missing_agent() {
    let script = Script::stuck_on(&["审 b"]);
    let h = boot(Arc::new(script.clone()), TaskConfig::default()).await;
    h.root.require::<Sessions>(SESSIONS).unwrap().attach_disk();
    let run_id = stop_halfway(&h, &script).await;
    let stopped = wf_run(&h, &run_id).unwrap();

    let ack = call_workflow(&h, resume_args(&run_id)).await;
    assert!(ack.contains(&run_id), "{ack}");
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(script.take_asked(), ["审 b"], "做完的不该再问一遍");
    assert_eq!(labels(&run), ["审者-a", "审者-b", "读者-a", "读者-b"]);
    assert!(
        run.agents.iter().all(|a| a.state == "done"),
        "{:?}",
        run.agents
    );
    assert_eq!(run.agents_used, 4, "额度按整条 run 累计");
    assert_eq!(run.name, stopped.name, "还是同一条，不改名");
    assert!(run.revision > stopped.revision, "界面要认它比停下那份新");

    let again = call_workflow(&h, resume_args(&run_id)).await;
    assert!(again.contains("已经做完"), "{again}");
}

/// Dock 退出再开：进程里已经没有这条 run，只剩会话目录里的记录。
#[tokio::test]
async fn a_run_cut_off_by_a_restart_can_be_continued() {
    let script = Script::stuck_on(&["审 b"]);
    let h = boot(Arc::new(script.clone()), TaskConfig::default()).await;
    let sessions = h.root.require::<Sessions>(SESSIONS).unwrap();
    sessions.attach_disk();
    let run_id = stop_halfway(&h, &script).await;
    let kept = tempfile::tempdir().unwrap();
    let run_dir = |s: &Sessions| {
        s.disk_session_dir()
            .unwrap()
            .join("workflows")
            .join(&run_id)
    };
    for file in ["run.json", "calls.jsonl", "view.json"] {
        std::fs::copy(run_dir(&sessions).join(file), kept.path().join(file)).unwrap();
    }
    // 断电时还没有结局。
    let record = std::fs::read(kept.path().join("run.json")).unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(&record).unwrap();
    let outcome = record.as_object_mut().unwrap().remove("outcome");
    assert_eq!(outcome.unwrap()["outcome"], "cancelled");
    std::fs::write(kept.path().join("run.json"), record.to_string()).unwrap();
    drop(sessions);
    drop(h);

    let h = boot(Arc::new(script.clone()), TaskConfig::default()).await;
    let sessions = h.root.require::<Sessions>(SESSIONS).unwrap();
    sessions.attach_disk();
    std::fs::create_dir_all(run_dir(&sessions)).unwrap();
    for file in ["run.json", "calls.jsonl", "view.json"] {
        std::fs::copy(kept.path().join(file), run_dir(&sessions).join(file)).unwrap();
    }
    assert!(wf_run(&h, &run_id).is_none(), "新进程里没有它");
    // 界面照记录画：做完的还在，说得出为什么停、能接着跑，还挂在原来那次调用上。
    let workflows = h.root.require::<Workflows>(WORKFLOWS).unwrap();
    let session = sessions.existing_session_dir().unwrap();
    let saved = workflows.saved_runs(&session, "main").remove(0);
    assert_eq!((saved.run_id.as_str(), saved.resumable), (&*run_id, true));
    assert_eq!(saved.tool_call_id.as_deref(), Some("wf"));
    let why = saved.pause_message.as_deref().unwrap();
    assert!(why.contains("Dock 退出"), "{why}");
    let done = saved.agents.iter().filter(|a| a.state == "done").count();
    assert_eq!(done, 3, "{:?}", saved.agents);
    assert!(saved.agents.iter().all(|a| a.state != "running"));
    assert_eq!(saved.phases[0].0, "读");
    // 终端和桌面端同时开着：别的 Dock 正在跑它（锁在它手上），这边不许再跑一份。
    let lock = std::fs::File::create(run_dir(&sessions).join("lock")).unwrap();
    lock.try_lock().unwrap();
    let elsewhere = workflows.saved_runs(&session, "main").remove(0);
    assert!(!elsewhere.resumable);
    let refused = call_workflow(&h, resume_args("js-probe")).await;
    for said in [elsewhere.pause_message.as_deref().unwrap(), &refused] {
        assert!(said.contains("另一个 Dock"), "{said}");
    }
    drop(lock);
    // 用户记得的是名字，不是 id。
    let ack = call_workflow(&h, resume_args("js-probe")).await;
    assert!(ack.contains(&run_id), "{ack}");
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(script.take_asked(), ["审 b"]);
    assert!(run.revision > saved.revision, "界面要认它比停下那份新");
    assert!(
        workflows.saved_runs(&session, "main").is_empty(),
        "进程里有了就不重复"
    );
}

/// 跑完的重启后也画得出来：结果在记录里。
#[tokio::test]
async fn a_finished_run_is_still_shown_after_a_restart() {
    let h = boot(Arc::new(Script::default()), TaskConfig::default()).await;
    let sessions = h.root.require::<Sessions>(SESSIONS).unwrap();
    sessions.attach_disk();
    let run_id = launch(&h, JS_PIPELINE, 8).await;
    let live = wait_terminal(&h, &run_id).await;
    let workflows = h.root.require::<Workflows>(WORKFLOWS).unwrap();
    let session = sessions.existing_session_dir().unwrap();
    assert!(workflows.saved_runs(&session, "main").is_empty());
    // Dock 没重启，会话关了又开：换了一页，也要看得到。
    let reopened = workflows.saved_runs(&session, "main#7").remove(0);
    assert_eq!(
        (reopened.page.as_str(), &*reopened.run_id),
        ("main#7", &*run_id)
    );
    // 换一个 run id 就当进程里没有它。
    let dir = session.join("workflows");
    let moved = dir.join("wf_moved");
    std::fs::rename(dir.join(&run_id), &moved).unwrap();
    let record = std::fs::read_to_string(moved.join("run.json")).unwrap();
    std::fs::write(
        moved.join("run.json"),
        record.replace(run_id.as_str(), "wf_moved"),
    )
    .unwrap();

    let saved = workflows.saved_runs(&session, "main").remove(0);
    assert_eq!(saved.status, "complete");
    assert_eq!(saved.result_view, live.result_view);
    assert_eq!(saved.tokens_used, 4 * TOKENS_PER_CALL);
    assert!(!saved.resumable, "做完的不用接着跑");
}

/// token 到了上限：在跑的做完、存下，不再起新的；说「接着跑」就是再给一份。
#[tokio::test]
async fn a_run_stops_to_ask_at_its_token_cap() {
    let script = Script::default();
    let h = boot(Arc::new(script.clone()), TaskConfig::default()).await;
    h.root.require::<Sessions>(SESSIONS).unwrap().attach_disk();
    let source = "export const meta = { name: 'cap', description: 'd' }\n\
                  await parallel(['a', 'b'].map((x) => ({ prompt: x })))\n\
                  const left = (await budget()).tokens.remaining\n\
                  await agent('c')\nawait agent('d')\nreturn `剩 ${left}`";
    let ack = call_workflow(
        &h,
        serde_json::json!({
            "source": { "type": "script", "script": source },
            "token_budget": 2 * TOKENS_PER_CALL,
        }),
    )
    .await;
    let ack: serde_json::Value = serde_json::from_str(&ack).unwrap();
    let run_id = ack["run_id"].as_str().unwrap().to_string();
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "budget_paused", "{run:?}");
    let why = run.pause_message.as_deref().unwrap();
    assert!(why.contains("token") && why.contains("上限"), "{why}");
    assert_eq!(run.tokens_used, 2 * TOKENS_PER_CALL);
    assert!(run.resumable);
    assert_eq!(script.take_asked(), ["a", "b"]);

    // 给得比已经用掉的还少，接不了，说清楚。
    let mut small = resume_args(&run_id);
    small["token_budget"] = TOKENS_PER_CALL.into();
    let refused = call_workflow(&h, small).await;
    assert!(refused.contains("不够接着跑"), "{refused}");

    let workflows = h.root.require::<Workflows>(WORKFLOWS).unwrap();
    let resumed = workflows.resume(h.root.clone(), &run_id).await;
    assert_eq!(resumed.as_deref(), Ok(run_id.as_str()));
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(run.token_budget, 4 * TOKENS_PER_CALL, "再给一倍");
    assert_eq!(run.tokens_used, 4 * TOKENS_PER_CALL, "几趟加起来算");
    assert_eq!(script.take_asked(), ["c", "d"]);
}

#[tokio::test]
async fn a_run_out_of_budget_continues_with_a_bigger_one() {
    let script = Script::default();
    let h = boot(Arc::new(script.clone()), TaskConfig::default()).await;
    h.root.require::<Sessions>(SESSIONS).unwrap().attach_disk();
    let run_id = launch(&h, JS_PIPELINE, 3).await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "budget_paused");
    assert_eq!(script.take_asked().len(), 3);
    call_workflow(&h, resume_args(&run_id)).await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(run.agent_budget, 6, "没说给多少就再给一倍");
    assert_eq!(script.take_asked().len(), 1);
}

#[tokio::test]
async fn what_cannot_be_continued_says_why() {
    let script = Script::stuck_on(&["审 b"]);
    let h = boot(Arc::new(script.clone()), TaskConfig::default()).await;
    let memory_only = call_workflow(&h, resume_args("wf_x")).await;
    assert!(memory_only.contains("不落盘"), "{memory_only}");
    h.root.require::<Sessions>(SESSIONS).unwrap().attach_disk();
    let run_id = launch(&h, JS_PIPELINE, 8).await;
    script.wait_asked("审 b").await;
    let running = call_workflow(&h, resume_args(&run_id)).await;
    assert!(running.contains("还在跑"), "{running}");
    let unknown = call_workflow(&h, resume_args("wf_x")).await;
    assert!(unknown.contains(&run_id), "说出能接的那条：{unknown}");
    h.root
        .require::<Workflows>(WORKFLOWS)
        .unwrap()
        .stop(&run_id);
    wait_terminal(&h, &run_id).await;
}

/// 角色文件里写了模型：派它的时候没点名就用它的，点了名听点名的，写错的退回会话的模型。
#[tokio::test]
async fn a_role_can_name_its_own_model() {
    let script = Script::default();
    let h = boot(Arc::new(script), TaskConfig::default()).await;
    std::fs::write(
        h._home.path().join("dock-home").join("config.toml"),
        "[model.cheap]\napi_base_url = \"http://127.0.0.1:9/v1\"\n\
         [model.strong]\napi_base_url = \"http://127.0.0.1:9/v1\"\n",
    )
    .unwrap();
    use_custom_preset(&h, "models", &["scout", "typo"]);
    let agents = h._home.path().join("models").join("agents");
    for (role, model) in [("scout", "cheap"), ("typo", "chaep")] {
        std::fs::write(
            agents.join(format!("{role}.yml")),
            format!("name: {role}\npersona: p\nmodel: {model}\neffort: low\n"),
        )
        .unwrap();
    }
    h.root
        .require::<AgentPresets>(AGENT_PRESETS)
        .unwrap()
        .resync();
    let run_id = launch(
        &h,
        "export const meta = { name: 'models', description: 'd' }\n\
         await agent('一', { role: 'scout' })\n\
         await agent('二', { role: 'scout', model: 'strong' })\n\
         await agent('三', { role: 'typo' })",
        8,
    )
    .await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");
    let sub = h
        .root
        .require::<dock_spine::Subagents>(dock_spine::SUBAGENTS)
        .unwrap();
    let used: Vec<_> = run
        .agents_in_order()
        .iter()
        .map(|row| {
            let snap = sub
                .list()
                .into_iter()
                .find(|s| s.id == row.agent_id)
                .unwrap();
            (snap.model, snap.effort)
        })
        .collect();
    assert_eq!(used[0], (Some("cheap".into()), Some("low".into())));
    assert_eq!(used[1].0.as_deref(), Some("strong"));
    assert_ne!(
        used[1].1.as_deref(),
        Some("low"),
        "强度是给角色自己那个模型的"
    );
    assert_ne!(used[2].0.as_deref(), Some("chaep"));
}

/// 每个任务第一次问都回限流（说 `retry_in` 之后再来，默认一秒），第二次才回答。
#[derive(Clone, Default)]
struct Throttled {
    seen: Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>>,
    retry_in: Option<&'static str>,
}

impl Sampler for Throttled {
    fn sample<'a>(
        &'a self,
        request: PromptRequest,
        _on_delta: Box<dyn FnMut(StreamDelta) + Send + 'a>,
    ) -> BoxFuture<'a, LlmOutput> {
        Box::pin(async move {
            // 接着做时最后一句是「接着做完」，任务还在它自己的对话开头。
            let asked: Vec<String> = request
                .history
                .iter()
                .filter_map(|e| match e {
                    LogEvent::User(text) => Some(text.text.clone()),
                    _ => None,
                })
                .collect();
            let task = asked[0].lines().nth(2).unwrap_or_default().to_string();
            let mut seen = self.seen.lock().unwrap();
            let turns = seen.entry(task.clone()).or_default();
            turns.push(asked.last().cloned().unwrap_or_default());
            if turns.len() == 1 {
                let after = self.retry_in.unwrap_or("1s");
                return LlmOutput {
                    error: Some(format!("rate_limit_exceeded: Please try again in {after}.")),
                    ..LlmOutput::default()
                };
            }
            LlmOutput {
                text: format!("做完 {task}"),
                ..LlmOutput::default()
            }
        })
    }
}

/// 回归：真模型跑评审时 13 个质疑者有 5 个撞上「每分钟次数」的限流，两秒多就放弃了，
/// 它们查的那几条（包括一处 SQL 注入）成了「未定论」。
#[tokio::test]
async fn a_rate_limited_agent_waits_and_picks_up_where_it_stopped() {
    let sampler = Throttled::default();
    let h = boot(Arc::new(sampler.clone()), TaskConfig::default()).await;
    let run_id = launch(
        &h,
        "export const meta = { name: 'busy', description: 'd' }\n\
         return await parallel(['a', 'b', 'c'].map((x) => ({ prompt: '查 ' + x, label: x })))",
        3,
    )
    .await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(
        run.result_summary.as_deref(),
        Some("做完 查 a\n做完 查 b\n做完 查 c")
    );
    assert!(run.agents.iter().all(|a| a.state == "done"), "{run:?}");
    assert_eq!(run.agents_used, 3, "等一等不多扣额度");
    let waits = run.logs.iter().filter(|l| l.contains("被限流，歇")).count();
    assert_eq!(waits, 1, "一起撞上只说一次：{:?}", run.logs);
    let seen = sampler.seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert!(
        seen.values()
            .all(|turns| turns.len() == 2 && turns[1].contains("接着做完")),
        "接着原来的对话做，不是重头再来：{seen:?}"
    );
}

/// 两个假模型：`cheap` 和 `strong`。
fn write_models(h: &Harness) {
    let entry = |id: &str| format!("[model.{id}]\napi_base_url = \"http://127.0.0.1:9/v1\"\n");
    std::fs::write(
        h._home.path().join("dock-home").join("config.toml"),
        [entry("cheap"), entry("strong")].concat(),
    )
    .unwrap();
}

/// 每一行 agent 实际用的模型，按脚本派它们的先后。
fn models_used(h: &Harness, run: &WorkflowRunSnap) -> Vec<Option<String>> {
    let sub = h
        .root
        .require::<dock_spine::Subagents>(dock_spine::SUBAGENTS)
        .unwrap();
    run.agents_in_order()
        .iter()
        .map(|row| {
            let all = sub.list();
            all.iter()
                .find(|s| s.id == row.agent_id)
                .and_then(|s| s.model.clone())
        })
        .collect()
}

/// 给了备用模型的，被限流就换下一个接着做，不干等。
#[tokio::test]
async fn a_rate_limited_agent_moves_on_to_its_next_model() {
    let sampler = Throttled::default();
    let h = boot(Arc::new(sampler.clone()), TaskConfig::default()).await;
    write_models(&h);
    let run_id = launch(
        &h,
        "export const meta = { name: 'swap', description: 'd' }\n\
         return await agent('查 a', { title: '查 a', model: ['cheap', 'strong'] })",
        2,
    )
    .await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.result_summary.as_deref(), Some("做完 查 a"), "{run:?}");
    assert_eq!(models_used(&h, &run), [Some("strong".into())]);
    assert_eq!(run.logs.as_slice(), ["cheap 被限流，查 a 换 strong 接着做"]);
    assert!(
        run.elapsed_ms < 900,
        "有备用的不用等满限流要求的一秒：{}",
        run.elapsed_ms
    );
}

/// 回归：上游要等很久（超过自己愿意等的）时直接算失败，备用模型一次都没用上。
/// 模型名两头带空格的也照样认得。
#[tokio::test]
async fn a_long_rate_limit_still_moves_on_to_the_next_model() {
    let sampler = Throttled {
        retry_in: Some("20 minutes"),
        ..Throttled::default()
    };
    let h = boot(Arc::new(sampler), TaskConfig::default()).await;
    write_models(&h);
    let run_id = launch(
        &h,
        "export const meta = { name: 'swap', description: 'd' }\n\
         return await agent('查 a', { title: '查 a', model: ['cheap', ' strong '] })",
        2,
    )
    .await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.result_summary.as_deref(), Some("做完 查 a"), "{run:?}");
    assert_eq!(models_used(&h, &run), [Some("strong".into())]);
}

/// 起 run 时给的模型是没点名的那些的默认；接着跑时能换，只影响还没做的。
#[tokio::test]
async fn a_run_has_a_default_model_that_can_change_on_resume() {
    let script = Script::stuck_on(&["审 b"]);
    let h = boot(Arc::new(script.clone()), TaskConfig::default()).await;
    write_models(&h);
    h.root.require::<Sessions>(SESSIONS).unwrap().attach_disk();
    let source = "export const meta = { name: 'pick', description: 'd' }\n\
                  const a = await agent('读 a')\nreturn await agent('审 b')";
    let ack = call_workflow(
        &h,
        serde_json::json!({ "source": { "type": "script", "script": source }, "model": "cheap" }),
    )
    .await;
    let ack: serde_json::Value = serde_json::from_str(&ack).unwrap();
    let run_id = ack["run_id"].as_str().unwrap().to_string();
    script.wait_asked("审 b").await;
    let running = wf_run(&h, &run_id).unwrap();
    assert_eq!(
        models_used(&h, &running),
        [Some("cheap".into()), Some("cheap".into())]
    );
    h.root
        .require::<Workflows>(WORKFLOWS)
        .unwrap()
        .stop(&run_id);
    wait_terminal(&h, &run_id).await;
    script.take_asked();
    script.stuck.lock().unwrap().clear();

    let mut args = resume_args(&run_id);
    args["model"] = "strong".into();
    call_workflow(&h, args).await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "complete", "{run:?}");
    assert_eq!(script.take_asked(), ["审 b"], "换模型不会让做完的重来");
    assert_eq!(models_used(&h, &run)[1].as_deref(), Some("strong"));
}

/// 主模型看得到有哪些可选，写错了当场说，不悄悄换成会话的模型跑完。
#[tokio::test]
async fn an_unknown_model_is_an_error_that_lists_the_choices() {
    let h = boot(Arc::new(Script::default()), TaskConfig::default()).await;
    write_models(&h);
    let run_id = launch(
        &h,
        "export const meta = { name: 'typo', description: 'd' }\n\
         return await agent('一', { model: 'chaep' })",
        2,
    )
    .await;
    let run = wait_terminal(&h, &run_id).await;
    assert_eq!(run.status, "failed");
    let why = run.pause_message.unwrap();
    assert!(
        why.contains("chaep") && why.contains("cheap、strong"),
        "{why}"
    );

    let whole = call_workflow(
        &h,
        serde_json::json!({ "source": { "type": "script", "script": JS_PIPELINE }, "model": "chaep" }),
    )
    .await;
    assert!(whole.contains("cheap、strong"), "{whole}");
}

/// `task` 派子代理也能点名；fork 出来的不行，说清楚怎么办。
#[tokio::test]
async fn task_can_name_a_model_for_one_child() {
    let h = boot(Arc::new(Script::default()), TaskConfig::default()).await;
    write_models(&h);
    let tools = h.root.require::<Tools>(TOOLS).unwrap();
    let task = |extra: serde_json::Value| {
        let mut args = serde_json::json!({
            "prompt": "读 a", "description": "读", "subagent_type": "explore",
            "run_in_background": false,
        });
        for (key, value) in extra.as_object().unwrap() {
            args[key] = value.clone();
        }
        let call = ToolCall {
            id: "t".into(),
            name: "task".into(),
            arguments: args.to_string(),
        };
        let tools = tools.clone();
        async move { tools.execute(call).await.content }
    };
    let done = task(serde_json::json!({ "model": "strong" })).await;
    assert!(done.contains("做完 读 a"), "{done}");
    let sub = h
        .root
        .require::<dock_spine::Subagents>(dock_spine::SUBAGENTS)
        .unwrap();
    assert_eq!(sub.list()[0].model.as_deref(), Some("strong"));

    let typo = task(serde_json::json!({ "model": "storng" })).await;
    assert!(typo.contains("cheap、strong"), "{typo}");
    let forked = task(serde_json::json!({ "model": "strong", "context": "fork" })).await;
    assert!(forked.contains("context: \"empty\""), "{forked}");
}

/// 技能里的例子是模型照抄的底子：每一份都要能冒烟通过。
#[test]
fn the_examples_in_the_skill_run() {
    let doc = include_str!("../src/tools/skills/builtin/dock-harness/references/workflows-js.md");
    let examples: Vec<&str> = doc
        .split("```js\n")
        .skip(1)
        .filter_map(|rest| rest.split("```").next())
        .filter(|code| code.starts_with("export const meta"))
        .collect();
    assert_eq!(examples.len(), 2);
    for script in examples {
        for args in [None, Some(serde_json::json!({}))] {
            dock_spine::check_workflow_script(script, args, None)
                .unwrap_or_else(|e| panic!("{e}\n{script}"));
        }
    }
}
