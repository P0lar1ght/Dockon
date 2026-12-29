//! 流程脚本的流程图：让脚本对着假宿主走一遍（`outline.js`），把它要做的事照先后记下来。
//! 不真起 agent，不碰盘。
//!
//! 走一遍只看得到一条路，所以换着条件多走几遍：没给参数、是非题换个答案、交回的清单是空的、
//! 只交必填的几项。
//! 走得最远的那遍是主线；别的在主线半路就结束的，记成「什么时候 → 就此结束」；走到底但结局不同
//! 的，结局并到主线上。没走到的阶段照 `meta.phases` 补上。
//!
//! 跑起来才知道的值是 `{名字}`：界面拿它当占位。

use rquickjs::prelude::Func;
use rquickjs::{CatchResultExt, Function, Object, Value as JsValue};
use serde_json::{Value, json};

use super::{META_MAX_OPS, PRELUDE, eval, explain, options, sync_context, to_json, wrap};
use crate::meta::{MetaError, WorkflowMeta, extract_meta};
use crate::validate::Stub;

/// 提示词最多留这么多字。
const MAX_PROMPT: usize = 12_000;

/// 最多替几个是非题换答案。
const MAX_QUESTIONS: usize = 6;

/// 走一遍时给什么。
#[derive(Clone)]
struct Try<'a> {
    /// `None` = 要哪个参数都给占位。
    args: Option<&'a Value>,
    /// 清单都是空的。
    empty: bool,
    /// 只交必填的几项。
    sparse: bool,
    /// 这几个是非题答「否」。
    no: Vec<String>,
}

impl Try<'_> {
    /// 这一题换个答案。
    fn answering(&self, key: &str) -> Self {
        let mut other = self.clone();
        if self.no.iter().any(|no| no == key) {
            other.no.retain(|no| no != key);
        } else {
            other.no.push(key.to_string());
        }
        other
    }
}

/// 流程图的 `{ meta, nodes }`。给了 `args` 就照那次的参数走。
pub fn outline(script: &str, args: Option<&Value>) -> Result<Value, MetaError> {
    let meta = extract_meta(script)?;
    let nothing = json!({});
    let mut given = Try {
        args,
        empty: false,
        sparse: false,
        no: Vec::new(),
    };
    let mut main = walk(script, &given);
    // 先找走得最远的那条路：不给参数有时反而走得通（有默认值），是非题也常是「否」才往下走。
    let mut tries = vec![Try {
        args: args.or(Some(&nothing)),
        ..given.clone()
    }];
    let mut asked: Vec<(String, String)> = Vec::new();
    while let Some(other) = tries.pop() {
        let path = walk(script, &other);
        if path.nodes.len() > main.nodes.len() {
            (main, given) = (path, other);
        }
        let new = main.questions.iter().find(|q| !asked.contains(q));
        if let Some(question) = new.filter(|_| asked.len() < MAX_QUESTIONS).cloned() {
            tries.push(given.answering(&question.0));
            asked.push(question);
        }
    }
    // 再从这条路出发，每次只换一样，看会不会提前结束。
    let mut others: Vec<(String, Path)> = Vec::new();
    if given.args.is_none() {
        let bare = Try {
            args: Some(&nothing),
            ..given.clone()
        };
        others.push(("没给参数".into(), walk(script, &bare)));
    }
    for (key, title) in &asked {
        let answer = if given.no.contains(key) { "是" } else { "否" };
        let path = walk(script, &given.answering(key));
        others.push((format!("「{title}」为{answer}"), path));
    }
    let hollow = Try {
        empty: true,
        ..given.clone()
    };
    others.push(("交回的是空的".into(), walk(script, &hollow)));
    let sparse = [given, hollow].map(|given| {
        let sparse = true;
        walk(script, &Try { sparse, ..given })
    });

    let mut nodes = main.nodes;
    let mut exits: Vec<(usize, Value)> = Vec::new();
    for (when, path) in &others {
        match exit_of(&nodes, path, when) {
            Some(exit) => exits.push(exit),
            None => add_ending(&mut nodes, path),
        }
    }
    // 可填可不填的几项都空着：只看结局有没有别的可能，说不清是「什么时候」，不画成分支。
    for path in &sparse {
        if exit_of(&nodes, path, "").is_none() {
            add_ending(&mut nodes, path);
        }
    }
    // 先放靠后的：插进去不挪动前面的位置。同一处的照试的先后。
    exits.reverse();
    exits.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    for (at, exit) in exits {
        nodes.insert(at, exit);
    }
    let nodes = fold_loops(nodes);
    Ok(json!({ "meta": meta_json(&meta), "nodes": with_missing_phases(nodes, &meta) }))
}

/// 一条路走下来。
#[derive(Default)]
struct Path {
    /// 最后一个多半是怎么结束的。
    nodes: Vec<Value>,
    /// 路上问过的是非题：字段名和给人看的名字。
    questions: Vec<(String, String)>,
}

fn walk(script: &str, given: &Try<'_>) -> Path {
    // QuickJS 要的栈比调用方可能剩下的多，也别占着异步线程。
    let walked = std::thread::scope(|scope| scope.spawn(|| trace(script, given)).join());
    let Ok(Ok((steps, end))) = walked else {
        return Path::default();
    };
    let mut questions = Vec::new();
    for step in &steps {
        questions_in(&step["opts"]["output_schema"], "", &mut questions);
    }
    Path {
        questions,
        nodes: nodes_of(steps, end),
    }
}

/// 一份 schema 里的是非题。
fn questions_in(schema: &Value, key: &str, found: &mut Vec<(String, String)>) {
    if schema["type"] == "boolean" && !found.iter().any(|(known, _)| known == key) {
        let title = schema["title"].as_str().unwrap_or(key);
        found.push((key.to_string(), title.to_string()));
    }
    for (key, field) in schema["properties"].as_object().into_iter().flatten() {
        questions_in(field, key, found);
    }
    if schema["items"].is_object() {
        questions_in(&schema["items"], key, found);
    }
}

/// 走一遍：记下的每一步，和最后怎么样（`return` 的值 / 抛的错；半路停了是 `None`）。
#[allow(clippy::type_complexity)]
fn trace(
    script: &str,
    given: &Try<'_>,
) -> rquickjs::Result<(Vec<Value>, Option<Result<Value, String>>)> {
    let context = sync_context(META_MAX_OPS * 10)?;
    context.with(|ctx| {
        let stub = Stub {
            named: true,
            empty: given.empty,
            sparse: given.sparse,
            no: given.no.clone(),
            ids: Vec::new(),
        };
        let fill = Func::from(move |schema: String, prompt: String| {
            let schema = serde_json::from_str(&schema).unwrap_or_default();
            let stub = stub.clone().with_ids(&prompt);
            stub.value(&schema, "结果").to_string()
        });
        let make: Function = ctx.eval_with_options(include_str!("outline.js"), options("o.js"))?;
        let fake: Object = make.call((fill,))?;
        let prelude: Function = ctx.eval_with_options(PRELUDE, options("dock-prelude.js"))?;
        prelude.call::<_, ()>((fake.get::<_, Object>("host")?,))?;
        let args: JsValue = match given.args {
            Some(args) => ctx.json_parse(args.to_string())?,
            None => fake.get("args")?,
        };
        ctx.globals().set("args", args)?;
        let flush: Function = fake.get("flush")?;
        let promise = eval(&ctx, wrap(script, "      "))?;
        let end = loop {
            match promise.finish::<JsValue>() {
                Err(rquickjs::Error::WouldBlock) => {
                    if !flush.call::<_, bool>(())? {
                        break None;
                    }
                }
                Ok(value) => break to_json(&ctx, value).ok().map(Ok),
                Err(error) => break Some(Err(explain_thrown(&ctx, error))),
            }
        };
        let steps: String = fake.get::<_, Function>("steps")?.call(())?;
        Ok((serde_json::from_str(&steps).unwrap_or_default(), end))
    })
}

fn explain_thrown(ctx: &rquickjs::Ctx<'_>, error: rquickjs::Error) -> String {
    match Err::<(), _>(error).catch(ctx) {
        Err(caught) => explain(caught),
        Ok(()) => String::new(),
    }
}

/// 记下的步骤 → 节点。一批里一样的并成「每一项一个」，换了阶段的补上阶段。
fn nodes_of(steps: Vec<Value>, end: Option<Result<Value, String>>) -> Vec<Value> {
    let mut nodes = Vec::new();
    let mut phase: Option<String> = None;
    let mut batch: Vec<Value> = Vec::new();
    for step in steps {
        if step["type"] == "agent" {
            batch.push(step);
            continue;
        }
        close_batch(&mut nodes, &mut batch, &mut phase);
        match step["type"].as_str().unwrap_or_default() {
            "phase" => {
                let title = step["title"].as_str().unwrap_or_default().to_string();
                if phase.as_ref() != Some(&title) {
                    nodes.push(step);
                }
                phase = Some(title);
            }
            "pause" => nodes.push(json!({
                "type": "gate", "gate": "pause", "line": step["line"],
                "kind": step["kind"], "message": step["message"],
            })),
            "log" | "file" => nodes.push(step),
            _ => {}
        }
    }
    close_batch(&mut nodes, &mut batch, &mut phase);
    match end {
        Some(Ok(result)) => nodes.push(finish(&result)),
        // 脚本自己抛的是一种结束；别的错多半是假数据喂出来的，不算流程的一部分。
        Some(Err(error)) if error.starts_with("Error: ") => nodes.push(json!({
            "type": "stop", "how": "throw", "line": null,
            "text": error.trim_start_matches("Error: "),
        })),
        _ => {}
    }
    nodes
}

fn finish(result: &Value) -> Value {
    let status = result["status"].as_str().filter(|s| !s.contains('{'));
    json!({
        "type": "finish", "line": null,
        "status": status.into_iter().collect::<Vec<_>>(),
        "keys": result.as_object().map(|map| map.keys().collect::<Vec<_>>()).unwrap_or_default(),
        "text": result.as_str().map(|text| clip(text, 160)).unwrap_or_default(),
    })
}

/// 同时在跑的那一批落成节点：按写明的阶段分开，每段一个 `agent` 或 `parallel`。
fn close_batch(nodes: &mut Vec<Value>, batch: &mut Vec<Value>, phase: &mut Option<String>) {
    let mut rest = std::mem::take(batch);
    while let Some(first) = rest.first() {
        let wanted = first["opts"]["phase"].as_str().map(str::to_string);
        let (now, later): (Vec<Value>, Vec<Value>) = rest
            .into_iter()
            .partition(|step| step["opts"]["phase"].as_str() == wanted.as_deref());
        rest = later;
        if let Some(title) = wanted.filter(|title| phase.as_ref() != Some(title)) {
            nodes.push(json!({ "type": "phase", "line": null, "title": title }));
            *phase = Some(title);
        }
        let together = now.len() > 1;
        let line = now[0]["line"].clone();
        let mut specs: Vec<(String, Value, usize)> = Vec::new();
        for step in now {
            let spec = spec_of(&step);
            let key = same_shape(&spec);
            match specs.iter_mut().find(|(known, ..)| *known == key) {
                Some((_, known, count)) => {
                    merge(known, &spec);
                    *count += 1;
                }
                None => specs.push((key, spec, 1)),
            }
        }
        let agents: Vec<Value> = specs
            .into_iter()
            .map(|(_, mut spec, count)| {
                if count > 1 {
                    spec["over"] = json!(["每一项一个"]);
                    spec["overNotes"] = json!([null]);
                }
                spec
            })
            .collect();
        nodes.push(if together {
            json!({ "type": "parallel", "line": line, "source": "", "agents": agents })
        } else {
            json!({ "type": "agent", "line": line, "agent": agents[0] })
        });
    }
}

/// 只有编号不同的算同一种。
fn same_shape(spec: &Value) -> String {
    ["line", "label", "title", "prompt", "role", "mode", "model"]
        .iter()
        .map(|key| no_numbers(&spec[key].to_string()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn no_numbers(text: &str) -> String {
    text.chars().filter(|c| !c.is_ascii_digit()).collect()
}

fn merge_step(step: &mut Value, next: &Value) {
    if step["agent"].is_object() {
        merge(&mut step["agent"], &next["agent"]);
    }
    let agents = step["agents"].as_array_mut().into_iter().flatten();
    for (agent, other) in agents.zip(next["agents"].as_array().into_iter().flatten()) {
        merge(agent, other);
    }
}

/// 并成一种后，各不相同的编号写成占位。
fn merge(known: &mut Value, other: &Value) {
    for key in ["label", "title", "prompt"] {
        let (Some(a), Some(b)) = (known[key].as_str(), other[key].as_str()) else {
            continue;
        };
        if a != b && no_numbers(a) == no_numbers(b) {
            known[key] = json!(blank_numbers(a, b));
        }
    }
}

/// `a` 里和 `b` 对不上的那几串数字换成 `{序号}`。两边去掉数字后是一样的。
fn blank_numbers(a: &str, b: &str) -> String {
    let runs = |text: &str| -> Vec<(bool, String)> {
        let mut out: Vec<(bool, String)> = Vec::new();
        for c in text.chars() {
            let digit = c.is_ascii_digit();
            match out.last_mut() {
                Some((kind, run)) if *kind == digit => run.push(c),
                _ => out.push((digit, c.to_string())),
            }
        }
        out
    };
    let (a, b) = (runs(a), runs(b));
    if a.len() != b.len() {
        return a.into_iter().map(|(_, run)| run).collect();
    }
    a.into_iter()
        .zip(b)
        .map(|((digit, left), (_, right))| {
            if digit && left != right {
                "{序号}".to_string()
            } else {
                left
            }
        })
        .collect()
}

fn spec_of(step: &Value) -> Value {
    let opts = &step["opts"];
    let schema = &opts["output_schema"];
    let text = |key: &str| opts[key].as_str();
    let spares = opts["fallback_models"].as_array().into_iter().flatten();
    let models: Vec<&str> = text("model")
        .into_iter()
        .chain(spares.filter_map(Value::as_str))
        .collect();
    json!({
        "label": text("label").unwrap_or_default(),
        "title": text("title"),
        "output": schema["title"].as_str(),
        "mode": text("capability_mode"),
        "model": (!models.is_empty()).then(|| models.join("，限流时换 ")),
        "effort": text("effort"),
        "phase": text("phase"),
        "role": text("agent_type"),
        "prompt": clip(text("prompt").unwrap_or_default(), MAX_PROMPT),
        "schema": fields_of(schema),
        "over": [], "overNotes": [],
        "line": step["line"],
    })
}

fn fields_of(schema: &Value) -> Vec<Value> {
    let required = |name: &str| {
        let listed = schema["required"].as_array();
        listed.is_some_and(|list| list.iter().any(|item| item == name))
    };
    let properties = schema["properties"].as_object().into_iter().flatten();
    properties
        .map(|(name, field)| {
            let inner = field["items"]["properties"]
                .as_object()
                .or(field["properties"].as_object());
            json!({
                "name": name,
                "title": field["title"].as_str(),
                "type": type_of(field),
                "required": required(name),
                "description": field["description"].as_str().unwrap_or_default(),
                "values": field["enum"].as_array().cloned().unwrap_or_default(),
                "fields": inner.map(|map| map.keys().collect::<Vec<_>>()).unwrap_or_default(),
            })
        })
        .collect()
}

fn type_of(schema: &Value) -> String {
    match schema["type"].as_str() {
        Some("array") => format!("{}[]", type_of(&schema["items"])),
        Some(kind) => kind.to_string(),
        None if schema["enum"].is_array() => "string".into(),
        None => "any".into(),
    }
}

/// `other` 走着主线的路、半路就结束了：在主线的哪儿插一条「`when` → 就此结束」。
/// 结束前写的文件（多半是报告）跟着它走。
fn exit_of(main: &[Value], other: &Path, when: &str) -> Option<(usize, Value)> {
    let end = other.nodes.last()?;
    if !matches!(end["type"].as_str(), Some("finish" | "stop")) {
        return None;
    }
    // 日志里常有个数（「0 条发现」），两条路上不一样不算走岔。
    let steps = |nodes: &[Value]| -> Vec<(usize, String)> {
        let kept = nodes.iter().enumerate().filter(|(_, n)| n["type"] != "log");
        kept.map(|(at, n)| (at, same_place(n))).collect()
    };
    let (main_steps, walked) = (steps(main), steps(&other.nodes));
    let pairs = main_steps.iter().zip(&walked);
    let shared = pairs.take_while(|(a, b)| a.1 == b.1).count();
    let own: Vec<&Value> = walked[shared..]
        .iter()
        .map(|(at, _)| &other.nodes[*at])
        .collect();
    let (_, before) = own.split_last()?;
    if before.iter().any(|n| n["type"] != "file") || main_steps.len() <= shared + own.len() {
        return None;
    }
    let exit = json!({
        "type": "branch", "line": end["line"], "cond": "", "note": when, "yes": own, "no": [],
    });
    Some((main_steps[shared].0, exit))
}

/// 换个条件也走到了底、结局不同：并进主线的结局。
fn add_ending(main: &mut [Value], other: &Path) {
    let Some(end) = other.nodes.last().filter(|n| n["type"] == "finish") else {
        return;
    };
    let Some(last) = main.last_mut().filter(|n| n["type"] == "finish") else {
        return;
    };
    for status in end["status"].as_array().into_iter().flatten() {
        if let Some(known) = last["status"].as_array_mut()
            && !known.contains(status)
        {
            known.push(status.clone());
        }
    }
}

/// 脚本里的同一句，不管这一次说的是什么、派了几个：第一轮的提示词常和后面几轮不一样，
/// 清单只有一项时并行的也只剩一个。
fn same_place(node: &Value) -> String {
    let kind = node["type"].as_str().unwrap_or_default();
    let kind = kind.replace("parallel", "agent");
    let mut place = format!(
        "{kind} {} {} {} {}",
        node["line"], node["title"], node["note"], node["name"]
    );
    let one = std::iter::once(&node["agent"]).filter(|agent| agent.is_object());
    for agent in one.chain(node["agents"].as_array().into_iter().flatten()) {
        let label = agent["label"].as_str().unwrap_or_default();
        place += &no_numbers(&label.replace("{序号}", ""));
    }
    for step in node["body"].as_array().into_iter().flatten() {
        place += &same_place(step);
    }
    place
}

/// 连着重复的几步收成一个循环。先找短的：两步一圈的不会被当成四步一圈。
fn fold_loops(mut nodes: Vec<Value>) -> Vec<Value> {
    let keys = |nodes: &[Value]| -> Vec<String> { nodes.iter().map(same_place).collect() };
    let mut size = 1;
    while size * 2 <= nodes.len() {
        let known = keys(&nodes);
        let start = (0..=nodes.len() - size * 2)
            .find(|at| known[*at..at + size] == known[at + size..at + size * 2]);
        let Some(start) = start else {
            size += 1;
            continue;
        };
        let mut laps = 2;
        let body = &known[start..start + size];
        while known.get(start + size * laps..start + size * (laps + 1)) == Some(body) {
            laps += 1;
        }
        let mut body: Vec<Value> = nodes.splice(start..start + size * laps, []).collect();
        // 每一轮都变的编号（「第 1 轮」）别写死成第一轮的。
        let second = body.split_off(size);
        for (step, next) in body.iter_mut().zip(&second) {
            merge_step(step, next);
        }
        let line = body[0]["line"].clone();
        nodes.insert(
            start,
            json!({ "type": "loop", "line": line, "hint": "循环", "body": body }),
        );
        size = 1;
    }
    nodes
}

/// `meta.phases` 里写了、这几遍都没走到的阶段也摆上：放在它后面那个走到了的阶段之前。
fn with_missing_phases(mut nodes: Vec<Value>, meta: &WorkflowMeta) -> Vec<Value> {
    fn has(nodes: &[Value], title: &str) -> bool {
        nodes.iter().any(|node| {
            (node["type"] == "phase" && node["title"] == title)
                || node["body"].as_array().is_some_and(|body| has(body, title))
        })
    }
    for (at, phase) in meta.phases.iter().enumerate() {
        if has(&nodes, &phase.title) {
            continue;
        }
        let later: Vec<&str> = meta.phases[at + 1..].iter().map(|p| &*p.title).collect();
        let before = nodes
            .iter()
            .position(|node| {
                later
                    .iter()
                    .any(|title| has(std::slice::from_ref(node), title))
            })
            .or_else(|| nodes.iter().rposition(|node| node["type"] == "finish"))
            .unwrap_or(nodes.len());
        let missing = [
            json!({ "type": "phase", "line": null, "title": phase.title }),
            json!({ "type": "log", "line": null, "text": "这一步要看实际结果才走得到，里面派谁试跑看不出来" }),
        ];
        nodes.splice(before..before, missing);
    }
    nodes
}

fn meta_json(meta: &WorkflowMeta) -> Value {
    let phases: Vec<Value> = meta
        .phases
        .iter()
        .map(|p| json!({ "title": p.title, "detail": p.detail.as_deref().unwrap_or_default() }))
        .collect();
    json!({
        "name": meta.name,
        "title": meta.title,
        "examples": meta.examples,
        "description": meta.description,
        "whenToUse": meta.when_to_use,
        "phases": phases,
    })
}

fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}
