// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "windows")]
fn kill_previous_ramr_instances() {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};

    let current_pid = std::process::id();
    let mut killed_any = false;

    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot != INVALID_HANDLE_VALUE {
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

            if Process32FirstW(snapshot, &mut entry) != 0 {
                loop {
                    let pid = entry.th32ProcessID;
                    if pid != 0 && pid != current_pid {
                        let end = entry
                            .szExeFile
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(entry.szExeFile.len());
                        let exe_lower = String::from_utf16_lossy(&entry.szExeFile[..end]).to_lowercase();
                        if exe_lower == "ramr.exe"
                            || exe_lower == "holder-ram-guard.exe"
                            || exe_lower.contains("ramr")
                        {
                            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
                            if !handle.is_null() {
                                if TerminateProcess(handle, 0) != 0 {
                                    killed_any = true;
                                }
                                CloseHandle(handle);
                            }
                        }
                    }
                    if Process32NextW(snapshot, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snapshot);
        }
    }

    if killed_any {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

fn main() {
    #[cfg(target_os = "windows")]
    kill_previous_ramr_instances();

    holder_ram_guard_lib::run();
}
