use std::os::windows::process::CommandExt;
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x08000000;
pub const TASK_NAME: &str = "RAMR_Background_Guard";

/// Register RAMR in Windows Task Scheduler with `/RL HIGHEST` (Run with highest privileges)
/// and `/SC ONLOGON` so it starts silently on Windows boot even with UAC `requireAdministrator`.
pub fn register_task_scheduler_autostart() -> bool {
    let current_exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(_) => return false,
    };
    let exe_path = current_exe.to_string_lossy();

    // Create action command: "<exe_path>" --autostart
    let action_arg = format!("\"{}\" --autostart", exe_path);

    // schtasks /Create /TN "RAMR_Background_Guard" /TR "<action_arg>" /SC ONLOGON /RL HIGHEST /F
    let status = Command::new("schtasks")
        .args([
            "/Create",
            "/TN",
            TASK_NAME,
            "/TR",
            &action_arg,
            "/SC",
            "ONLOGON",
            "/RL",
            "HIGHEST",
            "/F",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    match status {
        Ok(s) => s.success(),
        Err(_) => false,
    }
}

/// Unregister RAMR from Windows Task Scheduler
pub fn unregister_task_scheduler_autostart() -> bool {
    let status = Command::new("schtasks")
        .args(["/Delete", "/TN", TASK_NAME, "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    match status {
        Ok(s) => s.success(),
        Err(_) => false,
    }
}

/// Query if the Task Scheduler entry exists
pub fn is_task_scheduler_registered() -> bool {
    let status = Command::new("schtasks")
        .args(["/Query", "/TN", TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    match status {
        Ok(s) => s.success(),
        Err(_) => false,
    }
}
