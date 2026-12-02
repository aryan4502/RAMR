use serde::{Deserialize, Serialize};
use std::os::windows::process::CommandExt;
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_notes: String,
    pub download_url: String,
    pub asset_name: String,
    pub asset_size_mb: f64,
    pub downloading: bool,
    pub download_progress: u32,
    pub status_text: String,
    pub github_repo: String,
}

impl UpdateStatus {
    pub fn initial(current_version: &str, github_repo: &str) -> Self {
        Self {
            current_version: current_version.to_string(),
            latest_version: current_version.to_string(),
            update_available: false,
            release_notes: String::new(),
            download_url: String::new(),
            asset_name: String::new(),
            asset_size_mb: 0.0,
            downloading: false,
            download_progress: 0,
            status_text: "Up to date".to_string(),
            github_repo: github_repo.to_string(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    size: u64,
    browser_download_url: String,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

fn parse_semver(v: &str) -> (u32, u32, u32) {
    let clean = v.trim().trim_start_matches('v').trim_start_matches('V');
    let mut parts = clean.split('.');
    let major = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let patch = parts
        .next()
        .and_then(|s| s.split('-').next())
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    (major, minor, patch)
}

pub fn is_newer_version(latest: &str, current: &str) -> bool {
    parse_semver(latest) > parse_semver(current)
}

pub fn check_github_release(current_version: &str, github_repo: &str) -> UpdateStatus {
    let mut status = UpdateStatus::initial(current_version, github_repo);
    let repo = github_repo.trim();
    if repo.is_empty() || !repo.contains('/') {
        status.status_text = "Configure GitHub repo (owner/repo)".to_string();
        return status;
    }

    let api_url = format!("https://api.github.com/repos/{}/releases/latest", repo);

    let output = Command::new("curl.exe")
        .args([
            "-sL",
            "--max-time",
            "10",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: RAMR-AutoUpdater",
            &api_url,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    match output {
        Ok(out) if out.status.success() => {
            let body_str = String::from_utf8_lossy(&out.stdout);
            if let Ok(release) = serde_json::from_str::<GitHubRelease>(&body_str) {
                let latest_clean = release.tag_name.trim().trim_start_matches('v').to_string();
                status.latest_version = latest_clean.clone();
                status.release_notes = release.body;

                // Prefer NSIS setup .exe asset
                let exe_asset = release
                    .assets
                    .iter()
                    .find(|a| a.name.to_lowercase().ends_with(".exe"));

                if let Some(asset) = exe_asset {
                    status.download_url = asset.browser_download_url.clone();
                    status.asset_name = asset.name.clone();
                    status.asset_size_mb =
                        ((asset.size as f64) / (1024.0 * 1024.0) * 100.0).round() / 100.0;
                }

                if is_newer_version(&latest_clean, current_version) && !status.download_url.is_empty()
                {
                    status.update_available = true;
                    status.status_text = format!("Update v{} available", latest_clean);
                } else {
                    status.update_available = false;
                    status.status_text = "Up to date".to_string();
                }
            } else {
                status.status_text = "No published releases found".to_string();
            }
        }
        _ => {
            status.status_text = "Offline or GitHub unreachable".to_string();
        }
    }

    status
}

pub fn download_and_install_update(download_url: &str) -> Result<(), String> {
    if download_url.is_empty() {
        return Err("No installer download URL available".to_string());
    }

    let temp_dir = std::env::temp_dir();
    let installer_path = temp_dir.join("RAMR_Update_Setup.exe");
    let installer_str = installer_path.to_string_lossy().to_string();

    // Remove stale temp installer if present
    let _ = std::fs::remove_file(&installer_path);

    let dl_status = Command::new("curl.exe")
        .args([
            "-sL",
            "--fail",
            "--max-time",
            "180",
            "-H",
            "User-Agent: RAMR-AutoUpdater",
            "-o",
            &installer_str,
            download_url,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("Failed to launch curl: {}", e))?;

    if !dl_status.success() || !installer_path.exists() {
        return Err("Failed to download installer from GitHub".to_string());
    }

    let current_exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();

    // Spawn detached PowerShell helper: wait for RAMR to exit -> run silent NSIS install (/S) -> relaunch RAMR
    let ps_script = format!(
        "Start-Sleep -Milliseconds 800; Start-Process -FilePath '{}' -ArgumentList '/S' -Wait; if (Test-Path '{}') {{ Start-Process -FilePath '{}' }}",
        installer_str.replace('\'', "''"),
        current_exe.replace('\'', "''"),
        current_exe.replace('\'', "''")
    );

    Command::new("powershell.exe")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_script])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Failed to launch update installer: {}", e))?;

    Ok(())
}
