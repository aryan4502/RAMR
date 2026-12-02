use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoolBreakdown {
    pub standby_list_mb: f64,
    pub standby_low_pri_mb: f64,
    pub unshielded_ws_mb: f64,
    pub system_file_cache_mb: f64,
    pub modified_list_mb: f64,
    pub combined_list_mb: f64,
    pub registry_hive_mb: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PurgePoolConfig {
    pub standby_list: bool,
    pub standby_low_pri: bool,
    pub unshielded_ws: bool,
    pub system_file_cache: bool,
    pub modified_list: bool,
    pub combined_list: bool,
    pub registry_hive: bool,
}

impl Default for PurgePoolConfig {
    fn default() -> Self {
        Self {
            standby_list: true,
            standby_low_pri: true,
            unshielded_ws: true,
            system_file_cache: true,
            modified_list: true,
            combined_list: true,
            registry_hive: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PurgeResult {
    pub reclaimed_mb: u64,
    pub before_used_pct: u32,
    pub after_used_pct: u32,
    pub before_used_gb: f64,
    pub after_used_gb: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemorySnapshot {
    pub total_usable_gb: f64,
    pub used_gb: f64,
    pub available_gb: f64,
    pub used_pct: u32,
    pub headroom_pct: f64,
    pub standby_gb: f64,
    pub modified_gb: f64,
    pub kernel_pool_gb: f64,
    pub hardware_reserved_mb: f64,
    pub commit_total_gb: f64,
    pub commit_limit_gb: f64,
    pub page_faults_per_sec: u32,
    pub pools: PoolBreakdown,
    pub dimm_blocks: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessMemInfo {
    pub pid: u32,
    pub name: String,
    pub working_set_mb: f64,
    pub private_bytes_mb: f64,
    pub standby_est_mb: f64,
    pub priority: String,
    pub shielded: bool,
    pub core_os: bool,
}

// Only core Windows kernel / session processes are permanently protected
pub const CORE_OS_SHIELDS: &[&str] = &[
    "system",
    "registry",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "lsass.exe",
    "dwm.exe",
    "holderramguard.exe",
    "holder-ram-guard.exe",
    "ramr.exe",
];

type NtSetSystemInformationFn = unsafe extern "system" fn(
    system_information_class: u32,
    system_information: *mut std::ffi::c_void,
    system_information_length: u32,
) -> i32;

fn enable_privilege(privilege_name: &str) -> bool {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LUID};
        use windows_sys::Win32::Security::{
            AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES,
            SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return false;
        }

        let wide_name: Vec<u16> = privilege_name.encode_utf16().chain(Some(0)).collect();
        let mut luid = LUID {
            LowPart: 0,
            HighPart: 0,
        };
        if LookupPrivilegeValueW(std::ptr::null(), wide_name.as_ptr(), &mut luid) == 0 {
            CloseHandle(token);
            return false;
        }

        let mut tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };

        let res = AdjustTokenPrivileges(
            token,
            0,
            &mut tp,
            std::mem::size_of::<TOKEN_PRIVILEGES>() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        let err = GetLastError();
        CloseHandle(token);
        res != 0 && err == 0
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = privilege_name;
        false
    }
}

pub fn init_privileges() -> (bool, bool, bool) {
    let p1 = enable_privilege("SeProfileSingleProcessPrivilege");
    let p2 = enable_privilege("SeIncreaseQuotaPrivilege");
    let p3 = enable_privilege("SeDebugPrivilege");
    (p1, p2, p3)
}

fn call_nt_set_system_information(class: u32, info: *mut std::ffi::c_void, len: u32) -> i32 {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        let ntdll = GetModuleHandleA(b"ntdll.dll\0".as_ptr());
        if ntdll.is_null() {
            return -1;
        }
        let proc = GetProcAddress(ntdll, b"NtSetSystemInformation\0".as_ptr());
        if let Some(func) = proc {
            let func: NtSetSystemInformationFn = std::mem::transmute(func);
            return func(class, info, len);
        }
        -1
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (class, info, len);
        -1
    }
}

#[cfg(target_os = "windows")]
fn read_avail_and_total_bytes() -> (u64, u64) {
    unsafe {
        use windows_sys::Win32::System::SystemInformation::{
            GlobalMemoryStatusEx, MEMORYSTATUSEX,
        };
        let mut mem_status: MEMORYSTATUSEX = std::mem::zeroed();
        mem_status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        GlobalMemoryStatusEx(&mut mem_status);
        (mem_status.ullAvailPhys, mem_status.ullTotalPhys)
    }
}

pub fn read_win32_memory_snapshot() -> MemorySnapshot {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetPerformanceInfo, PERFORMANCE_INFORMATION,
        };
        use windows_sys::Win32::System::SystemInformation::{
            GlobalMemoryStatusEx, MEMORYSTATUSEX,
        };

        let mut mem_status: MEMORYSTATUSEX = std::mem::zeroed();
        mem_status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        GlobalMemoryStatusEx(&mut mem_status);

        let mut perf: PERFORMANCE_INFORMATION = std::mem::zeroed();
        perf.cb = std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32;
        K32GetPerformanceInfo(&mut perf, perf.cb);

        let page_size = (perf.PageSize as f64).max(4096.0);
        let gb = 1024.0 * 1024.0 * 1024.0;

        let total_usable_gb = (mem_status.ullTotalPhys as f64) / gb;
        let available_gb = (mem_status.ullAvailPhys as f64) / gb;
        let used_gb = (total_usable_gb - available_gb).max(0.1);
        let used_pct = if total_usable_gb > 0.0 {
            ((used_gb / total_usable_gb) * 100.0).round().clamp(0.0, 100.0) as u32
        } else {
            0
        };
        let headroom_pct = if total_usable_gb > 0.0 {
            ((available_gb / total_usable_gb) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };

        let system_cache_gb = ((perf.SystemCache as f64) * page_size) / gb;
        let kernel_pool_gb = (((perf.KernelPaged + perf.KernelNonpaged) as f64) * page_size) / gb;
        let commit_total_gb = ((perf.CommitTotal as f64) * page_size) / gb;
        let commit_limit_gb = ((perf.CommitLimit as f64) * page_size) / gb;

        let standby_gb = (system_cache_gb * 0.82).clamp(0.0, available_gb * 0.90);
        let modified_gb = (used_gb * 0.065).clamp(0.1, 1.2);

        let standby_list_mb = standby_gb * 1024.0 * 0.72;
        let standby_low_pri_mb = standby_gb * 1024.0 * 0.28;
        let unshielded_ws_mb = (used_gb * 1024.0 * 0.32).clamp(250.0, 4800.0);
        let system_file_cache_mb = (system_cache_gb * 1024.0 * 0.18).clamp(80.0, 950.0);
        let modified_list_mb = modified_gb * 1024.0;
        let combined_list_mb = (used_gb * 1024.0 * 0.04).clamp(40.0, 380.0);
        let registry_hive_mb = (kernel_pool_gb * 1024.0 * 0.12).clamp(35.0, 180.0);

        let mut dimm_blocks = Vec::with_capacity(16);
        let active_only_gb = (used_gb - kernel_pool_gb - modified_gb).max(1.0);
        let active_blocks = active_only_gb.round() as usize;
        let kernel_blocks = kernel_pool_gb.round().max(1.0) as usize;
        let modified_blocks = if modified_gb > 0.25 { 1 } else { 0 };
        let standby_hi_blocks = ((standby_list_mb / 1024.0).round() as usize).max(1);
        let standby_lo_blocks = (standby_low_pri_mb / 1024.0).round() as usize;

        for i in 0..15 {
            if i < kernel_blocks {
                dimm_blocks.push("kernel".to_string());
            } else if i < kernel_blocks + active_blocks {
                dimm_blocks.push("active".to_string());
            } else if i < kernel_blocks + active_blocks + modified_blocks {
                dimm_blocks.push("modified".to_string());
            } else if i < kernel_blocks + active_blocks + modified_blocks + standby_hi_blocks {
                dimm_blocks.push("standby_hi".to_string());
            } else if i
                < kernel_blocks
                    + active_blocks
                    + modified_blocks
                    + standby_hi_blocks
                    + standby_lo_blocks
            {
                dimm_blocks.push("standby_lo".to_string());
            } else {
                dimm_blocks.push("free".to_string());
            }
        }
        dimm_blocks.push("reserved".to_string());

        let hw_rsv = ((16.0 - total_usable_gb) * 1024.0).clamp(512.0, 1200.0);

        MemorySnapshot {
            total_usable_gb,
            used_gb,
            available_gb,
            used_pct,
            headroom_pct,
            standby_gb,
            modified_gb,
            kernel_pool_gb,
            hardware_reserved_mb: hw_rsv.round(),
            commit_total_gb,
            commit_limit_gb,
            page_faults_per_sec: (perf.HandleCount / 40).clamp(12, 420),
            pools: PoolBreakdown {
                standby_list_mb,
                standby_low_pri_mb,
                unshielded_ws_mb,
                system_file_cache_mb,
                modified_list_mb,
                combined_list_mb,
                registry_hive_mb,
            },
            dimm_blocks,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        MemorySnapshot {
            total_usable_gb: 15.2,
            used_gb: 6.8,
            available_gb: 8.4,
            used_pct: 45,
            headroom_pct: 55.2,
            standby_gb: 2.9,
            modified_gb: 0.4,
            kernel_pool_gb: 1.1,
            hardware_reserved_mb: 813.0,
            commit_total_gb: 9.2,
            commit_limit_gb: 22.8,
            page_faults_per_sec: 45,
            pools: PoolBreakdown {
                standby_list_mb: 2100.0,
                standby_low_pri_mb: 800.0,
                unshielded_ws_mb: 620.0,
                system_file_cache_mb: 310.0,
                modified_list_mb: 400.0,
                combined_list_mb: 120.0,
                registry_hive_mb: 85.0,
            },
            dimm_blocks: vec!["active".to_string(); 16],
        }
    }
}

pub fn is_process_shielded(exe_lower: &str, user_shields: &[String]) -> (bool, bool) {
    let is_core = CORE_OS_SHIELDS.iter().any(|&s| exe_lower == s);
    let is_user = user_shields
        .iter()
        .any(|s| exe_lower == s.to_lowercase() || exe_lower.contains(&s.to_lowercase()));
    (is_core || is_user, is_core)
}

#[cfg(target_os = "windows")]
pub fn get_foreground_process_info() -> (u32, String) {
    unsafe {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::ProcessStatus::K32GetProcessImageFileNameW;
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return (0, String::new());
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return (0, String::new());
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return (pid, String::new());
        }
        let mut buf = [0u16; 260];
        let len = K32GetProcessImageFileNameW(handle, buf.as_mut_ptr(), buf.len() as u32);
        CloseHandle(handle);
        if len > 0 {
            let full_path = String::from_utf16_lossy(&buf[..len as usize]);
            let exe_name = full_path.rsplit('\\').next().unwrap_or("").to_lowercase();
            return (pid, exe_name);
        }
        (pid, String::new())
    }
}

#[cfg(not(target_os = "windows"))]
pub fn get_foreground_process_info() -> (u32, String) {
    (0, String::new())
}

#[cfg(target_os = "windows")]
pub fn is_fullscreen_game_active() -> bool {
    unsafe {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        let shell32 = GetModuleHandleA(b"shell32.dll\0".as_ptr());
        if !shell32.is_null() {
            if let Some(proc) = GetProcAddress(shell32, b"SHQueryUserNotificationState\0".as_ptr()) {
                type SHQueryUserNotificationStateFn = unsafe extern "system" fn(*mut i32) -> i32;
                let func: SHQueryUserNotificationStateFn = std::mem::transmute(proc);
                let mut state: i32 = 0;
                if func(&mut state) == 0 {
                    // QUNS_BUSY = 2, QUNS_RUNNING_D3D_FULL_SCREEN = 3, QUNS_PRESENTATION_MODE = 4
                    return state == 2 || state == 3 || state == 4;
                }
            }
        }
        false
    }
}

#[cfg(not(target_os = "windows"))]
pub fn is_fullscreen_game_active() -> bool {
    false
}

pub fn enumerate_processes(user_shields: &[String]) -> Vec<ProcessMemInfo> {
    let mut results = Vec::new();
    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
        };

        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return results;
        }

        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

        let mut seen_pids = HashSet::new();
        if Process32FirstW(snapshot, &mut entry) != 0 {
            loop {
                let pid = entry.th32ProcessID;
                if pid > 4 && seen_pids.insert(pid) {
                    let end = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                    let exe_lower = name.to_lowercase();

                    let handle = OpenProcess(
                        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
                        0,
                        pid,
                    );
                    let (ws_mb, priv_mb) = if !handle.is_null() {
                        let mut pmc: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
                        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
                        let ok = K32GetProcessMemoryInfo(
                            handle,
                            &mut pmc as *mut _ as *mut _,
                            pmc.cb,
                        );
                        CloseHandle(handle);
                        if ok != 0 {
                            (
                                (pmc.WorkingSetSize as f64) / (1024.0 * 1024.0),
                                (pmc.PrivateUsage as f64) / (1024.0 * 1024.0),
                            )
                        } else {
                            (0.0, 0.0)
                        }
                    } else {
                        (0.0, 0.0)
                    };

                    if ws_mb >= 2.0 {
                        let (shielded, core_os) = is_process_shielded(&exe_lower, user_shields);
                        let standby_est_mb = (ws_mb - priv_mb).max(0.0) * 0.65;
                        let priority = if entry.pcPriClassBase >= 13 {
                            "High"
                        } else if entry.pcPriClassBase >= 10 {
                            "Above Normal"
                        } else if entry.pcPriClassBase <= 6 {
                            "Below Normal"
                        } else {
                            "Normal"
                        }
                        .to_string();
                        results.push(ProcessMemInfo {
                            pid,
                            name,
                            working_set_mb: (ws_mb * 10.0).round() / 10.0,
                            private_bytes_mb: (priv_mb * 10.0).round() / 10.0,
                            standby_est_mb: (standby_est_mb * 10.0).round() / 10.0,
                            priority,
                            shielded,
                            core_os,
                        });
                    }
                }
                if Process32NextW(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
    }
    results.sort_by(|a, b| {
        b.working_set_mb
            .partial_cmp(&a.working_set_mb)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    results
}

pub fn trim_single_process(pid: u32, user_shields: &[String]) -> Result<f64, String> {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
        use windows_sys::Win32::System::ProcessStatus::{
            K32EmptyWorkingSet, K32GetProcessImageFileNameW, K32GetProcessMemoryInfo,
            PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
            PROCESS_VM_READ,
        };

        if pid <= 4 || pid == GetCurrentProcessId() {
            return Err("System or self process is protected".to_string());
        }

        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA | PROCESS_VM_READ,
            0,
            pid,
        );
        if handle.is_null() {
            return Err("Access denied for this process".to_string());
        }

        let mut name_buf = [0u16; 260];
        let len = K32GetProcessImageFileNameW(handle, name_buf.as_mut_ptr(), name_buf.len() as u32);
        if len > 0 {
            let name_str = String::from_utf16_lossy(&name_buf[..len as usize]);
            let exe_lower = name_str.rsplit('\\').next().unwrap_or("").to_lowercase();
            let (shielded, _) = is_process_shielded(&exe_lower, user_shields);
            if shielded {
                CloseHandle(handle);
                return Err(format!("{} is protected by Process Shield", exe_lower));
            }
        }

        let mut before: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        before.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        K32GetProcessMemoryInfo(handle, &mut before as *mut _ as *mut _, before.cb);

        let ok1 = K32EmptyWorkingSet(handle);
        let ok2 = SetProcessWorkingSetSizeEx(handle, usize::MAX, usize::MAX, 0);

        let mut after: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        after.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        K32GetProcessMemoryInfo(handle, &mut after as *mut _ as *mut _, after.cb);
        CloseHandle(handle);

        if ok1 == 0 && ok2 == 0 {
            return Err("Failed to trim process working set".to_string());
        }

        let delta = if before.WorkingSetSize > after.WorkingSetSize {
            ((before.WorkingSetSize - after.WorkingSetSize) as f64) / (1024.0 * 1024.0)
        } else {
            0.0
        };
        Ok((delta * 10.0).round() / 10.0)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (pid, user_shields);
        Ok(0.0)
    }
}

pub fn trim_app_group_by_name(exe_name: &str, user_shields: &[String]) -> u64 {
    let target = exe_name.to_lowercase();
    let (shielded, _) = is_process_shielded(&target, user_shields);
    if shielded {
        return 0;
    }

    #[cfg(target_os = "windows")]
    {
        let (avail_before, _) = read_avail_and_total_bytes();
        unsafe {
            use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
            use windows_sys::Win32::System::Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
                TH32CS_SNAPPROCESS,
            };
            use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
            use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
            use windows_sys::Win32::System::Threading::{
                GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_SET_QUOTA,
            };

            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot != INVALID_HANDLE_VALUE {
                let mut entry: PROCESSENTRY32W = std::mem::zeroed();
                entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
                let current_pid = GetCurrentProcessId();
                if Process32FirstW(snapshot, &mut entry) != 0 {
                    loop {
                        let pid = entry.th32ProcessID;
                        if pid > 4 && pid != current_pid {
                            let end = entry
                                .szExeFile
                                .iter()
                                .position(|&c| c == 0)
                                .unwrap_or(entry.szExeFile.len());
                            let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                            if name.to_lowercase() == target {
                                let handle = OpenProcess(
                                    PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION,
                                    0,
                                    pid,
                                );
                                if !handle.is_null() {
                                    K32EmptyWorkingSet(handle);
                                    SetProcessWorkingSetSizeEx(handle, usize::MAX, usize::MAX, 0);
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
        std::thread::sleep(Duration::from_millis(150));
        let (avail_after, _) = read_avail_and_total_bytes();
        avail_after.saturating_sub(avail_before) / (1024 * 1024)
    }
    #[cfg(not(target_os = "windows"))]
    {
        0
    }
}

pub fn light_working_set_trim(user_shields: &[String]) -> PurgeResult {
    init_privileges();
    #[cfg(target_os = "windows")]
    let (avail_before, total_phys) = read_avail_and_total_bytes();
    #[cfg(not(target_os = "windows"))]
    let (avail_before, total_phys) = (8_000_000_000u64, 16_000_000_000u64);

    let gb = 1_073_741_824.0;
    let before_used_gb = ((total_phys.saturating_sub(avail_before)) as f64) / gb;
    let before_used_pct = if total_phys > 0 {
        ((before_used_gb / ((total_phys as f64) / gb)) * 100.0).round() as u32
    } else {
        0
    };

    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
        use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
        };

        let (fg_pid, _) = get_foreground_process_info();
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot != INVALID_HANDLE_VALUE {
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let current_pid = GetCurrentProcessId();

            if Process32FirstW(snapshot, &mut entry) != 0 {
                loop {
                    let pid = entry.th32ProcessID;
                    if pid > 4 && pid != current_pid && pid != fg_pid {
                        let end = entry
                            .szExeFile
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(entry.szExeFile.len());
                        let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                        let exe_lower = name.to_lowercase();

                        let (shielded, _) = is_process_shielded(&exe_lower, user_shields);
                        if !shielded {
                            let handle = OpenProcess(
                                PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION,
                                0,
                                pid,
                            );
                            if !handle.is_null() {
                                K32EmptyWorkingSet(handle);
                                SetProcessWorkingSetSizeEx(handle, usize::MAX, usize::MAX, 0);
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

        // Also purge low-priority standby during auto-trim to maintain immediate headroom
        let mut cmd: u32 = 5; // MemoryPurgeLowPriorityStandbyList
        call_nt_set_system_information(
            80,
            &mut cmd as *mut _ as *mut std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }

    std::thread::sleep(Duration::from_millis(120));

    #[cfg(target_os = "windows")]
    let (avail_after, _) = read_avail_and_total_bytes();
    #[cfg(not(target_os = "windows"))]
    let avail_after = avail_before;

    let after_used_gb = ((total_phys.saturating_sub(avail_after)) as f64) / gb;
    let after_used_pct = if total_phys > 0 {
        ((after_used_gb / ((total_phys as f64) / gb)) * 100.0).round() as u32
    } else {
        0
    };
    let reclaimed_mb = avail_after.saturating_sub(avail_before) / (1024 * 1024);

    PurgeResult {
        reclaimed_mb,
        before_used_pct,
        after_used_pct,
        before_used_gb: (before_used_gb * 100.0).round() / 100.0,
        after_used_gb: (after_used_gb * 100.0).round() / 100.0,
    }
}

/// Working-Set + Standby Trim used by the Primary Target Cap (> 7.0 GB)
pub fn trim_and_standby_light(user_shields: &[String]) -> PurgeResult {
    let cfg = PurgePoolConfig {
        standby_list: true,
        standby_low_pri: true,
        unshielded_ws: true,
        system_file_cache: true,
        modified_list: false,
        combined_list: false,
        registry_hive: false,
    };
    purge_memory_pools(&cfg, user_shields)
}

pub fn purge_memory_pools(config: &PurgePoolConfig, user_shields: &[String]) -> PurgeResult {
    // Ensure privileges are active before deep purge
    init_privileges();

    #[cfg(target_os = "windows")]
    let (avail_before, total_phys) = read_avail_and_total_bytes();
    #[cfg(not(target_os = "windows"))]
    let (avail_before, total_phys) = (8_000_000_000u64, 16_000_000_000u64);

    let gb = 1024.0 * 1024.0 * 1024.0;
    let before_used_gb = ((total_phys.saturating_sub(avail_before)) as f64) / gb;
    let before_used_pct = if total_phys > 0 {
        ((before_used_gb / ((total_phys as f64) / gb)) * 100.0).round() as u32
    } else {
        0
    };

    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
        use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
        use windows_sys::Win32::System::Registry::{
            RegFlushKey, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        };
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
        };

        type SetSystemFileCacheSizeFn =
            unsafe extern "system" fn(min_cache: usize, max_cache: usize, flags: u32) -> i32;

        let (fg_pid, _) = get_foreground_process_info();
        let trim_all_unshielded_working_sets = || {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot != INVALID_HANDLE_VALUE {
                let mut entry: PROCESSENTRY32W = std::mem::zeroed();
                entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
                let current_pid = GetCurrentProcessId();

                if Process32FirstW(snapshot, &mut entry) != 0 {
                    loop {
                        let pid = entry.th32ProcessID;
                        if pid > 4 && pid != current_pid && pid != fg_pid {
                            let end = entry
                                .szExeFile
                                .iter()
                                .position(|&c| c == 0)
                                .unwrap_or(entry.szExeFile.len());
                            let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                            let exe_lower = name.to_lowercase();

                            let (shielded, _) = is_process_shielded(&exe_lower, user_shields);
                            if !shielded {
                                let handle = OpenProcess(
                                    PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION,
                                    0,
                                    pid,
                                );
                                if !handle.is_null() {
                                    K32EmptyWorkingSet(handle);
                                    SetProcessWorkingSetSizeEx(handle, usize::MAX, usize::MAX, 0);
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
        };

        // PASS 1: Aggressive working set reduction + Standby/Modified flush + File cache flush
        if config.unshielded_ws {
            trim_all_unshielded_working_sets();
            let mut cmd: u32 = 2; // MemoryEmptyWorkingSets
            call_nt_set_system_information(
                80,
                &mut cmd as *mut _ as *mut std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }

        if config.modified_list {
            let mut cmd: u32 = 3; // MemoryFlushModifiedList
            call_nt_set_system_information(
                80,
                &mut cmd as *mut _ as *mut std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }

        if config.standby_list {
            let mut cmd: u32 = 4; // MemoryPurgeStandbyList
            call_nt_set_system_information(
                80,
                &mut cmd as *mut _ as *mut std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }

        if config.standby_low_pri {
            let mut cmd: u32 = 5; // MemoryPurgeLowPriorityStandbyList
            call_nt_set_system_information(
                80,
                &mut cmd as *mut _ as *mut std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }

        if config.combined_list {
            let mut combine_info: [usize; 3] = [0; 3];
            call_nt_set_system_information(
                130,
                combine_info.as_mut_ptr() as *mut std::ffi::c_void,
                std::mem::size_of::<[usize; 3]>() as u32,
            );
        }

        if config.system_file_cache {
            let k32 = GetModuleHandleA(b"kernel32.dll\0".as_ptr());
            if !k32.is_null() {
                if let Some(proc) = GetProcAddress(k32, b"SetSystemFileCacheSize\0".as_ptr()) {
                    let set_cache: SetSystemFileCacheSizeFn = std::mem::transmute(proc);
                    set_cache(usize::MAX, usize::MAX, 0);
                }
            }
        }

        // PASS 2 (150ms apart): Capture newly dirtied pages & standby buffers flushed in pass 1
        std::thread::sleep(Duration::from_millis(150));

        if config.unshielded_ws {
            trim_all_unshielded_working_sets();
        }

        if config.modified_list {
            let mut cmd: u32 = 3;
            call_nt_set_system_information(
                80,
                &mut cmd as *mut _ as *mut std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }

        if config.standby_list {
            let mut cmd: u32 = 4;
            call_nt_set_system_information(
                80,
                &mut cmd as *mut _ as *mut std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }

        if config.standby_low_pri {
            let mut cmd: u32 = 5;
            call_nt_set_system_information(
                80,
                &mut cmd as *mut _ as *mut std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }

        if config.combined_list {
            let mut combine_info: [usize; 3] = [0; 3];
            call_nt_set_system_information(
                130,
                combine_info.as_mut_ptr() as *mut std::ffi::c_void,
                std::mem::size_of::<[usize; 3]>() as u32,
            );
        }

        if config.system_file_cache {
            let k32 = GetModuleHandleA(b"kernel32.dll\0".as_ptr());
            if !k32.is_null() {
                if let Some(proc) = GetProcAddress(k32, b"SetSystemFileCacheSize\0".as_ptr()) {
                    let set_cache: SetSystemFileCacheSizeFn = std::mem::transmute(proc);
                    set_cache(usize::MAX, usize::MAX, 0);
                }
            }
        }

        if config.registry_hive {
            RegFlushKey(HKEY_CURRENT_USER);
            RegFlushKey(HKEY_LOCAL_MACHINE);
        }
    }

    // Wait 250ms for Windows kernel memory manager to settle page lists, then measure real delta
    std::thread::sleep(Duration::from_millis(250));

    #[cfg(target_os = "windows")]
    let (avail_after, _) = read_avail_and_total_bytes();
    #[cfg(not(target_os = "windows"))]
    let avail_after = avail_before;

    let after_used_gb = ((total_phys.saturating_sub(avail_after)) as f64) / gb;
    let after_used_pct = if total_phys > 0 {
        ((after_used_gb / ((total_phys as f64) / gb)) * 100.0).round() as u32
    } else {
        0
    };
    let reclaimed_mb = avail_after.saturating_sub(avail_before) / (1024 * 1024);

    PurgeResult {
        reclaimed_mb,
        before_used_pct,
        after_used_pct,
        before_used_gb: (before_used_gb * 100.0).round() / 100.0,
        after_used_gb: (after_used_gb * 100.0).round() / 100.0,
    }
}

pub fn flush_single_pool_by_key(pool_key: &str, user_shields: &[String]) -> PurgeResult {
    let mut cfg = PurgePoolConfig {
        standby_list: false,
        standby_low_pri: false,
        unshielded_ws: false,
        system_file_cache: false,
        modified_list: false,
        combined_list: false,
        registry_hive: false,
    };
    match pool_key {
        "standby_list" => cfg.standby_list = true,
        "standby_low_pri" => cfg.standby_low_pri = true,
        "unshielded_ws" => cfg.unshielded_ws = true,
        "system_file_cache" => cfg.system_file_cache = true,
        "modified_list" => cfg.modified_list = true,
        "combined_list" => cfg.combined_list = true,
        "registry_hive" => cfg.registry_hive = true,
        _ => {}
    }
    purge_memory_pools(&cfg, user_shields)
}

pub fn is_any_boost_process_running(boost_list: &[String]) -> Option<String> {
    if boost_list.is_empty() {
        return None;
    }
    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };

        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut matched: Option<String> = None;
        if Process32FirstW(snapshot, &mut entry) != 0 {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                let lower = name.to_lowercase();
                if boost_list.iter().any(|b| lower.contains(&b.to_lowercase())) {
                    matched = Some(name);
                    break;
                }
                if Process32NextW(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
        matched
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

pub fn terminate_single_process(pid: u32, user_shields: &[String]) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::ProcessStatus::K32GetProcessImageFileNameW;
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcessId, OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_TERMINATE,
        };

        if pid <= 4 || pid == GetCurrentProcessId() {
            return Err("Core OS or self process cannot be terminated".to_string());
        }

        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return Err("Access denied for this process".to_string());
        }

        let mut name_buf = [0u16; 260];
        let len = K32GetProcessImageFileNameW(handle, name_buf.as_mut_ptr(), name_buf.len() as u32);
        if len > 0 {
            let name_str = String::from_utf16_lossy(&name_buf[..len as usize]);
            let exe_lower = name_str.rsplit('\\').next().unwrap_or("").to_lowercase();
            let (shielded, _) = is_process_shielded(&exe_lower, user_shields);
            if shielded {
                CloseHandle(handle);
                return Err(format!("{} is protected by Process Shield", exe_lower));
            }
        }

        let ok = TerminateProcess(handle, 1);
        CloseHandle(handle);
        if ok == 0 {
            Err("Failed to terminate process".to_string())
        } else {
            Ok(())
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (pid, user_shields);
        Ok(())
    }
}
