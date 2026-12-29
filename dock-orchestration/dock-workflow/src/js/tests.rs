use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::host::{AgentOpts, AgentResult, HostError, WorkflowHostRequest as Req};
use crate::{History, MetaError, WorkflowOutcome, WorkflowRunParams, extract_meta, run_workflow};

const HEAD: &str = "export const meta = { name: 'demo', description: 'd' }\n";

type Reply = oneshot::Sender<Result<AgentResult, HostError>>;

/// 宿主这一侧看到的。
#[derive(Default)]
struct Seen {
    asked: Vec<String>,
    replayed: Vec<String>,
    logs: Vec<String>,
}

fn ok(output: Json) -> Result<AgentResult, HostError> {
    Ok(AgentResult {
        agent_id: "child".into(),
        success: true,
        output,
        cancelled: false,
        tokens_used: 7,
        duration_ms: 3,
    })
}

fn broken(reason: &str) -> Result<AgentResult, HostError> {
    Ok(AgentResult {
        success: false,
        output: reason.into(),
        ..ok(Json::Null).unwrap()
    })
}

struct Setup {
    args: Json,
    history: Option<std::path::PathBuf>,
    budget: u64,
    cancel: CancellationToken,
    max_ops: u64,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            args: json!({}),
            history: None,
            budget: 100,
            cancel: CancellationToken::new(),
            max_ops: WorkflowRunParams::DEFAULT_MAX_OPS,
        }
    }
}

/// 跑一份脚本；`answer` 决定每个 agent 怎么回（可以攒着晚点回）。
fn run_with(
    setup: Setup,
    body: &str,
    mut answer: impl FnMut(AgentOpts, Reply) + Send + 'static,
) -> (WorkflowOutcome, Seen) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let host = {
        let seen = seen.clone();
        let mut used = 0;
        std::thread::spawn(move || {
            while let Some(req) = rx.blocking_recv() {
                let mut seen = seen.lock().unwrap();
                match req {
                    Req::ReserveAgentCalls { count, reply } => {
                        let _ = reply.send(if used + count > setup.budget {
                            Err(HostError::AgentCallQuotaExceeded {
                                requested: count,
                                maximum: setup.budget,
                            })
                        } else {
                            used += count;
                            Ok(())
                        });
                    }
                    Req::SpawnAgent { opts, reply } => {
                        seen.asked.push(opts.prompt.clone());
                        drop(seen);
                        answer(opts, reply);
                    }
                    Req::AgentReplayed { opts, .. } => seen.replayed.push(opts.prompt),
                    Req::Log { message, .. } => seen.logs.push(message),
                    Req::WriteScratchFile { name, reply, .. } => {
                        let _ = reply.send(Ok(format!("/scratch/{name}")));
                    }
                    Req::Phase { .. } => {}
                    other => panic!("unexpected {}", other.kind()),
                }
            }
        })
    };
    let script = format!("{HEAD}{body}");
    let history = match setup.history {
        Some(path) => History::load(&script, path).unwrap(),
        None => History::fresh(&script, None),
    };
    let outcome = run_workflow(WorkflowRunParams {
        script,
        args: setup.args,
        history,
        host_tx: tx,
        cancel: setup.cancel,
        max_ops: setup.max_ops,
    });
    host.join().unwrap();
    let seen = std::mem::take(&mut *seen.lock().unwrap());
    (outcome, seen)
}

/// 每个 agent 都回「做完 <任务>」。
fn run(body: &str) -> (WorkflowOutcome, Seen) {
    run_with(Setup::default(), body, |opts, reply| {
        let _ = reply.send(ok(format!("做完 {}", opts.prompt).into()));
    })
}

fn result(outcome: WorkflowOutcome) -> Json {
    match outcome {
        WorkflowOutcome::Completed { result } => result,
        other => panic!("expected Completed, got {other:?}"),
    }
}

fn error(outcome: WorkflowOutcome) -> String {
    match outcome {
        WorkflowOutcome::Failed { error } => error,
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn agent_returns_text_and_the_script_returns_the_result() {
    let (outcome, seen) = run("const a = await agent('一')\nreturn { a, n: args.n ?? 0 }");
    assert_eq!(result(outcome), json!({ "a": "做完 一", "n": 0 }));
    assert_eq!(seen.asked, ["一"]);
}

#[test]
fn a_script_that_returns_nothing_completes_with_null() {
    assert_eq!(result(run("log('hi')").0), Json::Null);
}

#[test]
fn options_reach_the_host_under_their_engine_names() {
    let got = Arc::new(Mutex::new(None));
    let slot = got.clone();
    let (outcome, _) = run_with(
        Setup::default(),
        "return await agent('审', { role: 'explore', model: 'm', effort: 'low', access: 'read-only', \
         label: 'L', title: 'T', phase: 'P', maxOutputTokens: 9, schema: { type: 'object' } })",
        move |opts, reply| {
            *slot.lock().unwrap() = Some(opts);
            let _ = reply.send(ok(json!({ "files": ["a.rs"] })));
        },
    );
    assert_eq!(
        result(outcome),
        json!({ "files": ["a.rs"] }),
        "有 schema 就是对象"
    );
    let opts = got.lock().unwrap().take().unwrap();
    assert_eq!(opts.agent_type.as_deref(), Some("explore"));
    assert_eq!(opts.model.as_deref(), Some("m"));
    assert_eq!(opts.effort.as_deref(), Some("low"));
    assert_eq!(opts.capability_mode.as_deref(), Some("read-only"));
    assert_eq!(opts.label.as_deref(), Some("L"));
    assert_eq!(opts.title.as_deref(), Some("T"));
    assert_eq!(opts.phase.as_deref(), Some("P"));
    assert_eq!(opts.max_output_tokens, Some(9));
    assert_eq!(opts.output_schema, Some(json!({ "type": "object" })));
}

#[test]
fn a_list_of_models_is_the_first_one_plus_spares() {
    let got = Arc::new(Mutex::new(Vec::new()));
    let slot = got.clone();
    let (outcome, _) = run_with(
        Setup::default(),
        "await agent('a', { model: ['x', 'y', 'z'] })\nawait agent('b', { model: 'x' })\n\
         await agent('c', { model: [] })",
        move |opts, reply| {
            slot.lock()
                .unwrap()
                .push((opts.model, opts.fallback_models));
            let _ = reply.send(ok("好".into()));
        },
    );
    assert!(error(outcome).contains("至少要有一个"));
    let spares = |list: &[&str]| list.iter().map(|m| m.to_string()).collect::<Vec<_>>();
    assert_eq!(
        *got.lock().unwrap(),
        [
            (Some("x".into()), spares(&["y", "z"])),
            (Some("x".into()), spares(&[]))
        ]
    );
}

#[test]
fn without_a_schema_a_json_looking_answer_is_still_text() {
    let (outcome, _) = run_with(
        Setup::default(),
        "return typeof await agent('数一数')",
        |_, reply| {
            let _ = reply.send(ok(json!(3)));
        },
    );
    assert_eq!(result(outcome), json!("string"));
}

#[test]
fn an_unknown_option_is_an_error_not_a_silent_drop() {
    let error = error(run("await agent('x', { schemaa: {} })").0);
    assert!(
        error.contains("不认得选项 schemaa") && error.contains("、schema"),
        "{error}"
    );
    assert!(error.contains("第 2 行"), "{error}");
}

/// 三个都发到宿主了才回第一个：只要有一个在等另一个，这里就会卡死。
#[test]
fn parallel_agents_are_all_in_flight_at_once() {
    let mut held = Vec::new();
    let (outcome, _) = run_with(
        Setup::default(),
        "return await parallel([{ prompt: 'a' }, () => agent('b'), agent('c')])",
        move |opts, reply| {
            held.push((opts.prompt, reply));
            if held.len() == 3 {
                // 倒着回：结果仍按任务的先后排。
                for (prompt, reply) in held.drain(..).rev() {
                    let _ = reply.send(ok(prompt.into()));
                }
            }
        },
    );
    assert_eq!(result(outcome), json!(["a", "b", "c"]));
}

/// 第一项的第一步一直不回，第二项照样走到第二步。
#[test]
fn pipeline_items_do_not_wait_for_each_other() {
    let mut slow = None;
    let (outcome, seen) = run_with(
        Setup::default(),
        "return await pipeline(['x', 'y'], (it) => agent('读 ' + it), (prev, it, i) => agent(`审 ${it} ${i} ${prev}`))",
        move |opts, reply| {
            if opts.prompt == "读 x" {
                slow = Some(reply);
                return;
            }
            let _ = reply.send(ok(format!("<{}>", opts.prompt).into()));
            if opts.prompt.starts_with("审 y") {
                let _ = slow.take().unwrap().send(ok("<读 x>".into()));
            }
        },
    );
    assert_eq!(
        result(outcome),
        json!(["<审 x 0 <读 x>>", "<审 y 1 <读 y>>"])
    );
    assert_eq!(seen.asked[2], "审 y 1 <读 y>");
}

#[test]
fn a_failed_agent_throws_an_error_the_script_can_catch() {
    let (outcome, _) = run_with(
        Setup::default(),
        "try { await agent('x', { label: '调研员' }) } catch (e) {\n\
         return [e instanceof AgentError, e.label, e.reason, e.message] }",
        |_, reply| {
            let _ = reply.send(broken("额度不够"));
        },
    );
    assert_eq!(
        result(outcome),
        json!([true, "调研员", "额度不够", "调研员 没做成：额度不够"])
    );
}

#[test]
fn an_uncaught_agent_failure_ends_the_run_with_the_reason() {
    let (outcome, _) = run_with(Setup::default(), "\nawait agent('x')", |_, reply| {
        let _ = reply.send(Err(HostError::Failed("没有角色 y".into())));
    });
    assert_eq!(
        error(outcome),
        "AgentError: agent 没做成：没有角色 y（第 3 行）"
    );
}

#[test]
fn a_failed_item_becomes_null_and_leaves_a_log_line() {
    let (outcome, seen) = run_with(
        Setup::default(),
        "return await parallel([{ prompt: 'a' }, { prompt: 'b', label: '乙' }])",
        |opts, reply| {
            let _ = reply.send(match opts.prompt.as_str() {
                "b" => broken("超时"),
                _ => ok("好".into()),
            });
        },
    );
    assert_eq!(result(outcome), json!(["好", null]));
    assert_eq!(seen.logs, ["parallel 第 2 项：乙 没做成：超时"]);
}

/// 脚本自己写错不能也变成 null：那样整条流程「成功」，结果却全是空的。
#[test]
fn a_bug_in_the_script_is_not_swallowed_by_parallel() {
    let error =
        error(run("await parallel([\n  () => agent('a').then((r) => r.files.map(String)),\n])").0);
    assert!(error.starts_with("TypeError"), "{error}");
    assert!(error.contains("第 3 行"), "{error}");
}

#[test]
fn forgetting_await_is_reported() {
    let mut held = Vec::new();
    let (outcome, _) = run_with(
        Setup::default(),
        "agent('a'); await agent('b'); return 'done'",
        move |opts, reply| {
            if opts.prompt == "a" {
                held.push(reply);
            } else {
                let _ = reply.send(ok("b".into()));
            }
        },
    );
    let error = error(outcome);
    assert!(
        error.contains("还有 1 个 agent") && error.contains("await"),
        "{error}"
    );
}

/// 额度用完时在跑的先跑完、存下，再收场；脚本 catch 不到，也不会接着起新的。
#[test]
fn running_out_of_budget_lets_running_agents_finish_and_be_saved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("calls.jsonl");
    let script = "try { return await parallel(['a', 'b', 'c'].map((prompt) => ({ prompt }))) }\n\
                  catch { return 'caught' }";
    let answer = |opts: AgentOpts, reply: Reply| {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            let _ = reply.send(ok(opts.prompt.into()));
        });
    };
    let (outcome, seen) = run_with(
        Setup {
            history: Some(path.clone()),
            budget: 2,
            ..Setup::default()
        },
        script,
        answer,
    );
    assert!(
        matches!(&outcome, WorkflowOutcome::BudgetExceeded { message } if message.contains("上限 2")),
        "{outcome:?}"
    );
    assert_eq!(seen.asked, ["a", "b"]);

    let (outcome, seen) = run_with(
        Setup {
            history: Some(path),
            ..Setup::default()
        },
        script,
        answer,
    );
    assert_eq!(result(outcome), json!(["a", "b", "c"]));
    assert_eq!(seen.asked, ["c"], "加了额度只补没跑的");
    assert_eq!(seen.replayed, ["a", "b"]);
}

#[test]
fn cancelling_stops_a_run_that_is_waiting_for_an_agent() {
    let setup = Setup::default();
    let cancel = setup.cancel.clone();
    let mut held = Vec::new();
    let (outcome, _) = run_with(setup, "await agent('a')", move |_, reply| {
        held.push(reply);
        cancel.cancel();
    });
    assert!(matches!(outcome, WorkflowOutcome::Cancelled), "{outcome:?}");
}

#[test]
fn cancelling_stops_a_script_that_never_yields() {
    let setup = Setup::default();
    let cancel = setup.cancel.clone();
    let started = Instant::now();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        cancel.cancel();
    });
    let (outcome, _) = run_with(setup, "while (true) {}", |_, _| {});
    assert!(matches!(outcome, WorkflowOutcome::Cancelled), "{outcome:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn an_endless_loop_runs_out_of_steps() {
    for body in ["while (true) {}", "await agent('a')\nwhile (true) {}"] {
        let (outcome, _) = run_with(
            Setup {
                max_ops: 1_000_000,
                ..Setup::default()
            },
            body,
            |_, reply| {
                let _ = reply.send(ok("a".into()));
            },
        );
        assert!(error(outcome).contains("算得太久"), "{body}");
    }
}

#[test]
fn clocks_randomness_and_the_machine_are_out_of_reach() {
    let (outcome, _) = run(
        "const refused = [() => Date.now(), () => new Date(), () => Math.random(),\n\
         () => new (Object.getPrototypeOf(Date))(), () => new Date(0).constructor.now()].map((f) => {\n\
         try { return String(f()) } catch { return 'refused' } })\n\
         return { refused, fixed: new Date(0).toISOString(),\n\
         reach: [typeof require, typeof process, typeof fetch, typeof performance, typeof host] }",
    );
    assert_eq!(
        result(outcome),
        json!({
            "refused": ["refused", "refused", "refused", "refused", "refused"],
            "fixed": "1970-01-01T00:00:00.000Z",
            "reach": ["undefined", "undefined", "undefined", "undefined", "undefined"],
        })
    );
}

/// 第一次停在半路（b 的第二步没做完），再跑一次只补没做完的——哪怕两次的先后不一样。
#[test]
fn a_resumed_run_only_redoes_what_was_not_finished() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("calls.jsonl");
    let script =
        "return await pipeline(['a', 'b'], (x) => agent('读 ' + x), (r) => agent('审 ' + r))";
    let first = Setup {
        history: Some(path.clone()),
        ..Setup::default()
    };
    let cancel = first.cancel.clone();
    let mut held = Vec::new();
    let (outcome, _) = run_with(first, script, move |opts, reply| {
        if opts.prompt == "审 读 b" {
            held.push(reply);
            // 让先回的那几个存完盘再停。
            std::thread::sleep(Duration::from_millis(80));
            cancel.cancel();
            return;
        }
        let _ = reply.send(ok(opts.prompt.into()));
    });
    assert!(matches!(outcome, WorkflowOutcome::Cancelled), "{outcome:?}");

    let (outcome, seen) = run_with(
        Setup {
            history: Some(path),
            ..Setup::default()
        },
        script,
        |opts, reply| {
            let _ = reply.send(ok(opts.prompt.into()));
        },
    );
    assert_eq!(result(outcome), json!(["审 读 a", "审 读 b"]));
    assert_eq!(seen.asked, ["审 读 b"]);
    assert_eq!(seen.replayed.len(), 3);
}

#[test]
fn a_failed_agent_is_retried_on_resume() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("calls.jsonl");
    let script = "const a = await agent('a')\nreturn a + await agent('b')";
    for (works, asked) in [(false, vec!["a", "b"]), (true, vec!["b"])] {
        let (outcome, seen) = run_with(
            Setup {
                history: Some(path.clone()),
                ..Setup::default()
            },
            script,
            move |opts, reply| {
                let _ = reply.send(if opts.prompt == "b" && !works {
                    broken("断网")
                } else {
                    ok(opts.prompt.into())
                });
            },
        );
        assert_eq!(seen.asked, asked);
        if works {
            assert_eq!(result(outcome), json!("ab"));
        } else {
            assert!(error(outcome).contains("断网"));
        }
    }
}

#[test]
fn pause_stops_the_run_and_a_resume_goes_past_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("calls.jsonl");
    let script = "const plan = await agent('计划')\nawait pause('看下计划：' + plan)\nreturn await agent('动手')";
    let go = |history: &Path| {
        run_with(
            Setup {
                history: Some(history.to_path_buf()),
                ..Setup::default()
            },
            script,
            |opts, reply| {
                let _ = reply.send(ok(opts.prompt.into()));
            },
        )
    };
    let (outcome, seen) = go(&path);
    assert!(
        matches!(&outcome, WorkflowOutcome::Paused { message, .. } if message == "看下计划：计划"),
        "{outcome:?}"
    );
    assert_eq!(seen.asked, ["计划"]);
    let (outcome, seen) = go(&path);
    assert_eq!(result(outcome), json!("动手"));
    assert_eq!(seen.asked, ["动手"]);
}

#[test]
fn scratch_files_go_through_the_host() {
    let (outcome, _) = run("return await writeScratch('r.md', '# 报告')");
    assert_eq!(result(outcome), json!("/scratch/r.md"));
}

#[test]
fn leftovers_from_other_dialects_get_a_hint() {
    assert!(error(run("complete('x')").0).contains("return 结果"));
    assert!(error(run("require('fs')").0).contains("Node"));
}

#[test]
fn meta_is_read_without_running_the_rest() {
    let meta = extract_meta(
        "// 说明\n/* 更多 */\nexport const meta = {\n  name: 'audit', title: '审计', description: 'd',\n  \
         whenToUse: '要审时', phases: [{ title: '读', detail: '读文件' }],\n}\nwhile (true) {}\n",
    )
    .unwrap();
    assert_eq!(meta.name, "audit");
    assert_eq!(meta.title.as_deref(), Some("审计"));
    assert_eq!(meta.when_to_use.as_deref(), Some("要审时"));
    assert_eq!(meta.phases[0].title, "读");
}

#[test]
fn meta_problems_are_named() {
    let parse = extract_meta("export const meta = { name: 'a', description: 'd' }\nconst x = ;\n");
    assert!(
        matches!(&parse, Err(MetaError::Parse(e)) if e.contains("第 2 行")),
        "{parse:?}"
    );
    let shape = extract_meta("export const meta = { name: 'a', description: 'd', nope: 1 }");
    assert!(
        matches!(&shape, Err(MetaError::InvalidShape(e)) if e.contains("nope")),
        "{shape:?}"
    );
    let missing = extract_meta("export const meta = { name: 'a', description: '' }");
    assert!(
        matches!(missing, Err(MetaError::MissingField(_))),
        "{missing:?}"
    );
}

/// 扫工作流目录就在异步任务里：那时不能再起一个运行时。
#[tokio::test]
async fn meta_can_be_read_from_async_code() {
    assert_eq!(extract_meta(HEAD).unwrap().name, "demo");
}

/// 照着额度做决定的脚本，冒烟时要走得到正常那条路。
#[test]
fn a_dry_run_reports_a_real_budget() {
    let script = format!(
        "{HEAD}const before = await budget()\nawait agent('x')\nreturn [before, await budget()]"
    );
    let report = crate::validate_script_with_agent_budget(&script, None, 5).unwrap();
    assert_eq!(
        report.outcome_summary,
        r#"completed: [{"remaining":5,"reserved":0,"spent":0,"total":5},{"remaining":4,"reserved":0,"spent":1,"total":5}]"#
    );
}

#[test]
fn a_dry_run_makes_up_answers_that_fit_the_schema() {
    let report = crate::validate_script(
        &format!(
            "{HEAD}const f = await agent('列', {{ schema: {{ type: 'object', properties: {{\n\
             files: {{ type: 'array', items: {{ type: 'string' }} }}, level: {{ enum: ['high', 'low'] }} }} }} }})\n\
             const r = await parallel(f.files.map((p) => ({{ prompt: p.toUpperCase() }})))\n\
             return {{ level: f.level, n: r.length }}"
        ),
        None,
    )
    .unwrap();
    assert_eq!(
        report.outcome_summary,
        r#"completed: {"level":"high","n":2}"#
    );
}
