//! 脚本里的 Dock App（`docs/DOCK-APP.md`）：`host.register_app` / `app_emit` / `open_app`。

use std::sync::Arc;

use rhai::{Dynamic, Engine, EvalAltResult, FnPtr, ImmutableString, Map, AST};
use serde_json::Value;

use super::{
    call_fnptr, dynamic_to_display, dynamic_to_json, err, eval_err, json_to_dynamic,
    main_exec_page, map_str, run_closure, Faults, Host, LastPage, Within, CLICKED,
};
use crate::host::apps::{AppCallError, AppDir, AppHandler, MAX_EVENT_BYTES, TOO_LARGE};
use crate::host::tui_slots::{SlotHandler, SlotKeyResult, TuiSlots};
use crate::names::TUI_SLOTS;
use crate::tools::registry::{exec_ctx, with_exec_ctx};

type Res<T> = Result<T, Box<EvalAltResult>>;

const KEYS: &[&str] = &["title", "page", "text", "api"];
const DEFAULT_PAGE: &str = "app/index.html";

impl Host {
    /// `host.register_app(#{ title?, page?, text?, api? })`：这颗插件的网页界面，一颗插件一个。
    /// 挂在以插件 id 命名的插槽上，入口、标题、状态项跳转都沿用插槽那一套。
    pub(super) fn register_app(&mut self, spec: Map) -> Res<()> {
        if let Some(key) = spec.keys().find(|k| !KEYS.contains(&k.as_str())) {
            return err(format!(
                "register_app 不认得 {key}（认得的：{}）",
                KEYS.join("、")
            ));
        }
        let slots = self.app_slots()?;
        let id = self.inner.plugin_id.clone();
        let plugin_dir = self.inner.plugin_dir.as_ref().ok_or_else(|| {
            eval_err("网页界面只能用在磁盘插件里（网页放在 .dock/plugins/<id>/app/）".into())
        })?;
        let page = map_str(&spec, "page").unwrap_or_else(|| DEFAULT_PAGE.into());
        let (dir, entry) = AppDir::of_page(plugin_dir, &page).map_err(eval_err)?;
        // 文件太多、太大在装的时候就说，别等用户打开才报。
        dir.files().map_err(eval_err)?;
        let api = match spec.get("api") {
            None => Vec::new(),
            Some(raw) => functions(&self.inner.ast, raw)?,
        };
        let names: Vec<String> = api.iter().map(|(name, ..)| name.clone()).collect();
        let app = RhaiApp {
            title: map_str(&spec, "title").unwrap_or_else(|| id.clone()),
            text: spec.get("text").cloned(),
            entry,
            dir,
            api,
            engine: self.inner.engine.clone(),
            ast: self.inner.ast.clone(),
            faults: self.inner.faults.clone(),
            surface: self.inner.surface.clone(),
            last_page: self.inner.last_page.clone(),
        };
        let d = slots
            .register(id, Arc::new(AppSlot(Arc::new(app))))
            .map_err(|e| eval_err(e.to_string()))?;
        self.own(d)?;
        self.note(|s| s.app = Some(names));
        Ok(())
    }

    /// `host.app_emit(name, data)`：推一条给开着的网页。
    pub(super) fn app_emit(&mut self, name: ImmutableString, data: Dynamic) -> Res<()> {
        let slots = self.app_slots()?;
        let id = &self.inner.plugin_id;
        if slots.app(id).is_none() {
            return err("先 host.register_app，再往网页推");
        }
        let data = dynamic_to_json(&data).map_err(eval_err)?;
        if data.to_string().len() > MAX_EVENT_BYTES {
            return err(format!(
                "推给网页的一条最多 {} KB：推个信号，让网页自己 dock.app.call 来取",
                MAX_EVENT_BYTES / 1024
            ));
        }
        slots.emit_app(id, name.as_str(), data);
        Ok(())
    }

    /// 只推个信号，不带数据。
    pub(super) fn app_signal(&mut self, name: ImmutableString) -> Res<()> {
        self.app_emit(name, Dynamic::UNIT)
    }

    /// `host.open_app()`：请桌面端打开它，在正看着这个会话的窗口里。
    pub(super) fn open_app(&mut self) -> Res<()> {
        let slots = self.app_slots()?;
        let id = &self.inner.plugin_id;
        if slots.app(id).is_none() {
            return err("先 host.register_app，再打开");
        }
        let page = main_exec_page().or_else(|| self.page_behind());
        slots.open_app(id, page);
        Ok(())
    }

    fn app_slots(&self) -> Res<Arc<TuiSlots>> {
        self.inner
            .ctx
            .get::<TuiSlots>(TUI_SLOTS)
            .ok_or_else(|| eval_err("tui.slots is not mounted; inject [\"tui.slots\"]".into()))
    }
}

/// 一个能调的函数：名字、闭包、闭包收不收参数。
type Function = (String, FnPtr, bool);

fn functions(ast: &AST, raw: &Dynamic) -> Res<Vec<Function>> {
    let Some(map) = raw.read_lock::<Map>() else {
        return err("api 要写成 #{ 函数名: |args| … }");
    };
    map.iter()
        .map(|(name, value)| {
            let Some(f) = value.clone().try_cast::<FnPtr>() else {
                return err(format!("api.{name} 要是一个函数：|args| …"));
            };
            match declared_params(ast, &f) {
                0 => Ok((name.to_string(), f, false)),
                1 => Ok((name.to_string(), f, true)),
                n => err(format!(
                    "api.{name} 收 {n} 个参数：网页只传一个，写成 |args| 再从里面取"
                )),
            }
        })
        .collect()
}

/// 闭包自己声明了几个参数（不算捕获进来的变量）。
fn declared_params(ast: &AST, f: &FnPtr) -> usize {
    ast.iter_functions()
        .find(|def| def.name == f.fn_name())
        .map_or(1, |def| def.params.len().saturating_sub(f.curry().len()))
}

struct RhaiApp {
    title: String,
    /// 终端里显示的：一段文字，或者现算的函数。
    text: Option<Dynamic>,
    entry: String,
    dir: AppDir,
    api: Vec<Function>,
    engine: Arc<Engine>,
    ast: AST,
    faults: Faults,
    /// 网页调了什么、成没成记在这里的日志里：模型看不到画面，靠它确认页面取到数据了。
    surface: crate::tools::dynamic_runner::registry::SurfaceCell,
    last_page: LastPage,
}

impl AppHandler for RhaiApp {
    fn entry(&self) -> String {
        self.entry.clone()
    }

    fn dir(&self) -> &AppDir {
        &self.dir
    }

    fn functions(&self) -> Vec<String> {
        self.api.iter().map(|(name, ..)| name.clone()).collect()
    }

    fn call(&self, name: &str, args: Value, clicked: bool) -> Result<Value, AppCallError> {
        let Some((_, f, takes_args)) = self.api.iter().find(|(n, ..)| n == name) else {
            return Err(AppCallError::new(
                "no_function",
                format!("插件没有登记函数 {name}"),
            ));
        };
        self.last_page.remember();
        let _clicked = Within::enter(&CLICKED, clicked.then_some(()));
        let run = || -> Result<Dynamic, Box<EvalAltResult>> {
            if !*takes_args {
                return run_closure(&self.engine, &self.ast, f, ());
            }
            // 网页没传就给空 map：函数里 `args.env` 是 `()`，不用先判断。
            let args = match args {
                Value::Null => Dynamic::from_map(Map::new()),
                args => json_to_dynamic(&args),
            };
            run_closure(&self.engine, &self.ast, f, (args,))
        };
        // 独立窗里没有会话：按插件最近打过交道的那一页算，要确认的事才有人看得见。
        let last = self.last_page.get();
        let result = match (exec_ctx(), last) {
            (None, Some(page)) => with_exec_ctx(&page, run),
            _ => run(),
        };
        let result = match result {
            Ok(value) => dynamic_to_json(&value).map_err(|e| {
                AppCallError::new("app_error", format!("{name} 返回的不能变成 JSON：{e}"))
            }),
            // 插件自己 `throw` 的（业务上没成）：原话给网页，不算插件坏了。
            Err(e) => Err(match e.unwrap_inner() {
                EvalAltResult::ErrorRuntime(value, _) => {
                    AppCallError::new("app_error", dynamic_to_display(value.clone()))
                }
                EvalAltResult::ErrorDataTooLarge(..) => AppCallError::new("too_large", TOO_LARGE),
                _ => {
                    self.faults
                        .record(&format!("网页调 {name}"), &e.to_string());
                    AppCallError::new("app_error", e.to_string())
                }
            }),
        };
        let line = match &result {
            Ok(_) => format!("网页调 {name}：好了"),
            Err(e) => format!("网页调 {name}：没成，{}", e.message),
        };
        self.surface.lock().unwrap().logged_once(&line);
        result
    }
}

/// App 挂着的那个插槽：终端只看得到一段文字。
struct AppSlot(Arc<RhaiApp>);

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
            None => format!(
                "「{}」是网页界面：在桌面端右侧的「插件」里打开。",
                app.title
            ),
            Some(text) => match text.clone().try_cast::<FnPtr>() {
                Some(f) => call_fnptr(&app.engine, &app.ast, &f, Dynamic::UNIT)
                    .unwrap_or_else(|e| format!("（正文出错：{e}）")),
                None => dynamic_to_display(text.clone()),
            },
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
