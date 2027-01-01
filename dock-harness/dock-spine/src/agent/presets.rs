//! Named `"agentPresets"`: roster + persona + tool allowlist.
//!
//! One agent is one file, `<id>.yml` (persona, tool allowlist, whom it may
//! dispatch). Layers (later wins, field by field): crate shipped <
//! `~/.dock/presets` < project `.dock/presets`. The old one-directory-per-preset
//! layout still loads ([`lay_old_dir`]). Drop a file — no code change.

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
/// 不绑项目的全局会话（日常聊天 + 总控）。绑定规则见 `session/chat.rs` 的 `bound_preset`。
pub const MASTER_PRESET_ID: &str = "master";

const PERSONA_OPEN: &str = "<agent-preset>\n";
const PERSONA_CLOSE: &str = "\n</agent-preset>";
const BLOCKED: &str = "当前 Agent 预设未包含此工具。用 /preset 调整工具集。";
const ROSTER_FILE: &str = "roster.yml";
/// [`ROSTER_FILE`] 占着的名字：agent 叫这个就写到它头上去了。
const ROSTER_ID: &str = "roster";
const AGENT_FILE: &str = "agent.yml";
const AGENTS_DIR: &str = "agents";
const FILE_HEADER: &str = "# Dock agent 定义：一个文件一个 agent，文件名就是 id（小写字母、数字、-，或 1–16 个汉字）。\n\
# 能选来直接对话，也能被别的 agent 派出去。\n\
# 省略 tools = 当前进程全部已注册工具；[] = 空；列表 = 允许名单（Dock 工具名）。\n\
# 省略 agents = 谁都能派；[] = 不派；列表 = 只能派这几个。\n\
# replace_prompt: true 时 persona 就是整份系统提示。\n\
# 改的是内置的（或下面一层已有的）：只写和它不同的几项，没写的沿用它；写成 null 回到默认（tools: null = 全部工具）。\n";
/// 项目里放 agent 的地方。写成相对路径：换个目录、换台机器，给模型看的文字不变（前缀缓存）。
pub(crate) const WORKSPACE_DIR: &str = ".dock/presets";

/// 内置的 agent：id 和它的那份文件。按「能动什么」和「站在哪一边」分，不按主题分：编码把事
/// 做成，调查把事查清（只读），审查专门挑错（只读）；极简、Master 是编码的变体。
const SHIPPED: &[(&str, &str)] = &[
    (DEFAULT_PRESET_ID, include_str!("../../presets/code.yml")),
    ("explore", include_str!("../../presets/explore.yml")),
    ("review", include_str!("../../presets/review.yml")),
    (MINIMAL_PRESET_ID, include_str!("../../presets/minimal.yml")),
    (MASTER_PRESET_ID, include_str!("../../presets/master.yml")),
];

/// 以前叫过的名字，老会话、旧文件、`task` 和名单里写的都还认。
const ALIASES: &[(&str, &str)] = &[("general-purpose", DEFAULT_PRESET_ID)];

/// 旧名换成现在的 id；不是旧名就原样。
pub(crate) fn canonical_id(id: &str) -> &str {
    ALIASES
        .iter()
        .find(|(old, _)| *old == id)
        .map_or(id, |(_, now)| now)
}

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
    /// 按需工具：本地工具也不进模型工具表，模型只在「按需工具」提醒里看到名字，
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
    /// 它能派谁（写在文件里的 `agents:`）：id 的名单。`None` = 谁都能派；`[]` = 一个都不能。
    #[serde(default, rename = "agents", skip_serializing_if = "Option::is_none")]
    pub delegates: Option<Vec<String>>,
    /// 它能派的那几个，加载完按 [`Self::delegates`] 算好（[`link`]），不进文件。只有一层：
    /// 里面各自的这一项是空的。
    #[serde(skip)]
    pub agents: IndexMap<String, AgentPreset>,
    #[serde(skip)]
    pub broken: Option<String>,
    #[serde(skip)]
    pub origin: PresetOrigin,
    /// 从旧目录里读来的（[`OldFile`]）；平铺的文件是 `None`。
    #[serde(skip)]
    pub old: Option<OldFile>,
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
    /// 能派谁（它自己写了 `agents:` 的，只留名单里的）。分组、共享状态、子代理的规矩说的是派它的
    /// 那一整组，总是跟着走。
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
            self.agents = self.of_delegates(&parent.agents);
        }
        self.teams.clone_from(&parent.teams);
        self.shared_state.clone_from(&parent.shared_state);
        self.subagents.clone_from(&parent.subagents);
    }

    /// 这份预设的子代理规矩（没写的项取默认值）。
    pub fn subagent_policy(&self) -> SubagentPolicy {
        self.subagents.clone().unwrap_or_default()
    }

    /// `all` 里它能派的那几个（[`Self::delegates`]）。
    fn of_delegates(&self, all: &IndexMap<String, AgentPreset>) -> IndexMap<String, AgentPreset> {
        let mut mine = all.clone();
        if let Some(named) = &self.delegates {
            mine.retain(|id, _| named.iter().any(|n| canonical_id(n) == id));
        }
        mine
    }

    pub fn builtin(&self) -> bool {
        self.origin == PresetOrigin::Shipped
    }

    /// 它派出去的 `type_id`（认旧名）显示成什么名字。不在名单里是 `None`。
    pub fn role_label(&self, type_id: &str) -> Option<String> {
        // `task` 的 `subagent_type: self`：分出来的自己，不在名册上（docs/SUBAGENT-FORK.md 第 2 节）。
        if type_id == "self" {
            return Some("分支".into());
        }
        let name = self.agents.get(canonical_id(type_id))?.name.trim();
        Some(if name.is_empty() { type_id } else { name }.to_string())
    }

    /// 这份预设套上一份编辑之后的样子，不写盘（预设编辑器预览没保存的草稿）。校验和
    /// [`AgentPresets::update`] 同一套。
    pub fn with_edit(mut self, edit: PresetEdit) -> Result<Self, String> {
        check_edit(edit, &self.agents)?.apply(&mut self);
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
    /// 宿主开页时给的改法（[`AgentPresets::set_host`]）。重读盘会换掉整张表，所以单独存着，
    /// 每次读完再叠到当前预设上。
    host: Option<HostOverride>,
    /// 不从盘上重读的那种（`persist: false`）：第一次叠宿主设置之前当前预设的原样，再叠时从它起步，
    /// 规则不会接两遍。从盘上读的用不着（`resync` 重读一份干净的）。
    host_base: Option<AgentPreset>,
}

/// 宿主开页时对这一页预设的改法：网关 `thread/start` / `thread/open` 的 `instructions`、
/// `instructionsMode`、`tools`。只在内存里，不写盘。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostOverride {
    /// 宿主自己的规则。
    pub instructions: Option<String>,
    /// `true` = 规则整份替换系统提示；`false` = 接在人设后面。
    pub replace: bool,
    pub tools: HostTools,
    /// 这一页常驻的工具（写法同 [`AgentPreset::resident_tools`]）：宿主带来的 MCP 服务器的
    /// 工具直接进工具表，不用先搜。
    pub resident: Vec<String>,
    /// 工具的允许名单（写法同 [`AgentPreset::tools`]，`Some([])` = 一颗不给），`None` = 照预设。
    pub tool_list: Option<Vec<String>>,
    /// 技能的允许名单（同 [`AgentPreset::skills`]），`None` = 照预设。
    pub skills: Option<Vec<String>>,
}

/// 宿主给这一页的工具档位。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostTools {
    /// 照预设。
    #[default]
    All,
    /// 只读场景（[`AgentPreset::read_only`]）：不改项目。
    Read,
    /// 一颗工具、一个技能都不给，只说话。
    None,
}

impl HostOverride {
    fn apply(&self, preset: &mut AgentPreset) {
        if let Some(text) = &self.instructions {
            if self.replace || preset.persona.trim().is_empty() {
                preset.persona = text.clone();
            } else {
                preset.persona = format!("{}\n\n{text}", preset.persona.trim_end());
            }
            preset.replace_prompt = self.replace;
        }
        // 先上启动参数的名单，再上这一页的档位：页上说了「一颗不给」就真的一颗不给。
        if let Some(list) = &self.tool_list {
            preset.tools = Some(list.clone());
        }
        if let Some(list) = &self.skills {
            preset.skills = Some(list.clone());
        }
        match self.tools {
            HostTools::All => {}
            HostTools::Read => preset.read_only = true,
            HostTools::None => {
                preset.tools = Some(Vec::new());
                preset.resident_tools = Vec::new();
                preset.skills = Some(Vec::new());
            }
        }
        for name in &self.resident {
            if !preset.resident_tools.contains(name) {
                preset.resident_tools.push(name.clone());
            }
        }
    }
}

/// 把宿主的改法叠到当前预设上。表是刚从盘上读来的（或刚叠之前重读过），不会叠两遍。
fn apply_host(inner: &mut Inner) {
    let Some(host) = inner.host.clone() else {
        return;
    };
    let id = inner.current.clone();
    let preset = inner
        .presets
        .entry(id.clone())
        .or_insert_with(|| AgentPreset::new(id));
    host.apply(preset);
}

/// Named `agentPresets` service. TUI live-looks it; the loop filters specs
/// and execute at the call site.
#[derive(Clone)]
pub struct AgentPresets {
    inner: Arc<Mutex<Inner>>,
    /// 从父会话继承下来的工具排序依据。子代理 overlay 只带**一个**角色预设，
    /// 自己算出来的先后只看得见这一个角色——和父会话排得不一样，工具表就对不齐，
    /// 公共的开头白排。见 [`Self::universal_tools`]。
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
    /// 真正 spawn 子代理走这条：不继承的话，父子两边的工具表排得不一样，都有的那几颗
    /// 就不在同一个开头里，公共头每次冷启动都要重付。预览类的调用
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
                host: None,
                host_base: None,
            })),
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

    /// 对着用户那一头的事：直接问用户、管这场对话的目标、请用户接手，还有装停插件（它管住的是
    /// 之后每一次调用，不该由派出去的来定）。被派出去的做不了，名单里写了也一样，有话跟派它的说。摆不出来，搜不到，硬调也拒（`Tools::outside_allowlist`）。
    pub fn is_for_main_only(&self, name: &str) -> bool {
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

    /// `/cd`：项目层换成新目录的。
    pub fn set_workspace_root(&self, cwd: &Path) {
        {
            let mut inner = self.inner.lock().unwrap();
            if !inner.persist {
                return;
            }
            inner.project_dir = Some(cwd.join(".dock").join("presets"));
        }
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
        let host = inner.host.take();
        let mut loaded = load_inner(user, project);
        if loaded.presets.contains_key(&keep) {
            loaded.current = keep;
        }
        loaded.host = host;
        apply_host(&mut loaded);
        *inner = loaded;
    }

    /// 在 `cwd` 这个项目里能用的那个预设：现读内置 + 用户层 + `cwd/.dock/presets`，
    /// 不碰本份的项目层和当前预设。网关一个进程服务多个项目，开新页前拿它校验——
    /// 根上那份的项目层是进程 cwd，GUI 下是应用数据目录，不是用户的项目。
    pub fn get_at(&self, cwd: &Path, id: &str) -> Option<AgentPreset> {
        self.layers_at(cwd).swap_remove(canonical_id(id))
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

    /// 这一份（按页 fork 出来的）叠上宿主的改法：规则、工具档位（网关 `thread/start` /
    /// `thread/open`）。只在内存里，不写盘、不改 `roster.yml`，别的页看不到；重读盘之后照样
    /// 叠着，续上这个会话时宿主再给一次。回叠完的当前预设。
    pub fn set_host(&self, host: HostOverride) -> AgentPreset {
        let mut inner = self.inner.lock().unwrap();
        inner.host = Some(host);
        if inner.persist {
            drop(inner);
            // 从盘上重读一份干净的再叠：同一页再给一次不会把规则接两遍。
            self.resync();
        } else {
            // 不重读盘的：从第一次叠之前的原样起步再叠。
            let id = inner.current.clone();
            if inner.host_base.is_none() {
                inner.host_base = inner.presets.get(&id).cloned();
            }
            if let Some(base) = inner.host_base.clone() {
                inner.presets.insert(id, base);
            }
            apply_host(&mut inner);
            drop(inner);
        }
        self.current()
    }

    /// 当前预设明确写了 `tools: []`：一颗工具都不给，连 `search_tool` / `use_tool` 也不给。
    pub fn has_no_tools(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        inner
            .presets
            .get(&inner.current)
            .is_some_and(|p| p.broken.is_none() && p.tools.as_ref().is_some_and(Vec::is_empty))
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
        let id = canonical_id(id);
        self.inner.lock().unwrap().presets.get(id).cloned()
    }

    pub fn apply(&self, id: &str) -> Result<AgentPreset, String> {
        let id = canonical_id(id);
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
        let id = canonical_id(id);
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
        inner.current = id;
        add(&mut inner, preset)
    }

    /// 新建一个用户层预设（GUI「新建自定义预设」）：起名、可带图标，`based_on` 给了就照
    /// 它复制人设、工具名单和能派谁。写 `~/.dock/presets/<id>.yml`，**不切**当前预设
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
        preset.old = None;
        add(&mut inner, preset)
    }

    /// 整份改一个 agent（GUI 预设编辑器）：基本信息、人设、工具名单、能派谁一次写下。内置的写成
    /// 用户层覆盖（同 TUI 画布）；损坏的整份重写、不再算损坏（「用默认模板重建」）。
    ///
    /// `edit.agents` 是它能派的那几个：少了谁只是不再派它，那个 agent 还在；内容变了就是改那个
    /// agent 本身；没见过的 id 是新建一个。里面它自己那条不看：要改它，改的就是这份 `edit`。
    pub fn update(&self, id: &str, edit: PresetEdit) -> Result<AgentPreset, String> {
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(preset) = inner.presets.get(id) else {
                return Err(format!("没有预设 {id}"));
            };
            let edit = check_edit(edit, &preset.agents)?;
            let known: Vec<String> = preset.agents.keys().cloned().collect();
            names_free(&inner, &known, &edit.agents)?;
            let layer = preset.origin;
            let sent = named(&inner.presets, &edit.agents);
            let preset = inner.presets.get_mut(id).expect("上面刚查过");
            preset.broken = None;
            let fewer = known.iter().any(|id| !edit.agents.contains_key(id));
            // 本来谁都能派、这次也一个没少：新建的那些不用列。
            if fewer || (preset.delegates.is_some() && edit.agents.len() != known.len()) {
                preset.delegates = sent;
            }
            let roles = edit.agents.clone();
            edit.apply(preset);
            if preset.origin == PresetOrigin::Shipped {
                preset.origin = PresetOrigin::User;
            }
            persist_preset(&mut inner, id)?;
            for (role, def) in roles.into_iter().filter(|(role, _)| role != id) {
                put_agent(&mut inner, &role, def, layer)?;
            }
            settle(&mut inner.presets);
        }
        self.get(id).ok_or_else(|| format!("没有预设 {id}"))
    }

    /// 新建一个用户层预设，一次写下整份定义（GUI 预设页的「创建」）。先校验、再占 id、
    /// 再写盘：校验不过什么都不留，写盘失败把占下的目录收回——不会留下半成品。
    /// 没给按需名单就照从零新建的规矩抄一份（[`seed_on_demand`]）。不切当前预设。
    ///
    /// `edit.agents` 是它能派的那几个：已有的写进名单，没见过的 id 一并建好；已有、内容却改了的
    /// 拒——新建一个不该顺手改掉别人的。
    pub fn create_from(&self, edit: PresetEdit) -> Result<AgentPreset, String> {
        let id = {
            let mut inner = self.inner.lock().unwrap();
            let edit = check_edit(edit, &everyone(&inner.presets))?;
            names_free(&inner, &[], &edit.agents)?;
            let id = mint_id(&inner, PresetOrigin::User)?;
            let mut preset = AgentPreset {
                on_demand_tools: seed_on_demand(),
                ..AgentPreset::new(id.clone())
            };
            let roles = edit.agents.clone();
            preset.delegates = named(&inner.presets, &roles);
            edit.apply(&mut preset);
            preset.origin = PresetOrigin::User;
            inner.presets.insert(id.clone(), preset);
            if let Err(e) = persist_preset(&mut inner, &id) {
                inner.presets.shift_remove(&id);
                if inner.persist {
                    let _ = std::fs::remove_dir(inner.user_dir.join(&id));
                }
                return Err(e);
            }
            for (role, def) in roles {
                put_agent(&mut inner, &role, def, PresetOrigin::User)?;
            }
            settle(&mut inner.presets);
            id
        };
        self.get(&id).ok_or_else(|| format!("没有预设 {id}"))
    }

    /// 它写在哪个文件里（内置未改过的没有文件，回 `None`）。
    pub fn file_of(&self, id: &str) -> Option<PathBuf> {
        let inner = self.inner.lock().unwrap();
        let preset = inner.presets.get(canonical_id(id))?;
        if preset.origin == PresetOrigin::Shipped {
            return None;
        }
        Some(match &preset.old {
            Some(old) => old.file.clone(),
            None => file_path(&inner, preset),
        })
    }

    pub fn duplicate(&self, from: &str) -> Result<AgentPreset, String> {
        let mut inner = self.inner.lock().unwrap();
        let Some(mut preset) = inner.presets.get(from).cloned() else {
            return Err(format!("没有预设 {from}"));
        };
        if preset.broken.is_some() {
            return Err("损坏的预设不能复制".into());
        }
        let origin = persist_origin(&inner);
        let id = mint_id(&inner, origin)?;
        preset.id = id.clone();
        preset.name = format!("{} 副本", preset.name);
        preset.broken = None;
        preset.origin = origin;
        preset.order = None;
        preset.old = None;
        inner.current = id;
        add(&mut inner, preset)
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap();
        let Some(preset) = inner.presets.get(id).cloned() else {
            return Err(format!("没有预设 {id}"));
        };
        if preset.origin == PresetOrigin::Shipped {
            return Err("不能删除内置预设".into());
        }
        // 只删它自己的那份：同在一个旧目录里的别的角色各是各的 agent，不跟着删。
        remove_file_of(&mut inner, &preset)?;
        // 下面还有一层（内置的，或用户那份）就露出来。
        inner.presets = load_inner(inner.user_dir.clone(), inner.project_dir.clone()).presets;
        if !inner.presets.contains_key(&inner.current) {
            inner.current = DEFAULT_PRESET_ID.into();
        }
        apply_host(&mut inner);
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

    // 下面几个是 `/preset` 画布「子代理」那一页用的：每个子代理就是一个独立的 agent，
    // 改它就是改它那一份；从谁那儿「删掉」只是谁不再派它。

    pub fn create_subagent(&self, mode_id: &str) -> Result<(String, AgentPreset), String> {
        let id = mint_role_id(&self.inner.lock().unwrap().presets);
        let def = AgentPreset::new(id.clone());
        self.upsert_subagent(mode_id, &id, def.clone())?;
        Ok((id, def))
    }

    pub fn delete_subagent(&self, mode_id: &str, role_id: &str) -> Result<(), String> {
        self.mutate(mode_id, |preset| {
            if preset.agents.shift_remove(role_id).is_none() {
                return Err(format!("没有子代理 {role_id}"));
            }
            preset.delegates = Some(preset.agents.keys().cloned().collect());
            Ok(())
        })
    }

    pub fn set_subagent_persona(
        &self,
        _mode_id: &str,
        role_id: &str,
        persona: String,
    ) -> Result<(), String> {
        self.set_persona(role_id, persona)
    }

    pub fn add_subagent_tool(&self, _mode: &str, role_id: &str, name: &str) -> Result<(), String> {
        self.add_tool(role_id, name)
    }

    pub fn remove_subagent_tool(
        &self,
        _mode_id: &str,
        role_id: &str,
        name: &str,
        live: &[String],
    ) -> Result<(), String> {
        self.remove_tool(role_id, name, live)
    }

    pub fn assigned_subagent_tools(
        &self,
        _mode_id: &str,
        role_id: &str,
        live: &[String],
    ) -> Vec<String> {
        self.assigned_tools(role_id, live)
    }

    pub fn upsert_subagent(
        &self,
        mode_id: &str,
        role_id: &str,
        def: AgentPreset,
    ) -> Result<(), String> {
        check_id(role_id)?;
        {
            let mut inner = self.inner.lock().unwrap();
            let mode = inner.presets.get(mode_id);
            let mode = mode.ok_or_else(|| format!("没有预设 {mode_id}"))?;
            let known: Vec<String> = mode.agents.keys().cloned().collect();
            let layer = mode.origin;
            names_free(
                &inner,
                &known,
                &IndexMap::from([(role_id.into(), def.clone())]),
            )?;
            put_agent(&mut inner, role_id, def, layer)?;
            settle(&mut inner.presets);
        }
        // 限定了能派谁的，把新的加进名单。
        self.mutate_if(mode_id, |preset| match &mut preset.delegates {
            Some(list) if !list.iter().any(|id| id == role_id) => {
                list.push(role_id.to_string());
                true
            }
            _ => false,
        })
    }

    /// Rename a role id and/or display name.
    pub fn rename_subagent(
        &self,
        _mode_id: &str,
        from: &str,
        to_id: &str,
        name: String,
    ) -> Result<(), String> {
        check_id(to_id)?;
        if from == to_id {
            return self.mutate(from, |preset| {
                preset.name = name;
                Ok(())
            });
        }
        let mut inner = self.inner.lock().unwrap();
        if inner.presets.contains_key(to_id) {
            return Err(format!("子代理 id 已存在: {to_id}"));
        }
        let old = editable(&inner, from)?.clone();
        if is_shipped(from) {
            return Err(format!("内置的 {from} 不能改 id"));
        }
        let def = AgentPreset {
            name,
            ..old.clone()
        };
        put_agent(&mut inner, to_id, def, old.origin)?;
        remove_file_of(&mut inner, &old)?;
        inner.presets.shift_remove(from);
        // 谁的名单、分组里写着旧 id，跟着改。
        let mut named: Vec<String> = Vec::new();
        for (id, preset) in &mut inner.presets {
            let listed = preset.delegates.iter_mut().flatten().find(|n| *n == from);
            let listed = listed.map(|at| *at = to_id.to_string()).is_some();
            if collab::rename(&mut preset.teams, &mut preset.shared_state, from, to_id) || listed {
                named.push(id.clone());
            }
        }
        for id in named {
            persist_preset(&mut inner, &id)?;
        }
        settle(&mut inner.presets);
        Ok(())
    }

    /// `f` 改了东西（回 `true`）才落盘。
    fn mutate_if(&self, id: &str, f: impl FnOnce(&mut AgentPreset) -> bool) -> Result<(), String> {
        let mut preset = self.get(id).ok_or_else(|| format!("没有预设 {id}"))?;
        if !f(&mut preset) {
            return Ok(());
        }
        self.mutate(id, |now| {
            *now = preset;
            Ok(())
        })
    }

    /// 工具表的排序依据：名册里每一份定义把哪些工具摆在表上。
    ///
    /// 取的是**整份名册**（每个预设 + 它旗下每个角色），不是「当前预设」：子代理
    /// 的 `"agentPresets"` 是隔离的，它的 current 是角色而不是模式，按 current 算
    /// 出来的顺序父子两边对不上，那就白排了。整份名册是从同一批文件读出来的，父子
    /// 算出来一模一样。
    ///
    /// 坏掉的预设不算数。
    pub fn universal_tools(&self) -> Arc<UniversalTools> {
        if let Some(order) = &self.order {
            return order.clone();
        }
        let inner = self.inner.lock().unwrap();
        let tables = inner
            .presets
            .values()
            .filter(|p| p.broken.is_none())
            .flat_map(|p| std::iter::once(p).chain(p.agents.values()))
            .filter(|def| def.broken.is_none())
            .map(|def| TableRule {
                tools: def.tools.clone(),
                on_demand: def.on_demand_tools.clone().unwrap_or_default(),
                resident: def.resident_tools.clone(),
            })
            .collect();
        Arc::new(UniversalTools { tables })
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

    /// 行为插件 `id` 在当前预设的 `plugins` 名单里吗（[`AgentPreset::plugins`]；没写名单 = 都在）。
    /// 名单只管第三方行为插件：Dock 自带的 `harness` 不受它约束，那一条由插件宿主（crate
    /// `dock-plugins`）在问这里之前先判——spine 不认识哪些是自带的。
    pub fn allows_plugin(&self, id: &str) -> bool {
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
    /// 优先；坏掉的预设不藏任何东西。`search_tool` / `use_tool` 永远不算按需；被派出去的
    /// 靠 `send_message` 汇报，对它也不算——主会话很少用，才写进名单。
    pub fn is_on_demand(&self, name: &str) -> bool {
        if is_discovery_tool(name) || (self.depth > 0 && name == "send_message") {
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
        collab::team_of(teams, canonical_id(role)).map(|t| t.name.clone())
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
        const DEFAULT: &str = DEFAULT_PRESET_ID;
        let roster = self.current_roster();
        if roster.contains_key(DEFAULT) || self.broken_role(DEFAULT).is_some() {
            return Some(DEFAULT.into());
        }
        roster.keys().next().cloned()
    }

    /// 它能派的那个 agent `id`（认旧名），写坏的也回。带着它自己能派谁：往下再派时按它的名单。
    pub fn role(&self, id: &str) -> Option<AgentPreset> {
        let id = canonical_id(id);
        let listed = self.current().agents.get(id).cloned()?;
        Some(self.get(id).unwrap_or(listed))
    }

    /// 角色 `type_id` 写坏了：错在哪。没这个角色、或它好好的是 `None`。
    pub fn broken_role(&self, type_id: &str) -> Option<String> {
        self.current()
            .agents
            .get(canonical_id(type_id))?
            .broken
            .clone()
    }

    pub fn subagent(&self, type_id: &str) -> Option<AgentPreset> {
        self.current_roster().swap_remove(canonical_id(type_id))
    }

    /// 它派出去的 `type_id` 显示成什么名字，见 [`AgentPreset::role_label`]。
    pub fn role_label(&self, type_id: &str) -> Option<String> {
        self.current().role_label(type_id)
    }

    /// 名册 reminder 里那一段：能派谁。随名册变；怎么新建、怎么改是固定的，见
    /// [`Self::agent_file_rules`]。
    pub fn subagent_role_hint(&self) -> String {
        let roster = self.current_roster();
        if roster.is_empty() {
            return "这个 agent 不派别的 agent（它的 `agents` 名单是空的）；subagent_type 填 self 照样能用。"
                .to_string();
        }
        let mut lines = vec!["subagent_type 能填：".to_string()];
        lines.extend(
            roster
                .iter()
                .map(|(id, def)| format!("- {}", listed(id, def))),
        );
        lines.join("\n")
    }

    /// 系统提示里那一段：agent 的文件在哪、怎么新建和修改。只由当前预设决定。
    pub fn agent_file_rules(&self) -> String {
        let narrowed = if self.current().delegates.is_some() {
            "这个 agent 只派自己 `agents` 名单里的：新加的 id 也要写进那份名单。"
        } else {
            ""
        };
        format!(
            "每个 agent 是一个文件 `{WORKSPACE_DIR}/<id>.yml`（id 是 `[a-z0-9][a-z0-9-]*`，或 1–16 个汉字），用户也能用 /preset 选它直接对话。用户要新建或改 agent 时，照 dock-harness 技能的 references/presets.md 做：先问清楚，贴出完整草稿，用户确认了才写文件，再用 `task` 的 reload_roster: true 刷新名单（这一次不派活）。{narrowed}用户没说要全局的，就不写 `~/.dock/presets/`。"
        )
    }

    /// Re-read the agent files and list callable `subagent_type` ids.
    /// Used by `task` when `reload_roster` is true.
    pub fn reload_roster_report(&self) -> String {
        self.resync();
        let preset = self.current();
        let mut lines = vec![format!(
            "Reloaded agents. {} ({}) can dispatch these from the next step (task subagent_type):",
            preset.id, preset.name
        )];
        if preset.agents.is_empty() {
            lines.push("(none — its `agents` list is empty; only self works)".into());
        }
        lines.extend(preset.agents.iter().map(|(id, def)| match &def.broken {
            Some(reason) => format!("- {id}: not usable, its file is broken — {reason}"),
            None => format!("- {}", listed(id, def)),
        }));
        lines.push(format!(
            "Call task with one of these ids. A new agent goes in {WORKSPACE_DIR}/<id>.yml{}. Do not write ~/.dock/presets/ unless the user asks to save globally.",
            if preset.delegates.is_some() {
                format!(", and its id in the `agents` list of {}", preset.id)
            } else {
                String::new()
            }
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
            if let Some(reason) = &preset.broken {
                return Err(format!("{id} 的文件写坏了，先改好文件：{reason}"));
            }
            f(preset)?;
            if preset.origin == PresetOrigin::Shipped {
                preset.origin = PresetOrigin::User;
            }
        }
        persist_roster(&inner)?;
        persist_preset(&mut inner, id)?;
        settle(&mut inner.presets);
        Ok(())
    }
}

/// 名册里的一条：`id (名字): 说明`，没有的部分不写。
fn listed(id: &str, def: &AgentPreset) -> String {
    let mut line = id.to_string();
    let name = def.name.trim();
    if !name.is_empty() && name != id {
        line.push_str(&format!(" ({name})"));
    }
    let desc = def.description.trim();
    if !desc.is_empty() {
        line.push_str(&format!(": {desc}"));
    }
    line
}

/// 要改的那个 agent。写坏的不给改：落盘会跳过它，改了也留不下。
fn editable<'a>(inner: &'a Inner, id: &str) -> Result<&'a AgentPreset, String> {
    let preset = inner
        .presets
        .get(id)
        .ok_or_else(|| format!("没有子代理 {id}"))?;
    match &preset.broken {
        Some(reason) => Err(format!("{id} 的文件写坏了，先改好文件：{reason}")),
        None => Ok(preset),
    }
}

/// 收掉一个 agent 自己的文件。从旧目录来的，先把那个目录搬成平铺的再删它那份：直接删的话，
/// 谁能派谁（以前靠目录表示）就跟着变了。搬不动就什么都不删。
fn remove_file_of(inner: &mut Inner, preset: &AgentPreset) -> Result<(), String> {
    if let Some(old) = &preset.old {
        flatten(inner, &old.dir)?;
    }
    let file = file_path(inner, preset);
    let _ = std::fs::remove_file(file.with_extension("toml"));
    match std::fs::remove_file(&file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{} 删不掉：{e}", file.display()))
        }
        _ => Ok(()),
    }
}

/// 把一个 agent 写成 `def` 这样。没改动就不动它的文件；写坏的原样留着。新建的写在 `layer`。
fn put_agent(
    inner: &mut Inner,
    id: &str,
    def: AgentPreset,
    layer: PresetOrigin,
) -> Result<(), String> {
    let had = inner.presets.get(id);
    if def.broken.is_some() || had.is_some_and(|h| unchanged(h, &def)) {
        return Ok(());
    }
    let origin = match had.map_or(layer, |h| h.origin) {
        PresetOrigin::Shipped => PresetOrigin::User,
        origin => origin,
    };
    let def = AgentPreset {
        id: id.to_string(),
        origin,
        old: had.and_then(|h| h.old.clone()),
        ..def
    };
    inner.presets.insert(id.to_string(), def);
    persist_preset(inner, id)
}

/// 两份写进文件是不是一回事。
fn unchanged(had: &AgentPreset, now: &AgentPreset) -> bool {
    overlay::changes(had, now).is_empty()
}

/// 写在名单里、又不在 `known`（本来就归它派）里的 id：要么没人用过，要么就是那个 agent 原样。
/// 内容不一样的是想新建却撞了名，拒——不能悄悄改掉别人的。
fn names_free(
    inner: &Inner,
    known: &[String],
    agents: &IndexMap<String, AgentPreset>,
) -> Result<(), String> {
    for (id, def) in agents.iter().filter(|(id, _)| !known.contains(id)) {
        let Some(had) = inner.presets.get(id) else {
            continue;
        };
        if def.broken.is_none() && !unchanged(had, def) {
            return Err(format!(
                "已经有一个 agent 叫 {id}（{}），和这里写的不一样：换一个 id，或原样用它",
                had.name
            ));
        }
    }
    Ok(())
}

/// 加进一个新的，写下来，重算谁能派谁。
fn add(inner: &mut Inner, preset: AgentPreset) -> Result<AgentPreset, String> {
    let id = preset.id.clone();
    inner.presets.insert(id.clone(), preset);
    persist_roster(inner)?;
    persist_preset(inner, &id)?;
    settle(&mut inner.presets);
    Ok(inner.presets[&id].clone())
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
    /// 能派的那几个，见 [`AgentPresets::update`]；id 不能重复。`None` = 保持原样（新建的是谁都能派）。
    /// 名单没动就该不传：拿着旧名单的客户端整份传回来，会把这期间新加的 agent 挡在外面。
    pub agents: Option<Vec<(String, AgentPreset)>>,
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

/// `had` 是没传名单时用的那份。
fn check_edit(
    edit: PresetEdit,
    had: &IndexMap<String, AgentPreset>,
) -> Result<CheckedEdit, String> {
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
    let sent = edit
        .agents
        .unwrap_or_else(|| had.clone().into_iter().collect());
    for (role, mut def) in sent {
        if agents.contains_key(&role) {
            return Err(format!("子代理 id 重复：{role}"));
        }
        // 没动过的不再查：手写的一份写法过不了编辑器这一关，不该拦着别的 agent 保存。
        if let Some(had) = had.get(&role).filter(|had| unchanged(had, &def)) {
            agents.insert(role, had.clone());
            continue;
        }
        check_id(&role)?;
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
        // 存下来的由 `link` 重算；没存的草稿（预览）就用这份。
        preset.agents = self.agents;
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
    "agents",
];

/// 一份定义里不认识的键。
fn unknown_keys(raw: &str) -> Vec<String> {
    let value = serde_yaml::from_str::<serde_yaml::Value>(raw).ok();
    let map = value.as_ref().and_then(|v| v.as_mapping());
    map.into_iter()
        .flat_map(|m| m.keys())
        .filter_map(|k| k.as_str())
        .filter(|k| !KEYS.contains(k))
        .map(str::to_string)
        .collect()
}

/// 检查一个 agent 文件 `<presets>/<id>.yml`（同一目录里别的 agent 也读进来，名单里写着它们），
/// 或旧写法的目录 `<presets>/<id>/`。和 Dock 加载、保存时同一套规则（[`check_edit`]、
/// [`collab::check`]），外加几条「能加载但多半写错了」的提醒。`live_tools` 是这台 Dock 的工具名
/// （MCP 的不在里面，MCP 用 `mcp_servers` 管）；给空就不查工具名。不写盘。
pub fn lint_preset(path: &Path, live_tools: &[String]) -> PresetLint {
    let old_dir = path.is_dir();
    let name = if old_dir {
        path.file_name()
    } else {
        path.file_stem()
    };
    let written = name.and_then(|n| n.to_str()).unwrap_or_default();
    let mut presets = shipped_presets();
    let id = if old_dir && !valid_id(written) {
        preset_id_for_display_name(&presets, written).unwrap_or_else(|| written.to_string())
    } else {
        written.to_string()
    };
    let mut lint = PresetLint {
        id: id.clone(),
        ..PresetLint::default()
    };
    if let Err(e) = check_id(&id) {
        lint.errors.push(e);
        return lint;
    }
    let missing = if old_dir {
        let old = read_old_dir(path);
        let missing = old.is_none();
        if let Some(old) = old {
            lay_old_dir(
                &mut presets,
                &id,
                old,
                PresetOrigin::User,
                &mut Taken::default(),
            );
        }
        missing.then(|| format!("{} 里没有 agent.yml", path.display()))
    } else if !path.is_file() {
        Some(format!("没有 {}", path.display()))
    } else if path.extension().and_then(|e| e.to_str()) != Some("yml") {
        Some(format!(
            "{}：文件要叫 <id>.yml，别的后缀不读",
            path.display()
        ))
    } else {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty());
        load_dir(
            dir.unwrap_or(Path::new(".")),
            PresetOrigin::User,
            &mut presets,
        );
        None
    };
    if let Some(e) = missing {
        lint.errors.push(e);
        return lint;
    }
    settle(&mut presets);
    let Some(preset) = presets.get(&id).cloned() else {
        lint.errors
            .push(format!("{} 里没有 agent.yml", path.display()));
        return lint;
    };
    // 旧目录里的叫 `agent.yml` / `agents/<角色>.yml`，平铺的就是它的文件名。
    let label = |id: &str, def: &AgentPreset| match &def.old {
        Some(old) => old
            .file
            .strip_prefix(path)
            .unwrap_or(&old.file)
            .display()
            .to_string(),
        None => format!("{id}.yml"),
    };
    // 这次要看的：平铺的就它自己；旧目录是里面的每一份。
    let mut looked: Vec<(String, AgentPreset)> = if old_dir {
        let from_here = presets.iter().filter(|(_, p)| p.old.is_some());
        from_here.map(|(id, p)| (id.clone(), p.clone())).collect()
    } else {
        vec![(id.clone(), preset.clone())]
    };
    // 键写错的照原文提醒：合并、成型之后就看不出来了。
    for (id, def) in &looked {
        let file = def.old.as_ref().map_or(path, |old| old.file.as_path());
        let raw = std::fs::read_to_string(file).unwrap_or_default();
        for key in unknown_keys(&raw) {
            lint.warnings.push(format!(
                "{} 的 `{key}` 不认识（拼错了？会被静默忽略）",
                label(id, def)
            ));
        }
        if let Some(e) = &def.broken {
            lint.errors
                .push(format!("{}：{e}——用不了，也派不出去", label(id, def)));
        }
    }
    if preset.broken.is_some() {
        return lint;
    }
    looked.retain(|(_, def)| def.broken.is_none());
    lint.name = preset.name.clone();
    for missing in preset.delegates.iter().flatten() {
        if !presets.contains_key(canonical_id(missing)) {
            lint.warnings.push(format!(
                "agents 里的 `{missing}` 不是内置的，同一目录里也没有 {missing}.yml：派不出去"
            ));
        }
    }
    let lacks = |def: &AgentPreset, tool: &str| {
        let tools = def.tools.as_ref();
        tools.is_some_and(|t| !t.iter().any(|x| x == tool))
    };
    // 整份的规矩（分组、共享状态）看它能派的全部。
    let mut all = preset.agents.clone();
    all.retain(|_, def| def.broken.is_none());
    if !lacks(&preset, SPAWN_TOOL_NAME) {
        lint.roles = all.keys().cloned().collect();
    }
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
        agents: None,
    };
    if let Err(e) = check_edit(edit, &all) {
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
        .flat_map(|(id, _)| parse_shipped(id).and_then(|p| p.tools).unwrap_or_default())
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
    for (id, def) in &looked {
        check_tools(&label(id, def), &def.tools, &def.on_demand_tools);
    }
    if preset.delegates.as_ref().is_some_and(|l| !l.is_empty()) && lacks(&preset, SPAWN_TOOL_NAME) {
        lint.warnings
            .push("写了 agents，但 tools 里没有 task：它派不出它们".into());
    }
    // 旧目录的 agent.yml 只用来直接对话，下面几条说的是被派出去的时候。
    let dispatched = looked.iter().filter(|(at, _)| !old_dir || *at != id);
    for (at, def) in dispatched {
        let who = label(at, def);
        let model = def.model.as_deref().map(str::trim).unwrap_or_default();
        if !model.is_empty() && !is_agent_model(model) {
            lint.warnings.push(format!(
                "{who} 的 model `{model}` 不在 config.toml 的模型目录里：被派出去时会跟派它的会话用同一个模型"
            ));
        }
        if lacks(def, "send_message") {
            lint.warnings.push(format!(
                "{who} 没给 send_message：被派出去时没法中途汇报（只剩回合结束通知）"
            ));
        }
        if def.persona.trim().is_empty() {
            lint.warnings.push(format!("{who} 没写 persona"));
        }
        if def.description.trim().is_empty() {
            lint.warnings
                .push(format!("{who} 没写 description：别的 agent 按它决定派不派"));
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
const SEED_EXTRA_ON_DEMAND: [&str; 1] = ["scheduler_*"];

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
    SHIPPED.iter().any(|(shipped, _)| *shipped == id)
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

/// 以前一个预设一个目录：`agent.yml` 加上只归它用的 `agents/*.yml`。现在拆开读：各成一个 agent。
struct OldDir {
    path: PathBuf,
    agent: Option<Written>,
    roles: Vec<(String, Written)>,
}

/// 从旧目录 `dir` 里的 `file` 读来的。改它或删它时整个目录一起搬成平铺的（[`flatten`]）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OldFile {
    dir: PathBuf,
    file: PathBuf,
}

/// 把一份文件叠到下层同名的那个上（没有就是它自己）。
fn lay(
    presets: &mut IndexMap<String, AgentPreset>,
    id: &str,
    written: Written,
    whole_copy: bool,
    origin: PresetOrigin,
) {
    let below = presets.get(id).filter(|b| b.broken.is_none());
    let written = written.map(|fields| match below {
        Some(below) => overlay::onto(below, &fields, whole_copy),
        None => fields,
    });
    let mut preset = from_fields(written, id, origin);
    ensure_mcp_discovery_tools(id, &mut preset);
    presets.insert(id.to_string(), preset);
}

/// 这一层里已经有主的 id。
#[derive(Default)]
struct Taken {
    /// 平铺的文件。
    flat: HashSet<String>,
    /// 旧目录：预设自己的 id，和已经安顿好的角色。
    dirs: HashSet<String>,
}

/// 旧目录 `<id>/` 拆成一个个 agent。
///
/// 内置那几个目录里的角色叠到同名的上面（以前就是改它们）；自己建的预设里的角色各成一个，预设没写
/// `agents:` 就补成只能派它们——和以前用起来一样。名字被这一层别的 agent 占了的换一个
/// （[`names_for`]）：那是两个 agent，不能叠到一起。
///
/// 平铺的和目录说的是同一个预设，就只看平铺的。
fn lay_old_dir(
    presets: &mut IndexMap<String, AgentPreset>,
    id: &str,
    dir: OldDir,
    origin: PresetOrigin,
    taken: &mut Taken,
) {
    let whole = matches!(&dir.agent, Some(Ok(fields)) if overlay::is_whole_copy(fields));
    let shipped = is_shipped(id);
    // 下面一层的同一个预设拆出来过的：这一层的同名角色是在改它们。
    let had = presets.get(id).and_then(|p| p.delegates.clone());
    let lay = |presets: &mut IndexMap<String, AgentPreset>, id: &str, file, written| {
        lay(presets, id, written, whole, origin);
        presets[id].old = Some(OldFile {
            dir: dir.path.clone(),
            file,
        });
    };
    if let Some(agent) = dir.agent.filter(|_| !taken.flat.contains(id)) {
        lay(presets, id, dir.path.join(AGENT_FILE), agent);
    }
    let mut own = had.clone().unwrap_or_default();
    let mut renamed: Vec<(String, String)> = Vec::new();
    for (role, written) in dir.roles {
        let free = |name: &String| {
            if taken.flat.contains(name) || taken.dirs.contains(name) {
                return false;
            }
            let mine = had.iter().flatten().any(|n| n == name);
            mine || !presets.contains_key(name) || (shipped && !is_whole_preset(name))
        };
        let Some(name) = names_for(id, &role).find(free) else {
            continue;
        };
        if name != role {
            // 改内置角色的那份只写了几项：换了名字，底子还是它。
            if let Some(base) = parse_shipped(&role).filter(|_| shipped) {
                let base = AgentPreset {
                    id: name.clone(),
                    ..base
                };
                presets.entry(name.clone()).or_insert(base);
            }
        }
        let file = dir.path.join(AGENTS_DIR).join(format!("{role}.yml"));
        lay(presets, &name, file, written);
        if presets[&name].name == name {
            presets[&name].name.clone_from(&role);
        }
        taken.dirs.insert(name.clone());
        if !own.contains(&name) {
            own.push(name.clone());
        }
        if name != role {
            renamed.push((role, name));
        }
    }
    if let Some(preset) = presets.get_mut(id) {
        // 换了名字的，分组和共享状态里写的还是原来的。
        for (role, name) in &renamed {
            collab::rename(&mut preset.teams, &mut preset.shared_state, role, name);
        }
        if !shipped && !own.is_empty() && preset.delegates == had {
            preset.delegates = Some(own);
        }
    }
}

/// 旧目录 `<preset>/` 里的角色 `role` 现在可以叫什么，按顺序试：本名、加上预设名、再不行（太长、
/// 掺了汉字、也被占了）用两者算出来的短码。同一个角色每次算出来都一样，几层才对得上。
fn names_for<'a>(preset: &'a str, role: &'a str) -> impl Iterator<Item = String> + 'a {
    // 短码的字头要能和 `-` 拼：预设名是汉字的，拼出来不合法。
    let head: String = match valid_id(preset) {
        true => preset.chars().take(23).collect(),
        false => "agent".into(),
    };
    let coded = (0u32..64)
        .map(move |n| format!("{head}-{:08x}", short_hash(&format!("{preset}/{role}/{n}"))));
    [role.to_string(), format!("{preset}-{role}")]
        .into_iter()
        .chain(coded)
        .filter(|name| check_id(name).is_ok())
}

/// FNV-1a。标准库的 hasher 不保证各版本一样，这个要跨版本、跨机器都算得出同一个。
fn short_hash(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

/// 内置的整份预设，从来不是谁的角色：旧目录里碰巧同名的角色不是在改它们。
fn is_whole_preset(id: &str) -> bool {
    is_shipped(id) && !["explore", "review"].contains(&id)
}

fn parse_shipped(id: &str) -> Option<AgentPreset> {
    SHIPPED
        .iter()
        .find(|(shipped, _)| *shipped == id)
        .map(|(id, raw)| parse_yaml_preset(raw, id, PresetOrigin::Shipped))
}

/// 能派给 agent 用的模型：在目录里，而且不是只给智能授权做判断的那种。
pub(crate) fn is_agent_model(id: &str) -> bool {
    dock_base::config::lookup_model(id).is_some_and(|m| !m.decision)
}

fn shipped_presets() -> IndexMap<String, AgentPreset> {
    SHIPPED
        .iter()
        .map(|(id, raw)| {
            (
                id.to_string(),
                parse_yaml_preset(raw, id, PresetOrigin::Shipped),
            )
        })
        .collect()
}

/// 改完一个之后：重新排序，重算谁能派谁。
fn settle(presets: &mut IndexMap<String, AgentPreset>) {
    sort_presets(presets);
    link(presets);
}

/// 给每个 agent 算好它能派谁。包括它自己（另起一个同样的）；不包括 Master（它只用在不绑项目
/// 的会话里）。写坏的也留着，派它时才说得清错在哪。
fn link(presets: &mut IndexMap<String, AgentPreset>) {
    for preset in presets.values_mut() {
        for (old, now) in ALIASES {
            collab::rename(&mut preset.teams, &mut preset.shared_state, old, now);
        }
    }
    let all = everyone(presets);
    for preset in presets.values_mut() {
        preset.agents = preset.of_delegates(&all);
    }
}

/// 选了 `chosen` 写成 `agents:` 是什么：一个不落就不写（谁都能派，以后新加的也算）。
fn named(
    presets: &IndexMap<String, AgentPreset>,
    chosen: &IndexMap<String, AgentPreset>,
) -> Option<Vec<String>> {
    let all = everyone(presets).keys().all(|id| chosen.contains_key(id));
    (!all).then(|| chosen.keys().cloned().collect())
}

/// 派得出去的全部，各自的名单不带。
fn everyone(presets: &IndexMap<String, AgentPreset>) -> IndexMap<String, AgentPreset> {
    let all = presets.values().filter(|p| p.id != MASTER_PRESET_ID);
    all.map(|p| {
        let alone = AgentPreset {
            agents: IndexMap::new(),
            ..p.clone()
        };
        (p.id.clone(), alone)
    })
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
    settle(&mut presets);
    if current == "default" || !presets.contains_key(&current) {
        current = DEFAULT_PRESET_ID.into();
    }
    let mut inner = Inner {
        user_dir,
        project_dir,
        current,
        presets,
        persist: true,
        host: None,
        host_base: None,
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
            && path.file_stem().and_then(|s| s.to_str()) != Some(ROSTER_ID)
        {
            files.push(path);
        }
    }
    files.sort();
    dirs.sort();
    alias_dirs.sort();
    // 旧名当文件名的（`general-purpose.yml`）以前是一份单独的预设，不是在改现在这个：换个名字留着。
    let own_name = |name: &str| match check_id(name) {
        Ok(()) => name.to_string(),
        Err(_) => format!("{name}-agent"),
    };
    let files: Vec<(String, PathBuf)> = files
        .into_iter()
        .filter_map(|path| {
            let name = path.file_stem()?.to_str()?;
            Some(own_name(name))
                .filter(|_| valid_agent_type_id(name))
                .map(|id| (id, path.clone()))
        })
        .collect();
    let old_dirs: Vec<(String, OldDir)> = dirs
        .into_iter()
        .chain(alias_dirs)
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?;
            let id = if valid_id(name) {
                Some(own_name(name))
            } else {
                preset_id_for_display_name(presets, name)
            };
            id.zip(read_old_dir(&path))
        })
        .collect();
    let mut taken = Taken {
        flat: files.iter().map(|(id, _)| id.clone()).collect(),
        dirs: old_dirs.iter().map(|(id, _)| id.clone()).collect(),
    };
    for (id, old) in old_dirs {
        lay_old_dir(presets, &id, old, origin, &mut taken);
    }
    for (id, path) in files {
        if let Some(written) = read_fields(&path) {
            let whole = matches!(&written, Ok(fields) if overlay::is_whole_copy(fields));
            lay(presets, &id, written, whole, origin);
            if path.file_stem().and_then(|s| s.to_str()) != Some(id.as_str()) {
                presets[&id].old = Some(OldFile {
                    dir: path.clone(),
                    file: path,
                });
            }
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
    // 「创造」已经不是内置的了，照这个名字建的旧目录还读：里面的各成一个 agent。
    if label == "创造" {
        return Some("cordis".into());
    }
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

/// 目录里没有 `agent.yml` 也没有 `agents/` 是 `None`。
fn read_old_dir(dir: &Path) -> Option<OldDir> {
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
    Some(OldDir {
        path: dir.to_path_buf(),
        agent,
        roles,
    })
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
    if !valid_id(&preset.id) || check_id(&preset.id).is_err() {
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

/// 落盘。从旧目录来的，整个目录一起搬。
fn persist_preset(inner: &mut Inner, id: &str) -> Result<(), String> {
    match inner.presets.get(id).and_then(|p| p.old.clone()) {
        Some(old) if inner.persist => flatten(inner, &old.dir),
        _ => write_flat(inner, id),
    }
}

/// 写成平铺的 `<id>.yml`。有下层的只写和它不一样的几项（[`overlay::changes`]），一样就收掉这份、
/// 露出下层；没有下层的写整份。
fn write_flat(inner: &mut Inner, id: &str) -> Result<(), String> {
    let Some(preset) = inner.presets.get(id).filter(|_| inner.persist) else {
        return Ok(());
    };
    // 写坏的那份原样留着让人改，不拿空的盖掉。
    if preset.broken.is_some() || preset.origin == PresetOrigin::Shipped {
        return Ok(());
    }
    let below = layer_below(inner, id, preset.origin);
    let fields = match &below {
        Some(below) => overlay::changes(below, preset),
        None => overlay::fields(preset),
    };
    let dest = file_path(inner, preset);
    if let Some(below) = below.filter(|_| fields.is_empty()) {
        inner.presets[id].origin = below.origin;
        return match std::fs::remove_file(&dest) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    let body = serde_yaml::to_string(&fields).map_err(|e| e.to_string())?;
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&dest, format!("{FILE_HEADER}{body}")).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(dest.with_extension("toml"));
    // 新建时占 id 用的空目录（[`mint_id`]）。
    let _ = std::fs::remove_dir(dest.with_extension(""));
    Ok(())
}

/// 把旧目录 `dir` 里的都写成平铺的，再收掉目录（空了才收：别的文件不是我们的）。
///
/// 一起搬，不只搬改动的那个：谁能派谁以前靠「在谁的目录里」表示，拿走一个，剩下的就认错了。
/// 全写好了才删旧的；写到一半不行就把写好的撤掉，旧目录原样还在。
fn flatten(inner: &mut Inner, dir: &Path) -> Result<(), String> {
    let of_dir = |p: &AgentPreset| p.old.clone().filter(|old| old.dir == dir);
    let moving: Vec<(String, OldFile)> = inner
        .presets
        .iter()
        .filter_map(|(id, p)| Some((id.clone(), of_dir(p)?)))
        .collect();
    let mut made: Vec<PathBuf> = Vec::new();
    for (id, old) in &moving {
        let dest = file_path(inner, &inner.presets[id]);
        let wrote = if dest.exists() {
            Err(format!("{} 已经在了，不盖掉它：先挪开再改", dest.display()))
        } else if inner.presets[id].broken.is_some() {
            // 写坏的写不出来，原文件照抄过去。
            made.push(dest.clone());
            let copied = std::fs::copy(&old.file, dest);
            copied.map(drop).map_err(|e| e.to_string())
        } else {
            made.push(dest);
            write_flat(inner, id)
        };
        if let Err(e) = wrote {
            for file in made {
                let _ = std::fs::remove_file(file);
            }
            return Err(e);
        }
    }
    for (id, old) in moving {
        let _ = std::fs::remove_file(old.file);
        inner.presets[&id].old = None;
    }
    let _ = std::fs::remove_dir(dir.join(AGENTS_DIR));
    let _ = std::fs::remove_dir(dir);
    Ok(())
}

fn file_path(inner: &Inner, preset: &AgentPreset) -> PathBuf {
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
    SHIPPED.iter().position(|(shipped, _)| *shipped == id)
}

/// 只归对着用户那一头的工具，见 [`AgentPresets::is_for_main_only`]。
const MAIN_ONLY: [&str; 4] = [
    "ask_user_question",
    "update_goal",
    "handoff_to_user",
    crate::names::CORDIS_PLUGIN,
];

/// 名册里每一份定义的工具表怎么来的。见 [`AgentPresets::universal_tools`]。
///
/// 存在的理由是前缀缓存：子代理那张工具表和主会话那张只有一部分相同，相同的若散落在
/// 数组中间，序列化出来的 `tools` 就从第一处不同开始分叉。而 tools 排在整份 prompt 的
/// 最前面，一分叉，后面**整段**都得重算。越多定义的表上有的排得越前，两边都有的就都在
/// 开头。只分「到处都有 / 不是到处都有」两档不够：名册里有一个工具很少的（`minimal`），
/// 「到处都有」就只剩两三颗。
#[derive(Clone, Default)]
pub struct UniversalTools {
    tables: Vec<TableRule>,
}

#[derive(Clone)]
struct TableRule {
    /// 允许名单；`None` = 全部。
    tools: Option<Vec<String>>,
    on_demand: Vec<String>,
    resident: Vec<String>,
}

impl UniversalTools {
    /// 几份定义的工具表上**没有**这颗（名单外，或者按需）。越小排得越前。
    pub fn missing_from(&self, name: &str) -> usize {
        // `task` 的 schema 由 `bind_spawn_schema` 按当前名册改写，内容本身就随预设变；
        // 只归主会话的那几颗，派出去的一律没有。排在前面反而把分叉点提前了。
        if name == SPAWN_TOOL_NAME {
            return usize::MAX;
        }
        if MAIN_ONLY.contains(&name) {
            return usize::MAX - 1;
        }
        self.tables
            .iter()
            .filter(|t| {
                let allowed = t.tools.as_ref().is_none_or(|l| tool_allowed(l, name));
                let on_demand = !is_discovery_tool(name)
                    && resident_matches(&t.on_demand, name)
                    && !resident_matches(&t.resident, name);
                !allowed || on_demand
            })
            .count()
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
    if !is_shipped(id) {
        return;
    }
    append_mcp_discovery(&mut preset.tools);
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
        if base.join(format!("{id}.yml")).exists() {
            continue;
        }
        std::fs::create_dir_all(base).map_err(|e| e.to_string())?;
        match std::fs::create_dir(base.join(&id)) {
            // 占到之后再看一眼：另一个进程可能刚写完 `<id>.yml`、收掉它占的目录。
            Ok(()) if base.join(format!("{id}.yml")).exists() => {
                let _ = std::fs::remove_dir(base.join(&id));
            }
            Ok(()) => return Ok(id),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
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

/// `id` 能不能拿来当一个 agent 的 id（也就是文件名）。
fn check_id(id: &str) -> Result<(), String> {
    if !valid_agent_type_id(id) {
        return Err(format!(
            "id 无效：{id:?}（小写字母、数字、-，字母或数字开头，最长 32；或 1–16 个汉字）"
        ));
    }
    if id == ROSTER_ID {
        return Err(format!(
            "{ROSTER_FILE} 是 Dock 记当前预设用的，agent 不能叫 {id}"
        ));
    }
    match canonical_id(id) {
        now if now != id => Err(format!("{id} 是 {now} 的旧名，换一个 id")),
        _ => Ok(()),
    }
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
                dir.path().join(format!("{}.yml", id)).is_file(),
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
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let all: Vec<String> = presets.list().into_iter().map(|p| p.id).collect();
        assert_eq!(all, ["code", "explore", "review", "minimal", "master"]);
        for p in presets.list() {
            assert!(p.broken.is_none(), "{}: {:?}", p.id, p.broken);
            assert!(!p.name.is_empty() && !p.description.is_empty(), "{}", p.id);
            assert!(p.tools.as_ref().is_some_and(|t| !t.is_empty()), "{}", p.id);
            // 人设只说它是谁、怎么做事：怎么写插件、有哪些技能归技能目录讲，写进来每轮都在付费。
            for word in ["插件", "技能"] {
                assert!(!p.persona.contains(word), "{} 的人设提了{word}", p.id);
            }
            // 谁都能派，包括另起一个自己；Master 只用在不绑项目的会话里。
            let can: Vec<&str> = p.agents.keys().map(String::as_str).collect();
            assert_eq!(can, ["code", "explore", "review", "minimal"], "{}", p.id);
        }
    }

    /// 删一个 agent 只删它自己的文件：平铺之后大家在同一个目录里，不能连着别人一起删。
    #[test]
    fn deleting_one_agent_leaves_every_other_file_alone() {
        let home = tempfile::tempdir().unwrap();
        let at = |f: &str| home.path().join(f);
        std::fs::write(at("a.yml"), "name: 甲\n").unwrap();
        std::fs::write(at("b.yml"), "name: 乙\n").unwrap();
        std::fs::create_dir_all(at("old").join(AGENTS_DIR)).unwrap();
        std::fs::write(at("old").join(AGENT_FILE), "name: 旧\n").unwrap();
        let helper = at("old").join(AGENTS_DIR).join("helper.yml");
        std::fs::write(&helper, "name: 帮手\n").unwrap();
        let presets = AgentPresets::load(home.path().to_path_buf());
        presets.delete("a").unwrap();
        assert!(!at("a.yml").exists() && at("b.yml").is_file() && helper.is_file());
        presets.delete("old").unwrap();
        assert!(!at("old").exists() && !at("old.yml").exists());
        let kept = std::fs::read_to_string(at("helper.yml")).unwrap();
        assert!(
            kept.contains("name: 帮手"),
            "旧目录里的角色搬出来，不跟着删：{kept}"
        );
        assert!(presets.get("old").is_none() && presets.get("helper").is_some());
        assert!(presets.get("b").is_some() && presets.get("code").is_some());
    }

    /// 以前一个预设一个目录、角色放在里面：拆成一个个独立的 agent，用起来和以前一样。
    #[test]
    fn an_old_preset_directory_splits_into_independent_agents() {
        let home = tempfile::tempdir().unwrap();
        let put = |f: &str, text: &str| {
            let path = home.path().join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        put("k4/agent.yml", "name: 研究\ntools: [task]\n");
        put("k4/agents/scanner.yml", "name: 扫描\n");
        put("lab/agent.yml", "name: 实验\n");
        put("lab/agents/general-purpose.yml", "name: 实验通用\n");
        put("lab/agents/scanner.yml", "name: 实验扫描\n");
        put("code/agents/explore.yml", "persona: 我的查法\n");
        put("code/agents/general-purpose.yml", "name: 旧通用\n");
        let presets = AgentPresets::load(home.path().to_path_buf());
        let can =
            |id: &str| -> Vec<String> { presets.get(id).unwrap().agents.keys().cloned().collect() };
        assert_eq!(can("k4"), ["scanner"], "只能派它原来那几个");
        assert_eq!(
            can("lab"),
            ["lab-general-purpose", "lab-scanner"],
            "重名的带前缀"
        );
        let explore = presets.get("explore").unwrap();
        assert_eq!(explore.persona, "我的查法");
        assert!(explore.read_only, "没写的跟着内置的");
        assert_eq!(
            presets.get("code").unwrap().name,
            "编码",
            "旧副本不盖掉编码"
        );
        assert_eq!(
            presets.get("general-purpose").unwrap().id,
            "code",
            "旧名还认"
        );
    }

    /// 调查、审查只读，手里没有能改项目的工具，也不往下派。
    #[test]
    fn the_read_only_agents_hold_nothing_that_changes_the_project() {
        for id in ["explore", "review"] {
            let agent = parse_shipped(id).unwrap();
            assert!(agent.read_only, "{id}");
            let tools = agent.tools.as_ref().unwrap();
            for tool in ["write_file", "search_replace", "monitor", "task"] {
                assert!(!tools.iter().any(|t| t == tool), "{id}: {tool}");
            }
        }
    }

    /// 往下再派时按它自己的名单：`agents: []` 是谁都不派，不是「没写，跟派它的走」。
    #[test]
    fn a_dispatched_agent_keeps_its_own_list() {
        let home = tempfile::tempdir().unwrap();
        let main = AgentPresets::load(home.path().into()).current();
        let sent = |yaml: &str| {
            let mut role = parse_yaml_preset(yaml, "r", PresetOrigin::User);
            role.inherit_scope(&main);
            role.agents.into_keys().collect::<Vec<_>>()
        };
        assert_eq!(sent("agents: []"), Vec::<String>::new());
        assert_eq!(
            sent("agents: [review, general-purpose]"),
            ["code", "review"]
        );
        assert_eq!(
            sent("name: 没写"),
            main.agents.into_keys().collect::<Vec<_>>()
        );
    }

    /// 同一份名单，坐在不同位置拿到的不一样：被派出去的不能直接问用户、管这场对话的目标、
    /// 请用户接手、起工作流；到了嵌套上限也派不了、没有子代理可打断。别的照给。
    #[test]
    fn what_only_the_main_session_gets_is_taken_away_by_position() {
        let worker = parse_shipped(DEFAULT_PRESET_ID).unwrap();
        let main = AgentPresets::overlay(worker.clone());
        let sent = AgentPresets::overlay(worker.clone()).at_depth(1);
        for tool in [
            "ask_user_question",
            "update_goal",
            "handoff_to_user",
            "workflow",
            "task",
            "interrupt_agent",
            "cordis_plugin",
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
        root.apply("explore").unwrap();
        let page = root.fork();
        page.pin(MINIMAL_PRESET_ID).unwrap();
        assert_eq!(page.current_id(), MINIMAL_PRESET_ID);
        assert_eq!(root.current_id(), "explore");
        let reloaded = AgentPresets::load(dir.path().to_path_buf());
        assert_eq!(reloaded.current_id(), "explore", "默认不该被改");
        assert!(page.pin("no-such").is_err());
        assert_eq!(page.current_id(), MINIMAL_PRESET_ID);
    }

    /// 回归：分页各持一份预设。第 2 页切预设、`/cd` 换项目层，都不能改到
    /// 第 1 页——以前所有常驻页共用根上那一份。
    #[test]
    fn forked_presets_switch_independently() {
        let dir = tempfile::tempdir().unwrap();
        let page1 = AgentPresets::load(dir.path().to_path_buf());
        page1.apply("explore").unwrap();
        let page2 = page1.fork();
        assert_eq!(page2.current_id(), "explore", "新页照抄当前预设");

        page2.apply(MINIMAL_PRESET_ID).unwrap();
        assert_eq!(page1.current_id(), "explore", "第 1 页不该跟着切");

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
                "explore",
                "review",
                MINIMAL_PRESET_ID,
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
        assert!(!presets.allows("scheduler_create"));
        // 写插件、装插件不用换预设：两颗工具在这儿，平时按需。
        for tool in ["cordis_inspect", "cordis_plugin"] {
            assert!(presets.allows(tool) && presets.is_on_demand(tool), "{tool}");
        }

        presets.apply(MINIMAL_PRESET_ID).unwrap();
        assert!(presets.allows("read_file"));
        assert!(!presets.allows("web_search"));
        assert!(!presets.allows("search_tool"));
        assert!(!presets.allows("use_tool"));
        assert!(!presets.allows("browser_open"));
        assert!(!presets.allows("cordis_plugin"));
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
            "name: 编码\ntools:\n  - bash\n  - read_file\non_demand_tools: []\n",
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
        // 从名单里去掉：不再派它，那个 agent 还在；真要删是另一回事。
        presets.delete_subagent(&mode.id, &rid).unwrap();
        let left = presets.get(&mode.id).unwrap().agents;
        assert!(!left.contains_key(&rid) && left.contains_key("explore"));
        assert_eq!(presets.get(&rid).unwrap().persona, "更新");
        presets.delete(&rid).unwrap();
        assert!(presets.get(&rid).is_none());
        assert!(!dir.path().join("role.yml").exists());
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
        let yml = dir.path().join("scout.yml");
        assert!(yml.is_file(), "一个 agent 一个文件，文件名就是 id");
    }

    #[test]
    fn renaming_moves_the_file_and_the_lists_that_name_it() {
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
        assert!(dir.path().join("old-role.yml").is_file());
        presets.delete_subagent(&mode.id, "explore").unwrap();
        presets
            .rename_subagent(&mode.id, "old-role", "new-role", "新名".into())
            .unwrap();
        let got = presets.get(&mode.id).unwrap();
        assert!(!got.agents.contains_key("old-role"));
        assert_eq!(got.agents.get("new-role").unwrap().name, "新名");
        assert_eq!(got.agents.get("new-role").unwrap().persona, "keep");
        assert!(!dir.path().join("old-role.yml").exists());
        assert!(dir.path().join("new-role.yml").is_file());
        let named = got.delegates.unwrap();
        assert!(
            named.iter().any(|id| id == "new-role") && !named.iter().any(|id| id == "old-role")
        );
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
            dir.path().join("reviewer.yml"),
            "name: 评审\npersona: 只读代码。\ntools:\n  - read_file\n  - grep\n",
        )
        .unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let got = presets.get("reviewer").unwrap();
        assert_eq!(got.name, "评审");
        assert_eq!(got.tools, Some(vec!["read_file".into(), "grep".into()]));
        presets.apply("reviewer").unwrap();
        assert!(presets.allows("read_file"));
        assert!(!presets.allows("bash"));
    }

    #[test]
    fn project_yaml_overrides_user() {
        let home = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("reviewer.yml"),
            "name: 家\ntools:\n  - bash\n",
        )
        .unwrap();
        std::fs::write(
            proj.path().join("reviewer.yml"),
            "name: 仓\ntools:\n  - read_file\n",
        )
        .unwrap();
        let presets =
            AgentPresets::load_layers(home.path().to_path_buf(), Some(proj.path().to_path_buf()));
        let got = presets.get("reviewer").unwrap();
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
        assert!(dir.path().join(format!("{}.yml", "code")).is_file());
        let got = presets.get(DEFAULT_PRESET_ID).unwrap();
        assert_eq!(got.origin, PresetOrigin::User);
        assert!(got.persona.contains("覆盖人设"));
        assert!(got.agents.contains_key("explore"));
        presets.delete(DEFAULT_PRESET_ID).unwrap();
        let restored = presets.get(DEFAULT_PRESET_ID).unwrap();
        assert_eq!(restored.origin, PresetOrigin::Shipped);
        assert!(restored.persona.contains("做完再停"));
        assert!(!dir.path().join(format!("{}.yml", "code")).is_file());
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
        assert!(dir.path().join(format!("{}.yml", "custom")).is_file());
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
        let yaml = std::fs::read_to_string(path.join(format!("{}.yml", "custom"))).unwrap();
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

    /// 「极简」整份覆盖默认的系统提示，默认那份（和里面的规矩）一个字都不留。
    #[test]
    fn minimal_replaces_the_whole_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        presets.apply(MINIMAL_PRESET_ID).unwrap();
        assert!(presets.replaces_prompt());
        let mut assembled = "You are a test agent.".into();
        presets.merge_persona(&mut assembled);
        assert!(!assembled.contains("test agent"), "{assembled}");
        assert!(!assembled.contains("<agent-preset>"), "{assembled}");
        assert!(assembled.contains("用最少的请求和工具调用"), "{assembled}");
        // 默认那份里的并行规矩没了，自己带着。
        assert!(assembled.contains("同一次回复一起发"), "{assembled}");
        for other in ["code", "explore", "review", "master"] {
            assert!(!presets.get(other).unwrap().replace_prompt, "{other}");
        }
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
        assert!(assembled.contains("做完再停"));
        // 能派谁、文件写在哪都不归人设：前者在名册提醒里，后者是系统提示的另一段。
        assert!(!assembled.contains("send_message"), "{assembled}");
        assert!(!assembled.contains("reload_roster"), "{assembled}");
        assert_eq!(presets.role_label("explore").as_deref(), Some("调查"));
        let hint = presets.subagent_role_hint();
        assert!(hint.contains("explore"), "{hint}");
        assert!(hint.contains("code (编码)"), "{hint}");
        // 角色说明现在也进 hint（原先只有 roster 段有）。
        assert!(hint.contains("要读很多、只要结论的派它"), "{hint}");
        // 固定的说明不在名册里：名册变一次就重发一次。
        assert!(!hint.contains("reload_roster"), "{hint}");
        assert!(!hint.contains(".dock/presets"), "{hint}");
    }

    /// 写在哪儿的说明在系统提示里：不带绝对路径，也不随当前是哪个 agent、名册里有谁变。
    #[test]
    fn where_to_write_does_not_move_with_the_mode() {
        let dir = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let rules = presets.agent_file_rules();
        for said in [
            "`.dock/presets/<id>.yml`",
            "dock-harness",
            "reload_roster",
            "用户确认了才写文件",
            "没说要全局的，就不写 `~/.dock/presets/`",
            "[a-z0-9]",
        ] {
            assert!(rules.contains(said), "{said}: {rules}");
        }
        let cwd = std::env::current_dir().unwrap().display().to_string();
        assert!(!rules.contains(&cwd), "{rules}");
        presets.apply(MINIMAL_PRESET_ID).unwrap();
        assert_eq!(presets.agent_file_rules(), rules);
        std::fs::write(dir.path().join("extra.yml"), "name: 新来的\n").unwrap();
        presets.resync();
        assert!(presets.subagent_role_hint().contains("新来的"));
        assert_eq!(presets.agent_file_rules(), rules, "名册变了说明不变");
    }

    /// 不派别人的 agent 也说清楚：新的写在哪儿、怎么让它派得动。
    #[test]
    fn an_agent_that_dispatches_nobody_still_learns_how() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("solo.yml"), "name: 独\nagents: []\n").unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        presets.apply("solo").unwrap();
        let hint = presets.subagent_role_hint();
        assert!(
            hint.contains("不派别的 agent") && hint.contains("self"),
            "{hint}"
        );
        assert!(!hint.contains("explore"), "{hint}");
        let rules = presets.agent_file_rules();
        for said in ["`.dock/presets/<id>.yml`", "也要写进那份名单"] {
            assert!(rules.contains(said), "{said}: {rules}");
        }
        let report = presets.reload_roster_report();
        assert!(report.contains("only self") && report.contains(".dock/presets"));
        assert!(report.contains("list of solo"), "{report}");
    }

    /// `listings` is additive: absent from old YAML, and never written back
    /// when a preset is persisted, so `/preset` edits do not rewrite user files.
    #[test]
    fn listings_defaults_off_and_is_not_serialized() {
        let legacy: AgentPreset = serde_yaml::from_str("name: 探索\npersona: hi\n").unwrap();
        assert!(!legacy.listings, "absent listings must default to false");

        let opted: AgentPreset = serde_yaml::from_str("name: 干活\nlistings: true\n").unwrap();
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
        assert!(home.path().join(format!("{}.yml", made.id)).is_file());
        assert!(!proj.path().join(format!("{}.yml", made.id)).is_file());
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
            agents: Some(agents.into_iter().collect()),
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
        assert!(home.path().join("data.yml").is_file());
        assert_eq!(saved.agents.keys().collect::<Vec<_>>(), ["data", "web"]);

        // 名单里去掉的：不再派它，重读也不回来；它自己那份还在。
        roster.shift_remove("data");
        presets.update(&made.id, edit(roster.clone())).unwrap();
        assert!(home.path().join("data.yml").is_file());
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
        bad.agents
            .as_mut()
            .unwrap()
            .push(("Bad Id".into(), role("x")));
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
        bad.agents.as_mut().unwrap().push(("web".into(), role_bad));
        assert!(presets.update(&made.id, bad).is_err());
        assert!(presets.update("nope", edit(IndexMap::new())).is_err());
    }

    #[test]
    fn update_on_builtin_writes_an_overlay_and_keeps_the_other_agents() {
        let home = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load_layers(home.path().to_path_buf(), None);
        let code = presets.get(DEFAULT_PRESET_ID).unwrap();
        assert!(
            presets.file_of(DEFAULT_PRESET_ID).is_none(),
            "没改过没有文件"
        );
        let edit = |agents: IndexMap<String, AgentPreset>| PresetEdit {
            agents: Some(agents.into_iter().collect()),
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
        let left: Vec<String> = dropped.keys().cloned().collect();
        let fewer = presets.update(DEFAULT_PRESET_ID, edit(dropped)).unwrap();
        assert_eq!(fewer.delegates, Some(left), "去掉谁，只是不再派它");
        assert!(!fewer.agents.contains_key(&first));
        assert!(presets.get(&first).is_some(), "{first} 还在");
        presets.delete(DEFAULT_PRESET_ID).unwrap();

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
            agents: Some(vec![(
                "finder".into(),
                AgentPreset {
                    description: "只读找代码".into(),
                    persona: "你只读。".into(),
                    tools: Some(vec!["read_file".into()]),
                    read_only: true,
                    ..AgentPreset::default()
                },
            )]),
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
        let file = home.path().join(format!("{}.yml", made.id));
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
        assert!(yaml.contains("agents:\n- finder"), "只派它：{yaml}");
        assert!(home.path().join("finder.yml").is_file());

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
        assert!(back.agents["finder"].read_only);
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
                agents: Some(vec![("Bad Id".into(), AgentPreset::default())]),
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
                    agents: Some(vec![("finder".into(), made.agents["finder"].clone())]),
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
                    agents: Some(vec![("finder".into(), made.agents["finder"].clone())]),
                    ..PresetEdit::default()
                },
            )
            .unwrap();
        assert_eq!(cleared.skills, None);
        assert_eq!(cleared.mcp_servers, None);
        assert_eq!(cleared.plugins, None);
        assert_eq!(cleared.hooks, None);
        assert!(cleared.starters.is_empty());
        let yaml = std::fs::read_to_string(home.path().join(format!("{}.yml", made.id))).unwrap();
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
        assert!(proj.path().join(format!("{}.yml", created.id)).is_file());
        assert!(!home.path().join(format!("{}.yml", created.id)).is_file());
        let copy = presets.duplicate(DEFAULT_PRESET_ID).unwrap();
        assert_eq!(copy.origin, PresetOrigin::Project);
        assert!(proj.path().join(format!("{}.yml", copy.id)).is_file());
        assert!(!home.path().join(format!("{}.yml", copy.id)).is_file());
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
        assert!(home.path().join(format!("{}.yml", "code")).is_file());
        assert!(!proj.path().join(format!("{}.yml", "code")).is_file());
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
    }

    #[test]
    fn display_name_dir_overlays_shipped_roster() {
        let dir = tempfile::tempdir().unwrap();
        let alias = dir.path().join("编码");
        std::fs::create_dir_all(alias.join("agents")).unwrap();
        std::fs::write(
            alias.join("agents").join("review.yml"),
            "name: Review\ndescription: 评审\ntools:\n  - read_file\n  - report\n",
        )
        .unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        assert!(presets.get("编码").is_none());
        presets.apply(DEFAULT_PRESET_ID).unwrap();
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
        assert!(ids.contains(&"code"), "{ids:?}");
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
    fn set_host_applies_once_on_an_in_memory_copy() {
        let mut preset = AgentPreset::new("overlay".to_string());
        preset.persona = "原来的人设".into();
        let presets = AgentPresets::overlay(preset);
        let host = || HostOverride {
            instructions: Some("宿主的规矩".into()),
            replace: false,
            tools: HostTools::Read,
            ..HostOverride::default()
        };
        presets.set_host(host());
        let got = presets.set_host(host());
        assert!(got.read_only, "不重读盘的也要叠上：{got:?}");
        assert_eq!(
            got.persona.matches("宿主的规矩").count(),
            1,
            "{}",
            got.persona
        );
        assert!(got.persona.starts_with("原来的人设"), "{}", got.persona);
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
        assert!(dir.path().join(format!("{}.yml", "daily")).is_file());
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
        // 旧目录里改的是内置的审查：叠到那一份上，编码自己没动。
        let review = presets.get("review").unwrap();
        assert_eq!(review.origin, PresetOrigin::Project);
        assert!(review.read_only, "没写的跟着内置的");
        let code = presets.get(DEFAULT_PRESET_ID).unwrap();
        assert_eq!(code.origin, PresetOrigin::Shipped);
        assert!(code.agents.contains_key("explore"));
        assert_eq!(code.agents["review"].name, "审");
    }

    /// 平铺的和旧目录说的是同一个 agent，只看平铺的，两份不掺在一起；目录里的角色碰巧和
    /// 平铺的同名，那是两个 agent，都在。
    #[test]
    fn a_flat_file_wins_over_the_old_directory() {
        let dir = tempfile::tempdir().unwrap();
        let at = |path: &str| dir.path().join(path);
        std::fs::create_dir_all(at("lab/agents")).unwrap();
        std::fs::write(at("lab.yml"), "name: 文件\nagents: [scan]\n").unwrap();
        std::fs::write(at("scan.yml"), "name: 平铺的\n").unwrap();
        std::fs::write(at("lab/agent.yml"), "name: 目录\npersona: 旧\n").unwrap();
        std::fs::write(at("lab/agents/scan.yml"), "name: 目录的\npersona: 旧\n").unwrap();
        let presets = AgentPresets::load(dir.path().to_path_buf());
        let lab = presets.get("lab").unwrap();
        assert_eq!((lab.name.as_str(), lab.persona.as_str()), ("文件", ""));
        assert_eq!(lab.agents.keys().collect::<Vec<_>>(), ["scan"]);
        let scan = presets.get("scan").unwrap();
        assert_eq!((scan.name.as_str(), scan.persona.as_str()), ("平铺的", ""));
        assert_eq!(presets.get("lab-scan").unwrap().name, "目录的");
    }

    /// 旧目录里的 agent 能改能删，改完重读还是那样；整个目录搬成平铺的，谁能派谁不变，
    /// 写坏的那份原样搬过去。
    ///
    /// 回归：只写平铺的那份、旧文件留着，重读时旧的垫在底下，改回默认的几项又冒出来；删了也还在。
    #[test]
    fn touching_an_old_directory_moves_all_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let at = |path: &str| dir.path().join(path);
        std::fs::create_dir_all(at("lab/agents")).unwrap();
        let lab =
            "id: lab\nname: 实验\nteams:\n  - {name: 组, hub: review, members: [scan, review]}\n";
        std::fs::write(at("lab/agent.yml"), lab).unwrap();
        std::fs::write(at("lab/agents/scan.yml"), "name: 扫\nread_only: true\n").unwrap();
        std::fs::write(at("lab/agents/review.yml"), "name: 自己的审\n").unwrap();
        std::fs::write(at("lab/agents/bad.yml"), "tools: oops\n").unwrap();
        let load = || AgentPresets::load(dir.path().to_path_buf());
        let presets = load();
        let sent = |p: &AgentPresets| -> Vec<String> {
            p.get("lab").unwrap().agents.keys().cloned().collect()
        };
        let before = sent(&presets);
        assert_eq!(before, ["bad", "lab-review", "scan"]);
        let team = |p: &AgentPresets| p.get("lab").unwrap().teams.unwrap()[0].clone();
        assert_eq!(
            team(&presets).members,
            ["scan", "lab-review"],
            "分组跟着改名"
        );
        assert_eq!(team(&presets).hub.as_deref(), Some("lab-review"));
        let file = presets.file_of("lab-review").unwrap();
        assert!(file.ends_with("lab/agents/review.yml"), "{file:?}");

        let mut edit = edit_of(&presets.get("scan").unwrap());
        edit.persona = "改过".into();
        presets.update("scan", edit).unwrap();
        presets
            .mutate("scan", |scan| {
                scan.read_only = false;
                Ok(())
            })
            .unwrap();
        assert!(!at("lab").exists(), "旧目录收掉");
        assert_eq!(
            std::fs::read_to_string(at("bad.yml")).unwrap(),
            "tools: oops\n"
        );
        for presets in [&presets, &load()] {
            let scan = presets.get("scan").unwrap();
            assert_eq!((scan.persona.as_str(), scan.read_only), ("改过", false));
            assert_eq!(sent(presets), before, "谁能派谁不变");
            assert_eq!(presets.get("lab-review").unwrap().name, "自己的审");
            assert!(presets.get("bad").unwrap().broken.is_some());
            assert!(presets.get("review").unwrap().read_only, "内置的没动");
        }
        presets
            .rename_subagent("lab", "lab-review", "critic", "挑错".into())
            .unwrap();
        assert_eq!(team(&load()).hub.as_deref(), Some("critic"));
        presets.delete("scan").unwrap();
        assert!(load().get("scan").is_none());
        assert_eq!(sent(&load()), ["bad", "critic"]);
    }

    /// 没传名单就是没动它：这期间别处新加的 agent 照样派得到。
    #[test]
    fn saving_without_a_roster_leaves_it_open() {
        let home = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(home.path().to_path_buf());
        let mut edit = edit_of(&presets.get("code").unwrap());
        edit.agents = None;
        edit.description = "改说明".into();
        std::fs::write(home.path().join("late.yml"), "name: 后来的\n").unwrap();
        presets.resync();
        let saved = presets.update("code", edit).unwrap();
        assert_eq!(
            (saved.description.as_str(), saved.delegates),
            ("改说明", None)
        );
        assert!(saved.agents.contains_key("late"));

        // 收窄过的里面新建一个，撞上名单外的：拒，不盖掉那个。
        presets.delete_subagent("code", "review").unwrap();
        let err = presets
            .upsert_subagent("code", "review", AgentPreset::new("review"))
            .unwrap_err();
        assert!(err.contains("review"), "{err}");
        assert!(presets.get("review").unwrap().read_only);
    }

    /// 旧目录拆开时，两个 agent 不能叠成一个，也不能起一个读不回来的名字：重名的、太长的、掺汉字的、
    /// 占了 Dock 自己文件名的，都换一个；搬成平铺的再读，一个不少、谁能派谁不变。
    ///
    /// 回归：以前一律叫 `<预设>-<角色>`，不管合不合法、有没有人占；搬完就少几个，或盖掉别人的，
    /// 叫 `roster` 的还会盖掉记当前预设的 `roster.yml`。
    #[test]
    fn splitting_old_directories_never_merges_or_loses_an_agent() {
        let home = tempfile::tempdir().unwrap();
        let at = |path: &str| home.path().join(path);
        let long = "a-rather-long-preset-name";
        let files = [
            ("alpha/agent.yml", "name: 甲组"),
            ("alpha/agents/审查员.yml", "persona: 甲组的审查员"),
            ("alpha/agents/scan.yml", "persona: 甲组的扫描"),
            (
                "beta/agent.yml",
                "name: 乙组\nteams: [{name: 组, members: [审查员, explore]}]",
            ),
            ("beta/agents/审查员.yml", "persona: 乙组的审查员"),
            ("beta/agents/explore.yml", "persona: 乙组的调查"),
            ("beta/agents/roster.yml", "persona: 点名的"),
            ("beta-explore.yml", "persona: 本来就叫这个"),
            ("scan/agent.yml", "persona: 单独的扫描预设"),
            (&format!("{long}/agent.yml"), "name: 长名"),
            (&format!("{long}/agents/explore.yml"), "persona: 长名的调查"),
            ("code/agents/explore.yml", "persona: 编码的调查"),
            ("master/agents/explore.yml", "persona: 总控的调查"),
            ("创造/agent.yml", "name: 创造"),
            ("创造/agents/helper.yml", "persona: 创造的帮手"),
            ("code/agents/minimal.yml", "persona: 叫极简的角色"),
            ("roster/agent.yml", "persona: 叫 roster 的预设"),
            ("general-purpose.yml", "persona: 单独的一份"),
        ];
        for (path, text) in &files {
            std::fs::create_dir_all(at(path).parent().unwrap()).unwrap();
            std::fs::write(at(path), format!("{text}\n")).unwrap();
        }
        std::fs::write(at("roster.yml"), "current: beta\n").unwrap();
        let load = || AgentPresets::load(home.path().to_path_buf());
        let seen = |p: &AgentPresets| -> Vec<(String, String, Vec<String>)> {
            let agents = p.list().into_iter().filter(|a| !a.builtin());
            agents
                .map(|a| {
                    (
                        a.id.clone(),
                        a.persona.clone(),
                        a.agents.into_keys().collect(),
                    )
                })
                .collect()
        };
        let presets = load();
        let before = seen(&presets);
        for (_, text) in &files {
            let Some(persona) = text.strip_prefix("persona: ") else {
                continue;
            };
            let found = before.iter().filter(|a| a.1 == persona).count();
            assert_eq!(found, 1, "{persona}：{before:?}");
        }
        for (id, ..) in &before {
            check_id(id).unwrap();
        }
        let beta = presets.get("beta").unwrap();
        let personas: HashSet<&str> = beta.agents.values().map(|a| a.persona.as_str()).collect();
        let want = ["乙组的审查员", "乙组的调查", "点名的"];
        assert_eq!(personas, HashSet::from(want), "只派它自己那几个");
        let named: HashSet<&str> = beta.agents.values().map(|a| a.name.as_str()).collect();
        assert!(
            named.contains("审查员"),
            "换了 id，名字还是原来的：{named:?}"
        );
        for member in &beta.teams.as_ref().unwrap()[0].members {
            assert!(beta.agents.contains_key(member), "分组跟着改：{member}");
        }
        let borrowed = before.iter().find(|a| a.1 == "总控的调查").unwrap();
        let borrowed = presets.get(&borrowed.0).unwrap();
        assert!(borrowed.read_only, "只写了几项的，底子还是内置的调查");
        assert_eq!(presets.get("code").unwrap().origin, PresetOrigin::Shipped);

        // 每个目录都搬一遍，再读回来。
        for (id, ..) in &before {
            presets
                .set_persona(id, presets.get(id).unwrap().persona)
                .unwrap();
        }
        let dirs = std::fs::read_dir(home.path()).unwrap().flatten();
        let left: Vec<_> = dirs.filter(|e| e.path().is_dir()).collect();
        assert!(left.is_empty(), "{left:?}");
        assert!(!at("general-purpose.yml").exists());
        assert_eq!(seen(&load()), before);
        assert_eq!(load().current_id(), "beta", "`roster.yml` 没被盖掉");
    }

    /// 不管预设和角色叫什么，总有名字可换：没得换的角色会被悄悄跳过。
    #[test]
    fn every_role_has_a_name_to_fall_back_on() {
        let long = "a-name-that-takes-all-32-letters";
        for preset in ["beta", "看守", long] {
            for role in ["explore", "扫描", "roster", long] {
                let names: Vec<String> = names_for(preset, role).collect();
                assert!(names.len() >= 64, "{preset}/{role}：{names:?}");
                assert!(names.iter().all(|n| check_id(n).is_ok()), "{names:?}");
            }
        }
    }

    /// 搬到一半不行：旧目录原样留着，写好的几份撤掉，别人的文件不动。
    #[test]
    fn a_failed_move_leaves_the_old_directory_as_it_was() {
        let home = tempfile::tempdir().unwrap();
        let at = |path: &str| home.path().join(path);
        std::fs::create_dir_all(at("lab/agents")).unwrap();
        std::fs::write(at("lab/agent.yml"), "name: 实验\n").unwrap();
        for role in ["a", "b"] {
            std::fs::write(at(&format!("lab/agents/{role}.yml")), "name: 旧\n").unwrap();
        }
        let presets = AgentPresets::load(home.path().to_path_buf());
        // 读过之后，别的进程在要写的地方放了一份。
        std::fs::write(at("b.yml"), "name: 别人的\n").unwrap();
        assert!(presets.set_persona("a", "改".into()).is_err());
        assert!(presets.delete("b").is_err());
        assert!(!at("a.yml").exists() && !at("lab.yml").exists());
        assert!(at("lab/agent.yml").is_file() && at("lab/agents/a.yml").is_file());
        assert!(at("lab/agents/b.yml").is_file());
        assert_eq!(
            std::fs::read_to_string(at("b.yml")).unwrap(),
            "name: 别人的\n"
        );
    }

    /// Dock 自己用的名字和旧名都不能拿来起新 agent：前者写到 `roster.yml` 头上，后者读回来就成了
    /// 现在那个。
    #[test]
    fn reserved_ids_are_refused_everywhere() {
        let home = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(home.path().to_path_buf());
        let made = presets.create_custom("甲", None, "", None).unwrap();
        for id in ["roster", "general-purpose"] {
            let new = || AgentPreset::new(id);
            assert!(presets.upsert_subagent(&made.id, id, new()).is_err());
            let renamed = presets.rename_subagent(&made.id, &made.id, id, "乙".into());
            assert!(renamed.is_err(), "{id}");
            let mut edit = scoped_edit();
            edit.agents = Some(vec![(id.into(), new())]);
            assert!(presets.create_from(edit.clone()).is_err());
            assert!(presets.update(&made.id, edit).is_err());
        }
        assert_eq!(
            AgentPresets::load(home.path().to_path_buf()).list().len(),
            presets.list().len()
        );
    }

    /// 分组里写着旧名：读出来就是现在的 id，派它照样自动入组。
    #[test]
    fn teams_that_say_the_old_name_still_work() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("code.yml"),
            "teams: [{name: 组, hub: general-purpose, members: [general-purpose, explore]}]\n\
             shared_state: [{memory: n, owner: general-purpose}]\n",
        )
        .unwrap();
        let presets = AgentPresets::load(home.path().to_path_buf());
        let code = presets.get("code").unwrap();
        assert_eq!(code.teams.as_ref().unwrap()[0].members, ["code", "explore"]);
        assert_eq!(
            code.shared_state.as_ref().unwrap()[0].owner.as_deref(),
            Some("code")
        );
        for name in ["code", "general-purpose"] {
            assert_eq!(presets.declared_team(name).as_deref(), Some("组"), "{name}");
        }
        presets.update("code", edit_of(&code)).unwrap();
    }

    /// 别处有一份手写的过不了编辑器的校验，不拦着这个保存。
    #[test]
    fn another_agents_odd_file_does_not_block_saving() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("odd.yml"), "resident_tools: ['*']\n").unwrap();
        let presets = AgentPresets::load(home.path().to_path_buf());
        let mut edit = edit_of(&presets.get("code").unwrap());
        edit.description = "改".into();
        presets.update("code", edit.clone()).unwrap();
        edit.agents = None;
        edit.description = "再改".into();
        assert_eq!(presets.update("code", edit).unwrap().description, "再改");
    }

    /// 新建时写的角色和已有的 agent 撞了名：一样就用它，不一样就拒，不悄悄改掉别人的。
    /// 没动过的 agent 不因为在名单里就多出一份文件。
    #[test]
    fn making_an_agent_never_changes_another_one() {
        let home = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(home.path().to_path_buf());
        let files = || -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(home.path())
                .unwrap()
                .flatten()
                .map(|e| e.file_name().into_string().unwrap())
                .filter(|n| n != ROSTER_FILE)
                .collect();
            names.sort();
            names
        };
        let mut edit = scoped_edit();
        let review = presets.get("review").unwrap();
        // 界面传回来的「没开」是 `false`，不算改动。
        let same = AgentPreset {
            keep_alive: Some(false),
            ..review.clone()
        };
        edit.agents = Some(vec![("review".into(), same)]);
        let made = presets.create_from(edit.clone()).unwrap();
        assert_eq!(made.delegates, Some(vec!["review".into()]));
        assert_eq!(files(), [format!("{}.yml", made.id)]);

        for (id, why) in [("review", "不一样"), ("general-purpose", "旧名")] {
            edit.agents = Some(vec![(id.into(), AgentPreset::new(id))]);
            let err = presets.create_from(edit.clone()).unwrap_err();
            assert!(err.contains(why), "{err}");
        }
        edit.agents = Some(vec![("explore".into(), AgentPreset::new("explore"))]);
        let err = presets.update(&made.id, edit).unwrap_err();
        assert!(err.contains("explore"), "{err}");
        assert_eq!(files(), [format!("{}.yml", made.id)]);

        // 名单带上了所有的：以后新加的也能派，不写死。
        let mut all = scoped_edit();
        all.agents = Some(presets.get("code").unwrap().agents.into_iter().collect());
        assert_eq!(presets.create_from(all).unwrap().delegates, None);
        // 不说派谁：同上。
        let mut unsaid = scoped_edit();
        unsaid.agents = None;
        assert_eq!(presets.create_from(unsaid).unwrap().delegates, None);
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
        assert!(!presets.is_on_demand("todo_write"));
        assert!(!presets.is_on_demand("search_tool"));
        // `code` 不准调度，按需名单也不列。
        assert!(!presets.is_on_demand("scheduler_create"));
        presets.pin(MINIMAL_PRESET_ID).unwrap();
        assert!(!presets.is_on_demand("list_agents"));
    }

    /// 同一颗工具，谁用、在哪儿用，常驻的不一样：查资料是调查、审查的主业，网页工具常驻，派它们的
    /// 把网页设成按需也一样；`send_message` 平时按需，被派出去的靠它汇报，常驻。
    #[test]
    fn what_is_resident_follows_who_uses_it_and_where() {
        let home = tempfile::tempdir().unwrap();
        let main = AgentPresets::load(home.path().to_path_buf());
        assert!(main.is_on_demand("web_fetch") && main.is_on_demand("send_message"));
        for id in ["code", "explore", "review"] {
            let mut role = main.role(id).unwrap();
            role.inherit_scope(&main.current());
            let sent = AgentPresets::overlay(role).at_depth(1);
            assert!(!sent.is_on_demand("send_message"), "{id}");
            assert_eq!(sent.is_on_demand("web_fetch"), id == "code", "{id}");
            assert!(sent.is_on_demand("read_resource"), "{id}");
        }
        for id in ["explore", "review", "master"] {
            main.pin(id).unwrap();
            assert!(!main.is_on_demand("web_search"), "{id}");
        }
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

    /// 写坏的文件，哪条路都不能把它弄丢、也不能变成一个不受限的空 agent：改名、复制它自己
    /// 都拒，说清先改好哪个；复制能派它的那个不碍事，派它时照样说坏在哪。读不出来的文件
    /// （不是 UTF-8）也算写坏。
    #[test]
    fn a_broken_role_is_never_lost_or_opened_up() {
        let home = tempfile::tempdir().unwrap();
        write_patrol(home.path());
        let file = home.path().join("patrol").join(AGENTS_DIR).join("查.yml");
        let broken = "name: 查\nread_only: true\ntools: read_file\n";
        std::fs::write(&file, broken).unwrap();
        let presets = AgentPresets::load(home.path().to_path_buf());

        for to in ["查", "查二"] {
            let err = presets
                .rename_subagent("patrol", "查", to, "新名字".into())
                .unwrap_err();
            assert!(err.contains("写坏了"), "{to}: {err}");
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);

        assert!(presets.duplicate("查").is_err());
        assert!(presets.create_custom("新的", None, "", Some("查")).is_err());

        let copy = presets.duplicate("patrol").unwrap();
        assert!(copy.agents["查"].broken.is_some() && !copy.agents.contains_key("explore"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);

        std::fs::write(&file, [0xff, 0xfe, 0x00]).unwrap();
        presets.resync();
        let patrol = presets.get("patrol").unwrap();
        assert!(patrol.agents["查"].broken.is_some(), "{patrol:?}");
    }

    /// 没点名派谁时用编码；它写坏了就报它，不悄悄换成别的。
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
        std::fs::write(home.path().join("code.yml"), "tools: read_file\n").unwrap();
        presets.resync();
        presets.pin("explore").unwrap();
        assert_eq!(presets.default_role().as_deref(), Some("code"));
        assert!(presets.broken_role("general-purpose").is_some(), "旧名也认");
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
            agents: Some(p.agents.clone().into_iter().collect()),
        }
    }

    /// 改内置预设的一项，盘上只有这一项；没动过的角色不留文件。
    #[test]
    fn saving_a_shipped_preset_writes_only_what_changed() {
        let home = tempfile::tempdir().unwrap();
        let presets = AgentPresets::load(home.path().to_path_buf());
        let mut edit = edit_of(&presets.get("code").unwrap());
        edit.description = "我的说法".into();
        for (id, role) in edit.agents.as_mut().unwrap() {
            if id == "explore" {
                role.model = Some("cheap".into());
            }
        }
        presets.update("code", edit).unwrap();
        let written = |file: &str| {
            let raw = std::fs::read_to_string(home.path().join(file)).unwrap();
            serde_yaml::from_str::<serde_yaml::Value>(&raw).unwrap()
        };
        let want: serde_yaml::Value = serde_yaml::from_str("description: 我的说法").unwrap();
        assert_eq!(written("code.yml"), want);
        let want: serde_yaml::Value = serde_yaml::from_str("model: cheap").unwrap();
        assert_eq!(written("explore.yml"), want);
        let left = std::fs::read_dir(home.path()).unwrap().count();
        assert_eq!(left, 2, "没动过的不留文件");

        // 改回来：和内置的又一样了，两份都收掉，以后跟着内置的走。
        let fresh = AgentPresets::load(tempfile::tempdir().unwrap().path().to_path_buf());
        let shipped = fresh.get("code").unwrap();
        presets.update("code", edit_of(&shipped)).unwrap();
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
        assert_eq!(presets.get("code").unwrap().origin, PresetOrigin::Shipped);
        let again = AgentPresets::load(home.path().to_path_buf());
        assert_eq!(whole(&again.get("code").unwrap()), whole(&shipped));
    }

    /// 存完重读还是那一份，包括「回到默认」的几项：工具改成全部、去掉只读、清空说明……
    /// 只写不一样的几项时，这些不明写就成了沿用内置。
    #[test]
    fn what_was_saved_is_what_loads_again() {
        type Change = fn(&mut PresetEdit);
        fn role<'a>(e: &'a mut PresetEdit, id: &str) -> &'a mut AgentPreset {
            let agents = e.agents.as_mut().unwrap();
            &mut agents.iter_mut().find(|(r, _)| r == id).unwrap().1
        }
        let changes: [(&str, Change); 13] = [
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
            ("角色带上目录", |e| role(e, "review").listings = true),
            ("少派一个", |e| {
                e.agents.as_mut().unwrap().retain(|(id, _)| id != "explore")
            }),
            ("角色全部工具", |e| role(e, "review").tools = None),
            ("角色清空人设", |e| role(e, "review").persona.clear()),
            ("角色常驻加模型", |e| {
                role(e, "explore").keep_alive = Some(true);
                role(e, "review").model = Some("m".into());
            }),
            ("加一个角色", |e| {
                e.agents
                    .as_mut()
                    .unwrap()
                    .push(("新的".into(), AgentPreset::new("新的")));
            }),
        ];
        for id in ["code", "review", "master"] {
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
                let fresh = AgentPresets::load(tempfile::tempdir().unwrap().path().into());
                let mut back = edit_of(&fresh.get(id).unwrap());
                back.agents
                    .as_mut()
                    .unwrap()
                    .extend(saved.agents.get("新的").map(|r| ("新的".into(), r.clone())));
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

        let mut edit = edit_of(&code);
        edit.description = "动一下".into();
        presets.update("code", edit).unwrap();
        let code = presets.get("code").unwrap();
        let raw = std::fs::read_to_string(home.path().join("code.yml")).unwrap();
        assert!(
            raw.contains("tools: null") && !raw.contains("\nid:"),
            "{raw}"
        );
        let explore = std::fs::read_to_string(home.path().join("explore.yml")).unwrap();
        assert!(explore.contains("read_only: false"), "{explore}");
        assert!(!dir.exists(), "旧目录一起搬走");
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
            agents: Some(vec![("查".into(), AgentPreset::default())]),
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
