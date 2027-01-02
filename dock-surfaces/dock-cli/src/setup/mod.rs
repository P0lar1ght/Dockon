//! `dock init` / `doctor` / `upgrade` / `uninstall`：装机初始化、健康检查、原子升级与卸载。
//!
//! 这些子命令在起插件树之前就退出，不依赖 TUI / gateway。

mod busy;
mod doctor;
mod init;
mod progress;
mod signature;
mod uninstall;
pub(crate) mod upgrade;

pub use doctor::{print_doctor_report, run_doctor, DoctorReport};
pub use init::{print_init_report, run_init, InitOutcome};
pub use uninstall::{run_uninstall, UninstallArgs};
pub use upgrade::{run_upgrade, UpgradeArgs, UpgradeMode};
