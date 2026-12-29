//! Named `"agentPresets"`: roster + persona + tool allowlist.
//!
//! Each mode is a directory: `agent.yml` plus optional `agents/<type>.yml`
//! (that type's persona + Dock tool allowlist). Layers (later wins): crate
//! shipped < `~/.dock/presets` < project `.dock/presets`. Legacy `<id>.yml`
//! still loads. Drop a directory — no code change.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cordis::{plugin, Inject, Plugin};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::collab::{self, SharedState, TeamDef};
use super::preset_overlay as overlay;
use crate::names::AGENT_PRESETS;
use dock_base::types::ToolSpec;

pub const DEFAULT_PRESET_ID: &str = "code";
pub const MINIMAL_PRESET_ID: &str = "minimal";

/// 唯一的 spawn 工具（`TOOLS.md`：只有 `task`）。它的 schema 随当前名册改写，
/// 所以在排序里不算「到处都允许」。
const SPAWN_TOOL_NAME: &str = "task";
pub const CORDIS_PRESET_ID: &str = "cordis";
/// 不绑项目的全局会话（日常聊天 + 总控）。绑定规则见 `session/chat.rs` 的 `bound_preset`。
pub const MASTER_PRESET_ID: &str = "master";

const PERSONA_OPEN: &str = "<agent-preset>\n";
const PERSONA_CLOSE: &str = "\n</agent-preset>";
const BLOCKED: &str = "当前 Agent 预设未包含此工具。用 /preset 调整工具集。";
const ROSTER_FILE: &str = "roster.yml";
const AGENT_FILE: &str = "agent.yml";
const AGENTS_DIR: &str = "agents";
const FILE_HEADER: &str = "# Dock agent 预设。目录名即 id，须匹配 [a-z0-9][a-z0-9-]*。\n\
# 也可用内置模式的显示名做目录（如 创造/ 叠到 cordis，编码/ 叠到 code）。\n\
# 省略 tools = 当前进程全部已注册工具；[] = 空；列表 = 允许名单（Dock 工具名）。\n\
# replace_prompt: true 时 persona 就是整份系统提示。\n\
# 子代理写在 agents/<type>.yml（ascii 或汉字），不要写进本文件。\n\
# 改的是内置的（或下面一层已有的）：只写和它不同的几项，没写的沿用它；写成 null 回到默认（tools: null = 全部工具）。\n";

struct ShippedMode {
    id: &'static str,
    agent: &'static str,
    agents: &'static [(&'static str, &'static str)],
}

/// 基本角色，几个内置预设共用。按「能动什么」和「站在哪一边」分，不按主题分：
/// 通用把事做成，调查把事查清（只读），审查专门挑错（只读）。
const BASE_ROLES: &[(&str, &str)] = &[
    (
        "general-purpose",
        include_str!("../../presets/roles/general-purpose.yml"),
    ),
    ("explore", include_str!("../../presets/roles/explore.yml")),
    ("review", include_str!("../../presets/roles/review.yml")),
];

const SHIPPED: &[ShippedMode] = &[
    ShippedMode {
        id: DEFAULT_PRESET_ID,
        agent: include_str!("../../presets/code/agent.yml"),
        agents: BASE_ROLES,
    },
    ShippedMode {
        id: MASTER_PRESET_ID,
        agent: include_str!("../../presets/master/agent.yml"),
        agents: BASE_ROLES,
    },
    ShippedMode {
        id: MINIMAL_PRESET_ID,
        agent: include_str!("../../presets/minimal/agent.yml"),
        agents: &[],
    },
    ShippedMode {
        id: CORDIS_PRESET_ID,
        agent: include_str!("../../presets/cordis/agent.yml"),
        agents: BASE_ROLES,
    },
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PresetOrigin {
    Shipped,
    #[default]
    User,
    Project,
}

/// 预设 YAML 的 `subagents:`。
///
/// ```yaml
/// subagents:
///   max_depth: 1          # 子代理还能不能再派（1 = 不能）
///   checkin:              # 到点提醒：任一项到了就提醒它先汇报、再接着做；0 = 这一项不看
///     steps: 30
///     minutes: 10
///     tokens: 1000000
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkin: Option<CheckIn>,
}

impl SubagentPolicy {
    pub fn max_depth(&self) -> u32 {
        self.max_depth
            .unwrap_or(crate::tools::task::MAX_SUBAGENT_DEPTH)
    }

    pub fn checkin(&self) -> CheckIn {
        let d = CheckIn::DEFAULT;
        let c = self.checkin.clone().unwrap_or_default();
        CheckIn {
            steps: c.steps.or(d.steps),
            minutes: c.minutes.or(d.minutes),
            tokens: c.tokens.or(d.tokens),
        }
    }
}

/// 子代理一轮跑久了的提醒间隔（不是止损：到了只提醒它汇报进展、接着做）。每过一个间隔
/// 提醒一次；三项各自数，哪项先到就提醒，提醒里写着三项的当前值。没写的项取 [`Self::DEFAULT`]，
/// 写 0 关掉这一项。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckIn {
    /// 这一轮的采样步数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<u64>,
    /// 这一轮跑了多少分钟。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u64>,
    /// 这一轮用掉的 token（输入 + 输出）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
}

impl CheckIn {
    pub const DEFAULT: CheckIn = CheckIn {
        steps: Some(30),
        minutes: Some(10),
        tokens: Some(1_000_000),
    };
}

/// 一个 agent 的定义：`<预设>/agent.yml` 和 `<预设>/agents/<id>.yml` 是同一种，字段一样。
///
/// 是主会话还是被派出去的不写在定义里，看它此刻坐在哪（会话身份、[`AgentPresets::depth`]）；
/// 只在一头起作用的几项在字段上注明。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentPreset {
    /// 目录名 / 文件名，不从文件里读（旧版 TOML 除外），也不写进去。
    #[serde(default, skip_serializing)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub persona: String,
    /// `None` = every live registered tool. `Some` = allowlist (order kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    /// 常驻工具：本来藏在 `search_tool` 后面的工具（MCP、按需本地、动态包）直接进
    /// 模型工具表。写全名，或以 `*` 结尾的前缀（`mcp_browser__*`）。非 MCP 的仍要在
    /// `tools` 允许名单里才算数。见 [`resident_matches`]。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resident_tools: Vec<String>,
    /// 按需工具：本地工具也不进模型工具表，模型只在 `search_tool` 的描述里看到名字，
    /// 用时经 `search_tool` / `use_tool` 调。`None` / `[]` = 全部常驻（MCP 与动态包
    /// 照旧藏着）。写法同 [`Self::resident_tools`]，常驻优先。用户 / 项目层覆盖内置
    /// 预设而没写这一项时沿用内置的名单。
    /// `search_tool` / `use_tool` 自己永远常驻；拿不到 `use_tool` 的会话（只读子代理、
    /// `minimal`）按需名单不生效，见 `Tools::hidden_on`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_demand_tools: Option<Vec<String>>,
    /// Persona replaces the assembled system prompt instead of appending.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace_prompt: bool,
    /// 只在被派出去时有用：带上技能 / 工作流目录。默认不带——窄口径的很少加载技能，
    /// 同时跑几个就各付一遍。主会话总是带。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub listings: bool,
    /// 只读：不改项目。bash 只放行只读命令，别的一律问用户，自动批准也不算数；写文件工具
    /// 只能写记忆笔记。它派出去的也只读。见 [`crate::tools::read_only`]。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// 只在被派出去时有用：空闲下来也不参与「跑完 15 分钟就回收」的清扫（见
    /// [`crate::tools::task`] 的 `IDLE_TTL`）。观察者一类的要整场会话保持可继续。
    ///
    /// `None` = 文件里没写这一项：叠加时沿用下层。`Some(false)` = 显式不要常驻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_alive: Option<bool>,
    /// 被派出去时用哪个模型：`config.toml` 模型目录里的 id。不写 = 跟派它的会话。
    /// 派活时点了名的（`task` 的 `model`、工作流 `agent()` 的 `model`）压过它。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 推理强度，配合 [`Self::model`]；模型不支持推理时无效。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<i64>,
    /// 客户端显示用的图标名（lucide 名，如 `rocket`）；TUI 不用。没写就按 id 猜。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// 这个预设看得到的技能：名字，或以 `*` 结尾的前缀。`None` = 全部；`[]` = 一个
    /// 都不给。管的是技能目录 reminder 和 `skill` 工具；用户自己敲 `/name` 不受限。
    /// 被派出去的没写就跟派它的。见 [`AgentPresets::allows_skill`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    /// 这个预设能用的 MCP 服务（`[mcp_servers.<名>]` 的名字）。`None` = 全部开着的；
    /// `[]` = 一个都不给。名单外的服务的工具不进工具表、`search_tool` 搜不到、调了
    /// 也挡。被派出去的没写就跟派它的。见 [`AgentPresets::allows_mcp_server`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<Vec<String>>,
    /// 在这个预设的会话里生效的行为插件（`.dock/plugins/<id>/` 的 id）。`None` = 全部
    /// 已加载的；`[]` = 一个都不挂。名单外的插件在这里不跑钩子、它的工具也叫不动。
    /// 被派出去的没写就跟派它的。见 [`AgentPresets::allows_plugin`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<String>>,
    /// Claude Code / Codex 格式的 command hooks（`hooks-bridge`）在这个预设下跑不跑。
    /// `None` = 跑（默认）；`false` = 不跑。被派出去的没写就跟派它的。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<bool>,
    /// 新对话页选中这个预设时给的几条示例提问（客户端显示用，模型看不到）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub starters: Vec<String>,
    /// 子代理分组：同组的孩子之间能直接 `send_message`，`task` 派组里的角色时自动入组。
    /// `None` = 没写（覆盖内置预设时沿用内置的）；`[]` = 不分组。子代理继承所属预设的。
    /// 见 [`super::collab`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub teams: Option<Vec<TeamDef>>,
    /// 大家都看的共享状态（工作区文件 / 记忆笔记）和谁来写。`None` / `[]` 同 [`Self::teams`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_state: Option<Vec<SharedState>>,
    /// 子代理的规矩（docs/SUBAGENT-FORK.md 第 6 节 `subagents:`）：嵌套深度、到点提醒汇报。
    /// `None` = 没写（覆盖内置预设时沿用内置的；都没有就是默认值）。子代理继承。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagents: Option<SubagentPolicy>,
    /// 它能派谁：`agents/*.yml`，每个都是一份完整的定义，不写进 `agent.yml`。
    #[serde(default, skip_serializing)]
    pub agents: IndexMap<String, AgentPreset>,
    #[serde(skip)]
    pub broken: Option<String>,
    #[serde(skip)]
    pub origin: PresetOrigin,
    /// 正在以被派出去的角色跑（不是定义的一部分，派活时标上）。协作段据此决定讲给谁听。
    #[serde(skip)]
    pub is_role: bool,
}

impl AgentPreset {
    pub fn new(id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            name: id.clone(),
            id,
            ..Self::default()
        }
    }

    /// 派活时没点名模型的，用定义里写的补上。`known` 判断一个 id 在不在模型目录里：不在的
    /// 解析不出端点，退回派它的会话的模型（`dock check preset` 会提醒写错的 id）。
    pub(crate) fn fill_model(
        &self,
        llm: &mut crate::host::settings::ModelOverride,
        known: impl Fn(&str) -> bool,
    ) {
        let written = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        // 点了别的模型时，定义里写的强度是给它自己那个模型的，不套过去。
        if llm.model.is_some() {
            return;
        }
        llm.model = written(&self.model).filter(|m| {
            let ok = known(m);
            if !ok {
                tracing::warn!(role = %self.name, model = %m, "角色写的模型不在模型目录里，跟派它的会话走");
            }
            ok
        });
        if llm.effort.is_none() {
            llm.effort = written(&self.effort);
        }
    }

    /// 被派出去时，没写的那几项跟派它的走：按需名单，技能 / MCP / 插件 / hooks 的范围，
    /// 能派谁。分组、共享状态、子代理的规矩说的是派它的那一整组，总是跟着走。
    pub fn inherit_scope(&mut self, parent: &AgentPreset) {
        fn or<T: Clone>(mine: &mut Option<T>, theirs: &Option<T>) {
            if mine.is_none() {
                mine.clone_from(theirs);
            }
        }
        or(&mut self.on_demand_tools, &parent.on_demand_tools);
        or(&mut self.skills, &parent.skills);
        or(&mut self.mcp_servers, &parent.mcp_servers);
        or(&mut self.plugins, &parent.plugins);
        or(&mut self.hooks, &parent.hooks);
        if self.agents.is_empty() {
            self.agents.clone_from(&parent.agents);
        }
        self.teams.clone_from(&parent.teams);
        self.shared_state.clone_from(&parent.shared_state);
        self.subagents.clone_from(&parent.subagents);
    }

    /// 这份预设的子代理规矩（没写的项取默认值）。
    pub fn subagent_policy(&self) -> SubagentPolicy {
        self.subagents.clone().unwrap_or_default()
    }

    pub fn builtin(&self) -> bool {
        self.origin == PresetOrigin::Shipped
    }

    /// 这份预设套上一份编辑之后的样子，不写盘（预设编辑器预览没保存的草稿）。校验和
    /// [`AgentPresets::update`] 同一套。
    pub fn with_edit(mut self, edit: PresetEdit) -> Result<Self, String> {
        check_edit(edit)?.apply(&mut self);
        self.broken = None;
        Ok(self)
    }
}

#[derive(Serialize, Deserialize)]
struct RosterFile {
    current: String,
}

struct Inner {
    user_dir: PathBuf,
    project_dir: Option<PathBuf>,
    current: String,
    presets: IndexMap<String, AgentPreset>,
    persist: bool,
}

/// Write-path hints for the roster reminder. Workspace-relative so a `/cd`
/// or different machine does not rewrite the text (provider prompt cache).
#[derive(Clone)]
struct WriteHintSnap {
    mode: String,
    /// `.dock/presets`
    presets_dir: String,
    /// `.dock/presets/{mode}/agents`
    agents_dir: String,
}

/// Named `agentPresets` service. TUI live-looks it; the loop filters specs
/// and execute at the call site.
#[derive(Clone)]
pub struct AgentPresets {
    inner: Arc<Mutex<Inner>>,
    write_hint: Arc<Mutex<Option<WriteHintSnap>>>,
    /// 从父会话继承下来的工具排序依据。子代理 overlay 只带**一个**角色预设，
    /// 自己算出来的「到处都允许」会变成「这个角色允许的全部」——和父会话的分组
    /// 不同，工具表就对不齐，前缀白排。见 [`Self::universal_tools`]。
    order: Option<Arc<UniversalTools>>,
    /// 见 [`Self::depth`]。
    depth: u32,
}

impl AgentPresets {
    pub fn load(user_dir: PathBuf) -> Self {
        Self::load_layers(user_dir, None)
    }

    pub fn load_layers(user_dir: PathBuf, project_dir: Option<PathBuf>) -> Self {
        let inner = load_inner(user_dir, project_dir);
        Self {
            inner: Arc::new(Mutex::new(inner)),
            write_hint: Arc::new(Mutex::new(None)),
            order: None,
            depth: 0,
        }
    }

    /// In-memory overlay for a child isolate. Never writes disk.
    pub fn overlay(preset: AgentPreset) -> Self {
        Self::overlay_inner(preset, None)
    }

    /// 同 [`Self::overlay`]，另外继承父会话的工具排序依据。
    ///
    /// 真正 spawn 子代理走这条：不继承的话，父子两边的工具表分组不同，子代理那张
    /// 表就不再是主会话那张的真前缀，公共头每次冷启动都要重付。预览类的调用
    /// （`/context` 占用估算）用 [`Self::overlay`] 就行，它们不发请求。
    pub fn overlay_with_order(preset: AgentPreset, order: Arc<UniversalTools>) -> Self {
        Self::overlay_inner(preset, Some(order))
    }

    fn overlay_inner(preset: AgentPreset, order: Option<Arc<UniversalTools>>) -> Self {
        let id = preset.id.clone();
        let mut presets = IndexMap::new();
        presets.insert(id.clone(), preset);
        Self {
            inner: Arc::new(Mutex::new(Inner {
                user_dir: PathBuf::new(),
                project_dir: None,
                current: id,
                presets,
                persist: false,
            })),
            write_hint: Arc::new(Mutex::new(None)),
            order,
            depth: 0,
        }
    }

    pub fn at_depth(mut self, depth: u32) -> Self {
        self.depth = depth;
        self
    }

    /// 这一份是第几层的 agent 在用：主会话 0，它派出去的 1，再往下 2……
    ///
    /// 跟着 agent 自己的那份服务走，不用 task-local：每个子代理都另起一个任务跑，
    /// task-local 到不了那边，层层都会从 0 数起。
    pub fn depth(&self) -> u32 {
        self.depth
    }

    /// 对着用户那一头的事：直接问用户、管这场对话的目标、请用户接手。被派出去的做不了，名单里
    /// 写了也一样，有话跟派它的说。摆不出来，搜不到，硬调也拒（`Tools::outside_allowlist`）。
    pub fn is_for_main_only(&self, name: &str) -> bool {
        const MAIN_ONLY: [&str; 3] = ["ask_user_question", "update_goal", "handoff_to_user"];
        self.depth > 0 && MAIN_ONLY.contains(&name)
    }

    /// 坐在这一层还用得上 `name` 吗。同一份定义既能对着用户、也能被派出去，跟位置有关的
    /// 几颗不写在名单里减，在这儿收：[`Self::is_for_main_only`] 的几颗；到了嵌套上限的派
    /// 子代理、打断子代理；被派出去的起工作流。
    ///
    /// 后几颗只管该不该摆出来，真调了由那颗工具自己说清为什么不行。
    pub fn offers(&self, name: &str) -> bool {
        let seated = match name {
            SPAWN_TOOL_NAME | "interrupt_agent" => {
                self.scope(|p| self.depth < p.subagent_policy().max_depth())
            }
            crate::tools::workflow::WORKFLOW_TOOL_NAME => self.depth == 0,
            _ => !self.is_for_main_only(name),
        };
        seated && self.allows(name)
    }

    /// 给新分页的一份：同样的层（内置 / 用户 / 项目）、同样的当前预设，之后两页
    /// 各切各的——一页 `/preset` 不再改掉所有页。
    ///
    /// 只读 overlay（旁问页、子代理）不能被复制成常驻页的预设，那会把只读工具集
    /// 带进一个全权页；这时按默认层重新加载一份。
    pub fn fork(&self) -> Self {
        let (user, project, current) = {
            let inner = self.inner.lock().unwrap();
            if !inner.persist {
                let (user, project) = default_layers();
                return Self::load_layers(user, project);
            }
            (
                inner.user_dir.clone(),
                inner.project_dir.clone(),
                inner.current.clone(),
            )
        };
        let forked = Self::load_layers(user, project);
        {
            let mut inner = forked.inner.lock().unwrap();
            if inner.presets.contains_key(&current) {
                inner.current = current;
            }
        }
        forked
    }

    /// `/cd`: point the project overlay at the new workspace and drop the
    /// write-path cache so the next assemble picks up the new mode dir.
    pub fn set_workspace_root(&self, cwd: &Path) {
        {
            let mut inner = self.inner.lock().unwrap();
            if !inner.persist {
                return;
            }
            inner.project_dir = Some(cwd.join(".dock").join("presets"));
        }
        *self.write_hint.lock().unwrap() = None;
        self.resync();
    }

    /// Re-read shipped + user + project YAML so a newly written
    /// `agents/<type>.yml` is spawnable in this session. Child overlays
    /// (`persist: false`) are a snapshot and are not reloaded. Keeps the
    /// in-memory current id when that preset still exists.
    pub fn resync(&self) {
        let mut inner = self.inner.lock().unwrap();
        if !inner.persist {
            return;
        }
        let user = inner.user_dir.clone();
        let project = inner.project_dir.clone();
        let keep = inner.current.clone();
        let mut loaded = load_inner(user, project);
        if loaded.presets.contains_key(&keep) {
            loaded.current = keep;
        }
        *inner = loaded;
    }

    /// 在 `cwd` 这个项目里能用的那个预设：现读内置 + 用户层 + `cwd/.dock/presets`，
    /// 不碰本份的项目层和当前预设。网关一个进程服务多个项目，开新页前拿它校验——
    /// 根上那份的项目层是进程 cwd，GUI 下是应用数据目录，不是用户的项目。
    pub fn get_at(&self, cwd: &Path, id: &str) -> Option<AgentPreset> {
        self.layers_at(cwd).swap_remove(id)
    }

    /// 在 `cwd` 这个项目里能选的全部预设（顺序同 [`Self::list`]），现读盘。
    pub fn list_at(&self, cwd: &Path) -> Vec<AgentPreset> {
        self.layers_at(cwd).into_values().collect()
    }

    fn layers_at(&self, cwd: &Path) -> IndexMap<String, AgentPreset> {
        let user = {
            let inner = self.inner.lock().unwrap();
            if !inner.persist {
                return inner.presets.clone();
            }
            inner.user_dir.clone()
        };
        load_inner(user, Some(cwd.join(".dock").join("presets"))).presets
    }

    pub fn current_id(&self) -> String {
        self.inner.lock().unwrap().current.clone()
    }

    pub fn current(&self) -> AgentPreset {
        let inner = self.inner.lock().unwrap();
        inner
            .presets
            .get(&inner.current)
            .cloned()
            .unwrap_or_else(|| parse_shipped(DEFAULT_PRESET_ID).expect("shipped code"))
    }

    pub fn list(&self) -> Vec<AgentPreset> {
        self.inner
            .lock()
            .unwrap()
            .presets
            .values()
            .cloned()
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<AgentPreset> {
        self.inner.lock().unwrap().presets.get(id).cloned()
    }

    pub fn apply(&self, id: &str) -> Result<AgentPreset, String> {
        let mut inner = self.inner.lock().unwrap();
        let Some(preset) = inner.presets.get(id).cloned() else {
            return Err(format!("没有预设 {id}"));
        };
        if let Some(reason) = &preset.broken {
            return Err(reason.clone());
        }
        inner.current = id.to_string();
        persist_roster(&inner)?;
        Ok(preset)
    }

    /// 只切这一份（按页 fork 出来的）预设，**不写** `roster.yml`：会话的预设在
    /// 创建时定下、跟着会话走，不该顺手改掉下次启动的默认。
    pub fn pin(&self, id: &str) -> Result<AgentPreset, String> {
        let mut inner = self.inner.lock().unwrap();
        let Some(preset) = inner.presets.get(id).cloned() else {
            return Err(format!("没有预设 {id}"));
        };
        if let Some(reason) = &preset.broken {
            return Err(reason.clone());
        }
        inner.current = id.to_string();
        Ok(preset)
    }

    pub fn create(&self) -> Result<AgentPreset, String> {
        let mut inner = self.inner.lock().unwrap();
        let origin = persist_origin(&inner);
        let id = mint_id(&inner, origin)?;
        let preset = AgentPreset {
            id: id.clone(),
            name: "未命名".into(),
            origin,
            on_demand_tools: seed_on_demand(),
            ..AgentPreset::new(id.clone())
        };
        inner.presets.insert(id.clone(), preset.clone());
        inner.current = id.clone();
        persist_roster(&inner)?;
        persist_preset(&mut inner, &id)?;
        Ok(preset)
    }

    /// 新建一个用户层预设（GUI「新建自定义预设」）：起名、可带图标，`based_on` 给了就照
    /// 它复制人设、工具名单和子代理名册。写 `~/.dock/presets/<id>/`，**不切**当前预设
    /// ——预设在开会话时选。
    pub fn create_custom(
        &self,
        name: &str,
        icon: Option<String>,
        description: &str,
        based_on: Option<&str>,
    ) -> Result<AgentPreset, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("预设名不能为空".into());
        }
        if let Some(icon) = &icon {
            check_icon(icon)?;
        }
        let mut inner = self.inner.lock().unwrap();
        let mut preset = match based_on {
            Some(from) => {
                let base = inner
                    .presets
                    .get(from)
                    .cloned()
                    .ok_or_else(|| format!("没有预设 {from}"))?;
                if base.broken.is_some() {
                    return Err("损坏的预设不能当底子".into());
                }
                roles_intact(&base)?;
                base
            }
            None => AgentPreset {
                on_demand_tools: seed_on_demand(),
                ..AgentPreset::new(String::new())
            },
        };
        let id = mint_id(&inner, PresetOrigin::User)?;
        preset.id = id.clone();
        preset.name = name.to_string();
        preset.description = description.trim().to_string();
        preset.icon = icon;
        preset.order = None;
        preset.broken = None;
        preset.origin = PresetOrigin::User;
        inner.presets.insert(id.clone(), preset.clone());
        persist_preset(&mut inner, &id)?;
        Ok(preset)
    }

    /// 整份改一个预设（GUI 预设编辑器）：基本信息、人设、工具名单、子代理名册一次写下。
    /// 内置预设写成用户层覆盖（同 TUI 画布）；损坏的预设整份重写、不再算损坏（「用默认
    /// 模板重建」）。名册里去掉的角色删掉它的文件；内置预设自带的角色删不掉（加载时会
    /// 从内置合回来），回错。
    pub fn update(&self, id: &str, edit: PresetEdit) -> Result<AgentPreset, String> {
        let edit = check_edit(edit)?;
        if let Some(shipped) = parse_shipped(id) {
            if let Some(role) = shipped
                .agents
                .keys()
                .find(|r| !edit.agents.contains_key(*r))
            {
                return Err(format!("内置子代理不能删除：{role}"));
            }
        }
        let removed: Vec<String> = {
            let mut inner = self.inner.lock().unwrap();
            let Some(preset) = inner.presets.get_mut(id) else {
                return Err(format!("没有预设 {id}"));
            };
            let removed = preset
                .agents
                .keys()
                .filter(|r| !edit.agents.contains_key(*r))
                .cloned()
                .collect();
            if preset.broken.take().is_some() {
                preset.agents.clear();
            }
            edit.apply(preset);
            if preset.origin == PresetOrigin::Shipped {
                preset.origin = PresetOrigin::User;
            }
            persist_preset(&mut inner, id)?;
            removed
        };
        for role in removed {
            self.remove_role_file(id, &role);
        }
        self.get(id).ok_or_else(|| format!("没有预设 {id}"))
    }

    /// 新建一个用户层预设，一次写下整份定义（GUI 预设页的「创建」）。先校验、再占 id、
    /// 再写盘：校验不过什么都不留，写盘失败把占下的目录收回——不会留下半成品。
    /// 没给按需名单就照从零新建的规矩抄一份（[`seed_on_demand`]）。不切当前预设。
    pub fn create_from(&self, edit: PresetEdit) -> Result<AgentPreset, String> {
        let edit = check_edit(edit)?;
        let id = {
            let mut inner = self.inner.lock().unwrap();
            let id = mint_id(&inner, PresetOrigin::User)?;
            let mut preset = AgentPreset {
                on_demand_tools: seed_on_demand(),
                ..AgentPreset::new(id.clone())
            };
            edit.apply(&mut preset);
            preset.origin = PresetOrigin::User;
            inner.presets.insert(id.clone(), preset);
            if let Err(e) = persist_preset(&mut inner, &id) {
                inner.presets.shift_remove(&id);
                if inner.persist {
                    let _ = std::fs::remove_dir_all(inner.user_dir.join(&id));
                }
                return Err(e);
            }
            id
        };
        self.get(&id).ok_or_else(|| format!("没有预设 {id}"))
    }

    /// 预设落盘的 `agent.yml` 路径（内置未改过的没有文件，回 `None`）。
    pub fn file_of(&self, id: &str) -> Option<PathBuf> {
        let inner = self.inner.lock().unwrap();
        let preset = inner.presets.get(id)?;
        if preset.origin == PresetOrigin::Shipped {
            return None;
        }
        let path = file_path(&inner, preset);
        if path.is_file() {
            return Some(path);
        }
        let legacy = legacy_yml(&inner, preset);
        Some(if legacy.is_file() { legacy } else { path })
    }

    fn remove_role_file(&self, mode_id: &str, role_id: &str) {
        let inner = self.inner.lock().unwrap();
        if let Some(preset) = inner.presets.get(mode_id) {
            if preset.origin != PresetOrigin::Shipped && preset.broken.is_none() {
                let path = file_path(&inner, preset)
                    .parent()
                    .map(|p| p.join(AGENTS_DIR).join(format!("{role_id}.yml")));
                if let Some(path) = path {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }

    pub fn duplicate(&self, from: &str) -> Result<AgentPreset, String> {
        let mut inner = self.inner.lock().unwrap();
        let Some(mut preset) = inner.presets.get(from).cloned() else {
            return Err(format!("没有预设 {from}"));
        };
        if preset.broken.is_some() {
            return Err("损坏的预设不能复制".into());
        }
        roles_intact(&preset)?;
        let origin = persist_origin(&inner);
        let id = mint_id(&inner, origin)?;
        preset.id = id.clone();
        preset.name = format!("{} 副本", preset.name);
        preset.broken = None;
        preset.origin = origin;
        preset.order = None;
        inner.presets.insert(id.clone(), preset.clone());
        inner.current = id.clone();
        persist_roster(&inner)?;
        persist_preset(&mut inner, &id)?;
        Ok(preset)
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap();
        let Some(preset) = inner.presets.get(id).cloned() else {
            return Err(format!("没有预设 {id}"));
        };
        if preset.origin == PresetOrigin::Shipped {
            return Err("不能删除内置预设".into());
        }
        let dest = file_path(&inner, &preset);
        if let Some(mode_dir) = dest.parent() {
            let _ = std::fs::remove_dir_all(mode_dir);
        }
        let _ = std::fs::remove_file(legacy_yml(&inner, &preset));
        let _ = std::fs::remove_file(legacy_yml(&inner, &preset).with_extension("toml"));
        // 下面还有一层（内置的，或用户那份）就露出来。
        let mut left = load_inner(inner.user_dir.clone(), inner.project_dir.clone()).presets;
        match left.swap_remove(id) {
            Some(below) => {
                inner.presets.insert(id.to_string(), below);
            }
            None => {
                inner.presets.shift_remove(id);
                if inner.current == id {
                    inner.current = DEFAULT_PRESET_ID.into();
                }
            }
        }
        persist_roster(&inner)
    }

    pub fn set_persona(&self, id: &str, persona: String) -> Result<(), String> {
        self.mutate(id, |preset| {
            preset.persona = persona;
            Ok(())
        })
    }

    pub fn add_tool(&self, id: &str, name: &str) -> Result<(), String> {
        if name.trim().is_empty() {
            return Err("工具名不能为空".into());
        }
        self.mutate(id, |preset| match &mut preset.tools {
            None => Ok(()),
            Some(list) if list.iter().any(|n| n == name) => Ok(()),
            Some(list) => {
                list.push(name.to_string());
                Ok(())
            }
        })
    }

    /// `live` is the current `"tools"` catalog. Removing from an open
    /// (all-tools) preset snapshots that catalog minus `name`.
    pub fn remove_tool(&self, id: &str, name: &str, live: &[String]) -> Result<(), String> {
        self.mutate(id, |preset| {
            match &preset.tools {
                None => {
                    preset.tools = Some(
                        live.iter()
                            .filter(|n| n.as_str() != name)
                            .cloned()
                            .collect(),
                    );
                }
                Some(_) => {
                    if let Some(list) = preset.tools.as_mut() {
                        list.retain(|n| n != name);
                    }
                }
            }
            Ok(())
        })
    }

    pub fn assigned_tools(&self, id: &str, live: &[String]) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        let Some(preset) = inner.presets.get(id) else {
            return live.to_vec();
        };
        match &preset.tools {
            None => live.to_vec(),
            Some(list) => list.clone(),
        }
    }

    /// Create a new `agents/<id>.yml` role under this mode. Returns `(role_id, def)`.
    pub fn create_subagent(&self, mode_id: &str) -> Result<(String, AgentPreset), String> {
        let mut minted = None;
        self.mutate(mode_id, |preset| {
            let id = mint_role_id(&preset.agents);
            let def = AgentPreset::new(id.clone());
            preset.agents.insert(id.clone(), def.clone());
            minted = Some((id, def));
            Ok(())
        })?;
        minted.ok_or_else(|| "创建子代理失败".into())
    }

    pub fn delete_subagent(&self, mode_id: &str, role_id: &str) -> Result<(), String> {
        self.mutate(mode_id, |preset| {
            if preset.agents.shift_remove(role_id).is_none() {
                return Err(format!("没有子代理 {role_id}"));
            }
            Ok(())
        })?;
        // Remove only this role's YAML (do not scan-delete other disk files).
        let inner = self.inner.lock().unwrap();
        if let Some(preset) = inner.presets.get(mode_id) {
            if preset.origin != PresetOrigin::Shipped && preset.broken.is_none() {
                let path = file_path(&inner, preset)
                    .parent()
                    .map(|p| p.join(AGENTS_DIR).join(format!("{role_id}.yml")));
                if let Some(path) = path {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        Ok(())
    }

    pub fn set_subagent_persona(
        &self,
        mode_id: &str,
        role_id: &str,
        persona: String,
    ) -> Result<(), String> {
        self.mutate(mode_id, |preset| {
            let def = editable_role(preset, role_id)?;
            def.persona = persona;
            Ok(())
        })
    }

    pub fn add_subagent_tool(
        &self,
        mode_id: &str,
        role_id: &str,
        name: &str,
    ) -> Result<(), String> {
        if name.trim().is_empty() {
            return Err("工具名不能为空".into());
        }
        self.mutate(mode_id, |preset| {
            let def = editable_role(preset, role_id)?;
            match &mut def.tools {
                None => Ok(()),
                Some(list) if list.iter().any(|n| n == name) => Ok(()),
                Some(list) => {
                    list.push(name.to_string());
                    Ok(())
                }
            }
        })
    }

    pub fn remove_subagent_tool(
        &self,
        mode_id: &str,
        role_id: &str,
        name: &str,
        live: &[String],
    ) -> Result<(), String> {
        self.mutate(mode_id, |preset| {
            let def = editable_role(preset, role_id)?;
            match &def.tools {
                None => {
                    def.tools = Some(
                        live.iter()
                            .filter(|n| n.as_str() != name)
                            .cloned()
                            .collect(),
                    );
                }
                Some(_) => {
                    if let Some(list) = def.tools.as_mut() {
                        list.retain(|n| n != name);
                    }
                }
            }
            Ok(())
        })
    }

    pub fn assigned_subagent_tools(
        &self,
        mode_id: &str,
        role_id: &str,
        live: &[String],
    ) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        let Some(preset) = inner.presets.get(mode_id) else {
            return live.to_vec();
        };
        let Some(def) = preset.agents.get(role_id) else {
            return live.to_vec();
        };
        match &def.tools {
            None => live.to_vec(),
            Some(list) => list.clone(),
        }
    }

    pub fn upsert_subagent(
        &self,
        mode_id: &str,
        role_id: &str,
        def: AgentPreset,
    ) -> Result<(), String> {
        if !valid_agent_type_id(role_id) {
            return Err(format!(
                "子代理 id 无效（ascii slug 或 1–16 汉字）: {role_id}"
            ));
        }
        self.mutate(mode_id, |preset| {
            preset.agents.insert(role_id.to_string(), def);
            Ok(())
        })
    }

    /// Rename a role id and/or display name. When `to_id` differs from `from`,
    /// migrates memory + deletes `agents/<from>.yml` (persist writes the new file).
    pub fn rename_subagent(
        &self,
        mode_id: &str,
        from: &str,
        to_id: &str,
        name: String,
    ) -> Result<(), String> {
        if !valid_agent_type_id(to_id) {
            return Err(format!(
                "子代理 id 无效（ascii slug 或 1–16 汉字）: {to_id}"
            ));
        }
        let id_changed = from != to_id;
        self.mutate(mode_id, |preset| {
            editable_role(preset, from)?;
            if id_changed {
                if preset.agents.contains_key(to_id) {
                    return Err(format!("子代理 id 已存在: {to_id}"));
                }
                let Some(mut def) = preset.agents.shift_remove(from) else {
                    return Err(format!("没有子代理 {from}"));
                };
                def.name = name;
                preset.agents.insert(to_id.to_string(), def);
            } else {
                editable_role(preset, from)?.name = name;
            }
            Ok(())
        })?;
        if id_changed {
            let inner = self.inner.lock().unwrap();
            if let Some(preset) = inner.presets.get(mode_id) {
                if preset.origin != PresetOrigin::Shipped && preset.broken.is_none() {
                    let path = file_path(&inner, preset)
                        .parent()
                        .map(|p| p.join(AGENTS_DIR).join(format!("{from}.yml")));
                    if let Some(path) = path {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
        }
        Ok(())
    }

    /// 名册里所有白名单的快照，用来判断一个工具是不是**到处都允许**。
    ///
    /// 取的是**整份名册**（每个预设 + 它旗下每个角色），不是「当前预设」：子代理
    /// 的 `"agentPresets"` 是隔离的，它的 current 是角色而不是模式，按 current 算
    /// 出来的顺序父子两边对不上，那就白排了。整份名册是从同一批文件读出来的，父子
    /// 算出来一模一样。
    ///
    /// 坏掉的预设放行一切（见 [`Self::allows`]），不构成约束。
    pub fn universal_tools(&self) -> Arc<UniversalTools> {
        if let Some(order) = &self.order {
            return order.clone();
        }
        let inner = self.inner.lock().unwrap();
        let mut lists = Vec::new();
        for preset in inner.presets.values() {
            if preset.broken.is_some() {
                continue;
            }
            if let Some(allow) = &preset.tools {
                lists.push(allow.clone());
            }
            for def in preset.agents.values().filter(|d| d.broken.is_none()) {
                if let Some(allow) = &def.tools {
                    lists.push(allow.clone());
                }
            }
        }
        Arc::new(UniversalTools { lists })
    }

    pub fn allows(&self, name: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        let Some(preset) = inner.presets.get(&inner.current) else {
            return true;
        };
        if preset.broken.is_some() {
            return true;
        }
        match &preset.tools {
            None => true,
            Some(allow) => tool_allowed(allow, name),
        }
    }

    /// 当前预设准用技能 `name` 吗（[`AgentPreset::skills`]）。坏掉的预设放行一切，同
    /// [`Self::allows`]。
    pub fn allows_skill(&self, name: &str) -> bool {
        self.scope(|p| p.skills.as_ref().is_none_or(|l| resident_matches(l, name)))
    }

    /// 当前预设的技能名单（`None` = 全部）。技能目录按它过滤、按它分开冻结。
    pub fn skill_filter(&self) -> Option<Vec<String>> {
        let inner = self.inner.lock().unwrap();
        inner
            .presets
            .get(&inner.current)
            .filter(|p| p.broken.is_none())
            .and_then(|p| p.skills.clone())
    }

    /// 当前预设准用 MCP 服务 `server` 吗（[`AgentPreset::mcp_servers`]）。
    pub fn allows_mcp_server(&self, server: &str) -> bool {
        self.scope(|p| {
            p.mcp_servers
                .as_ref()
                .is_none_or(|l| l.iter().any(|s| s == server))
        })
    }

    /// 行为插件 `id` 在当前预设下生效吗（[`AgentPreset::plugins`]）。
    /// 预设的 `plugins` 名单只管第三方行为插件：Dock 自带的策略插件（系统提示、规约、
    /// 记忆、循环守卫……，docs/HARNESS-POLICY.md）不受它约束——它们是 harness 本身，写了
    /// 名单的预设不该因此丢掉系统提示。要关掉一颗自带的，在设置里停用它，或用别的插件
    /// `suppress` 它的条目。同 id 盖住自带的那份也算自带策略。
    pub fn allows_plugin(&self, id: &str) -> bool {
        if crate::tools::dynamic_runner::is_bundled_id(id) {
            return true;
        }
        self.scope(|p| p.plugins.as_ref().is_none_or(|l| l.iter().any(|s| s == id)))
    }

    /// `host.view("preset")`：当前预设对系统提示的贡献（docs/HARNESS-POLICY.md 第 4 节）。
    /// `persona` 是要放进系统提示的那份：不替换时是 `<persona>…</persona>` 段，
    /// `replace_prompt` 时是替换整份系统提示的正文；没有人设是 `null`。`collab` 是协作方式段。
    pub fn view(&self) -> serde_json::Value {
        let mut merged = String::new();
        self.merge_persona(&mut merged);
        let replace = self.replaces_prompt();
        let persona = if replace {
            merged
        } else {
            merged.strip_prefix("\n\n").unwrap_or(&merged).to_string()
        };
        let current = self.current();
        serde_json::json!({
            "id": self.current_id(),
            "name": current.name,
            "replace_prompt": replace,
            "persona": (!persona.trim().is_empty()).then_some(persona),
            "collab": self.collab_section(),
        })
    }

    /// Claude Code / Codex 格式的 hooks 在当前预设下跑吗（[`AgentPreset::hooks`]）。
    pub fn hooks_enabled(&self) -> bool {
        self.scope(|p| p.hooks != Some(false))
    }

    /// 拿当前预设判断；没有当前预设、或它坏掉了，放行（同 [`Self::allows`]）。
    fn scope(&self, f: impl FnOnce(&AgentPreset) -> bool) -> bool {
        let inner = self.inner.lock().unwrap();
        match inner.presets.get(&inner.current) {
            Some(p) if p.broken.is_none() => f(p),
            _ => true,
        }
    }

    /// 当前预设把 `name` 设成常驻了吗（见 [`AgentPreset::resident_tools`]）。坏掉的
    /// 预设不常驻任何东西——它放行一切，但不该把按需目录整个塞进工具表。
    pub fn is_resident(&self, name: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        inner
            .presets
            .get(&inner.current)
            .filter(|p| p.broken.is_none())
            .is_some_and(|p| resident_matches(&p.resident_tools, name))
    }

    /// 当前预设把 `name` 设成按需了吗（见 [`AgentPreset::on_demand_tools`]）。常驻
    /// 优先；坏掉的预设不藏任何东西。`search_tool` / `use_tool` 永远不算按需。
    pub fn is_on_demand(&self, name: &str) -> bool {
        if is_discovery_tool(name) {
            return false;
        }
        let inner = self.inner.lock().unwrap();
        inner
            .presets
            .get(&inner.current)
            .filter(|p| p.broken.is_none())
            .filter(|p| !resident_matches(&p.resident_tools, name))
            .and_then(|p| p.on_demand_tools.as_ref())
            .is_some_and(|list| resident_matches(list, name))
    }

    pub fn filter_specs(&self, specs: Vec<ToolSpec>) -> Vec<ToolSpec> {
        let inner = self.inner.lock().unwrap();
        let Some(preset) = inner.presets.get(&inner.current) else {
            return specs;
        };
        if preset.broken.is_some() {
            return specs;
        }
        match &preset.tools {
            None => specs,
            Some(allow) => specs
                .into_iter()
                .filter(|s| tool_allowed(allow, &s.name))
                .collect(),
        }
    }

    pub fn persona_addon(&self) -> Option<String> {
        let preset = self.current();
        if preset.broken.is_some() || preset.replace_prompt {
            return None;
        }
        let text = preset.persona.trim();
        if text.is_empty() {
            return None;
        }
        Some(format!("{PERSONA_OPEN}{text}{PERSONA_CLOSE}"))
    }

    pub fn merge_persona(&self, assembled: &mut String) {
        self.resync();
        let preset = self.current();
        if preset.broken.is_some() {
            return;
        }
        let text = preset.persona.trim();
        if text.is_empty() {
            return;
        }
        if preset.replace_prompt {
            *assembled = text.to_string();
            return;
        }
        if assembled.contains(PERSONA_OPEN) {
            return;
        }
        assembled.push_str("\n\n");
        assembled.push_str(&format!("{PERSONA_OPEN}{text}{PERSONA_CLOSE}"));
    }

    /// 系统提示里的 `<collaboration>` 段（[`collab::render`]）。主会话看全貌；子代理的
    /// overlay 预设 id 就是它的角色 id，看自己的组。预设坏了 / 没声明就没有。
    pub fn collab_section(&self) -> Option<String> {
        let preset = self.current();
        if preset.broken.is_some() {
            return None;
        }
        let teams = preset.teams.as_deref().unwrap_or_default();
        let shared = preset.shared_state.as_deref().unwrap_or_default();
        let me = preset.is_role.then_some(preset.id.as_str());
        collab::render(teams, shared, me)
    }

    /// 预设声明里 `role` 属于哪一组（`task` 派它时自动入组）。
    pub fn declared_team(&self, role: &str) -> Option<String> {
        let preset = self.current();
        let teams = preset.teams.as_deref().unwrap_or_default();
        collab::team_of(teams, role).map(|t| t.name.clone())
    }

    /// 现在派得动的角色。写坏的不在里面，见 [`Self::broken_role`]。
    pub fn current_roster(&self) -> IndexMap<String, AgentPreset> {
        self.resync();
        let mut agents = self.current().agents;
        agents.retain(|_, def| def.broken.is_none());
        agents
    }

    /// 派活没点名角色时用哪个：有 `general-purpose` 用它，否则第一个派得动的。
    /// `general-purpose` 写坏了照样回它：派的时候会说清错在哪，不悄悄换成别的角色。
    pub(crate) fn default_role(&self) -> Option<String> {
        const DEFAULT: &str = "general-purpose";
        let roster = self.current_roster();
        if roster.contains_key(DEFAULT) || self.broken_role(DEFAULT).is_some() {
            return Some(DEFAULT.into());
        }
        roster.keys().next().cloned()
    }

    /// 角色 `type_id` 写坏了：错在哪。没这个角色、或它好好的是 `None`。
    pub fn broken_role(&self, type_id: &str) -> Option<String> {
        self.current().agents.get(type_id)?.broken.clone()
    }

    pub fn subagent(&self, type_id: &str) -> Option<AgentPreset> {
        self.current_roster().swap_remove(type_id)
    }

    /// Display name for a roster role (`agents/<id>.yml` `name:`).
    pub fn role_label(&self, type_id: &str) -> Option<String> {
        // `task` 的 `subagent_type: self`：分出来的自己，不在名册上（docs/SUBAGENT-FORK.md 第 2 节）。
        if type_id == "self" {
            return Some("分支".into());
        }
        let preset = self.current();
        let def = preset.agents.get(type_id)?;
        let name = def.name.trim();
        Some(if name.is_empty() {
            type_id.to_string()
        } else {
            name.to_string()
        })
    }

    /// Appended to the model-facing `task` tool so it names this mode's roles.
    pub fn subagent_role_hint(&self) -> String {
        let roster = self.current_roster();
        if roster.is_empty() {
            return format!(
                " This Agent mode has no agents/ roles; add agents/<id>.yml under {}, then call with reload_roster true. To add a new Agent mode (not a role) or change one for the user, follow references/presets.md of the dock-harness skill: ask, show the full draft, write {}/<id>/agent.yml (id [a-z0-9][a-z0-9-]*) only after they confirm, then apply that id with /preset. Do not write ~/.dock/presets/ unless the user asks to save globally.",
                self.workspace_agents_dir(),
                self.workspace_presets_dir()
            );
        }
        let parts: Vec<String> = roster
            .iter()
            .map(|(id, def)| {
                let name = def.name.trim();
                let desc = def.description.trim();
                let head = if name.is_empty() || name == id {
                    id.clone()
                } else {
                    format!("{id} ({name})")
                };
                if desc.is_empty() {
                    head
                } else {
                    format!("{head}: {desc}")
                }
            })
            .collect();
        format!(
            " subagent_type is a role id from this mode's agents/: {}. After writing a new agents/<id>.yml, call task with reload_roster true (no spawn) to refresh the subagent_type enum. Write new roles under {}/. New Agent modes for the user: follow references/presets.md of the dock-harness skill (draft, confirm, then write {}/<id>/agent.yml, id [a-z0-9][a-z0-9-]*), then /preset apply; Han display-name dirs overlay a shipped mode and do not create one. Only ~/.dock/presets/ if the user asks to save globally.",
            parts.join("; "),
            self.workspace_agents_dir(),
            self.workspace_presets_dir()
        )
    }

    /// Workspace-relative `.dock/presets` (not an absolute `{cwd}/…` path).
    /// Same cache key as [`Self::workspace_agents_dir`] (current mode).
    pub fn workspace_presets_dir(&self) -> String {
        self.write_hint_snap().presets_dir
    }

    /// Workspace-relative `.dock/presets/{mode}/agents`.
    pub fn workspace_agents_dir(&self) -> String {
        self.write_hint_snap().agents_dir
    }

    fn write_hint_snap(&self) -> WriteHintSnap {
        let mode = self.current_id();
        {
            let snap = self.write_hint.lock().unwrap();
            if let Some(s) = snap.as_ref() {
                if s.mode == mode {
                    return s.clone();
                }
            }
        }
        let snap = WriteHintSnap {
            mode: mode.clone(),
            presets_dir: ".dock/presets".into(),
            agents_dir: format!(".dock/presets/{mode}/agents"),
        };
        *self.write_hint.lock().unwrap() = Some(snap.clone());
        snap
    }

    /// Re-read `agents/` and list callable `subagent_type` ids.
    /// Used by `task` when `reload_roster` is true.
    pub fn reload_roster_report(&self) -> String {
        self.resync();
        let preset = self.current();
        let mut lines = vec![format!(
            "Reloaded agents/ for mode {} ({}). Next model step's task subagent_type enum:",
            preset.id, preset.name
        )];
        if preset.agents.is_empty() {
            lines.push(format!(
                "(empty roster — add agents/<id>.yml under {}/, then call again. New Agent modes go in {}/<id>/agent.yml then /preset apply that id.)",
                self.workspace_agents_dir(),
                self.workspace_presets_dir()
            ));
        } else {
            for (id, def) in &preset.agents {
                let name = def.name.trim();
                let desc = def.description.trim();
                let line = if name.is_empty() || name == id {
                    if desc.is_empty() {
                        format!("- {id}")
                    } else {
                        format!("- {id}: {desc}")
                    }
                } else if desc.is_empty() {
                    format!("- {id} ({name})")
                } else {
                    format!("- {id} ({name}): {desc}")
                };
                lines.push(match &def.broken {
                    Some(reason) => format!("- {id}: not usable, its file is broken — {reason}"),
                    None => line,
                });
            }
        }
        lines.push("Call task with one of these ids. Do not use a type that is not listed.".into());
        lines.push(format!(
            "New roles go in {}/<type>.yml. New Agent modes go in {}/<id>/agent.yml (id [a-z0-9][a-z0-9-]*), then /preset apply. Do not write ~/.dock/presets/ unless the user asks to save globally.",
            self.workspace_agents_dir(),
            self.workspace_presets_dir()
        ));
        lines.join("\n")
    }

    /// Close the `task` `subagent_type` to the live roster so the sampler
    /// cannot fall back to a trained three-type enum. The roster itself
    /// (roles, descriptions, write paths) rides a history `<system-reminder>`
    /// — see `task::roster_reminder` — so the tool description stays static.
    pub fn bind_spawn_schema(&self, spec: &mut ToolSpec) {
        if spec.name != SPAWN_TOOL_NAME {
            return;
        }
        let roster = self.current_roster();
        // `self`（分出自己）总能用，名册空着也一样。
        let ids: Vec<String> = std::iter::once("self".to_string())
            .chain(roster.keys().cloned())
            .collect();
        if let Some(json) = inject_subagent_type_enum(&spec.parameters_json, &ids) {
            spec.parameters_json = json;
        }
    }

    pub fn replaces_prompt(&self) -> bool {
        let preset = self.current();
        preset.broken.is_none() && preset.replace_prompt
    }

    /// Whether this preset asked for the skills / workflows listings. Only
    /// consulted for child isolates — the main session always gets them.
    pub fn wants_listings(&self) -> bool {
        let preset = self.current();
        preset.broken.is_none() && preset.listings
    }

    fn mutate(
        &self,
        id: &str,
        f: impl FnOnce(&mut AgentPreset) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap();
        {
            let Some(preset) = inner.presets.get_mut(id) else {
                return Err(format!("没有预设 {id}"));
            };
            if preset.broken.is_some() {
                return Err("损坏的预设不能编辑".into());
            }
            f(preset)?;
            if preset.origin == PresetOrigin::Shipped {
                preset.origin = PresetOrigin::User;
            }
        }
        persist_roster(&inner)?;
        persist_preset(&mut inner, id)
    }
}

/// 要改的那个角色。写坏的不给改：落盘会跳过它，改了也留不下。
fn editable_role<'a>(preset: &'a mut AgentPreset, id: &str) -> Result<&'a mut AgentPreset, String> {
    let role = preset
        .agents
        .get_mut(id)
        .ok_or_else(|| format!("没有子代理 {id}"))?;
    match &role.broken {
        Some(reason) => Err(format!("子代理 {id} 的文件写坏了，先改好文件：{reason}")),
        None => Ok(role),
    }
}

/// 照着一份新建之前：里面有写坏的角色就拒。写坏的不落盘，抄过去就没了，分组里还留着它。
fn roles_intact(preset: &AgentPreset) -> Result<(), String> {
    match preset.agents.iter().find(|(_, def)| def.broken.is_some()) {
        Some((id, _)) => Err(format!(
            "预设「{}」的子代理 {id} 文件写坏了，先改好或去掉它再复制",
            preset.name
        )),
        None => Ok(()),
    }
}

/// [`AgentPresets::update`] 的整份内容。子代理名册按 id（`agents/<id>.yml` 的文件名）。
#[derive(Clone, Debug, Default)]
pub struct PresetEdit {
    pub name: String,
    pub description: String,
    pub icon: Option<String>,
    pub order: Option<i64>,
    pub persona: String,
    pub replace_prompt: bool,
    /// `None` = 全部已注册工具；`Some(vec![])` = 不用工具；其余是允许名单。
    pub tools: Option<Vec<String>>,
    /// 常驻工具（全名或 `前缀*`），见 [`AgentPreset::resident_tools`]。
    /// `None` = 保持原样（不认识这个字段的客户端整份写回时不会把它清掉）。
    pub resident_tools: Option<Vec<String>>,
    /// 按需工具，见 [`AgentPreset::on_demand_tools`]。外层 `None` = 保持原样；
    /// `Some(None)` = 不设名单（全部常驻，子代理继承预设的）；`Some(Some(list))` = 这份
    /// 名单，`[]` = 全部常驻。
    pub on_demand_tools: Option<Option<Vec<String>>>,
    /// 技能名单，见 [`AgentPreset::skills`]。外层 `None` = 保持原样；`Some(None)` =
    /// 全部技能；`Some(Some(list))` = 名单。
    pub skills: Option<Option<Vec<String>>>,
    /// MCP 服务名单，见 [`AgentPreset::mcp_servers`]。外层 `None` = 保持原样。
    pub mcp_servers: Option<Option<Vec<String>>>,
    /// 行为插件名单，见 [`AgentPreset::plugins`]。外层 `None` = 保持原样。
    pub plugins: Option<Option<Vec<String>>>,
    /// hooks 开关，见 [`AgentPreset::hooks`]。外层 `None` = 保持原样；`Some(None)` = 默认（跑）。
    pub hooks: Option<Option<bool>>,
    /// 开场示例，见 [`AgentPreset::starters`]。`None` = 保持原样。
    pub starters: Option<Vec<String>>,
    /// 分组，见 [`AgentPreset::teams`]。外层 `None` = 保持原样；`Some(None)` = 不分组；
    /// `Some(Some(list))` = 这份。
    pub teams: Option<Option<Vec<TeamDef>>>,
    /// 共享状态，见 [`AgentPreset::shared_state`]。写法同 `teams`。
    pub shared_state: Option<Option<Vec<SharedState>>>,
    /// 按顺序；id 不能重复。
    pub agents: Vec<(String, AgentPreset)>,
}

/// 开场示例最多几条、每条最多几个字。
pub const MAX_STARTERS: usize = 6;
pub const MAX_STARTER_CHARS: usize = 300;

/// 技能名单的写法：名字，或以 `*` 结尾的前缀（同常驻工具）。
fn check_skills(list: Vec<String>) -> Result<Vec<String>, String> {
    check_resident(list).map_err(|e| e.replace("常驻工具", "技能"))
}

/// MCP 服务名 / 插件 id 的名单：全名，不收通配和空白。
fn check_names(list: Vec<String>, what: &str) -> Result<Vec<String>, String> {
    for entry in &list {
        if entry.contains('*') || entry.chars().any(char::is_whitespace) {
            return Err(format!("{what}要写全名：{entry}"));
        }
    }
    Ok(list)
}

fn check_starters(list: Vec<String>) -> Result<Vec<String>, String> {
    let list: Vec<String> = list
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if list.len() > MAX_STARTERS {
        return Err(format!("开场示例最多 {MAX_STARTERS} 条"));
    }
    if let Some(long) = list.iter().find(|s| s.chars().count() > MAX_STARTER_CHARS) {
        let head: String = long.chars().take(12).collect();
        return Err(format!("开场示例每条最多 {MAX_STARTER_CHARS} 字：{head}…"));
    }
    Ok(list)
}

/// 校验过、规整过的 [`PresetEdit`]（`update` / `create_from` 共用）：写盘前什么都不动。
struct CheckedEdit {
    name: String,
    description: String,
    icon: Option<String>,
    order: Option<i64>,
    persona: String,
    replace_prompt: bool,
    tools: Option<Vec<String>>,
    resident_tools: Option<Vec<String>>,
    on_demand_tools: Option<Option<Vec<String>>>,
    skills: Option<Option<Vec<String>>>,
    mcp_servers: Option<Option<Vec<String>>>,
    plugins: Option<Option<Vec<String>>>,
    hooks: Option<Option<bool>>,
    starters: Option<Vec<String>>,
    teams: Option<Option<Vec<TeamDef>>>,
    shared_state: Option<Option<Vec<SharedState>>>,
    agents: IndexMap<String, AgentPreset>,
}

fn check_edit(edit: PresetEdit) -> Result<CheckedEdit, String> {
    let name = edit.name.trim().to_string();
    if name.is_empty() {
        return Err("预设名不能为空".into());
    }
    if let Some(icon) = &edit.icon {
        check_icon(icon)?;
    }
    if edit.replace_prompt && edit.persona.trim().is_empty() {
        return Err("整份替换系统提示时，角色提示词不能为空".into());
    }
    let mut agents = IndexMap::new();
    for (role, mut def) in edit.agents {
        if agents.contains_key(&role) {
            return Err(format!("子代理 id 重复：{role}"));
        }
        if !valid_agent_type_id(&role) {
            return Err(format!("子代理 id 无效（ascii slug 或 1–16 汉字）: {role}"));
        }
        if def.replace_prompt && def.persona.trim().is_empty() {
            return Err(format!(
                "子代理 {role}：整份替换系统提示时，角色提示词不能为空"
            ));
        }
        if def.name.trim().is_empty() {
            def.name = role.clone();
        }
        def.tools = def.tools.map(dedup);
        def.resident_tools =
            check_resident(dedup(def.resident_tools)).map_err(|e| format!("子代理 {role}：{e}"))?;
        def.on_demand_tools = def
            .on_demand_tools
            .map(|list| check_on_demand(dedup(list)))
            .transpose()
            .map_err(|e| format!("子代理 {role}：{e}"))?;
        agents.insert(role, def);
    }
    // 分组 / 共享状态按这次的名册校验；只传了一样时另一样也照名册过一遍会更严，但
    // 没传的那样保持原样、在 `apply` 里按新名册修剪（删了角色不留悬空的成员）。
    let roles: Vec<String> = agents.keys().cloned().collect();
    let (teams, shared_state) = match (edit.teams, edit.shared_state) {
        (None, None) => (None, None),
        (teams, shared) => {
            let (t, s) = collab::check(
                teams.clone().flatten().unwrap_or_default(),
                shared.clone().flatten().unwrap_or_default(),
                &roles,
            )?;
            (
                teams.map(|outer| outer.map(|_| t)),
                shared.map(|outer| outer.map(|_| s)),
            )
        }
    };
    let list = |v: Option<Option<Vec<String>>>,
                check: &dyn Fn(Vec<String>) -> Result<Vec<String>, String>|
     -> Result<Option<Option<Vec<String>>>, String> {
        v.map(|outer| outer.map(|l| check(dedup(l))).transpose())
            .transpose()
    };
    Ok(CheckedEdit {
        name,
        description: edit.description.trim().to_string(),
        icon: edit.icon,
        order: edit.order,
        persona: edit.persona,
        replace_prompt: edit.replace_prompt,
        tools: edit.tools.map(dedup),
        resident_tools: edit
            .resident_tools
            .map(|l| check_resident(dedup(l)))
            .transpose()?,
        on_demand_tools: list(edit.on_demand_tools, &check_on_demand)?,
        skills: list(edit.skills, &check_skills)?,
        mcp_servers: list(edit.mcp_servers, &|l| check_names(l, "MCP 服务"))?,
        plugins: list(edit.plugins, &|l| check_names(l, "插件"))?,
        hooks: edit.hooks,
        starters: edit.starters.map(check_starters).transpose()?,
        teams,
        shared_state,
        agents,
    })
}

impl CheckedEdit {
    fn apply(self, preset: &mut AgentPreset) {
        preset.name = self.name;
        preset.description = self.description;
        preset.icon = self.icon;
        preset.order = self.order;
        preset.persona = self.persona;
        preset.replace_prompt = self.replace_prompt;
        preset.tools = self.tools;
        if let Some(list) = self.resident_tools {
            preset.resident_tools = list;
        }
        if let Some(list) = self.on_demand_tools {
            preset.on_demand_tools = list;
        }
        if let Some(list) = self.skills {
            preset.skills = list;
        }
        if let Some(list) = self.mcp_servers {
            preset.mcp_servers = list;
        }
        if let Some(list) = self.plugins {
            preset.plugins = list;
        }
        if let Some(on) = self.hooks {
            preset.hooks = on;
        }
        if let Some(list) = self.starters {
            preset.starters = list;
        }
        if let Some(list) = self.teams {
            preset.teams = list;
        }
        if let Some(list) = self.shared_state {
            preset.shared_state = list;
        }
        // 角色的文件在哪一层，认手上这份的，不认编辑带来的：落盘按它决定该不该收掉文件。
        let had = std::mem::replace(&mut preset.agents, self.agents);
        for (role, def) in &mut preset.agents {
            def.origin = had.get(role).map(|old| old.origin).unwrap_or_default();
        }
        prune_collab(preset);
    }
}

/// `dock check preset` 的结果：`errors` 让这份预设加载失败或写不进去，`warnings` 能加载
/// 但多半不是作者想要的（拼错的键被静默忽略、名单里有这台 Dock 没有的工具……）。
#[derive(Clone, Debug, Default)]
pub struct PresetLint {
    pub id: String,
    pub name: String,
    pub roles: Vec<String>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// 定义里认的键，主会话和角色一样。`id` 是旧版写进去的，不起作用也不算写错。
const KEYS: &[&str] = &[
    "id",
    "name",
    "description",
    "persona",
    "replace_prompt",
    "tools",
    "resident_tools",
    "on_demand_tools",
    "read_only",
    "skills",
    "mcp_servers",
    "plugins",
    "hooks",
    "listings",
    "keep_alive",
    "model",
    "effort",
    "order",
    "icon",
    "starters",
    "teams",
    "shared_state",
    "subagents",
];
/// 写在 `agent.yml` 里现在不起作用的：只在被派出去时有用。
const SPAWNED_ONLY_KEYS: &[&str] = &["listings", "keep_alive", "model", "effort"];
/// 写在 `agents/<id>.yml` 里不起作用的：说的是主会话，或派它的那一整组。
const MAIN_ONLY_KEYS: &[&str] = &[
    "order",
    "icon",
    "starters",
    "teams",
    "shared_state",
    "subagents",
];

/// 一份定义里不起作用的键，各带一句为什么。`idle` 是写在这个位置没用的那几个。
fn idle_keys(raw: &str, idle: &[&str], why: &str) -> Result<Vec<(String, String)>, String> {
    let value: serde_yaml::Value =
        serde_yaml::from_str(raw).map_err(|e| format!("不是合法 YAML：{e}"))?;
    let Some(map) = value.as_mapping() else {
        return Err("YAML 顶层必须是字段映射".into());
    };
    Ok(map
        .keys()
        .filter_map(|k| k.as_str())
        .filter_map(|k| {
            let why = if idle.contains(&k) {
                format!("在这里不起作用：{why}")
            } else if k == "agents" {
                "不认识：子代理写在 agents/<id>.yml，不写进 agent.yml".into()
            } else if !KEYS.contains(&k) {
                "不认识（拼错了？会被静默忽略）".into()
            } else {
                return None;
            };
            Some((k.to_string(), why))
        })
        .collect())
}

/// 检查一个预设目录（`<presets>/<id>/agent.yml` + `agents/*.yml`），和 Dock 加载、
/// 保存时同一套规则（[`check_edit`]、[`collab::check`]），外加几条「能加载但多半写错了」
/// 的提醒。`live_tools` 是这台 Dock 的工具名（MCP 的不在里面，MCP 用 `mcp_servers` 管）；
/// 给空就不查工具名。不写盘。
pub fn lint_preset_dir(dir: &Path, live_tools: &[String]) -> PresetLint {
    let id = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    let mut lint = PresetLint {
        id: id.clone(),
        ..PresetLint::default()
    };
    let shipped_by_name = SHIPPED
        .iter()
        .map(parse_shipped_mode)
        .find(|p| p.name == id)
        .map(|p| p.id);
    if !valid_id(&id) && shipped_by_name.is_none() {
        lint.errors.push(format!(
            "目录名就是预设 id：{id:?} 不合法（小写字母、数字、-，字母或数字开头，最长 32）"
        ));
    }
    let base_id = shipped_by_name.clone().unwrap_or_else(|| id.clone());
    let shipped = parse_shipped(&base_id);
    let agent_path = dir.join(AGENT_FILE);
    match std::fs::read_to_string(&agent_path) {
        Ok(raw) => match idle_keys(&raw, SPAWNED_ONLY_KEYS, "只有被派出去的 agent 才看它")
        {
            Err(e) => {
                lint.errors.push(format!("agent.yml {e}"));
                return lint;
            }
            Ok(keys) => {
                for (k, why) in keys {
                    lint.warnings.push(format!("agent.yml 的 `{k}` {why}"));
                }
            }
        },
        // 改内置的可以只有 `agents/`。
        Err(_) if shipped.is_some() && dir.join(AGENTS_DIR).is_dir() => {}
        Err(_) => {
            lint.errors.push(format!(
                "没有 {}（预设就是这个目录里的 agent.yml）",
                agent_path.display()
            ));
            return lint;
        }
    }
    // 改内置的只写了几项：叠到内置的上面再检查，没写的不算漏。
    let preset =
        read_mode_dir(dir)
            .unwrap_or_default()
            .onto(shipped.as_ref(), &base_id, PresetOrigin::User);
    if let Some(e) = &preset.broken {
        lint.errors.push(format!("agent.yml {e}"));
        return lint;
    }
    lint.name = preset.name.clone();
    let mut agents: Vec<(String, AgentPreset)> = Vec::new();
    let agents_dir = dir.join(AGENTS_DIR);
    if agents_dir.is_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&agents_dir)
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        files.sort();
        for path in files {
            let Some(stem) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            if path.extension().and_then(|e| e.to_str()) != Some("yml") {
                if path.is_file() {
                    lint.warnings.push(format!(
                        "agents/{} 不是 .yml，不会被当成子代理",
                        path.file_name().and_then(|n| n.to_str()).unwrap_or("?")
                    ));
                }
                continue;
            }
            if !valid_agent_type_id(&stem) {
                lint.errors.push(format!(
                    "子代理文件名就是它的 id：{stem:?} 不合法（ascii slug 或 1–16 个汉字），不会被加载"
                ));
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                lint.errors.push(format!("读不了 agents/{stem}.yml"));
                continue;
            };
            let Some(def) = preset.agents.get(&stem).cloned() else {
                continue;
            };
            if let Some(e) = &def.broken {
                lint.errors
                    .push(format!("agents/{stem}.yml {e}——这个角色派不出去"));
                continue;
            }
            let idle = idle_keys(&text, MAIN_ONLY_KEYS, "写在 agent.yml 里才算数");
            for (k, why) in idle.unwrap_or_default() {
                lint.warnings
                    .push(format!("agents/{stem}.yml 的 `{k}` {why}"));
            }
            agents.push((stem, def));
        }
    }
    // 目录里有文件的角色逐个提醒（`agents`）；整份的规矩看叠好之后的全部角色。
    let mut all = preset.agents.clone();
    all.retain(|_, def| def.broken.is_none());
    lint.roles = all.keys().cloned().collect();
    let edit = PresetEdit {
        name: preset.name.clone(),
        description: preset.description.clone(),
        icon: preset.icon.clone(),
        order: preset.order,
        persona: preset.persona.clone(),
        replace_prompt: preset.replace_prompt,
        tools: preset.tools.clone(),
        resident_tools: Some(preset.resident_tools.clone()),
        on_demand_tools: Some(preset.on_demand_tools.clone()),
        skills: Some(preset.skills.clone()),
        mcp_servers: Some(preset.mcp_servers.clone()),
        plugins: Some(preset.plugins.clone()),
        hooks: Some(preset.hooks),
        starters: Some(preset.starters.clone()),
        teams: preset.teams.clone().map(Some),
        shared_state: preset.shared_state.clone().map(Some),
        agents: all.clone().into_iter().collect(),
    };
    if let Err(e) = check_edit(edit) {
        lint.errors.push(e);
    }
    // 下面是能加载、但多半写错了的。
    let writers = all.values().any(|def| !def.read_only);
    for path in preset
        .shared_state
        .iter()
        .flatten()
        .filter_map(|s| s.path.as_deref())
        .filter(|_| writers)
    {
        lint.warnings.push(format!(
            "shared_state 的文件 `{path}` 在 git 项目里不共享：能写的角色各在自己的工作树里，写的是自己那份。换成 memory（记忆笔记）"
        ));
    }
    let shipped_tools: Vec<String> = SHIPPED
        .iter()
        .flat_map(|mode| parse_shipped_mode(mode).tools.unwrap_or_default())
        .collect();
    let known = |name: &str| {
        live_tools.is_empty()
            || live_tools.iter().any(|t| t == name)
            || name.starts_with("mcp_")
            || DISCOVERY_TOOL_NAMES.contains(&name)
            // 开着才登记的（记忆关着时的 memory_*、没登录 Grok 的 x_search）：内置预设里有就不算写错。
            || shipped_tools.iter().any(|t| t == name)
    };
    let mut check_tools = |who: &str,
                           def_tools: &Option<Vec<String>>,
                           on_demand: &Option<Vec<String>>| {
        if let Some(tools) = def_tools {
            for t in tools {
                if !known(t) {
                    lint.warnings.push(format!(
                        "{who} 的 tools 里 `{t}` 不是这台 Dock 的工具名（照别的产品写的？）；MCP 工具不写进 tools，用 mcp_servers"
                    ));
                }
            }
            if let Some(list) = on_demand {
                for entry in list {
                    let covered = if let Some(prefix) = entry.strip_suffix('*') {
                        tools.iter().any(|t| t.starts_with(prefix)) || entry.starts_with("mcp_")
                    } else {
                        tools.contains(entry)
                    };
                    if !covered {
                        lint.warnings.push(format!(
                            "{who} 的 on_demand_tools 里 `{entry}` 不在它的 tools 允许名单里：叫不动，白占地方"
                        ));
                    }
                }
            }
        }
    };
    check_tools("agent.yml", &preset.tools, &preset.on_demand_tools);
    for (role, def) in &agents {
        check_tools(
            &format!("agents/{role}.yml"),
            &def.tools,
            &def.on_demand_tools,
        );
    }
    for (role, def) in &agents {
        if let Some(model) = def
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            if !is_agent_model(model) {
                lint.warnings.push(format!(
                    "agents/{role}.yml 的 model `{model}` 不在 config.toml 的模型目录里：这个角色会跟派它的会话用同一个模型"
                ));
            }
        }
    }
    if !all.is_empty()
        && preset
            .tools
            .as_ref()
            .is_some_and(|t| !t.iter().any(|x| x == SPAWN_TOOL_NAME))
    {
        lint.warnings
            .push("有子代理，但 agent.yml 的 tools 里没有 task：主代理派不出它们".into());
    }
    for (role, def) in &agents {
        if def
            .tools
            .as_ref()
            .is_some_and(|t| !t.iter().any(|x| x == "send_message"))
        {
            lint.warnings.push(format!(
                "agents/{role}.yml 没给 send_message：它没法向主代理回报阶段进度（只剩回合结束通知）"
            ));
        }
        if def.persona.trim().is_empty() {
            lint.warnings
                .push(format!("agents/{role}.yml 没写 persona"));
        }
        if def.description.trim().is_empty() {
            lint.warnings.push(format!(
                "agents/{role}.yml 没写 description：主代理按它决定派给谁"
            ));
        }
    }
    lint
}

/// 不管预设怎么写都在场的发现工具（MCP 客户端登记，离线检查的树里没有）。
const DISCOVERY_TOOL_NAMES: &[&str] =
    &["search_tool", "use_tool", "list_resources", "read_resource"];

/// 名册改了而分组 / 共享状态没跟着传：去掉已经不在名册里的成员、写入人，成员不到
/// 两个的组整组去掉，免得系统提示里讲一个派不出来的角色。
fn prune_collab(preset: &mut AgentPreset) {
    let roles: HashSet<String> = preset.agents.keys().cloned().collect();
    if let Some(teams) = preset.teams.as_mut() {
        for t in teams.iter_mut() {
            t.members.retain(|m| roles.contains(m));
            if t.hub.as_ref().is_some_and(|h| !t.members.contains(h)) {
                t.hub = None;
            }
        }
        teams.retain(|t| t.members.len() >= 2);
    }
    if let Some(shared) = preset.shared_state.as_mut() {
        for s in shared.iter_mut() {
            if s.owner
                .as_ref()
                .is_some_and(|o| o != collab::MAIN_OWNER && !roles.contains(o))
            {
                s.owner = None;
            }
        }
    }
}

/// 内置预设自带的子代理 id（不是内置预设为空）。这些角色在覆盖层里删不掉。
pub fn shipped_roles(id: &str) -> Vec<String> {
    parse_shipped(id)
        .map(|p| p.agents.keys().cloned().collect())
        .unwrap_or_default()
}

fn check_icon(icon: &str) -> Result<(), String> {
    let ok = !icon.is_empty()
        && icon.len() <= 40
        && icon
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(format!("图标名不合法：{icon}"))
    }
}

/// 常驻工具的写法：全名，或以 `*` 结尾的前缀。不收单独的 `*`（等于把整个按需目录
/// 塞回工具表），也不收中间带 `*` 的。
fn check_resident(list: Vec<String>) -> Result<Vec<String>, String> {
    for entry in &list {
        let body = entry.strip_suffix('*').unwrap_or(entry);
        if body.is_empty() {
            return Err("常驻工具不能只写 *，请写前缀，如 mcp_browser__*".into());
        }
        if body.contains('*') || body.chars().any(char::is_whitespace) {
            return Err(format!(
                "常驻工具写法不对：{entry}（全名，或以 * 结尾的前缀）"
            ));
        }
    }
    Ok(list)
}

/// `name` 命中常驻名单吗：全名相等，或命中 `前缀*`。单独的 `*` 不算。
pub fn resident_matches(list: &[String], name: &str) -> bool {
    list.iter().any(|entry| match entry.strip_suffix('*') {
        Some(prefix) => !prefix.is_empty() && name.starts_with(prefix),
        None => entry == name,
    })
}

/// 默认预设（`code`）不准、所以没列进它按需名单的低频工具。从零新建的预设
/// `tools` 省略 = 全部工具，它们要补进按需名单，不然全挤在工具表上。
const SEED_EXTRA_ON_DEMAND: [&str; 2] = ["scheduler_*", "cordis_*"];

/// 从零新建的预设先抄一份默认预设（`code`）的按需名单（加上
/// [`SEED_EXTRA_ON_DEMAND`]），写进它自己的 YAML：不抄的话 `tools` 省略 = 全部工具，
/// 低频的全挤在工具表上。
fn seed_on_demand() -> Option<Vec<String>> {
    let mut list = parse_shipped(DEFAULT_PRESET_ID).and_then(|p| p.on_demand_tools)?;
    for extra in SEED_EXTRA_ON_DEMAND {
        if !list.iter().any(|e| e == extra) {
            list.push(extra.to_string());
        }
    }
    Some(list)
}

/// 按需工具的发现口自己永远常驻：藏起来就再也找不回别的工具。
fn is_discovery_tool(name: &str) -> bool {
    name == "search_tool" || name == "use_tool"
}

/// 按需名单的写法同常驻名单；另外不收会盖住发现口本身的条目（`search_tool`、`se*`）。
fn check_on_demand(list: Vec<String>) -> Result<Vec<String>, String> {
    let list = check_resident(list).map_err(|e| e.replace("常驻工具", "按需工具"))?;
    for entry in &list {
        let one = std::slice::from_ref(entry);
        if resident_matches(one, "search_tool") || resident_matches(one, "use_tool") {
            return Err(format!("search_tool / use_tool 不能设成按需：{entry}"));
        }
    }
    Ok(list)
}

fn dedup(list: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    list.into_iter()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty() && seen.insert(n.clone()))
        .collect()
}

pub fn blocked_tool_message() -> &'static str {
    BLOCKED
}

pub fn is_shipped(id: &str) -> bool {
    SHIPPED.iter().any(|m| m.id == id)
}

/// 根会话的预设层：`~/.dock/presets` + 启动目录的 `.dock/presets`。
fn default_layers() -> (PathBuf, Option<PathBuf>) {
    let user = dock_base::config::dock_home().join("presets");
    let project = std::env::current_dir()
        .ok()
        .map(|cwd| cwd.join(".dock").join("presets"));
    (user, project)
}

/// 挂 `"agentPresets"`。人设、协作方式怎么进系统提示不在这里：那是自带的 `system-prompt`
/// 插件的策略（读 `host.view("preset")`，docs/HARNESS-POLICY.md）。
pub fn agent_presets() -> Plugin {
    plugin("agent-presets", Inject::new(), |ctx, _: &()| {
        let (user, project) = default_layers();
        Ok(Some(ctx.provide(
            AGENT_PRESETS,
            AgentPresets::load_layers(user, project),
        )?))
    })
}

/// 一份定义文件里写了哪几项；写坏了是错在哪（带行号）。
type Written = Result<serde_yaml::Mapping, String>;

fn parse_fields(raw: &str) -> Written {
    let fields = match serde_yaml::from_str::<serde_yaml::Value>(raw) {
        Ok(serde_yaml::Value::Mapping(map)) => map,
        Ok(_) => return Err("YAML 必须是预设字段的映射".into()),
        Err(e) => return Err(format!("不是合法 YAML: {e}")),
    };
    // 按原文过一遍类型：合并之后再报就说不出是第几行了。
    match serde_yaml::from_str::<AgentPreset>(raw) {
        Ok(_) => Ok(fields),
        Err(e) => Err(format!("字段写法不对：{e}")),
    }
}

/// 没有这个文件是 `None`。有却读不出来（没权限、不是 UTF-8）算写坏：当它不存在的话，下层同名
/// 的那份会顶上来，用户以为自己的在生效。
fn read_fields(path: &Path) -> Option<Written> {
    match std::fs::read_to_string(path) {
        Ok(raw) => Some(parse_fields(&raw)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(Err(format!("文件读不出来：{e}"))),
    }
}

fn from_fields(written: Written, id: &str, origin: PresetOrigin) -> AgentPreset {
    let read = written.and_then(|fields| {
        serde_yaml::from_value::<AgentPreset>(fields.into())
            .map_err(|e| format!("字段写法不对：{e}"))
    });
    let mut preset = match read {
        Ok(preset) => preset,
        Err(reason) => AgentPreset {
            broken: Some(reason),
            ..AgentPreset::new(id)
        },
    };
    preset.id = id.to_string();
    preset.origin = origin;
    if preset.name.trim().is_empty() {
        preset.name = id.to_string();
    }
    preset
}

fn parse_yaml_preset(raw: &str, id: &str, origin: PresetOrigin) -> AgentPreset {
    from_fields(parse_fields(raw), id, origin)
}

/// 一层里的一个预设目录：`agent.yml` 和 `agents/*.yml` 各写了什么。
#[derive(Default)]
struct ModeFiles {
    agent: Option<Written>,
    roles: IndexMap<String, Written>,
}

impl ModeFiles {
    /// 叠到下层的那一份上（没有下层就是它自己）。
    fn onto(self, below: Option<&AgentPreset>, id: &str, origin: PresetOrigin) -> AgentPreset {
        let whole = matches!(&self.agent, Some(Ok(fields)) if overlay::is_whole_copy(fields));
        let lay = |written: Written, below: Option<&AgentPreset>, id: &str| {
            let written = written.map(|fields| match below.filter(|b| b.broken.is_none()) {
                Some(below) => overlay::onto(below, &fields, whole),
                None => fields,
            });
            from_fields(written, id, origin)
        };
        let mut agents = below.map(|b| b.agents.clone()).unwrap_or_default();
        for (role, written) in self.roles {
            let def = lay(written, agents.get(&role), &role);
            agents.insert(role, def);
        }
        // 只有 `agents/`、没有 `agent.yml`：主会话那半原样是下层的。
        let agent = self.agent.unwrap_or_else(|| Ok(Default::default()));
        AgentPreset {
            agents,
            ..lay(agent, below, id)
        }
    }
}

fn parse_shipped(id: &str) -> Option<AgentPreset> {
    SHIPPED.iter().find(|m| m.id == id).map(parse_shipped_mode)
}

fn parse_shipped_mode(mode: &ShippedMode) -> AgentPreset {
    let mut preset = parse_yaml_preset(mode.agent, mode.id, PresetOrigin::Shipped);
    for (tid, raw) in mode.agents {
        let def = parse_yaml_preset(raw, tid, PresetOrigin::Shipped);
        preset.agents.insert((*tid).to_string(), def);
    }
    preset
}

/// 能派给 agent 用的模型：在目录里，而且不是只给智能授权做判断的那种。
pub(crate) fn is_agent_model(id: &str) -> bool {
    dock_base::config::lookup_model(id).is_some_and(|m| !m.decision)
}

fn shipped_presets() -> IndexMap<String, AgentPreset> {
    SHIPPED
        .iter()
        .map(|mode| (mode.id.to_string(), parse_shipped_mode(mode)))
        .collect()
}

fn load_inner(user_dir: PathBuf, project_dir: Option<PathBuf>) -> Inner {
    let mut presets = shipped_presets();
    let mut current = DEFAULT_PRESET_ID.to_string();
    let mut migrated = false;
    if user_dir.is_dir() {
        if let Some(c) = read_roster(&user_dir) {
            current = c;
        }
        migrated |= migrate_legacy_toml(&user_dir, &mut presets);
        if user_dir.join("roster.toml").is_file() {
            migrated = true;
        }
        load_dir(&user_dir, PresetOrigin::User, &mut presets);
    }
    if let Some(project) = project_dir.as_ref() {
        if project.is_dir() {
            if let Some(c) = read_roster(project) {
                current = c;
            }
            load_dir(project, PresetOrigin::Project, &mut presets);
        }
    }
    sort_presets(&mut presets);
    if current == "default" || !presets.contains_key(&current) {
        current = DEFAULT_PRESET_ID.into();
    }
    let mut inner = Inner {
        user_dir,
        project_dir,
        current,
        presets,
        persist: true,
    };
    if migrated {
        let _ = persist_roster(&inner);
        for id in inner
            .presets
            .iter()
            .filter(|(_, p)| p.origin == PresetOrigin::User && p.broken.is_none())
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>()
        {
            let _ = persist_preset(&mut inner, &id);
        }
    }
    inner
}

fn load_dir(dir: &Path, origin: PresetOrigin, presets: &mut IndexMap<String, AgentPreset>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut alias_dirs: Vec<PathBuf> = Vec::new();
    for path in entries.flatten().map(|e| e.path()) {
        if path.is_dir() {
            match path.file_name().and_then(|s| s.to_str()) {
                Some(name) if valid_id(name) => dirs.push(path),
                Some(name) if is_display_name_dir(name) => alias_dirs.push(path),
                _ => {}
            }
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) == Some("yml")
            && path.file_stem().and_then(|s| s.to_str()) != Some("roster")
        {
            files.push(path);
        }
    }
    files.sort();
    dirs.sort();
    for path in files {
        let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !valid_id(id) {
            continue;
        }
        if dir.join(id).is_dir() {
            continue;
        }
        let files = ModeFiles {
            agent: read_fields(&path),
            ..ModeFiles::default()
        };
        absorb(presets, id, files, origin);
    }
    for path in dirs {
        let Some(id) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(files) = read_mode_dir(&path) {
            absorb(presets, id, files, origin);
        }
    }
    alias_dirs.sort();
    for path in alias_dirs {
        let Some(label) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(target) = preset_id_for_display_name(presets, label) else {
            continue;
        };
        if let Some(files) = read_mode_dir(&path) {
            absorb(presets, &target, files, origin);
        }
    }
}

fn is_display_name_dir(name: &str) -> bool {
    !valid_id(name) && valid_agent_type_id(name)
}

fn preset_id_for_display_name(
    presets: &IndexMap<String, AgentPreset>,
    label: &str,
) -> Option<String> {
    let mut fallback = None;
    for (id, preset) in presets {
        if preset.name != label {
            continue;
        }
        if is_shipped(id) {
            return Some(id.clone());
        }
        fallback = Some(id.clone());
    }
    fallback
}

fn absorb(
    presets: &mut IndexMap<String, AgentPreset>,
    id: &str,
    files: ModeFiles,
    origin: PresetOrigin,
) {
    let mut preset = files.onto(presets.get(id), id, origin);
    ensure_mcp_discovery_tools(id, &mut preset);
    presets.insert(id.to_string(), preset);
}

/// 目录里没有 `agent.yml` 也没有 `agents/` 是 `None`。
fn read_mode_dir(dir: &Path) -> Option<ModeFiles> {
    let agents_dir = dir.join(AGENTS_DIR);
    let agent = read_fields(&dir.join(AGENT_FILE));
    if agent.is_none() && !agents_dir.is_dir() {
        return None;
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&agents_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("yml"))
        .collect();
    files.sort();
    let roles = files
        .iter()
        .filter_map(|path| {
            let role = path.file_stem()?.to_str()?;
            let written = read_fields(path).filter(|_| valid_agent_type_id(role))?;
            Some((role.to_string(), written))
        })
        .collect();
    Some(ModeFiles { agent, roles })
}

fn migrate_legacy_toml(dir: &Path, presets: &mut IndexMap<String, AgentPreset>) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut found = false;
    for path in entries.flatten().map(|e| e.path()) {
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        if path.file_stem().and_then(|s| s.to_str()) == Some("roster") {
            continue;
        }
        let Some(mut preset) = read_toml_preset(&path) else {
            continue;
        };
        found = true;
        preset.origin = PresetOrigin::User;
        presets.insert(preset.id.clone(), preset);
    }
    found
}

fn read_toml_preset(path: &Path) -> Option<AgentPreset> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut preset: AgentPreset = toml::from_str(&raw).ok()?;
    if preset.id.trim().is_empty() {
        preset.id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(DEFAULT_PRESET_ID)
            .to_string();
    }
    if !valid_id(&preset.id) {
        return None;
    }
    if preset.name.trim().is_empty() {
        preset.name = preset.id.clone();
    }
    preset.broken = None;
    Some(preset)
}

fn read_roster(dir: &Path) -> Option<String> {
    let yml = dir.join(ROSTER_FILE);
    if let Ok(raw) = std::fs::read_to_string(&yml) {
        if let Ok(roster) = serde_yaml::from_str::<RosterFile>(&raw) {
            if !roster.current.trim().is_empty() {
                return Some(roster.current);
            }
        }
    }
    let toml_path = dir.join("roster.toml");
    if let Ok(raw) = std::fs::read_to_string(toml_path) {
        #[derive(Deserialize)]
        struct Legacy {
            current: String,
        }
        if let Ok(roster) = toml::from_str::<Legacy>(&raw) {
            if !roster.current.trim().is_empty() {
                return Some(roster.current);
            }
        }
    }
    None
}

fn persist_roster(inner: &Inner) -> Result<(), String> {
    if !inner.persist {
        return Ok(());
    }
    std::fs::create_dir_all(&inner.user_dir).map_err(|e| e.to_string())?;
    let roster = serde_yaml::to_string(&RosterFile {
        current: inner.current.clone(),
    })
    .map_err(|e| e.to_string())?;
    std::fs::write(inner.user_dir.join(ROSTER_FILE), roster).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(inner.user_dir.join("roster.toml"));
    Ok(())
}

/// 这个预设写在 `origin` 那一层时，它下面一层是什么样。没有下层（自己新建的）是 `None`。
fn layer_below(inner: &Inner, id: &str, origin: PresetOrigin) -> Option<AgentPreset> {
    let mut presets = shipped_presets();
    if origin == PresetOrigin::Project && inner.project_dir.is_some() {
        load_dir(&inner.user_dir, PresetOrigin::User, &mut presets);
    }
    presets.swap_remove(id).filter(|p| p.broken.is_none())
}

/// 落盘。有下层的只写和它不一样的几项（[`overlay::changes`]），没有的写整份。
fn persist_preset(inner: &mut Inner, id: &str) -> Result<(), String> {
    if !inner.persist {
        return Ok(());
    }
    let Some(mut preset) = inner.presets.get(id).cloned() else {
        return Ok(());
    };
    if preset.broken.is_some() || preset.origin == PresetOrigin::Shipped {
        return Ok(());
    }
    let dest = file_path(inner, &preset);
    let agents_dir = dest.with_file_name(AGENTS_DIR);
    std::fs::create_dir_all(&agents_dir).map_err(|e| e.to_string())?;
    let below = layer_below(inner, id, preset.origin);
    let to_write = |now: &AgentPreset, below: Option<&AgentPreset>| match below {
        Some(below) => overlay::changes(below, now),
        None => overlay::fields(now),
    };
    let write = |path: &Path, head: &str, fields: serde_yaml::Mapping| {
        let body = serde_yaml::to_string(&fields).map_err(|e| e.to_string())?;
        std::fs::write(path, format!("{head}{body}")).map_err(|e| e.to_string())
    };
    write(&dest, FILE_HEADER, to_write(&preset, below.as_ref()))?;
    let _ = std::fs::remove_file(dest.with_extension("toml"));
    let _ = std::fs::remove_file(legacy_yml(inner, &preset));
    let _ = std::fs::remove_file(legacy_yml(inner, &preset).with_extension("toml"));
    let origin = preset.origin;
    // 写坏的那份原样留着让人改，不拿空的盖掉。
    for (role, def) in preset.agents.iter_mut().filter(|(_, d)| d.broken.is_none()) {
        let path = agents_dir.join(format!("{role}.yml"));
        let same = below
            .as_ref()
            .and_then(|b| b.agents.get(role))
            .filter(|b| b.broken.is_none());
        let fields = to_write(def, same);
        if same.is_some() && fields.is_empty() {
            // 和下层一样，不用留文件。只删这一层里认得的那份：手写了还没重读的，内存里还是
            // 下层的样子，别当成多余的删掉。
            if def.origin == origin {
                let _ = std::fs::remove_file(path);
            }
            continue;
        }
        write(&path, "", fields)?;
        def.origin = origin;
    }
    // Do NOT wipe agents/*.yml missing from memory: handwritten roles that
    // were never reload_roster'd must survive /preset edits of the same mode.
    // Explicit delete_subagent removes that role's file instead.
    inner.presets.insert(id.to_string(), preset);
    Ok(())
}

fn file_path(inner: &Inner, preset: &AgentPreset) -> PathBuf {
    base_dir(inner, preset).join(&preset.id).join(AGENT_FILE)
}

fn legacy_yml(inner: &Inner, preset: &AgentPreset) -> PathBuf {
    base_dir(inner, preset).join(format!("{}.yml", preset.id))
}

fn base_dir<'a>(inner: &'a Inner, preset: &AgentPreset) -> &'a Path {
    match preset.origin {
        PresetOrigin::Project => inner
            .project_dir
            .as_ref()
            .unwrap_or(&inner.user_dir)
            .as_path(),
        _ => inner.user_dir.as_path(),
    }
}

/// New modes (`/preset` n / d) land in the workspace when a project layer exists.
/// Editing a shipped preset via the canvas still flips origin to User overlay.
fn persist_origin(inner: &Inner) -> PresetOrigin {
    if inner.project_dir.is_some() {
        PresetOrigin::Project
    } else {
        PresetOrigin::User
    }
}

fn sort_presets(presets: &mut IndexMap<String, AgentPreset>) {
    let mut items: Vec<_> = presets.drain(..).collect();
    items.sort_by(|a, b| {
        match (a.1.order, b.1.order) {
            (Some(x), Some(y)) if x != y => return x.cmp(&y),
            (Some(_), None) => return std::cmp::Ordering::Less,
            (None, Some(_)) => return std::cmp::Ordering::Greater,
            _ => {}
        }
        match (shipped_index(&a.0), shipped_index(&b.0)) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.0.cmp(&b.0),
        }
    });
    for (k, v) in items {
        presets.insert(k, v);
    }
}

fn shipped_index(id: &str) -> Option<usize> {
    SHIPPED.iter().position(|m| m.id == id)
}

/// 名册里所有工具白名单的快照。见 [`AgentPresets::universal_tools`]。
///
/// 存在的理由是前缀缓存：子代理那张工具表是主会话那张按角色白名单过滤出来的，
/// 被过滤掉的项若散落在数组中间，序列化出来的 `tools` 就会从第一个缺口处和主会话
/// 分叉。而 tools 排在整份 prompt 的最前面，一分叉，后面**整段**都得重算——这正是
/// 每个子代理第一次调用要整份满价的原因。把「到处都允许」的排前面，子代理的数组
/// 就成了主会话数组的真前缀，公共头能整段命中。
#[derive(Clone, Default)]
pub struct UniversalTools {
    lists: Vec<Vec<String>>,
}

impl UniversalTools {
    /// 名册里每一份白名单都放行这个工具？没有任何白名单时全都算（那时本来就没人
    /// 过滤，顺序维持原样）。
    pub fn allows_everywhere(&self, name: &str) -> bool {
        // `task` 例外：它的 schema 由 `bind_spawn_schema` 按当前名册改写，内容
        // 本身就随预设变，排在前面反而把分叉点提前了。
        if name == SPAWN_TOOL_NAME {
            return false;
        }
        self.lists.iter().all(|allow| tool_allowed(allow, name))
    }
}

fn tool_allowed(allow: &[String], name: &str) -> bool {
    if allow.iter().any(|n| n == name) {
        return true;
    }
    // `report` 已并进 `send_message`（子→父同一颗工具）。用户写过的
    // `agents/<type>.yml` 里还留着旧名，照旧名放行，免得升级后子代理回不了话。
    (name == "run_terminal_cmd" && allow.iter().any(|n| n == "bash"))
        || (name == "send_message" && allow.iter().any(|n| n == "report"))
}

/// Overlay YAML snapshots an allowlist. When crate adds `search_tool` /
/// `use_tool` / `list_resources` / `read_resource`, stale user/project copies
/// would otherwise hide them from `/preset` and `allows()`. Skip `minimal`
/// and explicit empty lists.
fn ensure_mcp_discovery_tools(id: &str, preset: &mut AgentPreset) {
    if id == MINIMAL_PRESET_ID {
        return;
    }
    if !SHIPPED.iter().any(|m| m.id == id) {
        return;
    }
    append_mcp_discovery(&mut preset.tools);
    for def in preset.agents.values_mut() {
        append_mcp_discovery(&mut def.tools);
    }
}

fn append_mcp_discovery(tools: &mut Option<Vec<String>>) {
    let Some(list) = tools else {
        return;
    };
    if list.is_empty() {
        return;
    }
    for name in [
        crate::tools::mcp::SEARCH_TOOL_NAME,
        crate::tools::mcp::USE_TOOL_NAME,
        crate::tools::mcp::LIST_RESOURCES_NAME,
        crate::tools::mcp::READ_RESOURCE_NAME,
    ] {
        if !list.iter().any(|t| t == name) {
            list.push(name.to_string());
        }
    }
}

/// 新预设的 id：`custom`、`custom-2`……第一个**内存里和磁盘上都没被占**的。
///
/// 只看内存不够：TUI 和桌面 GUI 两个 Dock 共用 `~/.dock`，各自只认得启动时读到的
/// 预设，会各起一个 `custom` 写进同一个目录，后写的盖掉先写的。落盘的那层用
/// `create_dir`（不是 `_all`）原子地占住 `<层>/<id>/`，占不到就换下一个。
fn mint_id(inner: &Inner, origin: PresetOrigin) -> Result<String, String> {
    let candidates = std::iter::once("custom".to_string())
        .chain((2..10_000).map(|n| format!("custom-{n}")))
        .chain(std::iter::once(format!(
            "custom-{}",
            uuid::Uuid::now_v7().as_simple()
        )));
    let base = match origin {
        PresetOrigin::Project => inner.project_dir.as_ref().unwrap_or(&inner.user_dir),
        _ => &inner.user_dir,
    };
    for id in candidates {
        if inner.presets.contains_key(&id) {
            continue;
        }
        if !inner.persist {
            return Ok(id);
        }
        // 老布局 `<层>/<id>.yml` 也算占用。
        if base.join(format!("{id}.yml")).exists() {
            continue;
        }
        std::fs::create_dir_all(base).map_err(|e| e.to_string())?;
        match std::fs::create_dir(base.join(&id)) {
            Ok(()) => return Ok(id),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("找不到空闲的预设 id".into())
}

fn mint_role_id(agents: &IndexMap<String, AgentPreset>) -> String {
    if !agents.contains_key("role") {
        return "role".into();
    }
    for n in 2..10_000 {
        let id = format!("role-{n}");
        if !agents.contains_key(&id) {
            return id;
        }
    }
    format!("role-{}", uuid::Uuid::now_v7().as_simple())
}

/// 预设叠加的说明（docs/SUBAGENT-FORK.md 2.1）：`intro` 一句说明为什么叠加，接着是人设和可用工具。
/// 追加在历史后面，不动前缀；工具的硬约束不靠它，由预设在执行时卡。
pub fn overlay_text(intro: &str, preset: &AgentPreset) -> String {
    let mut text = format!("<system-reminder>\n{intro}");
    if !preset.persona.trim().is_empty() {
        text.push_str("\n\n");
        text.push_str(preset.persona.trim());
    }
    match &preset.tools {
        Some(tools) => {
            text.push_str("\n\nTools you may use from now on: ");
            text.push_str(&tools.join(", "));
            text.push_str(". Calls to any other tool are refused.");
        }
        None => text.push_str("\n\nYou may use every tool you see."),
    }
    if preset.read_only {
        text.push_str(" You are read-only from now on: do not modify files or state.");
    }
    text.push_str("\n</system-reminder>");
    text
}

fn inject_subagent_type_enum(parameters_json: &str, ids: &[String]) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    let mut v: Value = serde_json::from_str(parameters_json).ok()?;
    let field = v
        .get_mut("properties")?
        .get_mut("subagent_type")?
        .as_object_mut()?;
    field.insert(
        "enum".into(),
        Value::Array(ids.iter().cloned().map(Value::String).collect()),
    );
    Some(v.to_string())
}

fn valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    if !(1..=32).contains(&b.len()) {
        return false;
    }
    let first = b[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    b.iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn is_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}'
    )
}

/// Roster role id: ascii slug *or* 1–16 CJK characters (`甲`, `突击`).
pub(crate) fn valid_agent_type_id(id: &str) -> bool {
    if valid_id(id) {
        return true;
    }
    let n = id.chars().count();
    (1..=16).contains(&n) && id.chars().all(is_cjk)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 两个 Dock（TUI + 桌面 GUI）共用一个 `~/.dock`，各自新建预设：id 不能撞，
    /// 否则两边写进同一个 `presets/custom/`，后写的盖掉先写的（删一个也删掉另一个）。
    #[test]
    fn two_processes_creating_presets_never_share_an_id() {
        let dir = tempfile::tempdir().unwrap();
        let a = AgentPresets::load(dir.path().to_path_buf());
        let b = AgentPresets::load(dir.path().to_path_buf());
        let pa = a.create_custom("甲", None, "", None).unwrap();
        let pb = b.create_custom("乙", None, "", None).unwrap();
        assert_ne!(pa.id, pb.id, "两个进程各自起的 id 撞了");
        let c = a.create().unwrap();
        assert!(c.id != pa.id && c.id != pb.id, "{} 撞了", c.id);
        for id in [&pa.id, &pb.id, &c.id] {
            assert!(
                dir.path().join(id).join(AGENT_FILE).is_file(),
                "{id} 没落盘"
            );
        }
    }
    use crate::names::{AGENT_PRESETS, TOOLS};
    use crate::tools::registry::{tool_result, Tools};
    use cordis::Context;
    use dock_base::types::ToolCall;
    use std::sync::Arc;

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: name.into(),
            parameters_json: "{}".into(),
        }
    }

    #[test]
    fn shipped_yaml_parses() {
        for mode in SHIPPED {
            let p = parse_shipped_mode(mode);
            assert!(p.broken.is_none(), "{}: {:?}", mode.id, p.broken);
            assert!(!p.name.is_empty());
            assert!(p.tools.as_ref().is_some_and(|t| !t.is_empty()));
            if mode.id == MINIMAL_PRESET_ID {
                assert!(p.agents.is_empty(), "{}", mode.id);
            } else {
                assert!(p.agents.contains_key("explore"), "{}", mode.id);
                assert!(p.agents.contains_key("review"), "{}", mode.id);
                assert!(p.agents.contains_key("general-purpose"), "{}", mode.id);
                let explore = p.agents.get("explore").unwrap();
                assert!(!explore
                    .tools
                    .as_ref()
                    .unwrap()
                    .iter()
                    .any(|n| n == "write_file"));
                // 只读角色带 bash，靠 `read_only` 把关（只读命令直接跑，别的问用户）。
                assert!(explore.tools.as_ref().unwrap().iter().any(|n| n == "bash"));
                assert!(explore.read_only, "{}: explore 必须是只读角色", mode.id);
                let review = p.agents.get("review").unwrap();
                assert!(review.tools.as_ref().unwrap().iter().any(|n| n == "bash"));
                assert!(review.read_only, "{}: review 必须是只读角色", mode.id);
                assert!(explore
                    .tools
                    .as_ref()
                    .unwrap()
                    .iter()
                    .any(|n| n == "send_message"));
                assert!(
                    p.tools
                        .as_ref()
                        .unwrap()
                        .iter()
                        .any(|n| n == crate::tools::mcp::SEARCH_TOOL_NAME),
                    "{}",
                    mode.id
                );
            }
        }
    }

    /// 平时对话的「编码」和派出去干活的「通用」是同一个 agent：人设、工具一字不差。
    /// 调查、审查只读，手里没有能改项目的工具。
    #[test]
    fn the_worker_is_the_same_agent_you_talk_to() {
        let code = parse_shipped(DEFAULT_PRESET_ID).unwrap();
        let worker = &code.agents["general-purpose"];
        assert_eq!(worker.persona, code.persona);
        assert_eq!(worker.tools, code.tools);
        for role in ["explore", "review"] {
            let role = &code.agents[role];
            assert!(role.read_only, "{}", role.id);
            let tools = role.tools.as_ref().unwrap();
            for tool in ["write_file", "search_replace", "monitor", "task"] {
                assert!(!tools.iter().any(|t| t == tool), "{}: {tool}", role.id);
            }
        }
    }

    /// 同一份名单，坐在不同位置拿到的不一样：被派出去的不能直接问用户、管这场对话的目标、
    /// 请用户接手、起工作流；到了嵌套上限也派不了、没有子代理可打断。别的照给。
    #[test]
    fn what_only_the_main_session_gets_is_taken_away_by_position() {
        let worker = parse_shipped(DEFAULT_PRESET_ID).unwrap().agents["general-purpose"].clone();
        let main = AgentPresets::overlay(worker.clone());
        let sent = AgentPresets::overlay(worker.clone()).at_depth(1);
        for tool in [
            "ask_user_question",
            "update_goal",
            "handoff_to_user",
            "workflow",
            "task",
            "interrupt_agent",
        ] {
            assert!(main.offers(tool), "{tool}");
            assert!(!sent.offers(tool), "{tool}");
        }
        for tool in ["write_file", "bash", "skill", "send_message", "todo_write"] {
            assert!(sent.offers(tool), "{tool}");
        }
        let deeper = AgentPreset {
            subagents: Some(SubagentPolicy {
                max_depth: Some(2),
                checkin: None,
            }),
            ..worker
        };
        let sent = AgentPresets::overlay(deeper).at_depth(1);
        assert!(sent.offers("task") && sent.offers("interrupt_agent"));
        assert!(!sent.offers("ask_user_question"));
    }

    /// `pin` 只切这一份，不写 `roster.yml`：重新加载还是原来的默认。
    #[test]
    fn pin_does_not_touch_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let root = AgentPresets::load(dir.path().to_path_buf());
        root.apply(CORDIS_PRESET_ID).unwrap();
        let page = root.fork();
        page.pin(MINIMAL_PRESET_ID).unwrap();
        assert_eq!(page.current_id(), MINIMAL_PRESET_ID);
        assert_eq!(root.current_id(), CORDIS_PRESET_ID);
        let reloaded = AgentPresets::load(dir.path().to_path_buf());
        assert_eq!(reloaded.current_id(), CORDIS_PRESET_ID, "默认不该被改");
        assert!(page.pin("no-such").is_err());
        assert_eq!(page.current_id(), MINIMAL_PRESET_ID);
    }

    /// 回归：分页各持一份预设。第 2 页切预设、`/cd` 换项目层，都不能改到
    /// 第 1 页——以前所有常驻页共用根上那一份。
    #[test]
    fn forked_presets_switch_independently() {
        let dir = tempfile::tempdir().unwrap();
        let page1 = AgentPresets::load(dir.path().to_path_buf());
        page1.apply(CORDIS_PRESET_ID).unwrap();
        let page2 = page1.fork();
        assert_eq!(page2.current_id(), CORDIS_PRESET_ID, "新页照抄当前预设");

        page2.apply(MINIMAL_PRESET_ID).unwrap();
        assert_eq!(page1.current_id(), CORDIS_PRESET_ID, "第 1 页不该跟着切");

        let project = tempfile::tempdir().unwrap();
        page2.set_workspace_root(project.path());
        assert_eq!(
            page1.inner.lock().unwrap().project_dir,
            None,
            "第 1 页的项目层不该被第 2 页的 /cd 改掉"
        );
    }

    /// 只读 overlay（旁问页）不能被复制成常驻页的预设。
    #[test]
    fn forking_a_read_only_overlay_reloads_full_presets() {
        let overlay = AgentPresets::overlay(AgentPreset::new("aside"));
        let forked = overlay.fork();
        assert!(
            forked.inner.lock().unwrap().persist,
            "常驻页要能落盘的完整预设"
        );
        assert!(forked.get(DEFAULT_PRESET_ID).is_some());
    }

    #[test]
    fn shipped_modes_filter_dock_tools() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let ids: Vec<_> = presets.list().into_iter().map(|p| p.id).collect();
        assert_eq!(
            ids,
            vec![
                DEFAULT_PRESET_ID,
                MINIMAL_PRESET_ID,
                CORDIS_PRESET_ID,
                MASTER_PRESET_ID,
            ]
        );
        assert_eq!(presets.current_id(), DEFAULT_PRESET_ID);
        assert!(presets.allows("bash"));
        assert!(presets.allows("run_terminal_cmd"));
        assert!(presets.allows("lsp"));
        assert!(presets.allows("skill"));
        assert!(presets.allows("task"));
        assert!(presets.allows("send_message"));
        assert!(presets.allows("search_tool"));
        assert!(presets.allows("use_tool"));
        // 浏览器走内置 MCP（`mcp_browser__*`，经 use_tool，不看允许名单）；名单里不再列 browser_*。
        assert!(!presets.allows("browser_open"));
        assert!(!presets.allows("report"));
        assert!(!presets.allows("cordis_plugin"));
        assert!(!presets.allows("scheduler_create"));

        presets.apply(MINIMAL_PRESET_ID).unwrap();
        assert!(presets.allows("read_file"));
        assert!(!presets.allows("web_search"));
        assert!(!presets.allows("search_tool"));
        assert!(!presets.allows("use_tool"));
        assert!(!presets.allows("browser_open"));
        assert!(!presets.allows("cordis_plugin"));

        presets.apply(CORDIS_PRESET_ID).unwrap();
        assert!(presets.allows("cordis_inspect"));
        assert!(presets.allows("skill"));
        assert!(presets.allows("search_tool"));
        assert!(presets.allows("use_tool"));
        assert!(!presets.allows("browser_open"));
        assert!(presets.allows("cordis_plugin"));
        assert!(!presets.allows("scheduler_create"));
    }

    /// `report` 并进了 `send_message`。用户自己写的角色 YAML 里还列着旧名时，
    /// 照样放行 `send_message`，否则升级后这些子代理就回不了话。
    #[test]
    fn report_in_a_user_allowlist_still_allows_send_message() {
        let allow = vec!["read_file".to_string(), "report".to_string()];
        assert!(tool_allowed(&allow, "send_message"));
        assert!(!tool_allowed(&allow, "interrupt_agent"));
        assert!(!tool_allowed(&["read_file".to_string()], "send_message"));
    }

    #[test]
    fn stale_overlay_allowlist_gains_search_tool() {
        let dir = tempfile::tempdir().unwrap();
        let code = dir.path().join("code");
        std::fs::create_dir_all(code.join("agents")).unwrap();
        std::fs::write(
            code.join("agent.yml"),
            "name: 编码\ntools:\n  - bash\n  - read_file\n",
        )
        .unwrap();
        std::fs::write(
            code.join("agents").join("explore.yml"),
            "name: 探索\ntools:\n  - read_file\n  - report\n",
        )
        .unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        assert!(presets.allows("bash"));
        assert!(presets.allows("search_tool"));
        assert!(presets.allows("use_tool"));
        assert!(presets.allows("list_resources"));
        assert!(presets.allows("read_resource"));
        let explore = presets.subagent("explore").unwrap();
        let tools = explore.tools.unwrap();
        assert!(tools.iter().any(|n| n == "search_tool"), "{tools:?}");
        assert!(tools.iter().any(|n| n == "use_tool"), "{tools:?}");
        assert!(tools.iter().any(|n| n == "list_resources"), "{tools:?}");
        assert!(tools.iter().any(|n| n == "read_resource"), "{tools:?}");

        let ctx = Context::new();
        ctx.provide(AGENT_PRESETS, presets).unwrap();
        let tools_svc = Tools::echo(ctx.clone());
        let body: crate::tools::registry::ToolBody =
            Arc::new(|c| Box::pin(async move { tool_result(c, "ok") }));
        tools_svc
            .register(spec("search_tool"), body.clone())
            .unwrap();
        tools_svc.register(spec("use_tool"), body.clone()).unwrap();
        tools_svc
            .register(spec("list_resources"), body.clone())
            .unwrap();
        tools_svc
            .register(spec("read_resource"), body.clone())
            .unwrap();
        tools_svc.register(spec("bash"), body).unwrap();
        let model: Vec<String> = tools_svc
            .specs_for_model_on(&ctx)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(model.iter().any(|n| n == "search_tool"), "{model:?}");
        assert!(model.iter().any(|n| n == "use_tool"), "{model:?}");
        assert!(model.iter().any(|n| n == "list_resources"), "{model:?}");
        assert!(model.iter().any(|n| n == "read_resource"), "{model:?}");
    }

    #[test]
    fn subagent_crud_roundtrip_via_api() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let mode = presets.create().unwrap();
        let (rid, def) = presets.create_subagent(&mode.id).unwrap();
        assert_eq!(rid, "role");
        assert_eq!(def.name, "role");
        presets
            .set_subagent_persona(&mode.id, &rid, "你是侦察".into())
            .unwrap();
        presets.add_subagent_tool(&mode.id, &rid, "bash").unwrap();
        // open allowlist starts as None → add is no-op; remove snapshots.
        let live = vec!["bash".into(), "read_file".into()];
        presets
            .remove_subagent_tool(&mode.id, &rid, "read_file", &live)
            .unwrap();
        let tools = presets.assigned_subagent_tools(&mode.id, &rid, &live);
        assert_eq!(tools, vec!["bash".to_string()]);
        presets
            .set_subagent_persona(&mode.id, &rid, "更新".into())
            .unwrap();
        let got = presets.get(&mode.id).unwrap();
        assert_eq!(got.agents.get(&rid).unwrap().persona, "更新");
        presets.delete_subagent(&mode.id, &rid).unwrap();
        assert!(presets.get(&mode.id).unwrap().agents.is_empty());
        let agents_dir = dir.path().join(&mode.id).join("agents");
        assert!(
            !agents_dir.join("role.yml").exists(),
            "deleted role.yml should be removed"
        );
    }

    #[test]
    fn upsert_subagent_custom_id_persists() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let mode = presets.create().unwrap();
        let def = AgentPreset {
            name: "侦察".into(),
            ..AgentPreset::default()
        };
        presets.upsert_subagent(&mode.id, "scout", def).unwrap();
        let got = presets.get(&mode.id).unwrap();
        assert!(got.agents.contains_key("scout"));
        assert_eq!(got.agents.get("scout").unwrap().name, "侦察");
        let yml = dir.path().join(&mode.id).join("agents").join("scout.yml");
        assert!(yml.is_file(), "custom id must land as agents/scout.yml");
    }

    #[test]
    fn rename_subagent_migrates_agents_yml() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let mode = presets.create().unwrap();
        presets
            .upsert_subagent(
                &mode.id,
                "old-role",
                AgentPreset {
                    name: "旧名".into(),
                    persona: "keep".into(),
                    ..AgentPreset::default()
                },
            )
            .unwrap();
        let agents_dir = dir.path().join(&mode.id).join("agents");
        assert!(agents_dir.join("old-role.yml").is_file());
        presets
            .rename_subagent(&mode.id, "old-role", "new-role", "新名".into())
            .unwrap();
        let got = presets.get(&mode.id).unwrap();
        assert!(!got.agents.contains_key("old-role"));
        assert_eq!(got.agents.get("new-role").unwrap().name, "新名");
        assert_eq!(got.agents.get("new-role").unwrap().persona, "keep");
        assert!(
            !agents_dir.join("old-role.yml").exists(),
            "old agents yml must be removed on id rename"
        );
        assert!(agents_dir.join("new-role.yml").is_file());
    }

    #[test]
    fn upsert_subagent_rejects_invalid_id() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let mode = presets.create().unwrap();
        let err = presets
            .upsert_subagent(
                &mode.id,
                "Bad_ID",
                AgentPreset {
                    name: "x".into(),
                    ..AgentPreset::default()
                },
            )
            .unwrap_err();
        assert!(err.contains("无效"), "{err}");
        let err = presets
            .rename_subagent(&mode.id, "missing", "also Bad", "n".into())
            .unwrap_err();
        assert!(err.contains("无效"), "{err}");
    }

    #[test]
    fn persist_keeps_handwritten_agents_yml_not_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let mode = presets.create().unwrap();
        let agents_dir = dir.path().join(&mode.id).join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        std::fs::write(
            agents_dir.join("scout.yml"),
            "name: scout\npersona: 手写未 reload\n",
        )
        .unwrap();
        // Touch mode via /preset-like mutate without loading scout into memory.
        presets
            .set_persona(&mode.id, "改名 persona".into())
            .unwrap();
        assert!(
            agents_dir.join("scout.yml").exists(),
            "handwritten agents/scout.yml must survive persist without reload"
        );
        assert!(!presets.get(&mode.id).unwrap().agents.contains_key("scout"));
    }

    #[test]
    fn yaml_drop_in_is_enough() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("review.yml"),
            "name: 评审\npersona: 只读代码。\ntools:\n  - read_file\n  - grep\n",
        )
        .unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let got = presets.get("review").unwrap();
        assert_eq!(got.name, "评审");
        assert_eq!(got.tools, Some(vec!["read_file".into(), "grep".into()]));
        presets.apply("review").unwrap();
        assert!(presets.allows("read_file"));
        assert!(!presets.allows("bash"));
    }

    #[test]
    fn project_yaml_overrides_user() {
        let home = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("review.yml"),
            "name: 家\ntools:\n  - bash\n",
        )
        .unwrap();
        std::fs::write(
            proj.path().join("review.yml"),
            "name: 仓\ntools:\n  - read_file\n",
        )
        .unwrap();
        let presets =
            AgentPresets::load_layers(home.path().to_path_buf(), Some(proj.path().to_path_buf()));
        let got = presets.get("review").unwrap();
        assert_eq!(got.name, "仓");
        assert_eq!(got.origin, PresetOrigin::Project);
        assert_eq!(got.tools, Some(vec!["read_file".into()]));
    }

    #[test]
    fn editing_shipped_writes_user_overlay() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        presets
            .set_persona(DEFAULT_PRESET_ID, "覆盖人设。".into())
            .unwrap();
        assert!(dir.path().join("code").join(AGENT_FILE).is_file());
        let got = presets.get(DEFAULT_PRESET_ID).unwrap();
        assert_eq!(got.origin, PresetOrigin::User);
        assert!(got.persona.contains("覆盖人设"));
        assert!(got.agents.contains_key("explore"));
        presets.delete(DEFAULT_PRESET_ID).unwrap();
        let restored = presets.get(DEFAULT_PRESET_ID).unwrap();
        assert_eq!(restored.origin, PresetOrigin::Shipped);
        assert!(restored.persona.contains("把交给你的事做完整"));
        assert!(!dir.path().join("code").join(AGENT_FILE).is_file());
    }

    #[test]
    fn cannot_delete_unmodified_shipped() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        assert!(presets.delete(DEFAULT_PRESET_ID).is_err());
    }

    #[test]
    fn remove_snapshots_allowlist_on_user_copy() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let copy = presets.duplicate(MINIMAL_PRESET_ID).unwrap();
        let live = vec!["list_dir".into(), "read_file".into(), "bash".into()];
        presets.remove_tool(&copy.id, "bash", &live).unwrap();
        presets.apply(&copy.id).unwrap();
        assert!(!presets.allows("bash"));
        assert!(presets.allows("read_file"));
        presets.add_tool(&copy.id, "bash").unwrap();
        assert!(presets.allows("bash"));
        assert!(dir.path().join("custom").join(AGENT_FILE).is_file());
    }

    #[test]
    fn persist_roundtrip_writes_user_yaml_not_shipped_blob() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        {
            let presets = AgentPresets::load(path.clone());
            let copy = presets.duplicate(DEFAULT_PRESET_ID).unwrap();
            presets
                .set_persona(&copy.id, "你是安全研究员。".into())
                .unwrap();
            presets.remove_tool(&copy.id, "bash", &[]).unwrap();
            assert_eq!(presets.current_id(), copy.id);
        }
        let yaml = std::fs::read_to_string(path.join("custom").join(AGENT_FILE)).unwrap();
        assert!(yaml.contains("你是安全研究员"), "{yaml}");
        assert!(!yaml.contains("agent.cordis"), "{yaml}");
        assert!(path.join(ROSTER_FILE).is_file());
        let loaded = AgentPresets::load(path);
        assert_eq!(loaded.current_id(), "custom");
        let current = loaded.current();
        assert!(current.persona.contains("安全研究员"));
        assert!(!current.tools.as_ref().unwrap().iter().any(|n| n == "bash"));
        loaded.delete(&current.id).unwrap();
        assert_eq!(loaded.current_id(), DEFAULT_PRESET_ID);
    }

    #[test]
    fn empty_tools_list_is_not_all_tools() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("silent.yml"), "name: 静默\ntools: []\n").unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        presets.apply("silent").unwrap();
        assert!(!presets.allows("bash"));
    }

    #[test]
    fn omit_tools_means_all_live() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("wide.yml"), "name: 全开\npersona: hi\n").unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let got = presets.get("wide").unwrap();
        assert!(got.tools.is_none());
        presets.apply("wide").unwrap();
        assert!(presets.allows("scheduler_create"));
        assert!(presets.allows("cordis_plugin"));
    }

    #[test]
    fn minimal_appends_persona_inside_agent_preset() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        presets.apply(MINIMAL_PRESET_ID).unwrap();
        assert!(!presets.replaces_prompt());
        let mut assembled = "You are a test agent.".into();
        presets.merge_persona(&mut assembled);
        assert!(assembled.contains("test agent"), "{assembled}");
        assert!(assembled.contains("<agent-preset>"));
        assert!(assembled.contains("极少的工具"), "{assembled}");
        assert!(
            !assembled.contains("同一次回复一起发"),
            "并行调用只写在基座，人设不再重复: {assembled}"
        );
    }

    #[test]
    fn agent_type_id_allows_han() {
        assert!(valid_agent_type_id("explore"));
        assert!(valid_agent_type_id("general-purpose"));
        assert!(valid_agent_type_id("甲"));
        assert!(valid_agent_type_id("突击"));
        assert!(!valid_id("甲"));
        assert!(!valid_agent_type_id(""));
        assert!(!valid_agent_type_id("jia甲"));
    }

    #[test]
    fn user_han_agent_yml_is_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let mode = dir.path().join("review");
        std::fs::create_dir_all(mode.join("agents")).unwrap();
        std::fs::write(mode.join("agent.yml"), "name: 评\ntools:\n  - read_file\n").unwrap();
        std::fs::write(
            mode.join("agents").join("甲.yml"),
            "name: 甲\ndescription: 猎洞\ntools:\n  - report\n",
        )
        .unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let got = presets.get("review").unwrap();
        assert!(got.agents.contains_key("甲"), "{got:?}");
        assert_eq!(got.agents.get("甲").unwrap().name, "甲");
    }

    #[test]
    fn code_persona_appends_once() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let mut assembled = "You are a test agent.".into();
        presets.merge_persona(&mut assembled);
        presets.merge_persona(&mut assembled);
        assert_eq!(assembled.matches(PERSONA_OPEN).count(), 1);
        assert!(assembled.contains("</agent-preset>"));
        assert!(assembled.contains("把交给你的事做完整"));
        // 名册与写路径归 `task` 的 reminder，不再在系统提示里重写一遍。
        assert!(!assembled.contains("send_message"), "{assembled}");
        assert!(!assembled.contains("reload_roster"), "{assembled}");
        assert_eq!(presets.role_label("explore").as_deref(), Some("调查"));
        let hint = presets.subagent_role_hint();
        assert!(hint.contains("explore"), "{hint}");
        assert!(hint.contains("general-purpose"), "{hint}");
        assert!(hint.contains("reload_roster"), "{hint}");
        assert!(hint.contains(".dock/presets/code/agents"), "{hint}");
        assert!(hint.contains(".dock/presets"), "{hint}");
        assert!(hint.contains("~/.dock/presets"), "{hint}");
        assert!(hint.contains("globally"), "{hint}");
        assert!(
            !hint.contains(&std::env::current_dir().unwrap().display().to_string()),
            "role hint must not embed an absolute cwd: {hint}"
        );
        // 角色说明现在也进 hint（原先只有 roster 段有）。
        assert!(hint.contains("要读很多、只要结论的派它"), "{hint}");
    }

    #[test]
    fn roster_hint_uses_workspace_relative_path() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let hint = presets.subagent_role_hint();
        assert!(hint.contains(".dock/presets/code/agents"), "{hint}");
        assert!(hint.contains("New Agent modes"), "{hint}");
        assert!(hint.contains("dock-harness"), "{hint}");
        assert!(hint.contains("globally"), "{hint}");
        assert!(hint.contains(".dock/presets"), "{hint}");
        assert!(
            !hint.contains(&std::env::current_dir().unwrap().display().to_string()),
            "{hint}"
        );
    }

    #[test]
    fn write_hint_path_stable_until_mode_changes() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let a = presets.workspace_agents_dir();
        let b = presets.workspace_agents_dir();
        assert_eq!(a, b);
        assert_eq!(a, ".dock/presets/code/agents");
        let presets_dir = presets.workspace_presets_dir();
        assert_eq!(presets_dir, ".dock/presets");
        presets.apply(CORDIS_PRESET_ID).unwrap();
        let c = presets.workspace_agents_dir();
        assert_ne!(a, c);
        assert_eq!(c, ".dock/presets/cordis/agents");
        assert_eq!(presets_dir, presets.workspace_presets_dir());
    }

    #[test]
    fn empty_mode_still_injects_write_paths() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        presets.apply(MINIMAL_PRESET_ID).unwrap();
        let hint = presets.subagent_role_hint();
        assert!(hint.contains("no agents/ roles"), "{hint}");
        assert!(hint.contains("new Agent mode"), "{hint}");
        assert!(hint.contains("dock-harness"), "{hint}");
        assert!(hint.contains("[a-z0-9]"), "{hint}");
        assert!(hint.contains(".dock/presets"), "{hint}");
        assert!(hint.contains(".dock/presets/minimal/agents"), "{hint}");
        assert!(hint.contains("globally"), "{hint}");
        let report = presets.reload_roster_report();
        assert!(report.contains("empty roster"), "{report}");
        assert!(report.contains(".dock/presets"), "{report}");
    }

    /// `listings` is additive: absent from old YAML, and never written back
    /// when a preset is persisted, so `/preset` edits do not rewrite user files.
    #[test]
    fn listings_defaults_off_and_is_not_serialized() {
        let legacy: AgentPreset = serde_yaml::from_str("name: 探索\npersona: hi\n").unwrap();
        assert!(!legacy.listings, "absent listings must default to false");

        let opted: AgentPreset = serde_yaml::from_str("name: 通用\nlistings: true\n").unwrap();
        assert!(opted.listings);
        assert!(opted.clone().listings);

        let dumped = serde_yaml::to_string(&legacy).unwrap();
        assert!(!dumped.contains("listings"), "{dumped}");
        let dumped_on = serde_yaml::to_string(&opted).unwrap();
        assert!(dumped_on.contains("listings: true"), "{dumped_on}");
    }

    /// `listings: true` puts the skills / workflows catalogs into a child's
    /// history, and both headers name their loader (`skill` /
    /// `workflow`). A role that advertises them without holding the tool burns
    /// a round: the sampler hides it, `search_tool` no longer lists it (those
    /// tools stopped being deferred), and `use_tool` hits the same allowlist.
    #[test]
    fn a_listing_role_holds_the_tools_its_listing_names() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let mut checked = 0usize;
        for preset in presets.list() {
            if !preset.builtin() || preset.broken.is_some() {
                continue;
            }
            for (id, def) in &preset.agents {
                if !def.listings {
                    continue;
                }
                checked += 1;
                let overlay = AgentPresets::overlay(def.clone());
                assert!(overlay.wants_listings(), "{id} advertises listings");
                for tool in ["skill", "workflow"] {
                    assert!(
                        overlay.allows(tool),
                        "{}/{} advertises the {tool} listing without holding the tool: {:?}",
                        preset.id,
                        id,
                        def.tools
                    );
                }
            }
        }
        assert!(
            checked > 0,
            "no builtin role opts into listings — the assertion above is vacuous"
        );
    }

    /// The roster used to be a system-prompt section that repeated, in Chinese,
    /// what the `task` tool description already said in English. It is gone:
    /// role ids, write paths and the mailbox semantics now live on the tools.
    /// A child overlay therefore cannot inherit parent-only write hints.
    #[tokio::test]
    async fn roster_section_is_gone_from_the_assembly() {
        use crate::names::CONTEXT;
        use crate::prompt::context_book::ContextBook;
        let dir = tempfile::tempdir().unwrap();
        let _env = dock_base::test_env::scoped().home().cwd(dir.path());
        let ctx = cordis::Context::new();
        ctx.plugin(crate::prompt::context_book::context(), ())
            .unwrap()
            .wait()
            .await
            .unwrap();
        ctx.plugin(agent_presets(), ())
            .unwrap()
            .wait()
            .await
            .unwrap();
        let book = ctx.get::<ContextBook>(CONTEXT).unwrap();
        let ids: Vec<String> = book
            .assemble()
            .inspect()
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert!(!ids.iter().any(|id| id == "roster"), "{ids:?}");
        let rendered = book.assemble().render();
        assert!(!rendered.contains("本模式子代理"), "{rendered}");
        assert!(!rendered.contains("send_message"), "{rendered}");
        assert!(!rendered.contains("reload_roster"), "{rendered}");
    }

    /// GUI 的「新建自定义预设」：起名、带图标、照某个预设复制人设和工具；写用户层，
    /// 不切当前预设；重新加载后图标还在。
    #[test]
    fn create_custom_names_it_keeps_the_icon_and_leaves_current_alone() {
        let home = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        let presets =
            AgentPresets::load_layers(home.path().to_path_buf(), Some(proj.path().to_path_buf()));
        let before = presets.current_id();
        let base = presets.get(MINIMAL_PRESET_ID).unwrap();

        let made = presets
            .create_custom(
                "我的助手",
                Some("rocket".into()),
                "说明",
                Some(MINIMAL_PRESET_ID),
            )
            .unwrap();
        assert_eq!(made.name, "我的助手");
        assert_eq!(made.icon.as_deref(), Some("rocket"));
        assert_eq!(made.tools, base.tools, "照 minimal 复制工具名单");
        assert_eq!(made.origin, PresetOrigin::User);
        assert!(home.path().join(&made.id).join(AGENT_FILE).is_file());
        assert!(!proj.path().join(&made.id).join(AGENT_FILE).is_file());
        assert_eq!(presets.current_id(), before, "新建不切当前预设");

        let reloaded =
            AgentPresets::load_layers(home.path().to_path_buf(), Some(proj.path().to_path_buf()));
        assert_eq!(
            reloaded.get(&made.id).unwrap().icon.as_deref(),
            Some("rocket")
        );

        assert!(presets.create_custom("  ", None, "", None).is_err());
        assert!(presets
            .create_custom("x", Some("../evil".into()), "", None)
            .is_err());
        assert!(presets.create_custom("x", None, "", Some("nope")).is_err());
    }

    #[test]
    fn update_rewrites_the_whole_preset_and_its_roster() {
        let home = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load_layers(home.path().to_path_buf(), None);
        let made = presets
            .create_custom("研究员", None, "", Some(MINIMAL_PRESET_ID))
            .unwrap();
        let role = |persona: &str| AgentPreset {
            name: String::new(),
            description: "查网页".into(),
            persona: persona.into(),
            tools: Some(vec!["web_fetch".into(), "web_fetch".into()]),
            resident_tools: vec!["mcp_browser__browser_open".into()],
            listings: true,
            ..AgentPreset::default()
        };
        let edit = |agents: IndexMap<String, AgentPreset>| PresetEdit {
            agents: agents.into_iter().collect(),
            name: "深度研究员".into(),
            description: " 跨文档综合 ".into(),
            icon: Some("search".into()),
            order: Some(10),
            persona: "你是研究员。".into(),
            replace_prompt: false,
            tools: Some(vec!["read_file".into(), "grep".into()]),
            resident_tools: Some(vec!["mcp_browser__*".into(), " mcp_browser__* ".into()]),
            on_demand_tools: None,
            ..PresetEdit::default()
        };
        let mut roster = IndexMap::new();
        roster.insert("web".to_string(), role("只查网页"));
        roster.insert("data".to_string(), role("只算数"));
        let saved = presets.update(&made.id, edit(roster.clone())).unwrap();
        assert_eq!(saved.name, "深度研究员");
        assert_eq!(saved.description, "跨文档综合");
        assert_eq!(saved.icon.as_deref(), Some("search"));
        assert_eq!(saved.order, Some(10));
        assert_eq!(saved.agents["web"].name, "web", "空名字用 id");
        assert_eq!(
            saved.agents["web"].tools.as_deref(),
            Some(&["web_fetch".to_string()][..]),
            "工具去重"
        );
        let agents_dir = home.path().join(&made.id).join(AGENTS_DIR);
        assert!(agents_dir.join("data.yml").is_file());

        // 名册里去掉的角色：文件也删掉，重读后不再回来。
        roster.shift_remove("data");
        presets.update(&made.id, edit(roster.clone())).unwrap();
        assert!(!agents_dir.join("data.yml").exists());
        let reloaded = AgentPresets::load_layers(home.path().to_path_buf(), None);
        let back = reloaded.get(&made.id).unwrap();
        assert_eq!(back.persona, "你是研究员。");
        assert_eq!(back.tools.as_ref().map(Vec::len), Some(2));
        assert_eq!(back.agents.keys().collect::<Vec<_>>(), vec!["web"]);
        assert!(back.agents["web"].listings);
        assert_eq!(
            back.resident_tools,
            vec!["mcp_browser__*"],
            "常驻去重、去空白"
        );
        let mut keep = edit(roster.clone());
        keep.resident_tools = None;
        let kept = presets.update(&made.id, keep).unwrap();
        assert_eq!(
            kept.resident_tools,
            vec!["mcp_browser__*"],
            "None = 保持原样"
        );
        assert_eq!(
            back.agents["web"].resident_tools,
            vec!["mcp_browser__browser_open"]
        );

        // 校验：空名、整份替换却没有提示词、坏的角色 id、坏的图标。
        let mut bad = edit(roster.clone());
        bad.name = " ".into();
        assert!(presets.update(&made.id, bad).is_err());
        let mut bad = edit(roster.clone());
        bad.replace_prompt = true;
        bad.persona = "  ".into();
        assert!(presets.update(&made.id, bad).is_err());
        let mut bad = edit(IndexMap::new());
        bad.agents.push(("Bad Id".into(), role("x")));
        assert!(presets.update(&made.id, bad).is_err());
        let mut bad = edit(roster.clone());
        bad.icon = Some("../x".into());
        assert!(presets.update(&made.id, bad).is_err());
        // 常驻：不收单独的 *，也不收中间带 * 的。
        for wrong in ["*", "mcp_*_x", "a b"] {
            let mut bad = edit(roster.clone());
            bad.resident_tools = Some(vec![wrong.into()]);
            assert!(presets.update(&made.id, bad).is_err(), "{wrong}");
        }
        let mut bad = edit(IndexMap::new());
        let mut role_bad = role("x");
        role_bad.resident_tools = vec!["*".into()];
        bad.agents.push(("web".into(), role_bad));
        assert!(presets.update(&made.id, bad).is_err());
        assert!(presets.update("nope", edit(IndexMap::new())).is_err());
    }

    #[test]
    fn update_on_builtin_writes_an_overlay_and_keeps_shipped_roles() {
        let home = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load_layers(home.path().to_path_buf(), None);
        let code = presets.get(DEFAULT_PRESET_ID).unwrap();
        assert!(
            presets.file_of(DEFAULT_PRESET_ID).is_none(),
            "没改过没有文件"
        );
        let edit = |agents: IndexMap<String, AgentPreset>| PresetEdit {
            agents: agents.into_iter().collect(),
            name: code.name.clone(),
            description: "改过".into(),
            icon: None,
            order: code.order,
            persona: code.persona.clone(),
            replace_prompt: false,
            tools: code.tools.clone(),
            resident_tools: None,
            on_demand_tools: None,
            ..PresetEdit::default()
        };
        let mut dropped = code.agents.clone();
        let first = dropped.keys().next().unwrap().clone();
        dropped.shift_remove(&first);
        let err = presets
            .update(DEFAULT_PRESET_ID, edit(dropped))
            .unwrap_err();
        assert!(err.contains(&first), "{err}");

        let saved = presets
            .update(DEFAULT_PRESET_ID, edit(code.agents.clone()))
            .unwrap();
        assert_eq!(saved.origin, PresetOrigin::User);
        let file = presets.file_of(DEFAULT_PRESET_ID).unwrap();
        assert!(file.starts_with(home.path()) && file.is_file(), "{file:?}");
        let reloaded = AgentPresets::load_layers(home.path().to_path_buf(), None);
        assert_eq!(reloaded.get(DEFAULT_PRESET_ID).unwrap().description, "改过");
    }

    #[test]
    fn update_rebuilds_a_broken_preset() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("broken");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(AGENT_FILE), "tools: [bash\n").unwrap();
        let presets = AgentPresets::load_layers(home.path().to_path_buf(), None);
        assert!(presets.get("broken").unwrap().broken.is_some());
        let fixed = presets
            .update(
                "broken",
                PresetEdit {
                    name: "broken".into(),
                    ..PresetEdit::default()
                },
            )
            .unwrap();
        assert!(fixed.broken.is_none());
        let reloaded = AgentPresets::load_layers(home.path().to_path_buf(), None);
        assert!(reloaded.get("broken").unwrap().broken.is_none());
    }

    fn scoped_edit() -> PresetEdit {
        PresetEdit {
            name: "审查员".into(),
            description: "只读审代码".into(),
            icon: Some("shield".into()),
            persona: "你审代码。".into(),
            tools: Some(vec!["read_file".into(), "grep".into(), "task".into()]),
            on_demand_tools: Some(Some(vec!["task".into()])),
            skills: Some(Some(vec!["review-*".into(), "dock-config".into()])),
            mcp_servers: Some(Some(vec!["github".into()])),
            plugins: Some(Some(vec!["guard".into()])),
            hooks: Some(Some(false)),
            starters: Some(vec!["  审一下 main 上最新的提交 ".into(), " ".into()]),
            agents: vec![(
                "explore".into(),
                AgentPreset {
                    description: "只读找代码".into(),
                    persona: "你只读。".into(),
                    tools: Some(vec!["read_file".into()]),
                    read_only: true,
                    ..AgentPreset::default()
                },
            )],
            ..PresetEdit::default()
        }
    }

    /// GUI 预设页「创建」：整份定义一次写下，重读回来一项不差；新加的键都落进 YAML。
    #[test]
    fn create_from_writes_the_whole_definition_once() {
        let home = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load_layers(home.path().to_path_buf(), None);
        let before = presets.current_id();
        let made = presets.create_from(scoped_edit()).unwrap();
        assert_eq!(made.origin, PresetOrigin::User);
        assert_eq!(presets.current_id(), before, "新建不切当前预设");
        let file = home.path().join(&made.id).join(AGENT_FILE);
        let yaml = std::fs::read_to_string(&file).unwrap();
        for key in [
            "skills:",
            "mcp_servers:",
            "plugins:",
            "hooks: false",
            "starters:",
        ] {
            assert!(yaml.contains(key), "{key} 要落盘：{yaml}");
        }
        assert!(home
            .path()
            .join(&made.id)
            .join(AGENTS_DIR)
            .join("explore.yml")
            .is_file());

        let back = AgentPresets::load_layers(home.path().to_path_buf(), None)
            .get(&made.id)
            .unwrap();
        assert_eq!(back.name, "审查员");
        assert_eq!(
            back.skills,
            Some(vec!["review-*".into(), "dock-config".into()])
        );
        assert_eq!(back.mcp_servers, Some(vec!["github".into()]));
        assert_eq!(back.plugins, Some(vec!["guard".into()]));
        assert_eq!(back.hooks, Some(false));
        assert_eq!(
            back.starters,
            vec!["审一下 main 上最新的提交"],
            "去空白、丢空行"
        );
        assert_eq!(
            back.on_demand_tools,
            Some(vec!["task".into()]),
            "给了名单就不抄默认的"
        );
        assert!(back.agents["explore"].read_only);
    }

    /// 校验不过什么都不留：不会先占一个 `custom` 目录、再写一半。
    #[test]
    fn create_from_leaves_nothing_behind_when_the_edit_is_invalid() {
        let home = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load_layers(home.path().to_path_buf(), None);
        let listed = presets.list().len();
        let bad: Vec<PresetEdit> = vec![
            PresetEdit {
                name: " ".into(),
                ..scoped_edit()
            },
            PresetEdit {
                starters: Some((0..=MAX_STARTERS).map(|i| format!("问题 {i}")).collect()),
                ..scoped_edit()
            },
            PresetEdit {
                starters: Some(vec!["长".repeat(MAX_STARTER_CHARS + 1)]),
                ..scoped_edit()
            },
            PresetEdit {
                skills: Some(Some(vec!["*".into()])),
                ..scoped_edit()
            },
            PresetEdit {
                mcp_servers: Some(Some(vec!["git hub".into()])),
                ..scoped_edit()
            },
            PresetEdit {
                plugins: Some(Some(vec!["guard*".into()])),
                ..scoped_edit()
            },
            PresetEdit {
                agents: vec![("Bad Id".into(), AgentPreset::default())],
                ..scoped_edit()
            },
        ];
        for edit in bad {
            assert!(presets.create_from(edit).is_err());
        }
        let left: Vec<_> = std::fs::read_dir(home.path())
            .map(|d| d.flatten().map(|e| e.file_name()).collect())
            .unwrap_or_default();
        assert!(left.is_empty(), "校验不过不该留目录：{left:?}");
        assert_eq!(presets.list().len(), listed);
    }

    /// 老客户端整份写回时不带新键：技能 / MCP / 插件 / hooks / 开场示例都保持原样。
    #[test]
    fn update_keeps_scopes_a_client_does_not_send() {
        let home = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load_layers(home.path().to_path_buf(), None);
        let made = presets.create_from(scoped_edit()).unwrap();
        let kept = presets
            .update(
                &made.id,
                PresetEdit {
                    name: "改名".into(),
                    agents: vec![("explore".into(), made.agents["explore"].clone())],
                    ..PresetEdit::default()
                },
            )
            .unwrap();
        assert_eq!(kept.name, "改名");
        assert_eq!(kept.skills, made.skills);
        assert_eq!(kept.mcp_servers, made.mcp_servers);
        assert_eq!(kept.plugins, made.plugins);
        assert_eq!(kept.hooks, Some(false));
        assert_eq!(kept.starters, made.starters);

        // 显式清掉：`Some(None)` = 全部、hooks 回默认、示例清空。
        let cleared = presets
            .update(
                &made.id,
                PresetEdit {
                    name: "改名".into(),
                    skills: Some(None),
                    mcp_servers: Some(None),
                    plugins: Some(None),
                    hooks: Some(None),
                    starters: Some(Vec::new()),
                    agents: vec![("explore".into(), made.agents["explore"].clone())],
                    ..PresetEdit::default()
                },
            )
            .unwrap();
        assert_eq!(cleared.skills, None);
        assert_eq!(cleared.mcp_servers, None);
        assert_eq!(cleared.plugins, None);
        assert_eq!(cleared.hooks, None);
        assert!(cleared.starters.is_empty());
        let yaml = std::fs::read_to_string(home.path().join(&made.id).join(AGENT_FILE)).unwrap();
        assert!(
            !yaml.contains("skills:") && !yaml.contains("hooks:"),
            "{yaml}"
        );
    }

    /// 范围判断：不写 = 全部；名单 = 只这些（技能认 `前缀*`）；坏掉的预设放行一切。
    #[test]
    fn scope_gates_follow_the_current_preset() {
        let mut p = AgentPreset::new("scoped");
        let open = AgentPresets::overlay(p.clone());
        assert!(open.allows_skill("anything"));
        assert!(open.allows_mcp_server("github"));
        assert!(open.allows_plugin("guard"));
        assert!(open.hooks_enabled());
        assert_eq!(open.skill_filter(), None);

        p.skills = Some(vec!["review-*".into(), "dock-config".into()]);
        p.mcp_servers = Some(vec!["github".into()]);
        p.plugins = Some(Vec::new());
        p.hooks = Some(false);
        let narrow = AgentPresets::overlay(p.clone());
        assert!(narrow.allows_skill("review-pr"));
        assert!(narrow.allows_skill("dock-config"));
        assert!(!narrow.allows_skill("dock-guide"));
        assert!(narrow.allows_mcp_server("github"));
        assert!(!narrow.allows_mcp_server("browser"));
        assert!(!narrow.allows_plugin("guard"), "[] = 一个都不挂");
        assert!(!narrow.hooks_enabled());

        p.broken = Some("坏了".into());
        let broken = AgentPresets::overlay(p.clone());
        assert!(broken.allows_skill("dock-guide"));
        assert!(broken.allows_mcp_server("browser"));
        assert!(broken.allows_plugin("guard"));
        assert!(broken.hooks_enabled());

        // 子代理照所属预设的范围。
        let mut child = AgentPreset::default();
        p.broken = None;
        child.inherit_scope(&p);
        assert_eq!(child.skills, p.skills);
        assert_eq!(child.mcp_servers, p.mcp_servers);
        assert_eq!(child.plugins, p.plugins);
        assert_eq!(child.hooks, Some(false));

        // 自己写了的用自己的：同一种定义，角色也能定范围。
        let mut own = AgentPreset {
            skills: Some(vec!["review-*".into()]),
            mcp_servers: Some(vec!["github".into()]),
            hooks: Some(true),
            ..AgentPreset::default()
        };
        own.inherit_scope(&p);
        assert_eq!(own.skills, Some(vec!["review-*".into()]));
        assert_eq!(own.mcp_servers, Some(vec!["github".into()]));
        assert_eq!(own.hooks, Some(true));
        assert_eq!(own.plugins, p.plugins, "没写的照旧继承");
    }

    #[test]
    fn create_and_duplicate_write_project_dir_when_layered() {
        let home = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        let presets =
            AgentPresets::load_layers(home.path().to_path_buf(), Some(proj.path().to_path_buf()));
        let created = presets.create().unwrap();
        assert_eq!(created.origin, PresetOrigin::Project);
        assert!(proj.path().join(&created.id).join(AGENT_FILE).is_file());
        assert!(!home.path().join(&created.id).join(AGENT_FILE).is_file());
        let copy = presets.duplicate(DEFAULT_PRESET_ID).unwrap();
        assert_eq!(copy.origin, PresetOrigin::Project);
        assert!(proj.path().join(&copy.id).join(AGENT_FILE).is_file());
        assert!(!home.path().join(&copy.id).join(AGENT_FILE).is_file());
    }

    #[test]
    fn editing_shipped_stays_user_overlay_when_layered() {
        let home = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        let presets =
            AgentPresets::load_layers(home.path().to_path_buf(), Some(proj.path().to_path_buf()));
        presets
            .set_persona(DEFAULT_PRESET_ID, "覆盖人设。".into())
            .unwrap();
        assert!(home.path().join("code").join(AGENT_FILE).is_file());
        assert!(!proj.path().join("code").join(AGENT_FILE).is_file());
        assert_eq!(
            presets.get(DEFAULT_PRESET_ID).unwrap().origin,
            PresetOrigin::User
        );
    }

    #[test]
    fn new_subagent_yml_is_live_this_session() {
        let dir = tempfile::tempdir().unwrap();
        let mode = dir.path().join("review");
        std::fs::create_dir_all(mode.join("agents")).unwrap();
        std::fs::write(mode.join("agent.yml"), "name: 评\ntools:\n  - subagent\n").unwrap();
        std::fs::write(
            mode.join("agents").join("explore.yml"),
            "name: 探\ntools:\n  - read_file\n",
        )
        .unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        presets.apply("review").unwrap();
        assert!(presets.get("review").unwrap().agents.get("scout").is_none());

        std::fs::write(
            mode.join("agents").join("scout.yml"),
            "name: 侦察\ndescription: 新角色\ntools:\n  - read_file\n",
        )
        .unwrap();

        let def = presets
            .subagent("scout")
            .expect("new yml must be spawnable now");
        assert_eq!(def.name, "侦察");
        assert!(presets.current_roster().contains_key("scout"));
        let hint = presets.subagent_role_hint();
        assert!(hint.contains("scout"), "{hint}");
        assert!(hint.contains("侦察"), "{hint}");
        assert!(
            hint.contains("新角色"),
            "role descriptions ride along: {hint}"
        );
        let report = presets.reload_roster_report();
        assert!(report.contains("scout"), "{report}");
        assert!(report.contains("侦察"), "{report}");
    }

    #[test]
    fn overlay_resync_does_not_replace_child_snapshot() {
        let def = AgentPreset {
            name: "探".into(),
            tools: Some(vec!["read_file".into()]),
            ..AgentPreset::new("explore")
        };
        let overlay = AgentPresets::overlay(def.clone());
        overlay.resync();
        assert_eq!(overlay.current_id(), "explore");
        assert_eq!(overlay.current().name, "探");
        assert_eq!(overlay.current().tools, Some(vec!["read_file".into()]));
        assert!(overlay.get("code").is_none());
        assert!(overlay.get("cordis").is_none());
    }

    #[test]
    fn display_name_dir_overlays_shipped_roster() {
        let dir = tempfile::tempdir().unwrap();
        let alias = dir.path().join("创造");
        std::fs::create_dir_all(alias.join("agents")).unwrap();
        std::fs::write(
            alias.join("agents").join("review.yml"),
            "name: Review\ndescription: 评审\ntools:\n  - read_file\n  - report\n",
        )
        .unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        assert!(presets.get("创造").is_none());
        presets.apply(CORDIS_PRESET_ID).unwrap();
        let roster = presets.current_roster();
        assert!(roster.contains_key("review"), "{roster:?}");
        assert!(roster.contains_key("explore"));
        assert_eq!(roster.get("review").unwrap().name, "Review");
        assert!(presets.subagent("review").is_some());

        let mut spec = ToolSpec {
            name: "task".into(),
            description: "Delegate".into(),
            parameters_json: r#"{"type":"object","properties":{"subagent_type":{"type":"string"}},"required":["subagent_type"]}"#.into(),
        };
        presets.bind_spawn_schema(&mut spec);
        let v: serde_json::Value = serde_json::from_str(&spec.parameters_json).unwrap();
        let ids: Vec<&str> = v["properties"]["subagent_type"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|x| x.as_str())
            .collect();
        assert!(ids.contains(&"review"), "{ids:?}");
        assert!(ids.contains(&"explore"), "{ids:?}");
        assert!(ids.contains(&"general-purpose"), "{ids:?}");
        assert!(
            !spec.description.contains("review"),
            "名册走 reminder，工具描述保持静态: {}",
            spec.description
        );
    }

    #[test]
    fn inject_enum_skips_tools_without_subagent_type() {
        let json = inject_subagent_type_enum(
            r#"{"type":"object","properties":{"x":{"type":"string"}}}"#,
            &["review".into()],
        );
        assert!(json.is_none());
    }

    #[test]
    fn broken_yaml_lists_but_refuses_apply() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("leaky.yml"), "- just a list\n").unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let got = presets.get("leaky").unwrap();
        assert!(got.broken.is_some(), "{got:?}");
        assert!(presets.apply("leaky").is_err());
        presets.delete("leaky").unwrap();
        assert!(presets.get("leaky").is_none());
    }

    #[test]
    fn resync_picks_up_hand_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let presets = AgentPresets::load(path.clone());
        std::fs::write(path.join("hand.yml"), "name: 手改\ntools:\n  - bash\n").unwrap();
        assert!(presets.get("hand").is_none());
        presets.resync();
        let got = presets.get("hand").unwrap();
        assert_eq!(got.name, "手改");
        assert_eq!(got.tools, Some(vec!["bash".into()]));
    }

    #[test]
    fn migrates_legacy_toml_into_yaml() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("daily.toml"),
            "id = \"daily\"\nname = \"日常\"\npersona = \"守住。\"\ntools = [\"bash\"]\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("roster.toml"), "current = \"daily\"\n").unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let got = presets.get("daily").unwrap();
        assert_eq!(got.name, "日常");
        assert_eq!(got.tools, Some(vec!["bash".into()]));
        assert_eq!(presets.current_id(), "daily");
        assert!(dir.path().join("daily").join(AGENT_FILE).is_file());
        assert!(!dir.path().join("daily.yml").is_file());
        assert!(!dir.path().join("daily.toml").is_file());
    }

    #[test]
    fn filter_specs_keeps_allowlisted_order() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        presets.apply(MINIMAL_PRESET_ID).unwrap();
        let names: Vec<_> = presets
            .filter_specs(vec![
                spec("web_search"),
                spec("bash"),
                spec("read_file"),
                spec("cordis_plugin"),
            ])
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, vec!["bash", "read_file"]);
    }

    #[test]
    fn directory_preset_and_legacy_yml_both_load() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("review").join("agents")).unwrap();
        std::fs::write(
            dir.path().join("review").join(AGENT_FILE),
            "name: 评审\ntools:\n  - read_file\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("review").join("agents").join("explore.yml"),
            "name: 探\ntools:\n  - read_file\n  - grep\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("legacy.yml"),
            "name: 旧\ntools:\n  - bash\n",
        )
        .unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let review = presets.get("review").unwrap();
        assert_eq!(review.name, "评审");
        assert!(review.agents.contains_key("explore"));
        assert_eq!(presets.get("legacy").unwrap().name, "旧");
    }

    #[test]
    fn project_agents_overlay_merges_shipped_roster() {
        let home = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(proj.path().join("code").join("agents")).unwrap();
        std::fs::write(
            proj.path().join("code").join("agents").join("review.yml"),
            "name: 审\ndescription: 只读评审\ntools:\n  - read_file\n",
        )
        .unwrap();
        let presets =
            AgentPresets::load_layers(home.path().to_path_buf(), Some(proj.path().to_path_buf()));
        let code = presets.get(DEFAULT_PRESET_ID).unwrap();
        assert_eq!(code.origin, PresetOrigin::Project);
        assert!(code.agents.contains_key("explore"));
        assert!(code.agents.contains_key("review"));
        assert_eq!(code.agents.get("review").unwrap().name, "审");
    }

    #[test]
    fn directory_wins_over_legacy_yml() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("review.yml"),
            "name: 文件\ntools:\n  - bash\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("review")).unwrap();
        std::fs::write(
            dir.path().join("review").join(AGENT_FILE),
            "name: 目录\ntools:\n  - read_file\n",
        )
        .unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        assert_eq!(presets.get("review").unwrap().name, "目录");
    }

    #[tokio::test]
    async fn execute_blocks_tools_off_the_preset() {
        let ctx = Context::new();
        crate::install_without_llm(&ctx).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let user = presets.create().unwrap();
        presets
            .remove_tool(&user.id, "ghost", &["keep".into(), "ghost".into()])
            .unwrap();
        ctx.provide(AGENT_PRESETS, presets).unwrap();
        let tools = ctx.require::<Tools>(TOOLS).unwrap();
        let blocked = tools
            .execute(ToolCall {
                id: "1".into(),
                name: "ghost".into(),
                arguments: "nope".into(),
            })
            .await;
        assert!(
            blocked.content.contains("预设") && blocked.content.contains("/preset"),
            "{}",
            blocked.content
        );
        let allowed = tools
            .execute(ToolCall {
                id: "2".into(),
                name: "keep".into(),
                arguments: "ok".into(),
            })
            .await;
        assert_eq!(allowed.content, "ok");
    }

    #[test]
    fn resident_matches_full_names_and_prefixes() {
        let list = vec![
            "mcp_browser__*".to_string(),
            "lsp".to_string(),
            "*".to_string(),
        ];
        assert!(resident_matches(&list, "mcp_browser__browser_open"));
        assert!(resident_matches(&list, "lsp"));
        assert!(!resident_matches(&list, "lsp_extra"));
        // 单独的 * 不算通配（校验也会拒），不能把整个按需目录塞回工具表。
        assert!(!resident_matches(&list, "mcp_linear__save_issue"));
        assert!(!resident_matches(&[], "lsp"));
    }

    #[test]
    fn is_resident_follows_the_current_preset() {
        let mut preset = AgentPreset::new("t");
        preset.resident_tools = vec!["mcp_browser__*".into()];
        let presets = AgentPresets::overlay(preset);
        assert!(presets.is_resident("mcp_browser__browser_snapshot"));
        assert!(!presets.is_resident("mcp_cua-driver__click"));
        let plain = AgentPresets::overlay(AgentPreset::new("u"));
        assert!(!plain.is_resident("mcp_browser__browser_snapshot"));
    }

    /// 按需名单写在预设自己的 YAML 里：内置 `code` 带一份，`minimal` 不写 = 全部常驻。
    #[test]
    fn on_demand_tools_come_from_the_preset_yaml() {
        let home = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load_layers(home.path().to_path_buf(), None);
        assert!(presets.is_on_demand("workflow"));
        assert!(!presets.is_on_demand("web_search"));
        assert!(!presets.is_on_demand("search_tool"));
        // `code` 不准调度 / cordis_*，按需名单也不列。`cordis` 是写插件的预设：
        // 那两颗是主业，常驻；别的低频工具照样按需。
        assert!(!presets.is_on_demand("scheduler_create"));
        assert!(!presets.is_on_demand("cordis_plugin"));
        presets.pin(CORDIS_PRESET_ID).unwrap();
        assert!(!presets.is_on_demand("cordis_plugin"));
        assert!(!presets.is_on_demand("cordis_inspect"));
        assert!(presets.is_on_demand("workflow"));
        presets.pin(MINIMAL_PRESET_ID).unwrap();
        assert!(!presets.is_on_demand("list_agents"));
    }

    /// 旧的用户层覆盖（写于 `on_demand_tools` 出现之前）沿用内置名单，写 `[]` 才是
    /// 全部常驻。不然一份旧覆盖就把低频工具全塞回工具表。
    #[test]
    fn overlay_without_on_demand_keeps_the_shipped_list() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(DEFAULT_PRESET_ID);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(AGENT_FILE),
            "name: 编码\npersona: 旧覆盖\ntools:\n  - read_file\n  - workflow\n",
        )
        .unwrap();
        let presets = AgentPresets::load_layers(home.path().to_path_buf(), None);
        assert_eq!(presets.current().persona.trim(), "旧覆盖");
        assert!(presets.is_on_demand("workflow"), "沿用内置名单");

        std::fs::write(
            dir.join(AGENT_FILE),
            "name: 编码\npersona: 新覆盖\non_demand_tools: []\n",
        )
        .unwrap();
        let presets = AgentPresets::load_layers(home.path().to_path_buf(), None);
        assert!(!presets.is_on_demand("workflow"), "[] = 全部常驻");
    }

    /// 一份声明了分组和共享状态的预设：`看` 当枢纽，`查` 是组员。
    fn write_patrol(presets_dir: &Path) {
        let agents = presets_dir.join("patrol").join(AGENTS_DIR);
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(
            presets_dir.join("patrol").join(AGENT_FILE),
            "name: 巡查\ntools: [task]\nteams:\n  - name: 巡查组\n    hub: 看\n    members: [看, 查]\n\
             shared_state:\n  - memory: patrol-findings\n    owner: 看\n    note: 结论\n",
        )
        .unwrap();
        for role in ["看", "查"] {
            std::fs::write(
                agents.join(format!("{role}.yml")),
                format!("name: {role}\n"),
            )
            .unwrap();
        }
    }

    /// 写坏的角色文件，哪条路都不能把它弄丢、也不能变成一个不受限的空角色：改名、复制、
    /// 照着它新建都拒，说清先改好哪个；读不出来的文件（不是 UTF-8）也算写坏。
    #[test]
    fn a_broken_role_is_never_lost_or_opened_up() {
        let home = tempfile::tempdir().unwrap();
        write_patrol(home.path());
        let file = home.path().join("patrol").join(AGENTS_DIR).join("查.yml");
        let broken = "name: 查\nread_only: true\ntools: read_file\n";
        std::fs::write(&file, broken).unwrap();
        let presets = AgentPresets::load(home.path().to_path_buf());
        let before = presets.list().len();

        for to in ["查", "查二"] {
            let err = presets
                .rename_subagent("patrol", "查", to, "新名字".into())
                .unwrap_err();
            assert!(err.contains("写坏了"), "{to}: {err}");
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);

        let copied = presets.duplicate("patrol").unwrap_err();
        assert!(
            copied.contains("查") && copied.contains("写坏了"),
            "{copied}"
        );
        let based = presets.create_custom("新的", None, "", Some("patrol"));
        assert!(based.unwrap_err().contains("写坏了"));
        assert_eq!(presets.list().len(), before);
        let dirs = std::fs::read_dir(home.path()).unwrap().flatten();
        let left: Vec<_> = dirs.filter(|e| e.path().is_dir()).collect();
        assert_eq!(left.len(), 1, "不留半成品目录：{left:?}");

        std::fs::write(&file, [0xff, 0xfe, 0x00]).unwrap();
        presets.resync();
        let patrol = presets.get("patrol").unwrap();
        assert!(patrol.agents["查"].broken.is_some(), "{patrol:?}");
    }

    /// 没点名角色时用 `general-purpose`；它写坏了就报它，不悄悄换成别的。
    #[test]
    fn the_default_role_is_not_swapped_when_it_is_broken() {
        let home = tempfile::tempdir().unwrap();
        write_patrol(home.path());
        let presets = AgentPresets::load(home.path().to_path_buf());
        presets.pin("patrol").unwrap();
        assert_eq!(
            presets.default_role().as_deref(),
            Some("查"),
            "没有就用第一个"
        );
        let agents = home.path().join("patrol").join(AGENTS_DIR);
        std::fs::write(agents.join("general-purpose.yml"), "tools: read_file\n").unwrap();
        assert_eq!(presets.default_role().as_deref(), Some("general-purpose"));
        assert!(presets.broken_role("general-purpose").is_some());
    }

    /// 一份预设写成 YAML 的样子，连同它的角色：比较两份是不是一回事。
    fn whole(p: &AgentPreset) -> Vec<(String, serde_yaml::Mapping)> {
        let roles = p
            .agents
            .iter()
            .map(|(id, r)| (id.clone(), overlay::fields(r)));
        std::iter::once((String::new(), overlay::fields(p)))
            .chain(roles)
            .collect()
    }

    fn edit_of(p: &AgentPreset) -> PresetEdit {
        PresetEdit {
            name: p.name.clone(),
            description: p.description.clone(),
            icon: p.icon.clone(),
            order: p.order,
            persona: p.persona.clone(),
            replace_prompt: p.replace_prompt,
            tools: p.tools.clone(),
            resident_tools: Some(p.resident_tools.clone()),
            on_demand_tools: Some(p.on_demand_tools.clone()),
            skills: Some(p.skills.clone()),
            mcp_servers: Some(p.mcp_servers.clone()),
            plugins: Some(p.plugins.clone()),
            hooks: Some(p.hooks),
            starters: Some(p.starters.clone()),
            teams: Some(p.teams.clone()),
            shared_state: Some(p.shared_state.clone()),
            agents: p.agents.clone().into_iter().collect(),
        }
    }

    /// 改内置预设的一项，盘上只有这一项；没动过的角色不留文件。
    #[test]
    fn saving_a_shipped_preset_writes_only_what_changed() {
        let home = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(home.path().to_path_buf());
        let mut edit = edit_of(&presets.get("code").unwrap());
        edit.description = "我的说法".into();
        for (id, role) in &mut edit.agents {
            if id == "explore" {
                role.model = Some("cheap".into());
            }
        }
        presets.update("code", edit).unwrap();
        let dir = home.path().join("code");
        let written = |path: PathBuf| {
            let raw = std::fs::read_to_string(path).unwrap();
            serde_yaml::from_str::<serde_yaml::Value>(&raw).unwrap()
        };
        let want: serde_yaml::Value = serde_yaml::from_str("description: 我的说法").unwrap();
        assert_eq!(written(dir.join(AGENT_FILE)), want);
        let want: serde_yaml::Value = serde_yaml::from_str("model: cheap").unwrap();
        assert_eq!(written(dir.join(AGENTS_DIR).join("explore.yml")), want);
        let left = std::fs::read_dir(dir.join(AGENTS_DIR)).unwrap().count();
        assert_eq!(left, 1, "没动过的角色不留文件");

        // 改回来：那份角色文件也收掉。
        let shipped = parse_shipped("code").unwrap();
        presets.update("code", edit_of(&shipped)).unwrap();
        assert!(!dir.join(AGENTS_DIR).join("explore.yml").exists());
        let again = AgentPresets::load(home.path().to_path_buf());
        assert_eq!(whole(&again.get("code").unwrap()), whole(&shipped));
    }

    /// 存完重读还是那一份，包括「回到默认」的几项：工具改成全部、去掉只读、清空说明……
    /// 只写不一样的几项时，这些不明写就成了沿用内置。
    #[test]
    fn what_was_saved_is_what_loads_again() {
        type Change = fn(&mut PresetEdit);
        fn role<'a>(e: &'a mut PresetEdit, id: &str) -> &'a mut AgentPreset {
            &mut e.agents.iter_mut().find(|(r, _)| r == id).unwrap().1
        }
        let changes: [(&str, Change); 12] = [
            ("全部工具", |e| e.tools = None),
            ("不用工具", |e| e.tools = Some(Vec::new())),
            ("清空说明和人设", |e| {
                e.description.clear();
                e.persona.clear();
            }),
            ("不设按需名单", |e| e.on_demand_tools = Some(None)),
            ("去掉图标和排序", |e| {
                e.icon = None;
                e.order = None;
            }),
            ("收窄范围", |e| {
                e.skills = Some(Some(vec!["a".into()]));
                e.hooks = Some(Some(false));
            }),
            ("角色去掉只读", |e| {
                role(e, "explore").read_only = false
            }),
            ("角色不带目录", |e| {
                role(e, "general-purpose").listings = false
            }),
            ("角色全部工具", |e| role(e, "review").tools = None),
            ("角色清空人设", |e| role(e, "review").persona.clear()),
            ("角色常驻加模型", |e| {
                role(e, "review").keep_alive = Some(true);
                role(e, "review").model = Some("m".into());
            }),
            ("加一个角色", |e| {
                e.agents.push(("审查".into(), AgentPreset::new("审查")));
            }),
        ];
        for id in ["code", "cordis", "master"] {
            for (what, change) in &changes {
                let home = tempfile::tempdir().unwrap();
                let presets = AgentPresets::load(home.path().to_path_buf());
                let mut edit = edit_of(&presets.get(id).unwrap());
                change(&mut edit);
                let saved = presets.update(id, edit).unwrap();
                let again = AgentPresets::load(home.path().to_path_buf());
                assert_eq!(
                    whole(&again.get(id).unwrap()),
                    whole(&saved),
                    "{id}：{what}"
                );
                // 再改回内置的样子，也对得上。
                let shipped = parse_shipped(id).unwrap();
                let mut back = edit_of(&shipped);
                back.agents
                    .extend(saved.agents.get("审查").map(|r| ("审查".into(), r.clone())));
                let saved = again.update(id, back).unwrap();
                let again = AgentPresets::load(home.path().to_path_buf());
                assert_eq!(
                    whole(&again.get(id).unwrap()),
                    whole(&saved),
                    "{id}：撤销{what}"
                );
            }
        }
    }

    /// 没动过的几项跟着下层变：内置的更新了，改过一处的人也收得到。
    #[test]
    fn untouched_fields_follow_the_layer_below() {
        let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write_patrol(home.path());
        let load = || {
            let project = Some(project.path().to_path_buf());
            AgentPresets::load_layers(home.path().to_path_buf(), project)
        };
        let over = project.path().join("patrol");
        std::fs::create_dir_all(&over).unwrap();
        std::fs::write(over.join(AGENT_FILE), "description: 这个项目用\n").unwrap();
        let presets = load();
        let mut edit = edit_of(&presets.get("patrol").unwrap());
        edit.icon = Some("shield".into());
        presets.update("patrol", edit).unwrap();

        let below = home.path().join("patrol").join(AGENT_FILE);
        std::fs::write(
            &below,
            "name: 巡查二\ntools: [task, bash]\npersona: 新人设\n",
        )
        .unwrap();
        let patrol = load().get("patrol").unwrap();
        assert_eq!(patrol.origin, PresetOrigin::Project);
        assert_eq!(patrol.description, "这个项目用");
        assert_eq!(patrol.icon.as_deref(), Some("shield"));
        assert_eq!(patrol.name, "巡查二");
        assert_eq!(patrol.persona, "新人设");
        assert_eq!(patrol.tools, Some(vec!["task".into(), "bash".into()]));
    }

    /// 0.4.0 存的是整份副本（带 `id`）：没写的一项就是默认值，不是沿用内置的，读出来不能变样。
    /// 下次保存才换成只写改动。
    #[test]
    fn an_old_whole_copy_still_means_what_it_said() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("code");
        std::fs::create_dir_all(dir.join(AGENTS_DIR)).unwrap();
        std::fs::write(
            dir.join(AGENT_FILE),
            "id: code\nname: 编码\npersona: 旧的\n",
        )
        .unwrap();
        let explore = dir.join(AGENTS_DIR).join("explore.yml");
        std::fs::write(&explore, "name: 探索\ntools: [read_file]\n").unwrap();
        let presets = AgentPresets::load(home.path().to_path_buf());
        let code = presets.get("code").unwrap();
        assert_eq!(code.tools, None, "没写就是全部工具");
        assert!(code.on_demand_tools.is_some(), "后来才有的沿用内置");
        assert!(!code.agents["explore"].read_only, "没写就是不只读");
        assert!(code.agents["review"].read_only, "没有文件的角色是内置的");

        presets.update("code", edit_of(&code)).unwrap();
        let raw = std::fs::read_to_string(dir.join(AGENT_FILE)).unwrap();
        assert!(
            raw.contains("tools: null") && !raw.contains("\nid:"),
            "{raw}"
        );
        assert!(std::fs::read_to_string(&explore)
            .unwrap()
            .contains("read_only: false"));
        let again = AgentPresets::load(home.path().to_path_buf());
        assert_eq!(whole(&again.get("code").unwrap()), whole(&code));
    }

    /// 上层的角色文件没写 `keep_alive` / `model` / `effort` 就沿用下层的：旧的一份覆盖不该
    /// 把这几项悄悄抹掉。写了就用它的。
    #[test]
    fn a_role_overlay_keeps_what_it_does_not_say() {
        let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write_patrol(home.path());
        let below = home.path().join("patrol").join(AGENTS_DIR).join("看.yml");
        std::fs::write(
            &below,
            "name: 看\nkeep_alive: true\nmodel: m\neffort: low\n",
        )
        .unwrap();
        let over = project.path().join("patrol").join(AGENTS_DIR);
        std::fs::create_dir_all(&over).unwrap();
        let role = |yaml: &str| {
            std::fs::write(over.join("看.yml"), yaml).unwrap();
            let project = Some(project.path().to_path_buf());
            let presets = AgentPresets::load_layers(home.path().to_path_buf(), project);
            presets.get("patrol").unwrap().agents["看"].clone()
        };
        let old = role("name: 看\npersona: 旧人设\n");
        assert_eq!(old.persona, "旧人设");
        assert_eq!(old.keep_alive, Some(true));
        assert_eq!(old.model.as_deref(), Some("m"));
        assert_eq!(old.effort.as_deref(), Some("low"));
        let new = role("name: 看\nkeep_alive: false\nmodel: n\n");
        assert_eq!(new.keep_alive, Some(false));
        assert_eq!(new.model.as_deref(), Some("n"));
    }

    /// 协作段讲给主会话的是全貌，讲给组员的是自己的组和枢纽。
    #[test]
    fn collaboration_is_told_from_where_the_agent_sits() {
        let home = tempfile::tempdir().unwrap();
        write_patrol(home.path());
        let presets = AgentPresets::load_layers(home.path().to_path_buf(), None);
        let patrol = presets.get("patrol").unwrap();
        assert!(patrol.broken.is_none(), "{:?}", patrol.broken);

        let main = AgentPresets::overlay(patrol.clone())
            .collab_section()
            .unwrap();
        assert!(main.contains("自动进对应的组"), "{main}");
        let mut role = patrol.agents["查"].clone();
        role.inherit_scope(&patrol);
        role.is_role = true;
        let member = AgentPresets::overlay(role).collab_section().unwrap();
        assert!(
            member.contains("枢纽是看") && member.contains("[[patrol-findings]]"),
            "{member}"
        );
    }

    /// 覆盖文件没写分组 / 共享状态就沿用下层的（旧覆盖不该把协作方式整个抹掉）；写 `[]`
    /// 才是不要。编辑写盘前按名册校验。
    #[test]
    fn overlays_keep_the_collaboration_below_unless_they_say_otherwise() {
        let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write_patrol(home.path());
        let over = project.path().join("patrol");
        std::fs::create_dir_all(&over).unwrap();
        let load = || {
            let project = Some(project.path().to_path_buf());
            AgentPresets::load_layers(home.path().to_path_buf(), project)
        };
        std::fs::write(over.join(AGENT_FILE), "name: 巡查\npersona: 旧覆盖\n").unwrap();
        let patrol = load().get("patrol").unwrap();
        assert_eq!(patrol.persona.trim(), "旧覆盖");
        assert_eq!(patrol.teams.as_ref().map(Vec::len), Some(1), "沿用下层分组");
        assert!(patrol.shared_state.as_ref().is_some_and(|s| !s.is_empty()));

        std::fs::write(
            over.join(AGENT_FILE),
            "name: 巡查\npersona: 新覆盖\nteams: []\nshared_state: []\n",
        )
        .unwrap();
        let presets = load();
        let patrol = presets.get("patrol").unwrap();
        assert_eq!(patrol.teams.as_deref(), Some(&[][..]), "[] = 不分组");

        let bad = PresetEdit {
            name: "巡查".into(),
            agents: vec![("查".into(), AgentPreset::default())],
            teams: Some(Some(vec![TeamDef {
                name: "组".into(),
                members: vec!["查".into(), "无名".into()],
                hub: None,
                note: String::new(),
            }])),
            ..Default::default()
        };
        let err = presets.update("patrol", bad).unwrap_err();
        assert!(err.contains("不是这个预设的子代理"), "{err}");
    }

    /// 从零新建的预设把默认名单写进自己的 YAML，之后改它就是改那份文件。
    #[test]
    fn new_presets_start_from_the_default_on_demand_list() {
        let home = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load_layers(home.path().to_path_buf(), None);
        let made = presets.create_custom("空白", None, "", None).unwrap();
        let list = made.on_demand_tools.clone().unwrap();
        for entry in parse_shipped(DEFAULT_PRESET_ID)
            .unwrap()
            .on_demand_tools
            .unwrap()
        {
            assert!(list.contains(&entry), "{entry}: {list:?}");
        }
        // 新预设什么工具都准：默认预设不准、没列的低频工具也补成按需。
        for extra in SEED_EXTRA_ON_DEMAND {
            assert!(list.iter().any(|e| e == extra), "{extra}: {list:?}");
        }
        let written = std::fs::read_to_string(presets.file_of(&made.id).unwrap()).unwrap();
        assert!(written.contains("on_demand_tools:"), "{written}");
    }

    /// 按需名单的写法同常驻名单，另外不收会盖住发现口的条目。
    #[test]
    fn on_demand_entries_are_validated() {
        assert!(check_on_demand(vec!["scheduler_*".into(), "workflow".into()]).is_ok());
        for bad in ["*", "can*vas", "search_tool", "use_*", "s*"] {
            assert!(check_on_demand(vec![bad.into()]).is_err(), "{bad}");
        }
    }
}

#[cfg(test)]
mod subagent_policy_tests {
    use super::*;

    #[test]
    fn subagents_keys_parse_and_missing_items_take_defaults() {
        let p: AgentPreset = serde_yaml::from_str(
            "id: x\nname: X\nsubagents:\n  max_depth: 2\n  checkin:\n    steps: 5\n    tokens: 0\n",
        )
        .unwrap();
        let policy = p.subagent_policy();
        assert_eq!(policy.max_depth(), 2);
        let c = policy.checkin();
        assert_eq!(c.steps, Some(5));
        assert_eq!(c.minutes, CheckIn::DEFAULT.minutes, "没写的取默认");
        assert_eq!(c.tokens, Some(0), "写 0 是关掉");

        let bare = AgentPreset::new("y").subagent_policy();
        assert_eq!(bare.max_depth(), crate::tools::task::MAX_SUBAGENT_DEPTH);
        assert_eq!(bare.checkin(), CheckIn::DEFAULT);
    }

    #[test]
    fn a_role_inherits_its_presets_subagent_policy() {
        let mut parent = AgentPreset::new("p");
        parent.subagents = Some(SubagentPolicy {
            max_depth: Some(3),
            checkin: None,
        });
        let mut role = AgentPreset::new("r");
        role.inherit_scope(&parent);
        assert_eq!(role.subagent_policy().max_depth(), 3);
    }
}
