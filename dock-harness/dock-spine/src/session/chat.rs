//! 日常聊天页（不绑项目的会话）的背景：`host.view("chat")`。
//!
//! 告诉模型这里没有项目，并列出 `project_task` 能派到的项目。怎么派、别跨目录去改，这些不变的
//! 在 `master` 预设的人设里（不说的话它会拿 bash 直接跨目录去改别的项目，实测）。
//! 怎么进对话是 `harness` 插件的 `chat` 部分的策略（前导 14、`once`：这段会话里发过就不再发）。
//! `project_task` 本身在 `dock-orchestrator`（跨会话的能力归 Orchestration），这里只认名字。

use std::path::{Path, PathBuf};

use cordis::Context;

use crate::agent::presets::MASTER_PRESET_ID;
use crate::names::{SESSIONS, TOOLS};
use crate::session::log::Sessions;
use crate::session::projects::{is_chat_dir, known_projects, list_projects};
use crate::tools::registry::Tools;

/// 跨项目派活的那颗工具的名字（工具由 `dock-orchestrator` 登记）。
pub const PROJECT_TASK: &str = "project_task";

/// 预设和会话目录的绑定：Master 是不绑项目的全局会话（日常聊天 + 总控合一）。
/// - 日常聊天的目录：只用 Master，没指定也是它；指定了别的 → 报错。
/// - 项目目录：不能用 Master → 报错；其余照指定（`None` = 继承来的那个）。
///
/// 只管**新开**和**主动切换**；恢复旧会话照它记下的预设（旧聊天会话不动）。
pub fn bound_preset(home: &Path, requested: Option<&str>) -> Result<Option<String>, String> {
    if is_chat_dir(home) {
        return match requested {
            None | Some(MASTER_PRESET_ID) => Ok(Some(MASTER_PRESET_ID.to_string())),
            Some(other) => Err(format!(
                "不绑项目的会话只用 Master，不能换成 {other}；要用 {other} 就在某个项目里开会话"
            )),
        };
    }
    match requested {
        Some(MASTER_PRESET_ID) => {
            Err("Master 只用在不绑项目的会话（日常聊天）里；项目里的会话换别的预设".to_string())
        }
        other => Ok(other.map(str::to_string)),
    }
}

/// 日常聊天背景提醒的开头；历史里有它就不再发。
const CHAT_MARKER: &str = "<system-reminder>\n这是日常聊天";

/// 日常聊天这一页的背景说明。不是主会话、不是日常聊天、叫不到 `project_task` 都是 `None`。
fn chat_body(exec: &Context) -> Option<String> {
    let sessions = exec.get::<Sessions>(SESSIONS)?;
    if !sessions.is_main() {
        return None;
    }
    let home = crate::session::cwd::session_home(exec);
    if !is_chat_dir(&home) {
        return None;
    }
    if !exec
        .get::<Tools>(TOOLS)
        .is_some_and(|t| t.reachable_on(exec, PROJECT_TASK))
    {
        return None;
    }
    Some(render_chat_reminder(&known_projects(exec)))
}

/// `host.view("chat")`：`chat` = 这一页是不是日常聊天；`body` = 背景提醒（`null` =
/// 不适用）；`marker` = 认副本用的开头；`projects` = 认识的项目。
pub(crate) fn view(exec: &Context) -> Option<serde_json::Value> {
    let home = crate::session::cwd::session_home(exec);
    let chat = is_chat_dir(&home);
    // 每一步、每一页都会走到：不是日常聊天页就不去翻项目名册、不拼正文。
    let (body, projects) = if chat {
        let projects: Vec<String> = known_projects(exec)
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        (chat_body(exec), projects)
    } else {
        (None, Vec::new())
    };
    Some(serde_json::json!({
        "marker": CHAT_MARKER,
        "chat": chat,
        "home": home.display().to_string(),
        "body": body,
        "projects": projects,
    }))
}

/// 只放会变的：认识哪些项目。要动手就派过去、别跨目录改，这些不变的在 `master` 预设的人设里
/// （这种页只用 Master，见 [`bound_preset`]）；目录在环境信息里。
fn render_chat_reminder(known: &[PathBuf]) -> String {
    format!(
        "{CHAT_MARKER}：没有绑定项目，要动手用 project_task 派过去。\n{}\n</system-reminder>",
        list_projects(known)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Master 和目录绑死：聊天目录只用 Master（没指定也是它），项目目录不能用 Master。
    #[test]
    fn master_is_bound_to_sessions_without_a_project() {
        let chat = dock_base::config::dock_home().join("chats").join("x");
        assert_eq!(
            bound_preset(&chat, None).unwrap().as_deref(),
            Some(MASTER_PRESET_ID)
        );
        assert_eq!(
            bound_preset(&chat, Some(MASTER_PRESET_ID))
                .unwrap()
                .as_deref(),
            Some(MASTER_PRESET_ID)
        );
        assert!(bound_preset(&chat, Some("code"))
            .unwrap_err()
            .contains("只用 Master"));
        let project = Path::new("/work/dock");
        assert!(bound_preset(project, Some(MASTER_PRESET_ID))
            .unwrap_err()
            .contains("不绑项目"));
        assert_eq!(
            bound_preset(project, Some("code")).unwrap().as_deref(),
            Some("code")
        );
        assert_eq!(bound_preset(project, None).unwrap(), None);
    }

    /// 日常聊天的提醒点名 project_task、列出认识的项目；以标记开头，发过一次就认得出来。
    #[test]
    fn the_chat_reminder_names_the_tool_and_the_projects() {
        let text = render_chat_reminder(&[PathBuf::from("/work/dock")]);
        assert!(text.starts_with(CHAT_MARKER), "{text}");
        assert!(text.contains("project_task"), "{text}");
        assert!(text.contains("dock（/work/dock）"), "{text}");
        assert!(text.ends_with("</system-reminder>"), "{text}");
        let none = render_chat_reminder(&[]);
        assert!(none.contains("还没有用 Dock 打开过任何项目"), "{none}");
    }

    /// 提醒里不再重复的那几条规矩，`master` 的人设真的都有。
    #[test]
    fn the_master_persona_carries_the_rules_the_reminder_leaves_out() {
        let dir = tempfile::tempdir().unwrap();
        let persona = crate::agent::presets::AgentPresets::load(dir.path().to_path_buf())
            .get(MASTER_PRESET_ID)
            .unwrap()
            .persona;
        for rule in [
            "这段会话自己的空目录",
            "不要跨目录直接去改别的项目",
            "用 project_task 派到那个项目的会话里做",
            "先 project_task list 看看",
            "结果会自动送回这里",
        ] {
            assert!(persona.contains(rule), "{rule}：{persona}");
        }
    }
}
