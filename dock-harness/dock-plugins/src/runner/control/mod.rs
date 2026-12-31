//! 控制点：agent 循环里让插件脚本插手的 waterfall，每一个自己说清楚三件事——给脚本看什么
//! （[`ControlPoint::payload`]）、脚本能回什么（[`ControlPoint::apply`]）、脚本坏了 / 被停了怎么办
//! （[`ControlPoint::broke`] / [`ControlPoint::stopped`]），外加一份说明（[`PointDoc`]）。
//!
//! 全用 JSON，不认任何脚本语言：脚本宿主（现在是 Rhai，`rhai_host.rs`）只要把「调一下脚本里的
//! 函数」包成一个 [`ScriptFn`]，再 [`attach`]。以后接 JS / WASM / 外部进程，也是包一个
//! `ScriptFn`，这里一行不用改。
//!
//! 开放一个新控制点：给它的载荷类型写一份 `impl ControlPoint`（`points.rs`），再在 [`POINTS`]
//! 里加一行。`host.on` 的说明、`cordis_inspect what: "events"`、手册里的速查表都从这张表生成。

mod effects;
mod points;

use std::sync::Arc;

use cordis::{Context, Disposable};
use serde_json::Value;

pub(crate) use points::exec_identity;

/// 脚本里一个函数：收 JSON 载荷，回 `None`（没意见）或 JSON 效果。
pub(crate) type ScriptFn = Arc<dyn Fn(Value) -> Result<Option<Value>, CallError> + Send + Sync>;

/// 调脚本没成。
pub(crate) enum CallError {
    /// 用户停了这一轮，不是脚本写错。
    Stopped,
    /// 脚本抛错、超时、或回了宿主转不成 JSON 的值。宿主已经把错误记下了。
    Broke(String),
}

/// 记一笔不致命的错：`(控制点名, 说明)`。
pub(crate) type NoteFn = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// 一个控制点挂在谁身上：哪颗插件、往哪记「这一条写错了」。
#[derive(Clone)]
pub(crate) struct Env {
    pub ctx: Context,
    pub plugin_id: String,
    /// 从插件目录装的（用户放进去、或点过头的）或宿主自己（hooks 桥接跑用户的 hooks 配置）。
    /// 会话环境变量这类能改每条命令行为的效果只认它。
    pub trusted: bool,
    /// 形状不对、条目写错这类不致命的错往这里记。
    pub note: NoteFn,
}

/// 控制点解析效果时手边的东西。
pub(crate) struct Who<'a> {
    env: &'a Env,
    point: &'static str,
}

impl Who<'_> {
    pub fn plugin_id(&self) -> &str {
        &self.env.plugin_id
    }

    pub fn ctx(&self) -> &Context {
        &self.env.ctx
    }

    /// 见 [`Env::trusted`]。
    pub fn trusted(&self) -> bool {
        self.env.trusted
    }

    /// 记一笔不致命的错（跳过的条目之类）。
    pub fn note(&self, message: &str) {
        (self.env.note)(self.point, message);
    }
}

/// 给人和模型看的说明，一处写、几处生成。载荷和返回用 JSON 的写法（Rhai 里 map 是 `#{ }`）。
pub(crate) struct PointDoc {
    /// 什么时候触发。
    pub when: &'static str,
    /// 载荷字段。
    pub payload: &'static str,
    /// 能回什么；`()` / null 一律是没意见。
    pub returns: &'static str,
}

pub(crate) trait ControlPoint: Clone + Send + Sync + 'static {
    /// waterfall 名，也是 `host.on` 的名字。
    const NAME: &'static str;
    /// 能否决流程（拒调用、改系统提示、拒一整轮、改结果）的只给从插件目录装的插件。
    const DISK_ONLY: bool;
    /// 回的形状不对时记下的那句话。
    const EXPECTS: &'static str;

    fn doc() -> PointDoc;

    /// 这一次不问脚本（比如用户已经排了下一条消息，`agent/turn-end` 不该抢方向盘）。
    fn skip(&self) -> bool {
        false
    }

    /// 给脚本看的载荷。
    fn payload(&self, who: &Who) -> Value;

    /// 脚本回了非空的值。`Err(())` = 形状不对：记一笔 [`Self::EXPECTS`]，再调 [`Self::broke`]。
    fn apply(&mut self, effect: &Value, who: &Who) -> Result<(), ()>;

    /// 脚本坏了（抛错或形状不对）。默认当没意见；拦截类的控制点要改成「问人」。
    fn broke(&mut self, _error: &str, _who: &Who) {}

    /// 用户停了这一轮。默认当没意见。
    fn stopped(&mut self) {}
}

/// 控制点表里的一行。
pub(crate) struct PointEntry {
    pub name: &'static str,
    pub disk_only: bool,
    pub doc: fn() -> PointDoc,
    attach: fn(&Env, ScriptFn) -> cordis::Result<Disposable>,
}

const fn entry<P: ControlPoint>() -> PointEntry {
    PointEntry {
        name: P::NAME,
        disk_only: P::DISK_ONLY,
        doc: P::doc,
        attach: attach_point::<P>,
    }
}

/// 所有控制点，按一轮里先后排。
pub(crate) const POINTS: &[PointEntry] = &[
    entry::<dock_base::types::PreStep>(),
    entry::<dock_spine::prompt::assemble::PromptAssembly>(),
    entry::<dock_base::types::SessionStart>(),
    entry::<dock_base::types::ModelSwitch>(),
    entry::<dock_base::types::StepStart>(),
    entry::<dock_base::types::LlmRequest>(),
    entry::<dock_base::types::LlmOutput>(),
    entry::<dock_base::types::RequestError>(),
    entry::<dock_base::types::PreExecute>(),
    entry::<dock_base::types::PermissionAsk>(),
    entry::<dock_base::types::ToolResult>(),
    entry::<dock_base::types::StepEnd>(),
    entry::<dock_base::types::TurnEnd>(),
    entry::<dock_base::types::CompactPre>(),
    entry::<dock_base::types::CompactPost>(),
    entry::<dock_spine::session::spawn_plan::SpawnPlan>(),
];

pub(crate) fn find(name: &str) -> Option<&'static PointEntry> {
    POINTS.iter().find(|p| p.name == name)
}

/// 把脚本函数挂到控制点上。调用方先查过 [`PointEntry::disk_only`]。
pub(crate) fn attach(
    point: &PointEntry,
    env: &Env,
    script: ScriptFn,
) -> cordis::Result<Disposable> {
    (point.attach)(env, script)
}

fn attach_point<P: ControlPoint>(env: &Env, script: ScriptFn) -> cordis::Result<Disposable> {
    let env = env.clone();
    env.ctx
        .clone()
        .on_waterfall(P::NAME, move |start: P, args| {
            let mut next = args.next::<P>().unwrap_or(start);
            if next.skip() {
                return next;
            }
            let who = Who {
                env: &env,
                point: P::NAME,
            };
            match script(next.payload(&who)) {
                Ok(None) => {}
                Ok(Some(effect)) => {
                    if next.apply(&effect, &who).is_err() {
                        who.note(P::EXPECTS);
                        next.broke(P::EXPECTS, &who);
                    }
                }
                Err(CallError::Stopped) => next.stopped(),
                Err(CallError::Broke(e)) => next.broke(&e, &who),
            }
            next
        })
}

/// `cordis_inspect what: "events"` 和 `host.on` 说明里那几行：每个控制点一行。
pub(crate) fn describe_lines() -> Vec<String> {
    POINTS
        .iter()
        .map(|p| {
            let doc = (p.doc)();
            let gate = if p.disk_only {
                "（插件目录装的）"
            } else {
                ""
            };
            format!(
                "- {}{gate} — {}；收到 {{ {} }}；回 {}",
                p.name, doc.when, doc.payload, doc.returns
            )
        })
        .collect()
}

/// 手册 `references/plugins/hooks.md` 里的速查表（两个标记之间的部分由它生成）。
#[cfg(test)]
pub(crate) fn markdown_table() -> String {
    let mut out =
        String::from("| 控制点 | 谁能用 | 时机 | 收到 | 返回 |\n| --- | --- | --- | --- | --- |\n");
    for p in POINTS {
        let doc = (p.doc)();
        let who = if p.disk_only {
            "插件目录装的"
        } else {
            "任何插件"
        };
        out.push_str(&format!(
            "| `{}` | {who} | {} | `{{ {} }}` | {} |\n",
            p.name,
            doc.when.replace('|', "\\|"),
            doc.payload.replace('|', "\\|"),
            doc.returns.replace('|', "\\|")
        ));
    }
    out
}

#[cfg(test)]
mod tests;
