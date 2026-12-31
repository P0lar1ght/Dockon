//! 带回调的 host 函数：`register_*`、`card`、`every` / `after`。和语言无关——脚本函数到这里
//! 已经是 [`Callback`]，这里只管登记进 spine 的服务、回调在哪一页跑、出了错记在哪。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{Map as JsonMap, Value};

use dock_base::plugin_settings::SettingsSchema;
use dock_base::types::{LogEvent, ToolSpec};
use dock_base::view::ViewNode;
use dock_spine::host::apps::{AppCallError, AppDir, AppHandler, TOO_LARGE};
use dock_spine::host::slash::{ExtraSlashKind, Slash, SlashEntry};
use dock_spine::host::tool_views::{ToolViewFn, ToolViewInput, ToolViews};
use dock_spine::host::tui_slots::{SlotAction, SlotHandler, SlotKeyResult};
use dock_spine::names::{SESSION_PAGE_EVENT, SLASH, TOOLS, TOOL_VIEWS};
use dock_spine::tools::registry::{exec_ctx, tool_result, with_exec_ctx, ToolBody, Tools};

use super::callback::{display, Args, Callback, CallbackError};
use super::host_core::Trial;
use super::host_core::*;
use super::host_fns::trimmed;

pub(crate) const PARAMETERS_MUST_BE_MAP: &str = "host.register_tool parameters must be a map, not a JSON string. Use:\n\
    parameters: #{ type: \"object\", properties: #{ text: #{ type: \"string\" } }, required: [\"text\"] }";

/// web 面板 HTML 的上限。
const MAX_WEB_HTML: u64 = 2 * 1024 * 1024;

/// 插件的视图函数出错时画的那一行（中文、红字），不吞掉原因。
pub(crate) fn view_error(e: &str) -> ViewNode {
    ViewNode::parse(&serde_json::json!({
        "type": "text", "tone": "danger", "text": format!("（视图出错：{e}）")
    }))
}

fn flag(map: &JsonMap<String, Value>, key: &str) -> Option<bool> {
    map.get(key).and_then(Value::as_bool)
}

impl HostCore {
    pub(crate) fn register_tool(
        &self,
        spec: &JsonMap<String, Value>,
        args: &Args,
    ) -> Result<(), String> {
        let tools = self
            .ctx
            .get::<Tools>(TOOLS)
            .ok_or("tools is not mounted; inject [\"tools\"]")?;
        let name = trimmed(spec, "name").ok_or("register_tool needs name")?;
        let description = trimmed(spec, "description").unwrap_or_else(|| name.clone());
        let parameters = tool_parameters_json(spec)?;
        let execute = args
            .field_fn(spec, "execute")
            .ok_or("register_tool needs execute as a function")?;
        let last_page_outer = self.last_page.clone();
        let body: ToolBody = Arc::new(move |call| {
            let execute = execute.clone();
            let last_page = last_page_outer.clone();
            Box::pin(async move {
                // 按函数自己收几个参数传（同网页调的函数）：`||` 不传；`|args|` 一定传，模型没给
                // 参数（空、`null`）就给空 map——不然脚本那边报「找不到函数」，模型看不懂。非空却
                // 不是 JSON（输出截断了）不执行：拿空 map 跑，有副作用的工具会做出不是模型本意的事。
                let arguments = if execute.params == 0 {
                    None
                } else {
                    match parse_tool_arguments(&call.arguments) {
                        Ok(args) => Some(args),
                        Err(e) => return tool_result(call, e),
                    }
                };
                // 脚本跑在阻塞线程上，task-local 的「当前页」跟不过去。在这里抓住，
                // 进线程再挂上：脚本里的 `host.call_tool` / HTTP 确认才会落到发起
                // 调用的那一页，而不是插件 fiber 所在的根（GUI 里那一页多半没人看）。
                let page = exec_ctx();
                last_page.remember();
                let content = match tokio::task::spawn_blocking(move || {
                    let run = || execute.call_with(arguments);
                    match page {
                        Some(page) => with_exec_ctx(&page, run),
                        None => run(),
                    }
                })
                .await
                {
                    Ok(Ok(value)) => display(&value),
                    Ok(Err(e)) => format!("Error: {e}"),
                    Err(e) => format!("Error: {e}"),
                };
                tool_result(call, content)
            })
        });
        let view = args.field_fn(spec, "view");
        let tool = ToolSpec {
            name: name.clone(),
            description,
            parameters_json: parameters,
        };
        // 插件目录装的：记下归属，预设没绑这颗插件的页上它的工具叫不动。自带的（`harness`，
        // 和盖住它的同 id 插件）不受预设的 `plugins` 名单管，不记归属。
        let d = if self.disk_backed && !super::is_bundled_id(&self.plugin_id) {
            tools.register_plugin_tool(tool, body, &self.plugin_id)
        } else {
            tools.register_dynamic(tool, body)
        }
        .map_err(|e| e.to_string())?;
        self.own(d)?;
        self.note(|s| super::registry::Surface::push(&mut s.tools, &name));
        // `view` 写在工具上 = 给自己登记卡片视图。登记不上 apply 就失败，整个作用域
        // 回滚，刚挂上的工具跟着卸下（`register_tool_with_a_taken_view_leaves_no_tool_behind`）。
        if let Some(view) = view {
            self.register_tool_view(&name, view)?;
        }
        Ok(())
    }

    /// 给任意工具（自己注册的或别的）登记卡片视图：`|tc| #{ ... }`，`tc` 是
    /// `#{ name, arguments, output, failed }`（`arguments` 能解析就是 map）。
    pub(crate) fn register_tool_view(&self, name: &str, view: Callback) -> Result<(), String> {
        let views = self
            .ctx
            .get::<ToolViews>(TOOL_VIEWS)
            .ok_or("tool.views is not mounted")?;
        let render: ToolViewFn = Arc::new(move |input: &ToolViewInput<'_>| {
            let call = serde_json::json!({
                "name": input.name,
                "arguments": serde_json::from_str::<Value>(input.arguments.trim()).unwrap_or(Value::Null),
                "output": input.output,
                "failed": input.failed,
            });
            match view.call(call) {
                // `()` = 这次不给视图，用通用卡片。
                Ok(Value::Null) => None,
                Ok(tree) => Some(ViewNode::parse(&tree)),
                Err(e) => Some(view_error(&e.message)),
            }
        });
        let d = views.register(name, render).map_err(|e| e.to_string())?;
        self.own(d)
    }

    pub(crate) fn register_slash(&self, spec: &JsonMap<String, Value>) -> Result<(), String> {
        let command = trimmed(spec, "command").ok_or("register_slash needs command")?;
        let slash = self
            .ctx
            .get::<Slash>(SLASH)
            .ok_or("slash is not mounted; inject [\"slash\"]")?;
        if slash.is_builtin(&command) {
            let n = command.trim().trim_start_matches('/');
            return Err(format!(
                "cannot shadow builtin slash /{n} — extras cannot replace /agents, /help, /quit, …; pick a different command"
            ));
        }
        let kind =
            ExtraSlashKind::parse(&trimmed(spec, "kind").ok_or("register_slash needs kind")?)?;
        let text = trimmed(spec, "text").ok_or("register_slash needs text")?;
        let description = trimmed(spec, "description").unwrap_or_else(|| command.clone());
        let title = trimmed(spec, "title").unwrap_or_default();
        let send = flag(spec, "send").unwrap_or(kind == ExtraSlashKind::Prompt);
        let noted = command.trim().trim_start_matches('/').to_string();
        let d = slash
            .register(SlashEntry {
                command,
                description,
                kind,
                text,
                title,
                send,
            })
            .map_err(|e| e.to_string())?;
        self.own(d)?;
        self.note(|s| super::registry::Surface::push(&mut s.slash, &noted));
        Ok(())
    }

    pub(crate) fn register_settings(&self, spec: &Value) -> Result<(), String> {
        let settings = self.plugin_settings()?;
        let schema = SettingsSchema::parse(spec)?;
        let d = settings
            .register(&self.plugin_id, schema)
            .map_err(|e| e.to_string())?;
        self.own(d)?;
        self.note(|s| s.settings = true);
        Ok(())
    }

    pub(crate) fn register_slot(
        &self,
        spec: &JsonMap<String, Value>,
        args: &Args,
    ) -> Result<(), String> {
        let slots = self.app_slots()?;
        let id = trimmed(spec, "id").ok_or("register_slot needs id")?;
        let title = trimmed(spec, "title").unwrap_or_else(|| id.clone());
        let hud = flag(spec, "hud").unwrap_or(false);
        let render = args
            .field_fn(spec, "render")
            .ok_or("register_slot needs render as a function")?;
        let on_key = args.field_fn(spec, "on_key");
        let actions = slot_actions(spec)?;
        let view = args.field_fn(spec, "view");
        let web = match trimmed(spec, "web") {
            Some(rel) => Some(self.web_file(&rel)?),
            None => None,
        };
        let handler = Arc::new(ScriptSlot {
            title,
            hud,
            actions,
            view,
            web,
            last_page: self.last_page.clone(),
            render,
            on_key,
        });
        let d = slots
            .register(id.clone(), handler)
            .map_err(|e| e.to_string())?;
        self.own(d)?;
        self.note(|s| super::registry::Surface::push(&mut s.slots, &id));
        Ok(())
    }

    /// `register_slot` 的 `web: "panel.html"`：插件目录里的一个文件（不许绝对路径、`..`、
    /// 也不许经软链跑出插件目录）。只有磁盘插件有目录。
    fn web_file(&self, rel: &str) -> Result<PathBuf, String> {
        let dir = self
            .plugin_dir
            .as_ref()
            .ok_or("web 面板只能用在磁盘插件里（HTML 放在 .dock/plugins/<id>/ 里）")?;
        let rel_path = Path::new(rel.trim());
        if rel.trim().is_empty()
            || rel_path.is_absolute()
            || rel_path
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err(format!("web 要写插件目录里的相对路径：{rel}"));
        }
        let path = dir
            .join(rel_path)
            .canonicalize()
            .map_err(|e| format!("web 文件 {rel}：{e}"))?;
        let dir = dir.canonicalize().map_err(|e| format!("插件目录：{e}"))?;
        if !path.starts_with(&dir) || !path.is_file() {
            return Err(format!("web 文件要在插件目录里：{rel}"));
        }
        Ok(path)
    }

    /// `host.register_app(#{ title?, page?, text?, api? })`：这颗插件的网页界面，一颗插件一个。
    /// 挂在以插件 id 命名的插槽上，入口、标题、状态项跳转都沿用插槽那一套。
    pub(crate) fn register_app(
        &self,
        spec: &JsonMap<String, Value>,
        args: &Args,
    ) -> Result<(), String> {
        const KEYS: &[&str] = &["title", "page", "text", "api"];
        const DEFAULT_PAGE: &str = "app/index.html";
        if let Some(key) = spec.keys().find(|k| !KEYS.contains(&k.as_str())) {
            return Err(format!(
                "register_app 不认得 {key}（认得的：{}）",
                KEYS.join("、")
            ));
        }
        let slots = self.app_slots()?;
        let id = self.plugin_id.clone();
        let plugin_dir = self
            .plugin_dir
            .as_ref()
            .ok_or("网页界面只能用在磁盘插件里（网页放在 .dock/plugins/<id>/app/）")?;
        let page = trimmed(spec, "page").unwrap_or_else(|| DEFAULT_PAGE.into());
        let (dir, entry) = AppDir::of_page(plugin_dir, &page)?;
        // 文件太多、太大在装的时候就说，别等用户打开才报。
        dir.files()?;
        let api = match spec.get("api") {
            None => Vec::new(),
            Some(Value::Object(map)) => map
                .iter()
                .map(|(name, value)| {
                    let Some(f) = args.callback(value) else {
                        return Err(format!("api.{name} 要是一个函数：|args| …"));
                    };
                    match f.params {
                        0 | 1 => Ok((name.clone(), f)),
                        n => Err(format!(
                            "api.{name} 收 {n} 个参数：网页只传一个，写成 |args| 再从里面取"
                        )),
                    }
                })
                .collect::<Result<Vec<_>, String>>()?,
            Some(_) => return Err("api 要写成 #{ 函数名: |args| … }".into()),
        };
        let names: Vec<String> = api.iter().map(|(name, _)| name.clone()).collect();
        let text = match spec.get("text") {
            None => AppText::Default,
            Some(value) => match args.callback(value) {
                Some(f) => AppText::Live(f),
                None => AppText::Fixed(display(value)),
            },
        };
        let app = ScriptApp {
            title: trimmed(spec, "title").unwrap_or_else(|| id.clone()),
            text,
            entry,
            dir,
            api,
            faults: self.faults.clone(),
            surface: self.surface.clone(),
            last_page: self.last_page.clone(),
        };
        let d = slots
            .register(id, Arc::new(AppSlot(Arc::new(app))))
            .map_err(|e| e.to_string())?;
        self.own(d)?;
        self.note(|s| s.app = Some(names));
        Ok(())
    }

    /// 定时器归这次运行：插件停了、reload 换版了，任务跟着取消。回调一次跑完才排下一次，
    /// 不会叠着跑。
    pub(crate) fn timer(&self, seconds: f64, f: Callback, repeat: bool) -> Result<(), String> {
        let which = if repeat { "every" } else { "after" };
        let floor = if repeat { 5.0 } else { 1.0 };
        if !seconds.is_finite() || seconds < floor {
            return Err(format!("host.{which} needs at least {floor} seconds"));
        }
        // Timers may span days (unlike blocking hooks), but not more than a month.
        // Convert before taking a timer slot or spawning: a rejected value has no side effects.
        const MAX_TIMER_SECONDS: f64 = 30.0 * 24.0 * 60.0 * 60.0;
        let invalid_period = || format!("host.{which} 的间隔不能超过 2592000 秒（30 天）");
        let period =
            std::time::Duration::try_from_secs_f64(seconds).map_err(|_| invalid_period())?;
        if seconds > MAX_TIMER_SECONDS {
            return Err(invalid_period());
        }
        if let Some(Trial(ticks)) = &self.trial {
            let last_page = self.last_page.clone();
            ticks.lock().unwrap().push(Arc::new(move || {
                let _page = Within::enter(&IDLE_PAGE, last_page.get());
                f.call(Value::Null).map(|_| ()).map_err(|e| e.message)
            }));
            return Ok(());
        }
        let slot = TimerSlot::take(&self.timers)
            .ok_or_else(|| format!("a plugin run can hold at most {} timers", TimerSlot::MAX))?;
        let handle = tokio::runtime::Handle::try_current().map_err(|e| e.to_string())?;
        self.follow_the_user()?;
        let faults = self.faults.clone();
        let last_page = self.last_page.clone();
        // 在一个会话的工具、钩子、按钮里用 `after` 把慢活挪到后台：还是那个会话的事，用户这会儿去别处
        // 说话也不换，结果要送回那里。它关了才算最近的。启动时起的、`every` 的一直跟着最近的走。
        let origin = if repeat {
            None
        } else {
            let running = self.started.load(Ordering::Relaxed);
            main_exec_page().or_else(|| idle_page().filter(|_| running))
        };
        let task = handle.spawn(async move {
            let _slot = slot;
            let mut next = tokio::time::Instant::now() + period;
            loop {
                tokio::time::sleep_until(next).await;
                let (f, faults) = (f.clone(), faults.clone());
                let page = origin
                    .clone()
                    .filter(|p| {
                        p.get::<dock_spine::session::log::Sessions>(dock_spine::names::SESSIONS)
                            .is_some()
                    })
                    .or_else(|| last_page.get());
                let _ = tokio::task::spawn_blocking(move || {
                    let _page = Within::enter(&IDLE_PAGE, page);
                    if let Err(e) = f.call(Value::Null) {
                        faults.record("定时器", &e.message);
                    }
                })
                .await;
                if !repeat {
                    break;
                }
                next = tokio::time::Instant::now() + period;
            }
        });
        let abort = task.abort_handle();
        self.own(cordis::Disposable::from_fn(move || abort.abort()))
    }

    /// 定时器不在任何会话里：用户在哪个会话里说了话，就算在哪个会话头上（没挂钩子的插件也认得到）。
    fn follow_the_user(&self) -> Result<(), String> {
        if self.following.swap(true, Ordering::Relaxed) {
            return Ok(());
        }
        let (root, last_page) = (self.ctx.clone(), self.last_page.clone());
        let listener = self
            .ctx
            .on(
                SESSION_PAGE_EVENT,
                move |e: &dock_spine::session::log::PageLogEvent| {
                    let said = matches!(&*e.event, LogEvent::User(_));
                    if said && dock_base::types::is_main_identity(&e.page) {
                        if let Some(page) = find_page(&root, &e.page) {
                            last_page.set(page);
                        }
                    }
                },
            )
            .map_err(|e| e.to_string())?;
        self.own(listener)
    }

    fn turn_cards(&self) -> Result<Arc<dock_spine::host::turn_cards::TurnCards>, String> {
        self.ctx
            .get::<dock_spine::host::turn_cards::TurnCards>(dock_spine::names::TURN_CARDS)
            .ok_or_else(|| "turnCards is not mounted; this host has no card slot".to_string())
    }

    pub(crate) fn card(
        &self,
        spec: &JsonMap<String, Value>,
        args: &Args,
    ) -> Result<String, String> {
        let cards = self.turn_cards()?;
        let page = main_exec_page().or_else(|| self.page_behind()).ok_or(
            "host.card: no main page yet — call it from a tool or hook (or after one ran)",
        )?;
        let parsed = card_spec(spec, None)?;
        let handler = args.field_fn(spec, "on_action").map(|f| {
            let last_page = self.last_page.clone();
            let page = page.clone();
            let h: dock_spine::host::turn_cards::CardHandler = Arc::new(move |action: &str| {
                last_page.set(page.clone());
                let _clicked = Within::enter(&CLICKED, Some(()));
                let v = with_exec_ctx(&page, || f.call(Value::String(action.to_string())))
                    .map_err(|e| e.message)?;
                Ok((!v.is_null()).then(|| display(&v)))
            });
            h
        });
        let id = cards.post(
            &page,
            &self.plugin_id,
            trimmed(spec, "id").as_deref(),
            parsed,
            handler,
        )?;
        if !self.cards_owned.swap(true, Ordering::Relaxed) {
            let plugin_id = self.plugin_id.clone();
            let cards = cards.clone();
            self.own(cordis::Disposable::from_fn(move || {
                cards.detach_plugin(&plugin_id)
            }))?;
        }
        Ok(id)
    }

    pub(crate) fn update_card(
        &self,
        id: &str,
        spec: &JsonMap<String, Value>,
    ) -> Result<(), String> {
        let cards = self.turn_cards()?;
        let mut error = None;
        cards.update(&self.plugin_id, id, |current| {
            match card_spec(spec, Some(current)) {
                Ok(next) => *current = next,
                Err(e) => error = Some(e),
            }
        })?;
        match error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    pub(crate) fn remove_card(&self, id: &str) -> Result<(), String> {
        self.turn_cards()?.remove(&self.plugin_id, id)
    }
}

/// 模型给 `|args|` 工具的参数：空的、`null` 是空 map；非空却不是 JSON 回一条模型看得懂的错误。
fn parse_tool_arguments(raw: &str) -> Result<Value, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(Value::Object(JsonMap::new()));
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Null) => Ok(Value::Object(JsonMap::new())),
        Ok(v) => Ok(v),
        Err(e) => Err(format!(
            "Error: 参数不是合法的 JSON（{e}），这次没有执行。检查参数是不是写完整了，再调一次"
        )),
    }
}

/// `register_tool` 的 `parameters`：一张 JSON Schema（map），没写就是空对象。
pub(crate) fn tool_parameters_json(spec: &JsonMap<String, Value>) -> Result<String, String> {
    match spec.get("parameters") {
        None => Ok(r#"{"type":"object","properties":{}}"#.into()),
        Some(Value::String(_)) => Err(PARAMETERS_MUST_BE_MAP.into()),
        Some(raw) => Ok(normalize_tool_parameters(raw.clone())?.to_string()),
    }
}

pub(crate) fn normalize_tool_parameters(value: Value) -> Result<Value, String> {
    let Value::Object(mut obj) = value else {
        return Err(
            "host.register_tool parameters must be a map #{ type: \"object\", properties: #{ ... }, required: [...] }"
                .into(),
        );
    };
    match obj.get("type") {
        None => {
            obj.insert("type".into(), Value::String("object".into()));
        }
        Some(Value::String(t)) if t == "object" => {}
        Some(other) => {
            return Err(format!(
                "host.register_tool parameters.type must be \"object\" (got {other})"
            ));
        }
    }
    if !obj.contains_key("properties") {
        obj.insert("properties".into(), Value::Object(serde_json::Map::new()));
    }
    let property_keys: Vec<String> = match obj.get("properties") {
        Some(Value::Object(properties)) => properties.keys().cloned().collect(),
        _ => {
            return Err(
                "host.register_tool parameters.properties must be a map of field schemas".into(),
            );
        }
    };
    if let Some(required) = obj.get("required") {
        let Some(names) = required.as_array() else {
            return Err(
                "host.register_tool parameters.required must be an array of property names".into(),
            );
        };
        for name in names {
            let Some(key) = name.as_str() else {
                return Err(
                    "host.register_tool parameters.required must be an array of strings".into(),
                );
            };
            if !property_keys.iter().any(|k| k == key) {
                return Err(format!(
                    "host.register_tool parameters.required names undeclared property {key:?}"
                ));
            }
        }
    }
    Ok(Value::Object(obj))
}

/// 脚本给的卡片字段 → [`CardSpec`]。`base` 是更新时的旧值：没给的字段留着。
///
/// [`CardSpec`]: dock_spine::host::turn_cards::CardSpec
fn card_spec(
    spec: &JsonMap<String, Value>,
    base: Option<&dock_spine::host::turn_cards::CardSpec>,
) -> Result<dock_spine::host::turn_cards::CardSpec, String> {
    let mut out = base.cloned().unwrap_or_default();
    if let Some(title) = trimmed(spec, "title") {
        out.title = title;
    }
    if out.title.trim().is_empty() {
        return Err("host.card needs a title".into());
    }
    if let Some(text) = trimmed(spec, "text") {
        out.text = text;
    }
    if let Some(tone) = trimmed(spec, "tone") {
        out.tone = tone;
    }
    // 更新时写 `view: ()` = 去掉原来那块（审完了，「审查中」的进度条不该还挂着）。
    match spec.get("view") {
        None => {}
        Some(Value::Null) => out.view = None,
        Some(view) => out.view = Some(ViewNode::parse(view)),
    }
    if let Some(actions) = spec.get("actions") {
        let arr = actions
            .as_array()
            .ok_or("card actions must be an array of #{ id, label }")?;
        out.actions = arr
            .iter()
            .filter_map(|a| {
                let m = a.as_object()?;
                let id = trimmed(m, "id")?;
                let label = trimmed(m, "label").unwrap_or_else(|| id.clone());
                Some((id, label))
            })
            .collect();
    }
    Ok(out)
}

/// `register_slot` 的 `actions: [#{ id, label }]`。`label` 省略就用 `id`。
fn slot_actions(spec: &JsonMap<String, Value>) -> Result<Vec<SlotAction>, String> {
    let Some(raw) = spec.get("actions") else {
        return Ok(Vec::new());
    };
    let list = raw
        .as_array()
        .ok_or("register_slot actions must be an array")?;
    list.iter()
        .map(|item| {
            let map = item
                .as_object()
                .ok_or("each slot action must be #{ id, label }")?;
            let id = trimmed(map, "id").ok_or("slot action needs id")?;
            let label = trimmed(map, "label").unwrap_or_else(|| id.clone());
            Ok(SlotAction { id, label })
        })
        .collect()
}

/// 占着一个定时器名额。`after` 触发完、任务被取消就还回去：插件会在运行中不断 `after(1, …)`
/// 把慢活挪到后台，只借不还的话第 17 次就再也起不了。
pub(crate) struct TimerSlot(Arc<AtomicUsize>);

impl TimerSlot {
    /// 同时最多占几个。
    pub(crate) const MAX: usize = 16;

    fn take(timers: &Arc<AtomicUsize>) -> Option<Self> {
        let before = timers.fetch_add(1, Ordering::Relaxed);
        let slot = Self(timers.clone());
        (before < Self::MAX).then_some(slot)
    }
}

impl Drop for TimerSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// 脚本登记的面板。
struct ScriptSlot {
    title: String,
    hud: bool,
    actions: Vec<SlotAction>,
    /// `view()` → 视图树（map）。没有就只画 `render()` 的文本。
    view: Option<Callback>,
    /// web 界面的 HTML 文件（已确认在插件目录里）。
    web: Option<PathBuf>,
    last_page: LastPage,
    render: Callback,
    on_key: Option<Callback>,
}

impl ScriptSlot {
    /// 面板不属于哪个会话：画它、点它时算在最近打过交道的那个头上。
    fn call(&self, f: &Callback, arg: Value) -> Result<Value, CallbackError> {
        let _page = Within::enter(&IDLE_PAGE, self.last_page.get());
        f.call(arg)
    }
}

impl SlotHandler for ScriptSlot {
    fn title(&self) -> String {
        self.title.clone()
    }

    fn actions(&self) -> Vec<SlotAction> {
        self.actions.clone()
    }

    fn view(&self) -> Option<ViewNode> {
        let view = self.view.as_ref()?;
        match self.call(view, Value::Null) {
            // 返回 `()` = 这次不给视图，回退到 `render()`：插件可以按条件给。
            Ok(Value::Null) => None,
            Ok(tree) => Some(ViewNode::parse(&tree)),
            Err(e) => Some(view_error(&e.message)),
        }
    }

    fn hud(&self) -> bool {
        self.hud
    }

    fn has_web(&self) -> bool {
        self.web.is_some()
    }

    fn web(&self) -> Result<String, String> {
        let path = self.web.as_ref().ok_or("这个面板没有 web 界面")?;
        let meta = std::fs::metadata(path).map_err(|e| format!("读 web 文件：{e}"))?;
        if meta.len() > MAX_WEB_HTML {
            return Err(format!("web 文件超过 {} MiB", MAX_WEB_HTML / 1024 / 1024));
        }
        std::fs::read_to_string(path).map_err(|e| format!("读 web 文件：{e}"))
    }

    fn render(&self) -> String {
        match self.call(&self.render, Value::Null) {
            Ok(text) => display(&text),
            Err(e) => format!("（正文出错：{e}）"),
        }
    }

    fn on_key(&self, key: &str) -> SlotKeyResult {
        let Some(on_key) = &self.on_key else {
            if key == "esc" {
                return SlotKeyResult::Close;
            }
            return SlotKeyResult::Keep;
        };
        let _clicked = Within::enter(&CLICKED, Some(()));
        match self.call(on_key, Value::String(key.to_string())) {
            Ok(out) if display(&out).trim() == "close" => SlotKeyResult::Close,
            _ if key == "esc" => SlotKeyResult::Close,
            _ => SlotKeyResult::Keep,
        }
    }
}

/// App 在终端里显示的那段文字。
enum AppText {
    Default,
    Fixed(String),
    /// 现算的。
    Live(Callback),
}

/// 脚本登记的网页界面（`docs/DOCK-APP.md`）。
struct ScriptApp {
    title: String,
    text: AppText,
    entry: String,
    dir: AppDir,
    api: Vec<(String, Callback)>,
    faults: Faults,
    /// 网页调了什么、成没成记在这里的日志里：模型看不到画面，靠它确认页面取到数据了。
    surface: super::registry::SurfaceCell,
    last_page: LastPage,
}

impl AppHandler for ScriptApp {
    fn entry(&self) -> String {
        self.entry.clone()
    }

    fn dir(&self) -> &AppDir {
        &self.dir
    }

    fn functions(&self) -> Vec<String> {
        self.api.iter().map(|(name, _)| name.clone()).collect()
    }

    fn call(&self, name: &str, args: Value, clicked: bool) -> Result<Value, AppCallError> {
        let Some((_, f)) = self.api.iter().find(|(n, _)| n == name) else {
            return Err(AppCallError::new(
                "no_function",
                format!("插件没有登记函数 {name}"),
            ));
        };
        self.last_page.remember();
        let _clicked = Within::enter(&CLICKED, clicked.then_some(()));
        let run = || {
            if f.params == 0 {
                return f.call_with(None);
            }
            // 网页没传就给空 map：函数里 `args.env` 是 `()`，不用先判断。
            let args = match args {
                Value::Null => Value::Object(JsonMap::new()),
                args => args,
            };
            f.call_with(Some(args))
        };
        // 独立窗里没有会话：按插件最近打过交道的那一页算，要确认的事才有人看得见。
        let last = self.last_page.get();
        let result = match (exec_ctx(), last) {
            (None, Some(page)) => with_exec_ctx(&page, run),
            _ => run(),
        };
        let result = result.map_err(|e| {
            // 插件自己 `throw` 的（业务上没成）：原话给网页，不算插件坏了。
            if let Some(thrown) = e.thrown {
                AppCallError::new("app_error", thrown)
            } else if e.too_large {
                AppCallError::new("too_large", TOO_LARGE)
            } else {
                self.faults.record(&format!("网页调 {name}"), &e.message);
                AppCallError::new("app_error", e.message)
            }
        });
        let line = match &result {
            Ok(_) => format!("网页调 {name}：好了"),
            Err(e) => format!("网页调 {name}：没成，{}", e.message),
        };
        self.surface.lock().unwrap().logged_once(&line);
        result
    }
}

/// App 挂着的那个插槽：终端只看得到一段文字。
struct AppSlot(Arc<ScriptApp>);

impl SlotHandler for AppSlot {
    fn title(&self) -> String {
        self.0.title.clone()
    }

    fn hud(&self) -> bool {
        false
    }

    fn render(&self) -> String {
        let app = &self.0;
        match &app.text {
            AppText::Default => format!(
                "「{}」是网页界面：在桌面端右侧的「插件」里打开。",
                app.title
            ),
            AppText::Fixed(text) => text.clone(),
            AppText::Live(f) => f
                .call(Value::Null)
                .map(|v| display(&v))
                .unwrap_or_else(|e| format!("（正文出错：{e}）")),
        }
    }

    fn on_key(&self, key: &str) -> SlotKeyResult {
        if key == "esc" {
            SlotKeyResult::Close
        } else {
            SlotKeyResult::Keep
        }
    }

    fn app(&self) -> Option<Arc<dyn AppHandler>> {
        Some(self.0.clone())
    }
}
