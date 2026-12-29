pub mod host;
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

/// 从别家脚本带过来的写法，在这里对应什么。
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

pub use host::{AgentOpts, AgentResult, BudgetState, HostError, TokenBudget, WorkflowHostRequest};
pub use js::{outline::outline, run_workflow, starts_with_meta};
pub use meta::{MetaError, PhaseMeta, WorkflowMeta, extract_meta};
pub use run::{PauseKind, WorkflowOutcome, WorkflowRunParams};
pub use saved::{SavedCalls, SavedError};
pub use validate::{ValidationError, ValidationReport, validate_script};
