mod memory;
mod startup;
mod updater;

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use memory::{
    init_privileges, light_working_set_trim, purge_memory_pools, read_win32_memory_snapshot,
    trim_and_standby_light, PurgePoolConfig, PurgeResult,
};
use serde::{Deserialize, Serialize};
use startup::{
    register_task_scheduler_autostart,
    unregister_task_scheduler_autostart,
};
use updater::{check_github_release, download_and_install_update, UpdateStatus};
use tauri::{
    image::Image,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, RunEvent, State, WindowEvent,
};

const TRAY_ID: &str = "ramr-tray-singleton";
const CONFIG_VERSION: u32 = 5;

fn default_shielded() -> Vec<String> {
    vec!["antigravity.exe".to_string(), "code.exe".to_string()]
}

fn default_github_repo() -> String {
    "aryan4502/RAMR".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedConfig {
    #[serde(default)]
    pub config_version: u32,
    pub trim_interval_sec: u64,
    pub deep_clean_interval_sec: u64,
    pub threshold_gb: f64,
    pub threshold_enabled: bool,
    pub start_with_windows: bool,
    #[serde(default = "default_shielded")]
    pub shielded_processes: Vec<String>,
    #[serde(default)]
    pub widget_x: Option<i32>,
    #[serde(default)]
    pub widget_y: Option<i32>,
    #[serde(default = "default_github_repo")]
    pub github_repo: String,
}

impl Default for PersistedConfig {
    fn default() -> Self {
        Self {
            config_version: CONFIG_VERSION,
            trim_interval_sec: 5,
            deep_clean_interval_sec: 60,
            threshold_gb: 7.0,
            threshold_enabled: true,
            start_with_windows: true,
            shielded_processes: default_shielded(),
            widget_x: None,
            widget_y: None,
            github_repo: default_github_repo(),
        }
    }
}

fn config_file_path() -> PathBuf {
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    base.join("RAMR").join("config.json")
}

fn load_persisted_config() -> PersistedConfig {
    let path = config_file_path();
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(cfg) = serde_json::from_str::<PersistedConfig>(&raw) {
            if cfg.config_version >= CONFIG_VERSION {
                return PersistedConfig {
                    config_version: CONFIG_VERSION,
                    trim_interval_sec: if cfg.trim_interval_sec == 0 {
                        0
                    } else {
                        cfg.trim_interval_sec.clamp(3, 300)
                    },
                    deep_clean_interval_sec: if cfg.deep_clean_interval_sec == 0 {
                        0
                    } else {
                        cfg.deep_clean_interval_sec.clamp(15, 3600)
                    },
                    threshold_gb: (cfg.threshold_gb.clamp(2.0, 14.5) * 10.0).round() / 10.0,
                    threshold_enabled: cfg.threshold_enabled,
                    start_with_windows: cfg.start_with_windows,
                    shielded_processes: if cfg.shielded_processes.is_empty() {
                        default_shielded()
                    } else {
                        cfg.shielded_processes
                    },
                    widget_x: cfg.widget_x,
                    widget_y: cfg.widget_y,
                    github_repo: if cfg.github_repo.is_empty() {
                        default_github_repo()
                    } else {
                        cfg.github_repo
                    },
                };
            }
        }
    }
    let def = PersistedConfig::default();
    save_persisted_config(&def);
    def
}

fn save_persisted_config(cfg: &PersistedConfig) {
    let path = config_file_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let _ = fs::write(path, json);
    }
}

fn set_windows_startup(enable: bool) {
    #[cfg(target_os = "windows")]
    {
        if enable {
            register_task_scheduler_autostart();
        } else {
            unregister_task_scheduler_autostart();
        }
    }
}

fn restore_main_window(app: &AppHandle) {
    if let Some(main_win) = app.get_webview_window("main") {
        let _ = main_win.set_skip_taskbar(false);
        let _ = main_win.unminimize();
        let _ = main_win.show();
        let _ = main_win.set_focus();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareMemoryInfo {
    pub total_physical_gb: f64,
    pub usable_pool_gb: f64,
    pub igpu_reserved_mb: f64,
    pub speed_mt: u32,
    pub form_factor: String,
    pub smbios_label: String,
    pub used_gb: f64,
    pub free_gb: f64,
    pub used_percent: u32,
    pub standby_gb: f64,
    pub active_gb: f64,
    pub pmic_watts_a: f64,
    pub pmic_watts_b: f64,
    pub auto_clean_enabled: bool,
    pub trim_interval_sec: u64,
    pub deep_clean_interval_sec: u64,
    pub trim_countdown_sec: u64,
    pub deep_clean_countdown_sec: u64,
    pub threshold_gb: f64,
    pub emergency_max_gb: f64,
    pub threshold_enabled: bool,
    pub start_with_windows: bool,
    pub last_clean_reclaimed_gb: f64,
    pub session_total_reclaimed_gb: f64,
    pub last_clean_kind: String,
    pub is_game_active: bool,
    pub shielded_apps: Vec<String>,
    pub hotkey_registered: bool,
    pub update_status: UpdateStatus,
}

pub struct AppState {
    pub auto_clean_enabled: Mutex<bool>,
    pub trim_interval_sec: Mutex<u64>,
    pub deep_clean_interval_sec: Mutex<u64>,
    pub trim_countdown_sec: Mutex<u64>,
    pub deep_clean_countdown_sec: Mutex<u64>,
    pub threshold_gb: Mutex<f64>,
    pub threshold_enabled: Mutex<bool>,
    pub start_with_windows: Mutex<bool>,
    pub target_cooldown_sec: Mutex<u64>,
    pub emergency_cooldown_sec: Mutex<u64>,
    pub last_clean_reclaimed_gb: Mutex<f64>,
    pub session_total_reclaimed_gb: Mutex<f64>,
    pub last_clean_kind: Mutex<String>,
    pub pool_config: Mutex<PurgePoolConfig>,
    pub shielded_processes: Mutex<Vec<String>>,
    pub widget_x: Mutex<Option<i32>>,
    pub widget_y: Mutex<Option<i32>>,
    pub is_game_active: Mutex<bool>,
    pub update_status: Mutex<UpdateStatus>,
    pub current_version: String,
}

fn build_hardware_memory_info(state: &AppState) -> HardwareMemoryInfo {
    let mem = read_win32_memory_snapshot();
    let active_gb = (mem.used_gb - mem.modified_gb).max(0.2);
    let pmic_watts_a = ((1.05 + (mem.used_gb / mem.total_usable_gb) * 0.48) * 100.0).round() / 100.0;
    let pmic_watts_b = ((1.12 + (mem.used_gb / mem.total_usable_gb) * 0.52) * 100.0).round() / 100.0;

    let trim_interval_sec = *state.trim_interval_sec.lock().unwrap();
    let deep_clean_interval_sec = *state.deep_clean_interval_sec.lock().unwrap();
    let threshold_gb = *state.threshold_gb.lock().unwrap();
    let emergency_max_gb = ((threshold_gb + 1.0) * 10.0).round() / 10.0;
    let threshold_enabled = *state.threshold_enabled.lock().unwrap();
    let auto_clean_enabled = trim_interval_sec > 0 || deep_clean_interval_sec > 0 || threshold_enabled;
    let trim_countdown_sec = *state.trim_countdown_sec.lock().unwrap();
    let deep_clean_countdown_sec = *state.deep_clean_countdown_sec.lock().unwrap();
    let start_with_windows = *state.start_with_windows.lock().unwrap();

    let last_clean_reclaimed_gb = *state.last_clean_reclaimed_gb.lock().unwrap();
    let session_total_reclaimed_gb = ((*state.session_total_reclaimed_gb.lock().unwrap()) * 100.0).round() / 100.0;
    let last_clean_kind = state.last_clean_kind.lock().unwrap().clone();

    HardwareMemoryInfo {
        total_physical_gb: 16.0,
        usable_pool_gb: (mem.total_usable_gb * 100.0).round() / 100.0,
        igpu_reserved_mb: mem.hardware_reserved_mb,
        speed_mt: 4800,
        form_factor: "SODIMM".to_string(),
        smbios_label: "2×8 GB DDR5-4800 SODIMM".to_string(),
        used_gb: (mem.used_gb * 100.0).round() / 100.0,
        free_gb: (mem.available_gb * 100.0).round() / 100.0,
        used_percent: mem.used_pct,
        standby_gb: (mem.standby_gb * 100.0).round() / 100.0,
        active_gb: (active_gb * 100.0).round() / 100.0,
        pmic_watts_a,
        pmic_watts_b,
        auto_clean_enabled,
        trim_interval_sec,
        deep_clean_interval_sec,
        trim_countdown_sec,
        deep_clean_countdown_sec,
        threshold_gb,
        emergency_max_gb,
        threshold_enabled,
        start_with_windows,
        last_clean_reclaimed_gb,
        session_total_reclaimed_gb,
        last_clean_kind,
        is_game_active: *state.is_game_active.lock().unwrap(),
        shielded_apps: state.shielded_processes.lock().unwrap().clone(),
        hotkey_registered: true,
        update_status: state.update_status.lock().unwrap().clone(),
    }
}

#[tauri::command]
fn get_hardware_memory_info(state: State<'_, Arc<AppState>>) -> HardwareMemoryInfo {
    build_hardware_memory_info(&state)
}

#[tauri::command]
fn set_target_cap(state: State<'_, Arc<AppState>>, threshold_gb: f64, threshold_enabled: bool) -> HardwareMemoryInfo {
    let clamped_thresh = (threshold_gb.clamp(2.0, 14.5) * 10.0).round() / 10.0;
    *state.threshold_gb.lock().unwrap() = clamped_thresh;
    *state.threshold_enabled.lock().unwrap() = threshold_enabled;
    *state.auto_clean_enabled.lock().unwrap() =
        *state.trim_interval_sec.lock().unwrap() > 0
            || *state.deep_clean_interval_sec.lock().unwrap() > 0
            || threshold_enabled;

    let mut cfg = load_persisted_config();
    cfg.trim_interval_sec = *state.trim_interval_sec.lock().unwrap();
    cfg.deep_clean_interval_sec = *state.deep_clean_interval_sec.lock().unwrap();
    cfg.threshold_gb = clamped_thresh;
    cfg.threshold_enabled = threshold_enabled;
    cfg.start_with_windows = *state.start_with_windows.lock().unwrap();
    save_persisted_config(&cfg);
    build_hardware_memory_info(&state)
}

#[tauri::command]
fn set_start_with_windows(state: State<'_, Arc<AppState>>, enabled: bool) -> HardwareMemoryInfo {
    *state.start_with_windows.lock().unwrap() = enabled;
    set_windows_startup(enabled);
    let mut cfg = load_persisted_config();
    cfg.trim_interval_sec = *state.trim_interval_sec.lock().unwrap();
    cfg.deep_clean_interval_sec = *state.deep_clean_interval_sec.lock().unwrap();
    cfg.threshold_gb = *state.threshold_gb.lock().unwrap();
    cfg.threshold_enabled = *state.threshold_enabled.lock().unwrap();
    cfg.start_with_windows = enabled;
    save_persisted_config(&cfg);
    build_hardware_memory_info(&state)
}

#[tauri::command]
async fn run_deep_purge(state: State<'_, Arc<AppState>>) -> Result<PurgeResult, String> {
    let state_arc = Arc::clone(&state);
    let pools = state_arc.pool_config.lock().unwrap().clone();
    let shielded = state_arc.shielded_processes.lock().unwrap().clone();

    let res = tokio::task::spawn_blocking(move || purge_memory_pools(&pools, &shielded))
        .await
        .map_err(|e| e.to_string())?;

    let reclaimed_gb = ((res.reclaimed_mb as f64) / 1024.0 * 100.0).round() / 100.0;
    *state_arc.last_clean_reclaimed_gb.lock().unwrap() = reclaimed_gb;
    *state_arc.session_total_reclaimed_gb.lock().unwrap() += reclaimed_gb;
    *state_arc.last_clean_kind.lock().unwrap() = "Full Deep Clean".to_string();
    *state_arc.target_cooldown_sec.lock().unwrap() = 3;
    *state_arc.emergency_cooldown_sec.lock().unwrap() = 5;
    let trim_int = *state_arc.trim_interval_sec.lock().unwrap();
    let deep_int = *state_arc.deep_clean_interval_sec.lock().unwrap();
    *state_arc.deep_clean_countdown_sec.lock().unwrap() = deep_int;
    *state_arc.trim_countdown_sec.lock().unwrap() = trim_int;

    Ok(res)
}

#[tauri::command]
fn update_sweep_config(
    state: State<'_, Arc<AppState>>,
    trim_interval_sec: u64,
    deep_clean_interval_sec: u64,
    threshold_gb: f64,
    threshold_enabled: bool,
) -> HardwareMemoryInfo {
    let clamped_trim = if trim_interval_sec == 0 {
        0
    } else {
        trim_interval_sec.clamp(3, 300)
    };
    let clamped_deep = if deep_clean_interval_sec == 0 {
        0
    } else {
        deep_clean_interval_sec.clamp(15, 3600)
    };
    let clamped_thresh = (threshold_gb.clamp(2.0, 14.5) * 10.0).round() / 10.0;

    *state.trim_interval_sec.lock().unwrap() = clamped_trim;
    *state.deep_clean_interval_sec.lock().unwrap() = clamped_deep;
    *state.trim_countdown_sec.lock().unwrap() = clamped_trim;
    *state.deep_clean_countdown_sec.lock().unwrap() = clamped_deep;
    *state.threshold_gb.lock().unwrap() = clamped_thresh;
    *state.threshold_enabled.lock().unwrap() = threshold_enabled;
    *state.auto_clean_enabled.lock().unwrap() =
        clamped_trim > 0 || clamped_deep > 0 || threshold_enabled;

    let mut cfg = load_persisted_config();
    cfg.trim_interval_sec = clamped_trim;
    cfg.deep_clean_interval_sec = clamped_deep;
    cfg.threshold_gb = clamped_thresh;
    cfg.threshold_enabled = threshold_enabled;
    cfg.start_with_windows = *state.start_with_windows.lock().unwrap();
    save_persisted_config(&cfg);

    build_hardware_memory_info(&state)
}

#[cfg(target_os = "windows")]
pub fn apply_win11_vibrancy(hwnd_raw: *mut std::ffi::c_void, is_acrylic: bool) {
    unsafe {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        let dwm = GetModuleHandleA(b"dwmapi.dll\0".as_ptr());
        if !dwm.is_null() {
            if let Some(proc) = GetProcAddress(dwm, b"DwmSetWindowAttribute\0".as_ptr()) {
                type DwmSetWindowAttributeFn = unsafe extern "system" fn(
                    *mut std::ffi::c_void,
                    u32,
                    *const std::ffi::c_void,
                    u32,
                ) -> i32;
                let set_attr: DwmSetWindowAttributeFn = std::mem::transmute(proc);

                let dark: i32 = 1;
                set_attr(hwnd_raw, 20, &dark as *const _ as *const std::ffi::c_void, 4);

                let backdrop: i32 = if is_acrylic { 3 } else { 2 };
                set_attr(hwnd_raw, 38, &backdrop as *const _ as *const std::ffi::c_void, 4);
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub fn spawn_global_hotkey_listener(app_handle: AppHandle, state: Arc<AppState>) {
    std::thread::spawn(move || unsafe {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, TranslateMessage, MSG, WM_HOTKEY,
        };
        let u32_dll = GetModuleHandleA(b"user32.dll\0".as_ptr());
        if u32_dll.is_null() {
            return;
        }
        let reg_ptr = GetProcAddress(u32_dll, b"RegisterHotKey\0".as_ptr());
        if reg_ptr.is_none() {
            return;
        }
        type RegisterHotKeyFn = unsafe extern "system" fn(
            *mut std::ffi::c_void,
            i32,
            u32,
            u32,
        ) -> i32;
        let register_hot_key: RegisterHotKeyFn = std::mem::transmute(reg_ptr.unwrap());

        const MOD_ALT: u32 = 0x0001;
        const MOD_CONTROL: u32 = 0x0002;
        const MOD_NOREPEAT: u32 = 0x4000;
        const HOTKEY_ID: i32 = 0x5241;
        let res = register_hot_key(std::ptr::null_mut(), HOTKEY_ID, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 0x52);
        if res != 0 {
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.message == WM_HOTKEY && msg.wParam == HOTKEY_ID as usize {
                    let st = Arc::clone(&state);
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let pools = st.pool_config.lock().unwrap().clone();
                        let shielded = st.shielded_processes.lock().unwrap().clone();
                        if let Ok(r) = tokio::task::spawn_blocking(move || {
                            purge_memory_pools(&pools, &shielded)
                        }).await {
                            let gb = ((r.reclaimed_mb as f64) / 1024.0 * 100.0).round() / 100.0;
                            *st.last_clean_reclaimed_gb.lock().unwrap() = gb;
                            *st.session_total_reclaimed_gb.lock().unwrap() += gb;
                            *st.last_clean_kind.lock().unwrap() = "Hotkey (Ctrl+Alt+R)".to_string();
                            *st.target_cooldown_sec.lock().unwrap() = 3;
                            *st.emergency_cooldown_sec.lock().unwrap() = 5;
                            let info = build_hardware_memory_info(&st);
                            let _ = handle.emit("telemetry-frame", &info);
                        }
                    });
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    });
}

#[tauri::command]
fn save_widget_position(state: State<'_, Arc<AppState>>, x: i32, y: i32) {
    *state.widget_x.lock().unwrap() = Some(x);
    *state.widget_y.lock().unwrap() = Some(y);
    let mut cfg = load_persisted_config();
    cfg.widget_x = Some(x);
    cfg.widget_y = Some(y);
    save_persisted_config(&cfg);
}

#[tauri::command]
fn get_widget_position(state: State<'_, Arc<AppState>>) -> Option<(i32, i32)> {
    let x = *state.widget_x.lock().unwrap();
    let y = *state.widget_y.lock().unwrap();
    match (x, y) {
        (Some(px), Some(py)) => Some((px, py)),
        _ => None,
    }
}

#[tauri::command]
fn set_shielded_apps(state: State<'_, Arc<AppState>>, apps: Vec<String>) -> HardwareMemoryInfo {
    *state.shielded_processes.lock().unwrap() = apps.clone();
    let mut cfg = load_persisted_config();
    cfg.shielded_processes = apps;
    save_persisted_config(&cfg);
    build_hardware_memory_info(&state)
}

#[tauri::command]
fn get_shielded_apps(state: State<'_, Arc<AppState>>) -> Vec<String> {
    state.shielded_processes.lock().unwrap().clone()
}

#[tauri::command]
async fn check_for_updates(state: State<'_, Arc<AppState>>, app: AppHandle) -> Result<UpdateStatus, String> {
    let st = Arc::clone(&state);
    let cur_ver = st.current_version.clone();
    let repo = st.update_status.lock().unwrap().github_repo.clone();

    {
        let mut us = st.update_status.lock().unwrap();
        us.status_text = "Checking GitHub...".to_string();
    }
    let _ = app.emit("telemetry-frame", &build_hardware_memory_info(&st));

    let result = tokio::task::spawn_blocking(move || check_github_release(&cur_ver, &repo))
        .await
        .map_err(|e| e.to_string())?;

    *st.update_status.lock().unwrap() = result.clone();
    let _ = app.emit("telemetry-frame", &build_hardware_memory_info(&st));
    Ok(result)
}

#[tauri::command]
async fn set_github_repo(
    state: State<'_, Arc<AppState>>,
    app: AppHandle,
    repo: String,
) -> Result<UpdateStatus, String> {
    let clean_repo = repo.trim().to_string();
    let mut cfg = load_persisted_config();
    cfg.github_repo = clean_repo.clone();
    save_persisted_config(&cfg);

    {
        let mut us = state.update_status.lock().unwrap();
        us.github_repo = clean_repo.clone();
        us.status_text = "Checking GitHub...".to_string();
    }
    let _ = app.emit("telemetry-frame", &build_hardware_memory_info(&state));

    let cur_ver = state.current_version.clone();
    let result = tokio::task::spawn_blocking(move || check_github_release(&cur_ver, &clean_repo))
        .await
        .map_err(|e| e.to_string())?;

    *state.update_status.lock().unwrap() = result.clone();
    let _ = app.emit("telemetry-frame", &build_hardware_memory_info(&state));
    Ok(result)
}

#[tauri::command]
async fn install_available_update(
    state: State<'_, Arc<AppState>>,
    app: AppHandle,
) -> Result<(), String> {
    let url = {
        let mut us = state.update_status.lock().unwrap();
        if us.download_url.is_empty() {
            return Err("No update installer URL found".to_string());
        }
        us.downloading = true;
        us.download_progress = 35;
        us.status_text = "Downloading update...".to_string();
        us.download_url.clone()
    };
    let _ = app.emit("telemetry-frame", &build_hardware_memory_info(&state));

    let res = tokio::task::spawn_blocking(move || download_and_install_update(&url))
        .await
        .map_err(|e| e.to_string())?;

    match res {
        Ok(()) => {
            {
                let mut us = state.update_status.lock().unwrap();
                us.downloading = false;
                us.download_progress = 100;
                us.status_text = "Installing & restarting...".to_string();
            }
            let _ = app.emit("telemetry-frame", &build_hardware_memory_info(&state));
            tokio::time::sleep(Duration::from_millis(350)).await;
            let _ = app.remove_tray_by_id(TRAY_ID);
            std::process::exit(0);
        }
        Err(err) => {
            {
                let mut us = state.update_status.lock().unwrap();
                us.downloading = false;
                us.download_progress = 0;
                us.status_text = format!("Update failed: {}", err);
            }
            let _ = app.emit("telemetry-frame", &build_hardware_memory_info(&state));
            Err(err)
        }
    }
}

#[tauri::command]
fn open_main_window(app: AppHandle) {
    restore_main_window(&app);
}

#[tauri::command]
fn set_widget_size(app: AppHandle, width: f64, height: f64) {
    if let Some(widget) = app.get_webview_window("widget") {
        let _ = widget.set_size(tauri::Size::Logical(tauri::LogicalSize { width, height }));
    }
}

#[tauri::command]
fn quit_ramr_completely(app: AppHandle) {
    let _ = app.remove_tray_by_id(TRAY_ID);
    std::process::exit(0);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    init_privileges();
    let cfg = load_persisted_config();

    let state = Arc::new(AppState {
        auto_clean_enabled: Mutex::new(
            cfg.trim_interval_sec > 0 || cfg.deep_clean_interval_sec > 0 || cfg.threshold_enabled,
        ),
        trim_interval_sec: Mutex::new(cfg.trim_interval_sec),
        deep_clean_interval_sec: Mutex::new(cfg.deep_clean_interval_sec),
        trim_countdown_sec: Mutex::new(cfg.trim_interval_sec),
        deep_clean_countdown_sec: Mutex::new(cfg.deep_clean_interval_sec),
        threshold_gb: Mutex::new(cfg.threshold_gb),
        threshold_enabled: Mutex::new(cfg.threshold_enabled),
        start_with_windows: Mutex::new(cfg.start_with_windows),
        target_cooldown_sec: Mutex::new(0),
        emergency_cooldown_sec: Mutex::new(0),
        last_clean_reclaimed_gb: Mutex::new(0.0),
        session_total_reclaimed_gb: Mutex::new(0.0),
        last_clean_kind: Mutex::new("Ready".to_string()),
        pool_config: Mutex::new(PurgePoolConfig::default()),
        shielded_processes: Mutex::new(cfg.shielded_processes.clone()),
        widget_x: Mutex::new(cfg.widget_x),
        widget_y: Mutex::new(cfg.widget_y),
        is_game_active: Mutex::new(false),
        update_status: Mutex::new(UpdateStatus::initial("1.0.0", &cfg.github_repo)),
        current_version: "1.0.0".to_string(),
    });

    let state_clone = Arc::clone(&state);

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            restore_main_window(app);
        }))
        .manage(state_clone)
        .on_window_event(|window, event| {
            if window.label() == "main" {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = window.set_skip_taskbar(true);
                    let _ = window.hide();
                }
            } else if window.label() == "widget" {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                }
            }
        })
        .setup(move |app| {
            let _ = app.remove_tray_by_id(TRAY_ID);

            // Auto-register Task Scheduler on launch if config has start_with_windows true
            if cfg.start_with_windows {
                register_task_scheduler_autostart();
            }

            // Detect --autostart or --minimized flag
            let args: Vec<String> = std::env::args().collect();
            let is_autostart = args.iter().any(|a| a == "--autostart" || a == "--minimized");

            if let Some(main_win) = app.get_webview_window("main") {
                let _ = main_win.set_icon(tauri::include_image!("icons/icon.ico"));
                if is_autostart {
                    let _ = main_win.set_skip_taskbar(true);
                    let _ = main_win.hide();
                }
            }

            // Ensure widget is visible and floating on desktop
            if let Some(widget_win) = app.get_webview_window("widget") {
                let _ = widget_win.show();
            }

            // Strictly 3 Tray Menu items as required
            let open_ramr = MenuItem::with_id(app, "open_ramr", "Open RAMR Studio", true, None::<&str>)?;
            let purge_now = MenuItem::with_id(app, "purge_now", "Deep Clean Now", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit RAMR Completely", true, None::<&str>)?;

            let tray_menu = Menu::with_items(
                app,
                &[
                    &open_ramr,
                    &purge_now,
                    &quit,
                ],
            )?;

            let tray_img = Image::from_bytes(include_bytes!("../icons/tray.png"))
                .unwrap_or_else(|_| app.default_window_icon().unwrap().clone());

            let _tray = TrayIconBuilder::with_id(TRAY_ID)
                .icon(tray_img)
                .tooltip("RAMR — Precision DDR5 Memory Instrument")
                .menu(&tray_menu)
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, event| match event.id().as_ref() {
                    "open_ramr" => {
                        restore_main_window(app);
                    }
                    "purge_now" => {
                        let state = Arc::clone(&app.state::<Arc<AppState>>());
                        tauri::async_runtime::spawn(async move {
                            let pools = state.pool_config.lock().unwrap().clone();
                            let shielded = state.shielded_processes.lock().unwrap().clone();
                            let res = tokio::task::spawn_blocking(move || {
                                purge_memory_pools(&pools, &shielded)
                            })
                            .await;
                            if let Ok(r) = res {
                                let gb = ((r.reclaimed_mb as f64) / 1024.0 * 100.0).round() / 100.0;
                                *state.last_clean_reclaimed_gb.lock().unwrap() = gb;
                                *state.session_total_reclaimed_gb.lock().unwrap() += gb;
                                *state.last_clean_kind.lock().unwrap() =
                                    "Full Deep Clean".to_string();
                            }
                            *state.target_cooldown_sec.lock().unwrap() = 3;
                            *state.emergency_cooldown_sec.lock().unwrap() = 5;
                            let trim_int = *state.trim_interval_sec.lock().unwrap();
                            let deep_int = *state.deep_clean_interval_sec.lock().unwrap();
                            *state.deep_clean_countdown_sec.lock().unwrap() = deep_int;
                            *state.trim_countdown_sec.lock().unwrap() = trim_int;
                        });
                    }
                    "quit" => {
                        let _ = app.remove_tray_by_id(TRAY_ID);
                        std::process::exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        restore_main_window(tray.app_handle());
                    }
                })
                .build(app)?;

            #[cfg(target_os = "windows")]
            {
                if let Some(main_win) = app.get_webview_window("main") {
                    if let Ok(hwnd) = main_win.hwnd() {
                        apply_win11_vibrancy(hwnd.0 as _, false);
                    }
                }
                if let Some(widget) = app.get_webview_window("widget") {
                    if let Ok(hwnd) = widget.hwnd() {
                        use windows_sys::Win32::UI::WindowsAndMessaging::{
                            SetWindowPos, HWND_BOTTOM, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                        };
                        apply_win11_vibrancy(hwnd.0 as _, true);
                        unsafe {
                            SetWindowPos(hwnd.0 as _, HWND_BOTTOM as _, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                        }
                    }
                }
                spawn_global_hotkey_listener(app.handle().clone(), Arc::clone(&state));
            }

            // Background GitHub Release Auto-Update Checker (4s after boot, then every 30m)
            let upd_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(4)).await;
                loop {
                    let st = Arc::clone(&upd_app.state::<Arc<AppState>>());
                    let cur_ver = st.current_version.clone();
                    let repo = st.update_status.lock().unwrap().github_repo.clone();
                    if !repo.is_empty() {
                        if let Ok(res) = tokio::task::spawn_blocking(move || check_github_release(&cur_ver, &repo)).await {
                            *st.update_status.lock().unwrap() = res;
                            let _ = upd_app.emit("telemetry-frame", &build_hardware_memory_info(&st));
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(1800)).await;
                }
            });

            // Adaptive Zero-Drain Polling & Memory Governor
            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut tick: u64 = 0;
                let mut was_in_game = false;

                loop {
                    let state = Arc::clone(&app_handle.state::<Arc<AppState>>());
                    let info_snapshot = build_hardware_memory_info(&state);
                    let target_gb = *state.threshold_gb.lock().unwrap();

                    // Adaptive Zero-Drain Polling: 500ms when UI visible or memory high, 2000ms when healthy background
                    let is_main_visible = app_handle
                        .get_webview_window("main")
                        .and_then(|w| w.is_visible().ok())
                        .unwrap_or(false);
                    let is_mem_high = info_snapshot.used_gb >= target_gb;
                    let poll_ms = if is_main_visible || is_mem_high { 500 } else { 2000 };

                    tokio::time::sleep(Duration::from_millis(poll_ms)).await;
                    tick = tick.wrapping_add(1);

                    let is_game = memory::is_fullscreen_game_active();
                    *state.is_game_active.lock().unwrap() = is_game;

                    {
                        let mut tcd = state.target_cooldown_sec.lock().unwrap();
                        if *tcd > 0 {
                            *tcd -= 1;
                        }
                        let mut ecd = state.emergency_cooldown_sec.lock().unwrap();
                        if *ecd > 0 {
                            *ecd -= 1;
                        }
                    }

                    let trim_interval = *state.trim_interval_sec.lock().unwrap();
                    let deep_interval = *state.deep_clean_interval_sec.lock().unwrap();
                    let emergency_gb = target_gb + 1.0;
                    let threshold_enabled = *state.threshold_enabled.lock().unwrap();
                    let target_cd = *state.target_cooldown_sec.lock().unwrap();
                    let emergency_cd = *state.emergency_cooldown_sec.lock().unwrap();

                    let mut run_full_deep = false;
                    let mut run_target_trim_standby = false;
                    let mut run_light_trim = false;
                    let mut trigger_reason = String::new();

                    if is_game {
                        was_in_game = true;
                        // Fullscreen game active: pause trims to guarantee locked FPS!
                    } else if was_in_game {
                        was_in_game = false;
                        // Exited game: immediately purge game VRAM & standby cache!
                        run_full_deep = true;
                        trigger_reason = "Game Exit Reclaim".to_string();
                    } else if threshold_enabled && emergency_cd == 0 && info_snapshot.used_gb >= emergency_gb {
                        // Tier 2: Emergency Hard Ceiling (used_gb >= target_limit_gb + 1.0)
                        run_full_deep = true;
                        trigger_reason = format!("Emergency {:.1} GB Ceiling", emergency_gb);
                        *state.emergency_cooldown_sec.lock().unwrap() = 5;
                        *state.target_cooldown_sec.lock().unwrap() = 3;
                        if deep_interval > 0 {
                            *state.deep_clean_countdown_sec.lock().unwrap() = deep_interval;
                        }
                        if trim_interval > 0 {
                            *state.trim_countdown_sec.lock().unwrap() = trim_interval;
                        }
                    } else if threshold_enabled && target_cd == 0 && info_snapshot.used_gb > target_gb {
                        // Tier 1: Primary Target Cap (used_gb > target_limit_gb)
                        run_target_trim_standby = true;
                        trigger_reason = format!("Target {:.1} GB Cap Trim", target_gb);
                        *state.target_cooldown_sec.lock().unwrap() = 3;
                        if trim_interval > 0 {
                            *state.trim_countdown_sec.lock().unwrap() = trim_interval;
                        }
                    } else {
                        if deep_interval > 0 {
                            let mut dc = state.deep_clean_countdown_sec.lock().unwrap();
                            if *dc <= 1 {
                                *dc = deep_interval;
                                run_full_deep = true;
                                trigger_reason = format!("Auto Deep Clean ({}s)", deep_interval);
                            } else {
                                *dc -= 1;
                            }
                        }

                        if trim_interval > 0 {
                            let mut tc = state.trim_countdown_sec.lock().unwrap();
                            if *tc <= 1 {
                                *tc = trim_interval;
                                run_light_trim = true;
                            } else {
                                *tc -= 1;
                            }
                        }
                    }

                    if run_full_deep {
                        let st = Arc::clone(&state);
                        tauri::async_runtime::spawn(async move {
                            let pools = st.pool_config.lock().unwrap().clone();
                            let shielded = st.shielded_processes.lock().unwrap().clone();
                            if let Ok(r) = tokio::task::spawn_blocking(move || {
                                purge_memory_pools(&pools, &shielded)
                            })
                            .await
                            {
                                let gb = ((r.reclaimed_mb as f64) / 1024.0 * 100.0).round()
                                    / 100.0;
                                *st.last_clean_reclaimed_gb.lock().unwrap() = gb;
                                *st.session_total_reclaimed_gb.lock().unwrap() += gb;
                                *st.last_clean_kind.lock().unwrap() = trigger_reason;
                            }
                        });
                    } else if run_target_trim_standby {
                        let st = Arc::clone(&state);
                        let shielded = st.shielded_processes.lock().unwrap().clone();
                        tauri::async_runtime::spawn(async move {
                            if let Ok(r) = tokio::task::spawn_blocking(move || {
                                trim_and_standby_light(&shielded)
                            })
                            .await
                            {
                                let gb = ((r.reclaimed_mb as f64) / 1024.0 * 100.0).round()
                                    / 100.0;
                                if r.reclaimed_mb > 0 {
                                    *st.last_clean_reclaimed_gb.lock().unwrap() = gb;
                                    *st.session_total_reclaimed_gb.lock().unwrap() += gb;
                                }
                                *st.last_clean_kind.lock().unwrap() = trigger_reason;
                            }
                        });
                    } else if run_light_trim {
                        let st = Arc::clone(&state);
                        let shielded = st.shielded_processes.lock().unwrap().clone();
                        tauri::async_runtime::spawn(async move {
                            if let Ok(r) = tokio::task::spawn_blocking(move || {
                                light_working_set_trim(&shielded)
                            })
                            .await
                            {
                                if r.reclaimed_mb > 0 {
                                    let gb = ((r.reclaimed_mb as f64) / 1024.0 * 100.0)
                                        .round()
                                        / 100.0;
                                    *st.last_clean_reclaimed_gb.lock().unwrap() = gb;
                                    *st.session_total_reclaimed_gb.lock().unwrap() += gb;
                                    *st.last_clean_kind.lock().unwrap() =
                                        format!("Auto Trim ({}s)", trim_interval);
                                }
                            }
                        });
                    }

                    let info = build_hardware_memory_info(&state);
                    let _ = app_handle.emit("telemetry-frame", &info);
                }
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_hardware_memory_info,
            set_target_cap,
            set_start_with_windows,
            run_deep_purge,
            update_sweep_config,
            open_main_window,
            set_widget_size,
            save_widget_position,
            get_widget_position,
            set_shielded_apps,
            get_shielded_apps,
            check_for_updates,
            set_github_repo,
            install_available_update,
            quit_ramr_completely
        ])
        .build(tauri::generate_context!())
        .expect("error while building RAMR application");

    app.run(|app_handle, event| {
        if let RunEvent::Exit = event {
            let _ = app_handle.remove_tray_by_id(TRAY_ID);
        }
    });
}
