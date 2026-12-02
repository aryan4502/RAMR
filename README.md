<div align="center">

# RAMR — Precision Windows 11 Memory & Performance Engine

**Native Rust + Tauri v2 memory optimizer, Focus Shield, and DDR5 telemetry widget for Windows 11**

> [!IMPORTANT]
> ### ⬇️ Download Windows Installer (`.exe`)
> **[![Download RAMR Setup (.exe)](https://img.shields.io/badge/Download%20Installer-RAMR__1.0.0__x64--setup.exe-10B981?style=for-the-badge&logo=windows)](https://github.com/aryan4502/RAMR/releases/latest)**
>
> 👉 **[Direct Release Page (`RAMR_1.0.0_x64-setup.exe`)](https://github.com/aryan4502/RAMR/releases/latest)**
>
> *Windows 11 (x64) • NSIS Installer • Built-in GitHub OTA Auto-Updater + Desktop Widget*

</div>

---

## ✨ Key Features

- **Smart Active-Window Focus Shield (`GetForegroundWindow` + `GetWindowThreadProcessId`):**
  Automatically detects your active foreground window and shields it from working set trims, eliminating micro-stutters while working or browsing.
- **Chrome & Browser Multi-Process Optimizer:**
  Safely trims idle background `chrome.exe` and `msedgewebview2.exe` renderer/GPU processes while keeping all open tabs alive (no forced reloads or crashes).
- **2-Pass Kernel Memory Purge & Windows 11 Compression:**
  Executes targeted Auto-Trims (`MemoryPurgeLowPriorityStandbyList`) and 2-pass Deep Cleans (working sets, modified list, standby lists, physical page combining, and system file cache).
- **Global Hotkey (`Ctrl + Alt + R`):**
  Trigger an instant 2-pass Deep Clean from anywhere in Windows, including fullscreen apps and games.
- **Fullscreen Game Guard (`SHQueryUserNotificationState`):**
  Automatically pauses background trims during DirectX/Vulkan fullscreen gaming to keep FPS locked, and reclaims cached memory immediately on exit.
- **Native Windows 11 Mica / Acrylic Glass & Magnetic DDR5 Widget:**
  - Desktop-pinned (`HWND_BOTTOM`, `alwaysOnTop: false`) so it never overlaps open apps.
  - Magnetic screen-edge snapping (`12px` margin) with persisted position.
  - Two sleek modes: **Collapsed Floating Chip (`52 × 52 px`)** and **Expanded DDR5 RAM Stick (`300 × 74 px`)**.
- **Adaptive Zero-Drain Polling (`< 15 MB` Footprint):**
  Scales polling between `500ms` (active/high pressure) and `2000ms` (idle background).

---

## 🛠️ Tech Stack

- **Backend:** Rust, Tauri v2, Win32 API (`windows-sys`), `sysinfo`, `tokio`
- **Frontend:** React 19, TypeScript, Tailwind CSS v4, Vite 6

---

## 📦 Build from Source

```bash
npm install
npm run build
npx tauri build --bundles nsis
```

The compiled installer will be generated at:
`src-tauri/target/release/bundle/nsis/RAMR_1.0.0_x64-setup.exe`
