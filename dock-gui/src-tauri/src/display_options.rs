//! 系统「降低透明度」「增强对比度」（系统设置 › 辅助功能 › 显示），告诉网页照着变。
//!
//! 网页自己读不到：WKWebView 里 `prefers-reduced-transparency` 的两个值都不匹配（macOS 27 实测）。
//! 网页启动时用 `display_options` 取一次，之后系统改了就发一条 `dock://display-options`。

use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayOptions {
    reduce_transparency: bool,
    increase_contrast: bool,
}

/// 现在的设置。非 macOS 一律是没开。
#[tauri::command]
pub fn display_options() -> DisplayOptions {
    #[cfg(target_os = "macos")]
    return mac::read();
    #[cfg(not(target_os = "macos"))]
    DisplayOptions::default()
}

#[cfg(target_os = "macos")]
pub use mac::watch;

#[cfg(target_os = "macos")]
mod mac {
    use super::DisplayOptions;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject};
    use objc2::{class, define_class, msg_send, sel, AllocAnyThread, DefinedClass};
    use objc2_foundation::NSString;
    use tauri::{AppHandle, Emitter};

    const CHANGED: &str = "NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification";

    pub fn read() -> DisplayOptions {
        unsafe {
            let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            DisplayOptions {
                reduce_transparency: msg_send![
                    workspace,
                    accessibilityDisplayShouldReduceTransparency
                ],
                increase_contrast: msg_send![workspace, accessibilityDisplayShouldIncreaseContrast],
            }
        }
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "DockDisplayOptionsObserver"]
        #[ivars = AppHandle]
        struct Observer;

        impl Observer {
            #[unsafe(method(displayOptionsChanged:))]
            fn display_options_changed(&self, _note: *mut AnyObject) {
                let _ = self.ivars().emit("dock://display-options", read());
            }
        }
    );

    /// 系统改了设置就告诉所有窗口。App 开着期间一直听着，不注销。
    pub fn watch(app: &AppHandle) {
        let observer = Observer::alloc().set_ivars(app.clone());
        let observer: Retained<Observer> = unsafe { msg_send![super(observer), init] };
        let name = NSString::from_str(CHANGED);
        unsafe {
            let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            let center: *mut AnyObject = msg_send![workspace, notificationCenter];
            let _: () = msg_send![
                center,
                addObserver: &*observer,
                selector: sel!(displayOptionsChanged:),
                name: &*name,
                object: std::ptr::null::<AnyObject>()
            ];
        }
        // 通知中心不留引用：这一份跟进程同寿命。
        std::mem::forget(observer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 字段名是和网页的约定（src/dock/prefs.ts 的 DisplayOptions）。
    #[test]
    fn serializes_for_the_page() {
        let on = DisplayOptions {
            reduce_transparency: true,
            increase_contrast: false,
        };
        assert_eq!(
            serde_json::to_value(on).unwrap(),
            serde_json::json!({ "reduceTransparency": true, "increaseContrast": false })
        );
    }

    /// 读到的和系统设置一致（没设过 = 没开）。
    #[cfg(target_os = "macos")]
    #[test]
    fn reads_the_same_settings_as_defaults() {
        let defaults = |key: &str| {
            let out = std::process::Command::new("defaults")
                .args(["read", "com.apple.universalaccess", key])
                .output()
                .unwrap();
            out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "1"
        };
        assert_eq!(
            display_options().reduce_transparency,
            defaults("reduceTransparency")
        );
        assert_eq!(
            display_options().increase_contrast,
            defaults("increaseContrast")
        );
    }
}
