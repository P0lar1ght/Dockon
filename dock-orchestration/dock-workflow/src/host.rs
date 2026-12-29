use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentOpts {
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub label: Option<String>,
    /// 这一个在做什么，给人看的一句话（`label` 是谁，`title` 是在干什么）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// 前一个被限流时依次换上的模型（JS 里 `model` 写成一串）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub agent_type: Option<String>,
    #[serde(default)]
    pub capability_mode: Option<String>,
    #[serde(default)]
    pub output_schema: Option<serde_json::Value>,
    #[serde(default)]
    pub phase: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentResult {
    pub agent_id: String,
    pub success: bool,
    pub output: serde_json::Value,
    pub cancelled: bool,
    pub tokens_used: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct BudgetState {
    /// 子代理调用次数。
    pub total: u64,
    pub spent: u64,
    pub remaining: u64,
    /// 整条 run 的 token 用量（输入 + 输出，命中缓存的也算）。
    pub tokens: TokenBudget,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct TokenBudget {
    pub total: u64,
    pub spent: u64,
    pub remaining: u64,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum HostError {
    /// 次数或 token 到上限了，说清是哪样。
    #[error("{0}")]
    BudgetExceeded(String),
    #[error("已停止")]
    Cancelled,
    #[error("{0}")]
    Failed(String),
}

// 一次 run 只来往几十上百条，装箱省不下什么，反倒每个匹配的地方都要拆。
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum WorkflowHostRequest {
    /// 按收到的先后算名额、给它们排行；到上限的回 [`HostError::BudgetExceeded`]，不起。
    SpawnAgent {
        opts: AgentOpts,
        reply: oneshot::Sender<Result<AgentResult, HostError>>,
    },
    /// 续跑时直接用了上次存下的结果，没有真起。宿主只记账、补一行进度。
    AgentReplayed {
        opts: AgentOpts,
        result: AgentResult,
    },
    Phase {
        title: String,
    },
    Log {
        message: String,
    },
    BudgetQuery {
        reply: oneshot::Sender<Result<BudgetState, HostError>>,
    },
    WriteScratchFile {
        name: String,
        content: String,
        reply: oneshot::Sender<Result<String, HostError>>,
    },
    ReadScratchFile {
        name: String,
        reply: oneshot::Sender<Result<String, HostError>>,
    },
}

impl WorkflowHostRequest {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SpawnAgent { .. } => "spawn_agent",
            Self::AgentReplayed { .. } => "agent_replayed",
            Self::Phase { .. } => "phase",
            Self::Log { .. } => "log",
            Self::BudgetQuery { .. } => "budget",
            Self::WriteScratchFile { .. } => "write_scratch_file",
            Self::ReadScratchFile { .. } => "read_scratch_file",
        }
    }
}
