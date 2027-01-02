//! Standalone TUI app: fake spine + session actor. No grok-build.

mod auto_update;
mod check_cli;
mod cron_driver;
mod error;
mod names;
mod schedule_cli;
mod session;
mod setup;
mod tab;

pub use auto_update::{
    auto_update, auto_update_with, read_state as read_update_state, run_once as run_update_once,
    update_plan, UpdateNotice, UpdatePlan, UpdateState, CHECK_EVERY, UPDATE_STATE_FILE,
    UPDATE_STATUS_ID,
};
pub use check_cli::{parse_check_args, run_check, CheckCmd, CHECK_USAGE};
pub use cron_driver::{cron_driver, cron_driver_closing_after, CLOSE_IDLE_AFTER};
pub use error::{Error, Result};
pub use names::SESSION;
pub use schedule_cli::{parse_schedule_args, run_schedule_cmd, ScheduleCmd, SCHEDULE_USAGE};
pub use session::{session_actor, SessionHandle};
pub use tab::{tab_mount, tab_mount_headless};

pub use setup::{
    print_doctor_report, print_init_report, run_doctor, run_init, run_uninstall, run_upgrade,
    DoctorReport, InitOutcome, UninstallArgs, UpgradeArgs, UpgradeMode,
};
