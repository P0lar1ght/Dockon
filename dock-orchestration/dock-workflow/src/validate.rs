use crate::host::{AgentResult, BudgetState, HostError, TokenBudget, WorkflowHostRequest};
use crate::{SavedCalls, WorkflowOutcome, WorkflowRunParams, extract_meta, run_workflow};

#[derive(Debug, Clone)]
pub struct ValidationReport {
    pub name: String,
    pub phases: usize,
    /// 走到哪了：`completed: …`，或在哪儿停下等人。
    pub outcome_summary: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ValidationError {
    #[error("meta: {0}")]
    Meta(#[from] crate::MetaError),
    #[error("dry-run: {0}")]
    Run(String),
}

/// 没给参数时冒烟用的：斜杠命令 `/名字 一段话` 就是这个样子。
fn probe_args() -> serde_json::Value {
    serde_json::json!({ "query": "stub query", "objective": "stub query" })
}

/// 对着假宿主走一条路：校验 `meta`、编译，子代理的结果照 `schema` 造。
pub fn validate_script(
    script: &str,
    args: Option<serde_json::Value>,
    agent_budget: u64,
) -> Result<ValidationReport, ValidationError> {
    let meta = extract_meta(script)?;

    let (host_tx, mut host_rx) = tokio::sync::mpsc::unbounded_channel();
    let host = std::thread::spawn(move || {
        use WorkflowHostRequest as R;
        let mut spent = 0;
        while let Some(req) = host_rx.blocking_recv() {
            match req {
                R::SpawnAgent { reply, .. } if spent == agent_budget => {
                    let _ = reply.send(Err(HostError::BudgetExceeded(format!(
                        "子代理调用次数用完了（上限 {agent_budget}）"
                    ))));
                }
                R::SpawnAgent { opts, reply } => {
                    spent += 1;
                    let output = match &opts.output_schema {
                        Some(schema) => Stub::for_prompt(&opts.prompt).value(schema, ""),
                        None => "stub output".into(),
                    };
                    let _ = reply.send(Ok(AgentResult {
                        agent_id: "stub".into(),
                        success: true,
                        output,
                        cancelled: false,
                        tokens_used: 1,
                        duration_ms: 1,
                    }));
                }
                R::BudgetQuery { reply } => {
                    let tokens = TokenBudget {
                        total: 10_000_000,
                        spent,
                        remaining: 10_000_000 - spent,
                    };
                    let _ = reply.send(Ok(BudgetState {
                        total: agent_budget,
                        spent,
                        remaining: agent_budget - spent,
                        tokens,
                    }));
                }
                R::WriteScratchFile { name, reply, .. } => {
                    let _ = reply.send(Ok(format!("scratch/{name}")));
                }
                R::ReadScratchFile { reply, .. } => {
                    let _ = reply.send(Ok("stub content".into()));
                }
                R::AgentReplayed { .. } | R::Phase { .. } | R::Log { .. } => {}
            }
        }
    });

    let outcome = run_workflow(WorkflowRunParams {
        script: script.to_string(),
        args: args.unwrap_or_else(probe_args),
        saved: SavedCalls::new(None),
        host_tx,
        cancel: tokio_util::sync::CancellationToken::new(),
        max_ops: 10_000_000,
    });
    drop(host);

    let outcome_summary = match &outcome {
        WorkflowOutcome::Completed { result } => {
            format!("completed: {}", truncate(&result.to_string()))
        }
        WorkflowOutcome::Paused { kind, message } => {
            format!("paused ({kind:?}): {}", truncate(message))
        }
        WorkflowOutcome::Failed { error } => return Err(ValidationError::Run(error.clone())),
        WorkflowOutcome::BudgetExceeded { message } => {
            return Err(ValidationError::Run(message.clone()));
        }
        WorkflowOutcome::Cancelled => return Err(ValidationError::Run("已停止".into())),
    };
    Ok(ValidationReport {
        name: meta.name,
        phases: meta.phases.len(),
        outcome_summary,
    })
}

/// 照 JSON Schema 造假结果：冒烟、画流程图时脚本才走得到用这些字段的地方。
#[derive(Clone, Default)]
pub(crate) struct Stub {
    /// 文字写成 `{字段的标题或名字}`，不写死 `stub`。
    pub named: bool,
    /// 清单都是空的。
    pub empty: bool,
    /// 只交必填的几项。
    pub sparse: bool,
    /// 这几个是非题答「否」，别的都答「是」。
    pub no: Vec<String>,
    /// 任务里给的编号（`"id":"finding-0"`）：`id` / `…_id` 照着回，脚本才对得上哪条是哪条。
    pub ids: Vec<String>,
}

impl Stub {
    pub fn for_prompt(prompt: &str) -> Self {
        Self::default().with_ids(prompt)
    }

    pub fn with_ids(mut self, prompt: &str) -> Self {
        for (at, key) in prompt.match_indices("\"id\":") {
            let value = prompt[at + key.len()..].trim_start().strip_prefix('"');
            let id = value
                .and_then(|rest| rest.split_once('"'))
                .map(|(id, _)| id);
            if let Some(id) = id.filter(|id| !self.ids.iter().any(|known| known == id)) {
                self.ids.push(id.to_string());
            }
        }
        self
    }

    pub fn value(&self, schema: &serde_json::Value, key: &str) -> serde_json::Value {
        self.at(schema, key, 0, 0)
    }

    /// `nth`：在清单里排第几。
    fn at(
        &self,
        schema: &serde_json::Value,
        key: &str,
        nth: usize,
        depth: usize,
    ) -> serde_json::Value {
        use serde_json::{Value, json};
        let is_id = |key: &str| key == "id" || key.ends_with("_id");
        if let Some(value) = schema.get("const") {
            return value.clone();
        }
        if let Some(first) = schema["enum"].as_array().and_then(|values| values.first()) {
            return first.clone();
        }
        for either in ["anyOf", "oneOf"] {
            if let Some(first) = schema[either]
                .as_array()
                .and_then(|options| options.first())
            {
                return self.at(first, key, nth, depth + 1);
            }
        }
        let kind = match &schema["type"] {
            Value::Array(kinds) => kinds.first().and_then(Value::as_str),
            kind => kind.as_str(),
        };
        let properties = schema["properties"].as_object();
        match kind.or(properties.map(|_| "object")) {
            Some("object") if depth < 16 => properties
                .into_iter()
                .flatten()
                .filter(|(key, _)| match schema["required"].as_array() {
                    Some(required) if self.sparse => required.iter().any(|r| r == *key),
                    _ => true,
                })
                .map(|(key, field)| (key.clone(), self.at(field, key, nth, depth + 1)))
                .collect::<serde_json::Map<_, _>>()
                .into(),
            Some("object") => json!({}),
            Some("array") if depth < 16 && !self.empty => {
                let items = &schema["items"];
                let fields = items["properties"].as_object();
                let by_id = fields.is_some_and(|fields| fields.keys().any(|key| is_id(key)));
                let wanted = match self.ids.len() {
                    given if by_id && given > 0 => given,
                    _ => schema["minItems"].as_u64().unwrap_or(0).clamp(2, 8) as usize,
                };
                (0..wanted)
                    .map(|nth| self.at(items, key, nth, depth + 1))
                    .collect()
            }
            Some("array") => json!([]),
            Some("integer" | "number") => schema.get("minimum").cloned().unwrap_or(json!(1)),
            Some("boolean") => json!(!self.no.iter().any(|no| no == key)),
            Some("null") => Value::Null,
            _ => match self.ids.get(nth).filter(|_| is_id(key)) {
                Some(id) => json!(id),
                None if self.named => {
                    let name = schema["title"].as_str().unwrap_or(key);
                    json!(format!("{{{}}}", name.replace(['{', '}'], "")))
                }
                None => json!("stub"),
            },
        }
    }
}

fn truncate(s: &str) -> String {
    if s.chars().count() > 200 {
        let head: String = s.chars().take(200).collect();
        format!("{head}…")
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(body: &str) -> Result<ValidationReport, ValidationError> {
        let script = format!("export const meta = {{ name: 't', description: 'd' }}\n{body}");
        validate_script(&script, None, crate::DEFAULT_AGENT_BUDGET)
    }

    #[test]
    fn a_working_script_says_how_far_it_got() {
        let report = validate("return await agent('work')").unwrap();
        assert_eq!(report.name, "t");
        assert_eq!(report.outcome_summary, r#"completed: "stub output""#);
        let paused = validate("await pause('要你看一眼')").unwrap();
        assert!(paused.outcome_summary.contains("要你看一眼"));
    }

    #[test]
    fn what_would_break_a_real_run_is_reported() {
        assert!(matches!(
            validate_script("const x = 1", None, 1),
            Err(ValidationError::Meta(_))
        ));
        let error = |body: &str| validate(body).unwrap_err().to_string();
        assert!(error("notAFunction()").contains("第 2 行"));
        let too_many = error("await parallel(Array.from({ length: 1025 }, () => 'x'))");
        assert!(too_many.contains("一次最多 1024 项"), "{too_many}");
        let over = error("await parallel(Array.from({ length: 129 }, () => 'x'))");
        assert!(over.contains("上限 128"), "{over}");
    }

    /// 没给参数时当成 `/名字 一段话`。
    #[test]
    fn without_args_it_smokes_the_slash_form() {
        let report = validate("return [args.query, args.objective]").unwrap();
        assert!(
            report.outcome_summary.contains("stub query"),
            "{}",
            report.outcome_summary
        );
    }

    /// 脚本常按编号把结论对回去：编号照任务里给的回，不然冒烟永远走「一条都没核实」。
    #[test]
    fn ids_in_the_task_come_back_in_the_answer() {
        let report = validate(
            "const list = [{ id: 'f-0' }, { id: 'f-1' }, { id: 'f-2' }]\n\
             const verdict = { type: 'object', properties: { claim_id: { type: 'string' } } }\n\
             const schema = { type: 'object', properties: { verdicts: { type: 'array', items: verdict } } }\n\
             const { verdicts } = await agent(JSON.stringify(list), { schema })\n\
             return verdicts.map((v) => v.claim_id)",
        )
        .unwrap();
        assert_eq!(report.outcome_summary, r#"completed: ["f-0","f-1","f-2"]"#);
    }
}
