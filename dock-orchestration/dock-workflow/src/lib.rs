pub mod engine;
pub mod host;
pub mod journal;
mod js;
pub mod meta;
pub mod run;
pub mod saved;
pub mod validate;

pub const MAX_WORKFLOW_NAME_LEN: usize = 64;
pub const MAX_WORKFLOW_DESCRIPTION_LEN: usize = 1_024;
pub const MAX_WORKFLOW_WHEN_TO_USE_LEN: usize = 2_048;
pub const MAX_WORKFLOW_TITLE_LEN: usize = 128;
pub const MAX_WORKFLOW_EXAMPLES: usize = 8;
pub const MAX_WORKFLOW_EXAMPLE_LEN: usize = 256;
pub const MAX_WORKFLOW_PHASES: usize = 64;
pub const MAX_PHASE_TITLE_LEN: usize = 128;
pub const MAX_PHASE_DETAIL_LEN: usize = 1_024;
pub const MAX_PARALLEL: usize = 1_024;
pub const DEFAULT_AGENT_BUDGET: u64 = 128;
pub const MAX_AGENT_BUDGET: u64 = 1_024;
pub const MAX_HOST_CALLS: u64 = 10_000;

pub(crate) fn with_rhai_hint(msg: String) -> String {
    let hint = if msg.contains("Expression exceeds maximum complexity") {
        "a single expression nests too deep — usually one long chained `+` string \
         concatenation. Split it into multiple `+=` statements."
    } else if msg.contains("reserved keyword") {
        "Rhai reserves identifiers it doesn't use — `shared`, `sync`, `async`, `await`, \
         `spawn`, `go`, `thread`, `new`, `match`, `case`, `default`, `void`, `null`, \
         `nil`, `exit`, `static`, `var` — rename the variable (`shared` → `has_shared`)."
    } else if msg.contains("getter is not registered for type 'char'") {
        "indexing a string yields a `char`, so field access on it fails — you likely \
         indexed a string you expected to be an array (e.g. unparsed JSON in an agent \
         output). Check with `type_of(x)`; slice strings with `s.sub_string(start, len)`."
    } else {
        return msg;
    };
    format!("{msg}\nhint: {hint}")
}

/// 从 Rhai 或别家脚本带过来的写法，在 JS 流程脚本里对应什么。
pub(crate) fn with_js_hint(msg: String) -> String {
    let hint = if msg.contains("complete is not defined") {
        "没有 complete()：用顶层 `return 结果` 交回结果。"
    } else if msg.contains("setTimeout is not defined") {
        "没有定时器：agent() 自己会等到做完。"
    } else if msg.contains("require is not defined") || msg.contains("process is not defined") {
        "流程脚本里没有 Node 的接口：读文件、跑命令交给 agent() 去做。"
    } else {
        return msg;
    };
    format!("{msg}\n提示：{hint}")
}

/// 流程脚本用哪种语言写的。看第一条语句，不看文件名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptLang {
    Js,
    Rhai,
}

impl ScriptLang {
    pub fn of(script: &str) -> Self {
        if js::is_js(script) {
            Self::Js
        } else {
            Self::Rhai
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Js => "js",
            Self::Rhai => "rhai",
        }
    }
}

pub use engine::{History, WorkflowRunParams, run_workflow};
pub use host::{AgentOpts, AgentResult, BudgetState, HostError, TokenBudget, WorkflowHostRequest};
pub use journal::{Journal, JournalEntry, JournalError};
pub use meta::{MetaError, PhaseMeta, WorkflowMeta, extract_meta};
pub use run::{PauseKind, WorkflowOutcome};
pub use saved::SavedCalls;
/// JS 流程脚本的流程图 `{ meta, nodes }`；不是 JS 脚本回 `None`。给了 `args` 就照那次的参数走。
pub fn outline_js(
    script: &str,
    args: Option<&serde_json::Value>,
) -> Option<Result<serde_json::Value, MetaError>> {
    (ScriptLang::of(script) == ScriptLang::Js).then(|| js::outline::outline(script, args))
}

pub use validate::{
    ValidationError, ValidationReport, validate_script, validate_script_with_agent_budget,
};
