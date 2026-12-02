import React, { useState, useEffect, useRef, useMemo, useCallback } from 'react';

// ============================================================================
// TAURI V2 BRIDGE & HARDWARE TELEMETRY TYPES
// ============================================================================

type ResizeDirection =
  | 'East'
  | 'North'
  | 'NorthEast'
  | 'NorthWest'
  | 'South'
  | 'SouthEast'
  | 'SouthWest'
  | 'West';

declare global {
  interface Window {
    __TAURI__?: {
      core?: {
        invoke: <T = unknown>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
      };
      event?: {
        listen: <T = unknown>(
          event: string,
          handler: (event: { payload: T }) => void
        ) => Promise<() => void>;
      };
      window?: {
        getCurrentWindow: () => {
          minimize: () => Promise<void>;
          toggleMaximize?: () => Promise<void>;
          setSize?: (size: { type: 'Logical'; width: number; height: number }) => Promise<void>;
          startResizeDragging?: (direction: ResizeDirection) => Promise<void>;
          close: () => Promise<void>;
        };
      };
    };
  }
}

export type CellState = 0 | 1 | 2; // 0: Free (#1A212C), 1: Active Working Set (#2563EB), 2: Standby Cache (#F59E0B)

export interface DramDieTelemetry {
  id: string;
  channel: 'A' | 'B';
  dimm: 1 | 2;
  index: number;
  bankGroup: string;
  activeMb: number;
  standbyMb: number;
  freeMb: number;
  powerMw: number;
  isIgpuReserved: boolean;
  cells: CellState[];
}

export interface HardwareMemoryInfo {
  totalPhysicalGb: number;
  usablePoolGb: number;
  igpuReservedMb: number;
  speedMt: number;
  formFactor: string;
  smbiosLabel: string;
  usedGb: number;
  freeGb: number;
  usedPercent: number;
  standbyGb: number;
  activeGb: number;
  pmicWattsA: number;
  pmicWattsB: number;
  autoCleanEnabled: boolean;
  trimIntervalSec: number;
  deepCleanIntervalSec: number;
  trimCountdownSec: number;
  deepCleanCountdownSec: number;
  thresholdGb: number;
  emergencyMaxGb: number;
  thresholdEnabled: boolean;
  startWithWindows: boolean;
  lastCleanReclaimedGb: number;
  sessionTotalReclaimedGb: number;
  lastCleanKind: string;
  isGameActive?: boolean;
  shieldedApps?: string[];
  hotkeyRegistered?: boolean;
  updateStatus?: UpdateStatus;
}

export interface UpdateStatus {
  currentVersion: string;
  latestVersion: string;
  updateAvailable: boolean;
  releaseNotes: string;
  downloadUrl: string;
  assetName: string;
  assetSizeMb: number;
  downloading: boolean;
  downloadProgress: number;
  statusText: string;
  githubRepo: string;
}

const TRIM_OPTIONS: { label: string; sec: number }[] = [
  { label: '5s', sec: 5 },
  { label: '10s', sec: 10 },
  { label: '15s', sec: 15 },
  { label: '30s', sec: 30 },
  { label: 'OFF', sec: 0 },
];

const DEEP_OPTIONS: { label: string; sec: number }[] = [
  { label: '1m', sec: 60 },
  { label: '2m', sec: 120 },
  { label: '5m', sec: 300 },
  { label: 'OFF', sec: 0 },
];

const CLEAN_PHASES = [
  'Idle',
  'Trimming Working Sets...',
  'Flushing Standby List...',
  'Compacting System File Cache',
] as const;

function mulberry32(seed: number) {
  return function () {
    let t = (seed += 0x6d2b79f5);
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function recalculateDieStats(die: DramDieTelemetry): DramDieTelemetry {
  let activeCells = 0;
  let standbyCells = 0;
  for (let i = 0; i < 64; i++) {
    if (die.cells[i] === 1) activeCells++;
    else if (die.cells[i] === 2) standbyCells++;
  }
  const cellCapacityMb = 16.0;
  const activeMb = Math.round(activeCells * cellCapacityMb);
  const standbyMb = Math.round(standbyCells * cellCapacityMb);
  const freeMb = Math.max(0, 1024 - activeMb - standbyMb);
  const powerMw = Math.round(115 + activeCells * 3.1 + standbyCells * 1.4);
  return { ...die, activeMb, standbyMb, freeMb, powerMw };
}

function buildDiesFromRealMemory(
  usedGb: number,
  standbyGb: number,
  usablePoolGb: number
): DramDieTelemetry[] {
  const TOTAL_USABLE_CHIPS = 15;
  const TOTAL_USABLE_CELLS = 960;

  const safeUsable = Math.max(1.0, usablePoolGb);
  const activeOnlyGb = Math.max(0, usedGb - standbyGb);

  const blueActiveCells = Math.min(
    TOTAL_USABLE_CELLS,
    Math.max(0, Math.round((activeOnlyGb / safeUsable) * TOTAL_USABLE_CELLS))
  );
  const amberStandbyCells = Math.min(
    TOTAL_USABLE_CELLS - blueActiveCells,
    Math.max(0, Math.round((standbyGb / safeUsable) * TOTAL_USABLE_CELLS))
  );

  const baseBlue = Math.floor(blueActiveCells / TOTAL_USABLE_CHIPS);
  const remBlue = blueActiveCells % TOTAL_USABLE_CHIPS;
  const baseAmber = Math.floor(amberStandbyCells / TOTAL_USABLE_CHIPS);
  const remAmber = amberStandbyCells % TOTAL_USABLE_CHIPS;

  const dies: DramDieTelemetry[] = [];
  const channels: ('A' | 'B')[] = ['A', 'B'];
  let usableChipOrdinal = 0;

  channels.forEach((channel, chIdx) => {
    const dimm = (chIdx + 1) as 1 | 2;
    for (let i = 0; i < 8; i++) {
      const id = `U${i + 1}`;
      const isIgpuReserved = channel === 'B' && i === 7;
      const bankGroup = `BG${i % 4}`;
      const rng = mulberry32((chIdx + 1) * 997 + (i + 1) * 131);

      const cells: CellState[] = new Array(64).fill(0);
      const indices = Array.from({ length: 64 }, (_, k) => k);
      for (let k = indices.length - 1; k > 0; k--) {
        const j = Math.floor(rng() * (k + 1));
        [indices[k], indices[j]] = [indices[j], indices[k]];
      }

      if (isIgpuReserved) {
        for (let k = 0; k < 51; k++) cells[indices[k]] = 1;
      } else {
        const chipBlue = Math.min(64, baseBlue + (usableChipOrdinal < remBlue ? 1 : 0));
        const chipAmber = Math.min(64 - chipBlue, baseAmber + (usableChipOrdinal < remAmber ? 1 : 0));
        for (let k = 0; k < chipBlue; k++) cells[indices[k]] = 1;
        for (let k = chipBlue; k < chipBlue + chipAmber; k++) cells[indices[k]] = 2;
        usableChipOrdinal++;
      }

      dies.push(
        recalculateDieStats({
          id,
          channel,
          dimm,
          index: i + 1,
          bankGroup,
          activeMb: 0,
          standbyMb: 0,
          freeMb: 1024,
          powerMw: 115,
          isIgpuReserved,
          cells,
        })
      );
    }
  });

  return dies;
}

// Deterministic bank-interleaved cell distribution map across 4 chips (64 total cells)
// Rotates across Chip 0, 2, 1, 3 with spatial dispersion to avoid progress-bar sequential filling
const WIDGET_INTERLEAVED_MAP: [number, number][] = (() => {
  const cellDispersion = [
    0, 10, 5, 15,
    3, 9, 6, 12,
    2, 8, 7, 13,
    1, 11, 4, 14
  ];
  const chipPattern = [0, 2, 1, 3];
  
  const map: [number, number][] = [];
  for (let step = 0; step < 16; step++) {
    for (let c = 0; c < 4; c++) {
      const chip = chipPattern[c];
      const cell = cellDispersion[(step + chip * 3) % 16];
      map.push([chip, cell]);
    }
  }
  return map;
})();

function RamrStickMark() {
  return (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" className="shrink-0">
      <rect x="2" y="6" width="20" height="12" rx="2" fill="#0E131B" stroke="#2563EB" strokeWidth="1.5" />
      <rect x="5" y="8" width="3" height="4" rx="0.5" fill="#2563EB" />
      <rect x="9.5" y="8" width="3" height="4" rx="0.5" fill="#2563EB" />
      <rect x="14" y="8" width="3" height="4" rx="0.5" fill="#F59E0B" />
      <rect x="18" y="8" width="2" height="4" rx="0.5" fill="#1E293B" />
      <line x1="4" y1="18" x2="6" y2="18" stroke="#E6C665" strokeWidth="2" strokeLinecap="round" />
      <line x1="8" y1="18" x2="10" y2="18" stroke="#E6C665" strokeWidth="2" strokeLinecap="round" />
      <line x1="12" y1="18" x2="14" y2="18" stroke="#E6C665" strokeWidth="2" strokeLinecap="round" />
      <line x1="16" y1="18" x2="18" y2="18" stroke="#E6C665" strokeWidth="2" strokeLinecap="round" />
    </svg>
  );
}

// ============================================================================
// STANDALONE DDR5 RAM STICK DESKTOP WIDGET
// ============================================================================

export const DesktopWidgetView: React.FC = () => {
  const [hwInfo, setHwInfo] = useState<HardwareMemoryInfo>({
    totalPhysicalGb: 16.0,
    usablePoolGb: 15.2,
    igpuReservedMb: 813,
    speedMt: 4800,
    formFactor: 'SODIMM',
    smbiosLabel: '2×8 GB DDR5-4800 SODIMM',
    usedGb: 7.0,
    freeGb: 8.2,
    usedPercent: 46,
    standbyGb: 0.3,
    activeGb: 6.7,
    pmicWattsA: 1.25,
    pmicWattsB: 1.32,
    autoCleanEnabled: true,
    trimIntervalSec: 5,
    deepCleanIntervalSec: 60,
    trimCountdownSec: 5,
    deepCleanCountdownSec: 60,
    thresholdGb: 7.0,
    emergencyMaxGb: 8.0,
    thresholdEnabled: true,
    startWithWindows: true,
    lastCleanReclaimedGb: 0,
    sessionTotalReclaimedGb: 0,
    lastCleanKind: 'Ready',
  });
  const [expanded, setExpanded] = useState<boolean>(true);
  const [cleaning, setCleaning] = useState<boolean>(false);
  const [cleanLaser, setCleanLaser] = useState<boolean>(false);

  // Restore saved widget screen position on mount
  useEffect(() => {
    (async () => {
      try {
        if (window.__TAURI__?.core?.invoke) {
          const saved = await window.__TAURI__.core.invoke<[number, number] | null>('get_widget_position');
          if (saved) {
            const [sx, sy] = saved;
            const win = window.__TAURI__?.window?.getCurrentWindow();
            if (win?.setSize) {
              // Position restore
              const setPos = (win as any).setPosition;
              if (setPos) await setPos({ type: 'Logical', x: sx, y: sy });
            }
          }
        }
      } catch {}
    })();
  }, []);

  // Magnetic edge-snapping handler on drag end (pointer up)
  const handleDragEnd = async () => {
    try {
      const win = window.__TAURI__?.window?.getCurrentWindow();
      const getPos = (win as any)?.outerPosition;
      if (!getPos) return;
      const pos = await getPos();
      if (!pos) return;

      const screenW = window.screen.availWidth || 1920;
      const screenH = window.screen.availHeight || 1080;
      const w = expanded ? 300 : 52;
      const h = expanded ? 74 : 52;

      let newX = pos.x;
      let newY = pos.y;
      let snapped = false;

      // Magnetic snap within 16px to clean 12px margin
      if (newX < 16) { newX = 12; snapped = true; }
      else if (screenW - (newX + w) < 16) { newX = screenW - w - 12; snapped = true; }

      if (newY < 16) { newY = 12; snapped = true; }
      else if (screenH - (newY + h) < 16) { newY = screenH - h - 12; snapped = true; }

      const setPos = (win as any)?.setPosition;
      if (snapped && setPos) {
        await setPos({ type: 'Logical', x: newX, y: newY });
      }
      if (window.__TAURI__?.core?.invoke) {
        await window.__TAURI__.core.invoke('save_widget_position', { x: newX, y: newY });
      }
    } catch {}
  };

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    (async () => {
      try {
        if (window.__TAURI__?.core?.invoke) {
          const initial = await window.__TAURI__.core.invoke<HardwareMemoryInfo>('get_hardware_memory_info');
          setHwInfo(initial);
        }
        if (window.__TAURI__?.event?.listen) {
          unlisten = await window.__TAURI__.event.listen<HardwareMemoryInfo>('telemetry-frame', (ev) => {
            if (ev.payload) {
              setHwInfo((prev) => {
                if (ev.payload.lastCleanKind !== prev.lastCleanKind && ev.payload.lastCleanReclaimedGb > 0) {
                  setCleanLaser(true);
                  setTimeout(() => setCleanLaser(false), 800);
                }
                return ev.payload;
              });
            }
          });
        }
      } catch {}
    })();
    return () => {
      if (unlisten) unlisten();
    };
  }, []);

  const hasUpdate = Boolean(hwInfo.updateStatus?.updateAvailable);

  useEffect(() => {
    if (!expanded) return;
    const targetH = hasUpdate ? 96 : 74;
    (async () => {
      try {
        if (window.__TAURI__?.core?.invoke) {
          await window.__TAURI__.core.invoke('set_widget_size', { width: 300, height: targetH });
        }
        const win = window.__TAURI__?.window?.getCurrentWindow();
        if (win?.setSize) {
          await win.setSize({ type: 'Logical', width: 300, height: targetH });
        }
      } catch {}
    })();
  }, [expanded, hasUpdate]);

  const toggleExpand = async (e?: React.MouseEvent) => {
    if (e) e.stopPropagation();
    const next = !expanded;
    setExpanded(next);
    const targetW = next ? 300 : 52;
    const targetH = next ? (hasUpdate ? 96 : 74) : 52;
    try {
      if (window.__TAURI__?.core?.invoke) {
        await window.__TAURI__.core.invoke('set_widget_size', { width: targetW, height: targetH });
      }
      const win = window.__TAURI__?.window?.getCurrentWindow();
      if (win?.setSize) {
        await win.setSize({ type: 'Logical', width: targetW, height: targetH });
      }
    } catch {}
  };

  const handleWidgetUpdate = async (e: React.MouseEvent) => {
    e.stopPropagation();
    try {
      await window.__TAURI__?.core?.invoke('install_available_update');
    } catch {}
  };

  const handleDeepClean = async (e?: React.MouseEvent) => {
    if (e) e.stopPropagation();
    if (cleaning) return;
    setCleaning(true);
    setCleanLaser(true);
    try {
      await window.__TAURI__?.core?.invoke('run_deep_purge');
    } catch {}
    setTimeout(() => {
      setCleaning(false);
      setCleanLaser(false);
    }, 700);
  };

  const handleOpenMain = async (e: React.MouseEvent) => {
    e.stopPropagation();
    try {
      await window.__TAURI__?.core?.invoke('open_main_window');
    } catch {}
  };

  const activeOnlyGb = Math.max(0, hwInfo.usedGb - hwInfo.standbyGb);
  const safeUsable = Math.max(1, hwInfo.usablePoolGb);

  // 4 DRAM Silicon chips simulation (each has 16 mini-cells = 64 cells total)
  // Truly interleaved across all 4 chips simultaneously using WIDGET_INTERLEAVED_MAP
  const chips = useMemo(() => {
    const totalCells = 64; // 4 chips * 16 cells
    const activeCells = Math.min(64, Math.round((activeOnlyGb / safeUsable) * totalCells));
    const standbyCells = Math.min(64 - activeCells, Math.round((hwInfo.standbyGb / safeUsable) * totalCells));

    const chipArrays: CellState[][] = [
      new Array(16).fill(0),
      new Array(16).fill(0),
      new Array(16).fill(0),
      new Array(16).fill(0),
    ];

    for (let k = 0; k < activeCells; k++) {
      const [chipIdx, cellIdx] = WIDGET_INTERLEAVED_MAP[k];
      chipArrays[chipIdx][cellIdx] = 1; // Blue active
    }

    for (let k = activeCells; k < activeCells + standbyCells; k++) {
      const [chipIdx, cellIdx] = WIDGET_INTERLEAVED_MAP[k];
      chipArrays[chipIdx][cellIdx] = 2; // Amber standby
    }

    return chipArrays;
  }, [activeOnlyGb, hwInfo.standbyGb, safeUsable]);

  // =========================================================================
  // STATE A: COLLAPSED FLOATING CHIP BUTTON (52 × 52 px)
  // =========================================================================
  if (!expanded) {
    return (
      <div
        data-tauri-drag-region
        onClick={toggleExpand}
        onPointerUp={handleDragEnd}
        title={hasUpdate ? 'There is new update available. Please download.' : 'RAMR Silicon Core (Click to Expand)'}
        className="w-[52px] h-[52px] p-[2px] select-none overflow-hidden bg-transparent cursor-pointer group"
        style={{ fontFamily: 'Inter, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif' }}
      >
        <div
          data-tauri-drag-region
          className={`relative w-full h-full rounded-2xl bg-[#0D1117] border ${
            hasUpdate ? 'border-cyan-400 shadow-[0_0_14px_rgba(34,211,238,0.45)]' : 'border-emerald-500/40'
          } group-hover:border-emerald-400 group-hover:shadow-[0_0_14px_rgba(16,185,129,0.35)] shadow-[0_6px_18px_rgba(0,0,0,0.85)] flex flex-col items-center justify-between p-1.5 transition-all duration-200`}
        >
          {hasUpdate && (
            <span className="absolute top-1 right-1 w-2 h-2 rounded-full bg-cyan-400 animate-ping pointer-events-none" />
          )}
          {cleanLaser && (
            <div className="absolute inset-0 bg-emerald-400/30 animate-pulse pointer-events-none rounded-2xl" />
          )}

          {/* Micro Silicon Die RAM Icon */}
          <div className="pt-0.5 flex items-center justify-center pointer-events-none">
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" className="shrink-0">
              <rect x="3" y="5" width="18" height="14" rx="2.5" fill="#0E141D" stroke="#10B981" strokeWidth="1.5" />
              <rect x="6" y="8" width="3" height="4" rx="0.5" fill="#2563EB" />
              <rect x="10.5" y="8" width="3" height="4" rx="0.5" fill="#2563EB" />
              <rect x="15" y="8" width="3" height="4" rx="0.5" fill="#F59E0B" />
              <line x1="5" y1="19" x2="7" y2="19" stroke="#E6C665" strokeWidth="1.8" strokeLinecap="round" />
              <line x1="9" y1="19" x2="11" y2="19" stroke="#E6C665" strokeWidth="1.8" strokeLinecap="round" />
              <line x1="13" y1="19" x2="15" y2="19" stroke="#E6C665" strokeWidth="1.8" strokeLinecap="round" />
              <line x1="17" y1="19" x2="19" y2="19" stroke="#E6C665" strokeWidth="1.8" strokeLinecap="round" />
            </svg>
          </div>

          {/* Live RAM Percentage */}
          <div className="flex items-center justify-center pointer-events-none">
            <span className="font-mono font-black text-[11px] text-emerald-400 tracking-tight leading-none tabular-nums group-hover:scale-105 transition-transform">
              {hwInfo.usedPercent}%
            </span>
          </div>

          {/* Miniature Gold Pins on bottom */}
          <div className="w-full flex items-center justify-center gap-[2.5px] pb-0.5 pointer-events-none">
            <div className="w-1.5 h-[2px] rounded-[0.5px] bg-gradient-to-b from-[#E6C665] to-[#B8922C]" />
            <div className="w-1.5 h-[2px] rounded-[0.5px] bg-gradient-to-b from-[#E6C665] to-[#B8922C]" />
            <div className="w-1.5 h-[2px] rounded-[0.5px] bg-gradient-to-b from-[#E6C665] to-[#B8922C]" />
            <div className="w-1.5 h-[2px] rounded-[0.5px] bg-gradient-to-b from-[#E6C665] to-[#B8922C]" />
          </div>
        </div>
      </div>
    );
  }

  // =========================================================================
  // STATE B: EXPANDED DDR5 RAM STICK BAR (300 × 74 px, ZERO DROPDOWN)
  // =========================================================================
  return (
    <div
      data-tauri-drag-region
      onPointerUp={handleDragEnd}
      className="h-screen w-screen p-[1px] select-none overflow-hidden bg-transparent"
      style={{ fontFamily: 'Inter, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif' }}
    >
      <div
        data-tauri-drag-region
        className="relative h-full w-full rounded-[8px] bg-[#0A0D12] border border-[#263142] hover:border-emerald-500/50 shadow-[0_10px_26px_rgba(0,0,0,0.95)] flex flex-col justify-between overflow-hidden transition-colors"
      >
        {/* Left & Right Gold Semicircular Notches */}
        <div className="absolute left-0 top-1/2 -translate-y-1/2 w-[3px] h-[12px] bg-[#000000] border-r border-t border-b border-[#E6C665] rounded-r-full z-20 pointer-events-none" />
        <div className="absolute right-0 top-1/2 -translate-y-1/2 w-[3px] h-[12px] bg-[#000000] border-l border-t border-b border-[#E6C665] rounded-l-full z-20 pointer-events-none" />

        {/* Photonic Emerald Sweep Beam on Purge */}
        {cleanLaser && (
          <div className="absolute inset-0 bg-gradient-to-r from-transparent via-emerald-400/40 to-transparent pointer-events-none animate-[pulse_0.6s_ease-out] z-30" />
        )}

        {/* TOP ROW: Live Telemetry + Clean + Open App + Collapse */}
        <div className="pt-1.5 px-3 flex items-center justify-between" data-tauri-drag-region>
          <div className="flex items-center gap-1.5" data-tauri-drag-region>
            <span className="font-mono font-bold text-[14px] text-white tracking-tight leading-none tabular-nums">
              {hwInfo.usedGb.toFixed(2)} GB
            </span>
            <span className="px-1.5 py-[0.5px] text-[9.5px] font-mono font-bold bg-blue-500/20 text-blue-300 border border-blue-500/40 rounded-full tabular-nums leading-none">
              {hwInfo.usedPercent}%
            </span>
            <span className="font-mono font-bold text-[12px] text-emerald-400 tracking-tight leading-none tabular-nums ml-1">
              {hwInfo.freeGb.toFixed(2)} GB FREE
            </span>
          </div>

          <div className="flex items-center gap-1.5">
            {/* Instant Deep Clean Pill Button */}
            <button
              type="button"
              onClick={handleDeepClean}
              disabled={cleaning}
              title="Instant Deep Clean"
              className={`px-2 py-[2px] rounded text-[10px] font-mono font-bold transition-all cursor-pointer flex items-center gap-1 ${
                cleaning
                  ? 'bg-emerald-500/30 text-emerald-300 border border-emerald-400 animate-pulse'
                  : 'bg-emerald-500/15 hover:bg-emerald-500/25 active:scale-95 text-emerald-300 border border-emerald-500/40'
              }`}
            >
              <span>⚡</span>
              <span>{cleaning ? 'CLEANING' : 'CLEAN'}</span>
            </button>

            {/* Direct Open App ↗ Button */}
            <button
              type="button"
              onClick={handleOpenMain}
              title="Open RAMR Studio"
              className="w-5 h-5 rounded flex items-center justify-center text-[11px] font-mono text-[#94A3B8] hover:text-white hover:bg-[#202735] active:scale-90 transition-all cursor-pointer"
            >
              ↗
            </button>

            {/* Collapse to Floating Chip Button */}
            <button
              type="button"
              onClick={toggleExpand}
              title="Collapse to Chip"
              className="w-5 h-5 rounded flex items-center justify-center text-[12px] font-mono font-bold text-[#94A3B8] hover:text-white hover:bg-[#202735] active:scale-90 transition-all cursor-pointer"
            >
              −
            </button>
          </div>
        </div>

        {/* MIDDLE ROW: 4 Interleaved DRAM Silicon Chips (16 cells each) */}
        <div className="px-3 flex items-center justify-between gap-1.5 my-0.5" data-tauri-drag-region>
          {chips.map((chipCells, chipIdx) => (
            <div
              key={chipIdx}
              className="flex-1 h-[17px] rounded-[2px] bg-[#10141D] border border-[#252E3E] p-[1px] grid grid-cols-4 grid-rows-4 gap-[0.5px]"
            >
              {chipCells.map((st, i) => (
                <div
                  key={i}
                  className={`rounded-[0.5px] transition-colors duration-300 ${
                    st === 1
                      ? 'bg-[#2563EB] shadow-[0_0_2px_#2563EB]'
                      : st === 2
                      ? 'bg-[#F59E0B] shadow-[0_0_2px_#F59E0B]'
                      : 'bg-[#181F2B]'
                  }`}
                />
              ))}
            </div>
          ))}
        </div>

        {/* UPDATE AVAILABLE NOTIFICATION BAR (WIDGET) */}
        {hasUpdate && (
          <div className="mx-2 mb-0.5 px-2 py-[2px] rounded bg-cyan-500/15 border border-cyan-400/50 flex items-center justify-between gap-1.5">
            <span className="text-[8.5px] font-mono font-semibold text-cyan-200 truncate">
              {hwInfo.updateStatus?.downloading
                ? hwInfo.updateStatus.statusText
                : 'There is new update available. Please download.'}
            </span>
            <button
              type="button"
              onClick={handleWidgetUpdate}
              disabled={hwInfo.updateStatus?.downloading}
              className="shrink-0 px-1.5 py-[1px] rounded bg-cyan-400 text-[#090C10] font-mono font-bold text-[8px] hover:bg-cyan-300 active:scale-95 cursor-pointer disabled:opacity-60"
            >
              {hwInfo.updateStatus?.downloading ? '...' : '⬇ Update'}
            </button>
          </div>
        )}

        {/* BOTTOM ROW: Realistic Beveled Gold Contact Pins with DDR5 Notch */}
        <div className="h-[6px] w-full bg-[#0D1017] px-2 flex items-center justify-between border-t border-[#1C2330]" data-tauri-drag-region>
          <div className="flex-1 flex justify-between px-0.5">
            {Array.from({ length: 38 }).map((_, i) => (
              <div
                key={i}
                className={`w-[2px] h-[4px] rounded-[0.5px] ${
                  i === 21 ? 'opacity-0' : 'bg-gradient-to-b from-[#E6C665] to-[#B8922C]'
                }`}
              />
            ))}
          </div>
        </div>
      </div>
    </div>
  );
};

// ============================================================================
// MAIN APPLICATION — RAMR PRECISION MEMORY INSTRUMENT
// ============================================================================

export function App() {
  const isWidgetWindow =
    typeof window !== 'undefined' &&
    new URLSearchParams(window.location.search).get('window') === 'widget';

  if (isWidgetWindow) {
    return <DesktopWidgetView />;
  }

  const [theme, setTheme] = useState<'ceramic' | 'graphite'>('graphite');
  const isDark = theme === 'graphite';
  const [showSettings, setShowSettings] = useState<boolean>(false);
  const [repoInput, setRepoInput] = useState<string>('');
  const [checkingUpdate, setCheckingUpdate] = useState<boolean>(false);

  const [hoveredDieKey, setHoveredDieKey] = useState<string | null>(null);
  const [sweepProgress, setSweepProgress] = useState<number | null>(null);
  const [cleanPhaseIdx, setCleanPhaseIdx] = useState<number>(0);
  const [shimmerPhase, setShimmerPhase] = useState<number>(0);

  const [customTrimInput, setCustomTrimInput] = useState<string>('5');
  const [customDeepInput, setCustomDeepInput] = useState<string>('60');

  const [hwInfo, setHwInfo] = useState<HardwareMemoryInfo>({
    totalPhysicalGb: 16.0,
    usablePoolGb: 15.2,
    igpuReservedMb: 813,
    speedMt: 4800,
    formFactor: 'SODIMM',
    smbiosLabel: '2×8 GB DDR5-4800 SODIMM',
    usedGb: 7.0,
    freeGb: 8.2,
    usedPercent: 46,
    standbyGb: 0.3,
    activeGb: 6.7,
    pmicWattsA: 1.25,
    pmicWattsB: 1.32,
    autoCleanEnabled: true,
    trimIntervalSec: 5,
    deepCleanIntervalSec: 60,
    trimCountdownSec: 5,
    deepCleanCountdownSec: 60,
    thresholdGb: 7.0,
    emergencyMaxGb: 8.0,
    thresholdEnabled: true,
    startWithWindows: true,
    lastCleanReclaimedGb: 0,
    sessionTotalReclaimedGb: 0,
    lastCleanKind: 'Ready',
  });

  const [pressureHistory, setPressureHistory] = useState<number[]>(() => new Array(60).fill(0));
  const [cleanPulses, setCleanPulses] = useState<boolean[]>(() => new Array(60).fill(false));
  const pendingPulseRef = useRef<boolean>(false);
  const lastSeenReclaimKindRef = useRef<string>('Ready');

  const triggerSweepWave = useCallback(() => {
    const duration = 620;
    const start = performance.now();
    const step = (now: number) => {
      const t = Math.min(1, (now - start) / duration);
      setSweepProgress(t);
      if (t < 1) requestAnimationFrame(step);
      else setSweepProgress(null);
    };
    requestAnimationFrame(step);
  }, []);

  const dies = useMemo(
    () => buildDiesFromRealMemory(hwInfo.usedGb, hwInfo.standbyGb, hwInfo.usablePoolGb),
    [hwInfo.usedGb, hwInfo.standbyGb, hwInfo.usablePoolGb]
  );

  const dimmADies = useMemo(() => dies.filter((d) => d.channel === 'A'), [dies]);
  const dimmBDies = useMemo(() => dies.filter((d) => d.channel === 'B'), [dies]);
  const hoveredDie = useMemo(
    () => dies.find((d) => `${d.channel}-${d.id}` === hoveredDieKey) ?? null,
    [dies, hoveredDieKey]
  );

  useEffect(() => {
    let unlisten: (() => void) | undefined;

    const applyInfo = (info: HardwareMemoryInfo) => {
      setHwInfo(info);
      if (info.updateStatus?.githubRepo) {
        setRepoInput((prev) => (prev === '' ? info.updateStatus!.githubRepo : prev));
      }
      setShimmerPhase((p) => (p + 1) % 11);

      if (info.lastCleanKind !== lastSeenReclaimKindRef.current && info.lastCleanReclaimedGb > 0) {
        lastSeenReclaimKindRef.current = info.lastCleanKind;
        pendingPulseRef.current = true;
        triggerSweepWave();
      }

      setPressureHistory((prev) => {
        const next = [...prev.slice(1), info.usedPercent];
        return next;
      });

      setCleanPulses((prev) => {
        const hasPulse = pendingPulseRef.current;
        pendingPulseRef.current = false;
        return [...prev.slice(1), hasPulse];
      });
    };

    (async () => {
      try {
        if (window.__TAURI__?.core?.invoke) {
          const initial = await window.__TAURI__.core.invoke<HardwareMemoryInfo>('get_hardware_memory_info');
          applyInfo(initial);
        }
        if (window.__TAURI__?.event?.listen) {
          unlisten = await window.__TAURI__.event.listen<HardwareMemoryInfo>('telemetry-frame', (ev) => {
            if (ev.payload) applyInfo(ev.payload);
          });
        }
      } catch {}
    })();

    return () => {
      if (unlisten) unlisten();
    };
  }, [triggerSweepWave]);

  const syncConfig = useCallback(
    async (trimSec: number, deepSec: number, thresholdGb: number, enabled: boolean) => {
      const clampedThresh = Math.round(Math.max(2.0, Math.min(14.5, thresholdGb)) * 10) / 10;
      setHwInfo((prev) => ({
        ...prev,
        trimIntervalSec: trimSec,
        deepCleanIntervalSec: deepSec,
        thresholdGb: clampedThresh,
        emergencyMaxGb: Math.round((clampedThresh + 1.0) * 10) / 10,
        thresholdEnabled: enabled,
        autoCleanEnabled: trimSec > 0 || deepSec > 0 || enabled,
      }));

      try {
        if (window.__TAURI__?.core?.invoke) {
          const updated = await window.__TAURI__.core.invoke<HardwareMemoryInfo>('update_sweep_config', {
            trimIntervalSec: trimSec,
            deepCleanIntervalSec: deepSec,
            thresholdGb: clampedThresh,
            thresholdEnabled: enabled,
          });
          setHwInfo(updated);
        }
      } catch {}
    },
    []
  );

  const triggerDeepClean = async () => {
    if (cleanPhaseIdx !== 0) return;
    setCleanPhaseIdx(1);
    triggerSweepWave();

    const t1 = setTimeout(() => setCleanPhaseIdx(2), 350);
    const t2 = setTimeout(() => setCleanPhaseIdx(3), 700);

    try {
      if (window.__TAURI__?.core?.invoke) {
        await window.__TAURI__.core.invoke('run_deep_purge');
      }
    } catch {}

    setTimeout(() => {
      clearTimeout(t1);
      clearTimeout(t2);
      setCleanPhaseIdx(0);
    }, 1100);
  };

  const handleToggleStartup = useCallback(async () => {
    const next = !hwInfo.startWithWindows;
    setHwInfo((prev) => ({ ...prev, startWithWindows: next }));
    try {
      if (window.__TAURI__?.core?.invoke) {
        const updated = await window.__TAURI__.core.invoke<HardwareMemoryInfo>('set_start_with_windows', {
          enabled: next,
        });
        setHwInfo(updated);
      }
    } catch {}
  }, [hwInfo.startWithWindows]);

  const handleMinimizeWindow = async () => {
    try {
      await window.__TAURI__?.window?.getCurrentWindow()?.minimize();
    } catch {}
  };

  const handleMaximizeWindow = async () => {
    try {
      await window.__TAURI__?.window?.getCurrentWindow()?.toggleMaximize?.();
    } catch {}
  };

  const handleCloseWindow = async () => {
    try {
      await window.__TAURI__?.window?.getCurrentWindow()?.close();
    } catch {}
  };

  const startResize = (dir: ResizeDirection) => {
    try {
      window.__TAURI__?.window?.getCurrentWindow()?.startResizeDragging?.(dir);
    } catch {}
  };

  const formatMmSs = (sec: number) => `${Math.floor(sec / 60)}:${String(sec % 60).padStart(2, '0')}`;

  const totalPhys = Math.max(1, hwInfo.totalPhysicalGb);
  const activeOnlyGb = Math.max(0, hwInfo.usedGb - hwInfo.standbyGb);
  const activeBarPct = Math.min(100, (activeOnlyGb / totalPhys) * 100);
  const standbyBarPct = Math.min(100 - activeBarPct, (hwInfo.standbyGb / totalPhys) * 100);
  const freeBarPct = Math.max(0, Math.min(100 - activeBarPct - standbyBarPct, (hwInfo.freeGb / totalPhys) * 100));

  const thresholdPct = Math.round((hwInfo.thresholdGb / Math.max(1, hwInfo.usablePoolGb)) * 100);

  return (
    <div
      className={`relative h-screen w-screen overflow-hidden flex flex-col justify-between p-3.5 gap-2.5 select-none transition-colors duration-200 ${
        isDark ? 'bg-[#111215] text-[#F2F3F5]' : 'bg-[#F3F2EE] text-[#121316]'
      }`}
      style={{ fontFamily: 'Inter, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif' }}
    >
      {/* FRAMELESS WINDOW RESIZE HANDLES */}
      <div onMouseDown={() => startResize('North')} className="fixed top-0 left-2 right-2 h-1 cursor-ns-resize z-50" />
      <div onMouseDown={() => startResize('South')} className="fixed bottom-0 left-2 right-2 h-1 cursor-ns-resize z-50" />
      <div onMouseDown={() => startResize('West')} className="fixed left-0 top-2 bottom-2 w-1 cursor-ew-resize z-50" />
      <div onMouseDown={() => startResize('East')} className="fixed right-0 top-2 bottom-2 w-1 cursor-ew-resize z-50" />
      <div onMouseDown={() => startResize('SouthEast')} className="fixed bottom-0 right-0 w-3 h-3 cursor-nwse-resize z-50" />

      {/* TOP HEADER */}
      <header
        data-tauri-drag-region
        className={`h-[40px] shrink-0 px-3.5 rounded-xl flex items-center justify-between border ${
          isDark ? 'bg-[#181A1F] border-[#272A32]' : 'bg-[#FFFFFF] border-[#E0DFD8]'
        }`}
      >
        <div className="flex items-center gap-2.5" data-tauri-drag-region>
          <div className="flex items-center gap-2">
            <RamrStickMark />
            <span className="text-[13px] font-bold tracking-[0.18em]">RAMR</span>
          </div>
          <div
            title={`${hwInfo.smbiosLabel} • ${hwInfo.usablePoolGb.toFixed(1)} GB USABLE • ${Math.round(hwInfo.igpuReservedMb)} MB iGPU RSV`}
            className={`hidden md:flex items-center gap-2 px-2.5 py-0.5 rounded-full border text-[9.5px] font-mono ${
              isDark ? 'bg-[#111215] border-[#272A32] text-[#A1A8B3]' : 'bg-[#F3F2EE] border-[#E0DFD8] text-[#4B4E57]'
            }`}
          >
            <span className="w-1.5 h-1.5 rounded-full bg-emerald-500" />
            <span>
              {hwInfo.usablePoolGb.toFixed(1)} GB DDR5-4800 • {Math.round(hwInfo.igpuReservedMb)} MB iGPU
            </span>
          </div>

          <div
            title="Active Foreground Window is 100% Stutter-Protected"
            className={`flex items-center gap-1.5 px-2.5 py-0.5 rounded-full border text-[9px] font-mono ${
              isDark ? 'bg-[#111215] border-[#272A32] text-emerald-400' : 'bg-[#F3F2EE] border-[#E0DFD8] text-emerald-600'
            }`}
          >
            <span className="w-1.5 h-1.5 rounded-full bg-emerald-400 shadow-[0_0_6px_#10B981]" />
            <span>FOCUS SHIELD: ACTIVE</span>
          </div>

          <div
            title="Fullscreen DirectX/Vulkan Game Detection (Trims Paused During Gameplay)"
            className={`flex items-center gap-1.5 px-2 py-0.5 rounded-full border text-[9px] font-mono ${
              hwInfo.isGameActive
                ? 'bg-amber-500/15 border-amber-500/40 text-amber-300 animate-pulse font-bold'
                : isDark
                ? 'bg-[#111215] border-[#272A32] text-[#88909C]'
                : 'bg-[#F3F2EE] border-[#E0DFD8] text-[#686B73]'
            }`}
          >
            <span className={`w-1.5 h-1.5 rounded-full ${hwInfo.isGameActive ? 'bg-amber-400' : 'bg-[#64748B]'}`} />
            <span>GAME GUARD: {hwInfo.isGameActive ? 'PAUSED' : 'STANDBY'}</span>
          </div>

          <div
            title="Global Hotkey: Press Ctrl + Alt + R from inside any app/game to trigger instant 2-pass deep clean"
            className={`hidden lg:flex items-center gap-1.5 px-2 py-0.5 rounded-full border text-[9px] font-mono ${
              isDark ? 'bg-[#111215] border-[#272A32] text-cyan-300' : 'bg-[#F3F2EE] border-[#E0DFD8] text-cyan-600'
            }`}
          >
            <span>⚡ Ctrl+Alt+R</span>
          </div>
        </div>

        <div className="flex items-center gap-2">
          {/* Start with Windows Toggle */}
          <button
            type="button"
            onClick={handleToggleStartup}
            className={`px-2.5 py-0.5 rounded-full border text-[9px] font-mono cursor-pointer transition-colors ${
              hwInfo.startWithWindows
                ? 'bg-blue-500/15 border-blue-500/50 text-blue-300 font-semibold'
                : isDark
                ? 'bg-[#111215] border-[#272A32] text-[#88909C]'
                : 'bg-[#F3F2EE] border-[#E0DFD8] text-[#686B73]'
            }`}
          >
            Startup: {hwInfo.startWithWindows ? 'ON' : 'OFF'}
          </button>

          {/* Settings Screen Toggle */}
          <button
            type="button"
            onClick={() => setShowSettings((s) => !s)}
            className={`relative px-2.5 py-0.5 rounded-full border text-[9.5px] font-mono cursor-pointer transition-colors flex items-center gap-1.5 ${
              showSettings
                ? 'bg-cyan-500/20 border-cyan-400/60 text-cyan-300 font-semibold'
                : isDark
                ? 'bg-[#111215] border-[#272A32] text-[#CBD5E1] hover:border-cyan-500/50'
                : 'bg-[#F3F2EE] border-[#E0DFD8] text-[#4B4E57] hover:border-cyan-500/50'
            }`}
          >
            <span>⚙</span>
            <span>{showSettings ? 'Back to Studio' : 'Settings'}</span>
            {hwInfo.updateStatus?.updateAvailable && (
              <span className="w-1.5 h-1.5 rounded-full bg-cyan-400 animate-ping" />
            )}
          </button>

          {/* Theme Switcher */}
          <div
            className={`flex items-center p-0.5 rounded-full border text-[9.5px] font-mono ${
              isDark ? 'bg-[#111215] border-[#272A32]' : 'bg-[#F3F2EE] border-[#E0DFD8]'
            }`}
          >
            <button
              type="button"
              onClick={() => setTheme('ceramic')}
              className={`px-2 py-0.5 rounded-full cursor-pointer ${
                !isDark ? 'bg-[#FFFFFF] text-[#121316] font-semibold' : 'text-[#88909C]'
              }`}
            >
              Ceramic
            </button>
            <button
              type="button"
              onClick={() => setTheme('graphite')}
              className={`px-2 py-0.5 rounded-full cursor-pointer ${
                isDark ? 'bg-[#252830] text-[#F2F3F5] font-semibold' : 'text-[#686B73]'
              }`}
            >
              Graphite
            </button>
          </div>

          <div className={`h-4 w-[1px] mx-0.5 ${isDark ? 'bg-[#272A32]' : 'bg-[#E0DFD8]'}`} />

          <div className="flex items-center gap-1">
            <button
              type="button"
              onClick={handleMinimizeWindow}
              aria-label="Minimize Window"
              className={`w-6 h-6 rounded flex items-center justify-center text-xs font-mono cursor-pointer ${
                isDark ? 'text-[#94A3B8] hover:bg-[#252830] hover:text-white' : 'text-[#52555E] hover:bg-[#E7E6E0]'
              }`}
            >
              —
            </button>
            <button
              type="button"
              onClick={handleMaximizeWindow}
              aria-label="Maximize or Restore Window"
              className={`w-6 h-6 rounded flex items-center justify-center text-[11px] font-mono cursor-pointer ${
                isDark ? 'text-[#94A3B8] hover:bg-[#252830] hover:text-white' : 'text-[#52555E] hover:bg-[#E7E6E0]'
              }`}
            >
              □
            </button>
            <button
              type="button"
              onClick={handleCloseWindow}
              aria-label="Hide to Tray"
              className={`w-6 h-6 rounded flex items-center justify-center text-sm font-mono cursor-pointer ${
                isDark ? 'text-[#94A3B8] hover:bg-red-500/20 hover:text-red-400' : 'text-[#52555E] hover:bg-red-500/15'
              }`}
            >
              ×
            </button>
          </div>
        </div>
      </header>

      {/* MAIN SCREEN UPDATE NOTIFICATION BANNER */}
      {hwInfo.updateStatus?.updateAvailable && (
        <div className="shrink-0 px-3.5 py-2 rounded-xl bg-gradient-to-r from-cyan-500/15 via-emerald-500/10 to-blue-500/15 border border-cyan-400/50 flex items-center justify-between gap-3">
          <div className="flex items-center gap-2.5">
            <span className="w-2 h-2 rounded-full bg-cyan-400 animate-pulse" />
            <span className="text-[11px] font-mono font-bold text-cyan-200">
              There is new update available (v{hwInfo.updateStatus.latestVersion}). Please download.
            </span>
            {hwInfo.updateStatus.assetSizeMb > 0 && (
              <span className="text-[9.5px] font-mono text-cyan-300/80">
                ({hwInfo.updateStatus.assetName} • {hwInfo.updateStatus.assetSizeMb.toFixed(2)} MB)
              </span>
            )}
          </div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => setShowSettings(true)}
              className="px-2.5 py-1 rounded-lg border border-cyan-400/40 text-cyan-200 text-[10px] font-mono hover:bg-cyan-500/20 cursor-pointer"
            >
              Details
            </button>
            <button
              type="button"
              disabled={hwInfo.updateStatus.downloading}
              onClick={async () => {
                try {
                  await window.__TAURI__?.core?.invoke('install_available_update');
                } catch {}
              }}
              className="px-3 py-1 rounded-lg bg-cyan-400 hover:bg-cyan-300 text-[#090C10] text-[10px] font-mono font-bold cursor-pointer disabled:opacity-60"
            >
              {hwInfo.updateStatus.downloading ? hwInfo.updateStatus.statusText : '⬇ Download & Restart'}
            </button>
          </div>
        </div>
      )}

      {showSettings ? (
        <main className="flex-1 min-h-0 flex flex-col gap-3 overflow-y-auto">
          <div className="grid grid-cols-12 gap-3 flex-1 min-h-0">
            {/* SOFTWARE UPDATE PANEL */}
            <div className={`col-span-7 rounded-xl p-4 border flex flex-col justify-between gap-3 ${isDark ? 'bg-[#181A1F] border-[#272A32]' : 'bg-[#FFFFFF] border-[#E0DFD8]'}`}>
              <div className="flex flex-col gap-3">
                <div className="flex items-center justify-between border-b border-[#272A32]/70 pb-2.5">
                  <div>
                    <h2 className="text-[14px] font-bold tracking-wide">Software Updates (GitHub Auto-Updater)</h2>
                    <p className="text-[10.5px] font-mono text-[#88909C]">
                      Automatically detects new GitHub Releases, downloads installer, and restarts RAMR
                    </p>
                  </div>
                  <span className="px-2.5 py-0.5 rounded-full bg-emerald-500/15 border border-emerald-500/40 text-emerald-300 text-[10px] font-mono font-bold">
                    v{hwInfo.updateStatus?.currentVersion || '1.0.0'}
                  </span>
                </div>

                {/* GitHub Repo Input */}
                <div className="flex flex-col gap-1.5">
                  <label className="text-[10px] font-mono font-semibold text-[#94A3B8]">
                    GITHUB REPOSITORY (owner/repo)
                  </label>
                  <div className="flex items-center gap-2">
                    <input
                      type="text"
                      value={repoInput}
                      onChange={(e) => setRepoInput(e.target.value)}
                      placeholder="username/RAMR"
                      className={`flex-1 px-3 py-1.5 rounded-lg border text-[11px] font-mono outline-none ${
                        isDark
                          ? 'bg-[#111215] border-[#272A32] text-white focus:border-cyan-400'
                          : 'bg-[#F7F6F2] border-[#D1D5DB] text-black focus:border-cyan-500'
                      }`}
                    />
                    <button
                      type="button"
                      onClick={async () => {
                        setCheckingUpdate(true);
                        try {
                          await window.__TAURI__?.core?.invoke('set_github_repo', { repo: repoInput });
                        } catch {}
                        setCheckingUpdate(false);
                      }}
                      className="px-3 py-1.5 rounded-lg bg-[#252830] hover:bg-[#323642] text-white text-[10.5px] font-mono font-semibold cursor-pointer"
                    >
                      Save & Check
                    </button>
                  </div>
                </div>

                {/* Update Status Card */}
                <div className={`p-3.5 rounded-xl border flex flex-col gap-2.5 ${
                  hwInfo.updateStatus?.updateAvailable
                    ? 'bg-cyan-500/10 border-cyan-400/50'
                    : isDark
                    ? 'bg-[#111215] border-[#272A32]'
                    : 'bg-[#F7F6F2] border-[#E0DFD8]'
                }`}>
                  <div className="flex items-center justify-between">
                    <div className="flex items-center gap-2">
                      <span className={`w-2 h-2 rounded-full ${hwInfo.updateStatus?.updateAvailable ? 'bg-cyan-400 animate-ping' : 'bg-emerald-400'}`} />
                      <span className="text-[12px] font-mono font-bold">
                        {hwInfo.updateStatus?.statusText || 'Up to date'}
                      </span>
                    </div>
                    <button
                      type="button"
                      disabled={checkingUpdate}
                      onClick={async () => {
                        setCheckingUpdate(true);
                        try {
                          await window.__TAURI__?.core?.invoke('check_for_updates');
                        } catch {}
                        setCheckingUpdate(false);
                      }}
                      className="px-2.5 py-1 rounded-lg border border-[#323949] hover:border-cyan-400 text-[10px] font-mono cursor-pointer disabled:opacity-50"
                    >
                      {checkingUpdate ? 'Checking...' : '↻ Check Now'}
                    </button>
                  </div>

                  {hwInfo.updateStatus?.updateAvailable && (
                    <>
                      <div className="text-[10.5px] font-mono text-[#CBD5E1] whitespace-pre-wrap max-h-[110px] overflow-y-auto p-2 rounded bg-black/30 border border-white/10">
                        {hwInfo.updateStatus.releaseNotes || `New release v${hwInfo.updateStatus.latestVersion} is ready to install.`}
                      </div>

                      {hwInfo.updateStatus.downloading && (
                        <div className="w-full h-2 rounded-full bg-[#1E2533] overflow-hidden">
                          <div
                            className="h-full bg-gradient-to-r from-cyan-400 to-emerald-400 transition-all duration-300"
                            style={{ width: `${hwInfo.updateStatus.downloadProgress || 45}%` }}
                          />
                        </div>
                      )}

                      <button
                        type="button"
                        disabled={hwInfo.updateStatus.downloading}
                        onClick={async () => {
                          try {
                            await window.__TAURI__?.core?.invoke('install_available_update');
                          } catch {}
                        }}
                        className="w-full py-2 rounded-lg bg-gradient-to-r from-cyan-400 to-emerald-400 hover:opacity-95 text-[#090C10] font-mono font-bold text-[11.5px] cursor-pointer disabled:opacity-60"
                      >
                        {hwInfo.updateStatus.downloading
                          ? hwInfo.updateStatus.statusText
                          : `⬇ Download v${hwInfo.updateStatus.latestVersion} & Auto-Restart`}
                      </button>
                    </>
                  )}
                </div>
              </div>

              <div className="text-[9.5px] font-mono text-[#64748B] flex items-center justify-between pt-2 border-t border-[#272A32]/60">
                <span>Silent NSIS Installer (/S) • Automatic Relaunch</span>
                <span>Zero Manual Re-install</span>
              </div>
            </div>

            {/* SYSTEM & PROTECTION SETTINGS */}
            <div className={`col-span-5 rounded-xl p-4 border flex flex-col justify-between gap-3 ${isDark ? 'bg-[#181A1F] border-[#272A32]' : 'bg-[#FFFFFF] border-[#E0DFD8]'}`}>
              <div className="flex flex-col gap-3">
                <div className="border-b border-[#272A32]/70 pb-2.5">
                  <h2 className="text-[14px] font-bold tracking-wide">System & Protection</h2>
                  <p className="text-[10.5px] font-mono text-[#88909C]">
                    Startup, Hotkey, and Process Shield configuration
                  </p>
                </div>

                <div className={`p-3 rounded-xl border flex items-center justify-between ${isDark ? 'bg-[#111215] border-[#272A32]' : 'bg-[#F7F6F2] border-[#E0DFD8]'}`}>
                  <div>
                    <div className="text-[11px] font-mono font-bold">Start with Windows (Silent Boot)</div>
                    <div className="text-[9.5px] font-mono text-[#88909C]">Task Scheduler /RL HIGHEST bypass</div>
                  </div>
                  <button
                    type="button"
                    onClick={handleToggleStartup}
                    className={`px-3 py-1 rounded-lg font-mono text-[10px] font-bold cursor-pointer ${
                      hwInfo.startWithWindows
                        ? 'bg-emerald-500/20 border border-emerald-500/50 text-emerald-300'
                        : 'bg-[#20242C] text-[#88909C]'
                    }`}
                  >
                    {hwInfo.startWithWindows ? 'ENABLED' : 'DISABLED'}
                  </button>
                </div>

                <div className={`p-3 rounded-xl border flex flex-col gap-2 ${isDark ? 'bg-[#111215] border-[#272A32]' : 'bg-[#F7F6F2] border-[#E0DFD8]'}`}>
                  <div className="text-[11px] font-mono font-bold">Active Engine Protections</div>
                  <div className="text-[10px] font-mono text-emerald-400">✓ Focus Shield: Active Foreground Protected</div>
                  <div className="text-[10px] font-mono text-emerald-400">✓ Chrome Multi-Process Background Trimmer</div>
                  <div className="text-[10px] font-mono text-emerald-400">✓ Fullscreen Game Guard (Auto-Pause)</div>
                  <div className="text-[10px] font-mono text-cyan-300">⚡ Global Deep Clean Hotkey: Ctrl + Alt + R</div>
                </div>
              </div>

              <button
                type="button"
                onClick={() => setShowSettings(false)}
                className="w-full py-2 rounded-lg border border-[#323949] hover:border-emerald-400 text-[11px] font-mono font-bold cursor-pointer"
              >
                ← Return to Memory Studio
              </button>
            </div>
          </div>
        </main>
      ) : (
        <>
      {/* UPPER SECTION — DUAL-CHANNEL DDR5 SODIMM MODULES */}
      <section
        className="relative flex-[42] min-h-[215px] rounded-xl flex flex-col justify-between px-4 py-2 bg-[#0E1218] border border-[#232833] overflow-hidden"
        style={{
          backgroundImage: 'radial-gradient(circle at 50% 48%, rgba(26, 35, 48, 0.55) 0%, rgba(14, 18, 24, 0.96) 78%)',
        }}
      >
        <div className="flex items-center justify-between text-[9px] font-mono tracking-[0.1em] text-[#64748B]">
          <span>DUAL-CHANNEL 4800 MT/S • 960 SILICON CELLS (1:1 PROPORTION)</span>
          <div className="px-3 py-0.5 rounded-full bg-[#151B24] border border-[#263040] text-[9.5px] font-mono text-[#E2E8F0] tabular-nums">
            {hoveredDie ? (
              <span>
                <span className="text-emerald-400 font-semibold">
                  CH {hoveredDie.channel} • {hoveredDie.id} ({hoveredDie.bankGroup})
                </span>
                {' | '}
                <span className="text-blue-400">ACT {hoveredDie.activeMb}MB</span>
                {' • '}
                <span className="text-amber-400">CACHE {hoveredDie.standbyMb}MB</span>
                {' • '}
                <span>FREE {hoveredDie.freeMb}MB</span>
              </span>
            ) : (
              <span className="text-[#94A3B8]">
                15 USABLE DRAM + 1 iGPU • <span className="text-blue-400">■ ACTIVE</span>{' '}
                <span className="text-amber-400">■ STANDBY</span>{' '}
                <span className="text-slate-400">■ FREE</span> • HOVER DIE TO INSPECT
              </span>
            )}
          </div>
          <span className="tabular-nums">ALLOC: {hwInfo.usedPercent}%</span>
        </div>

        <div className="flex-1 min-h-0 flex items-center justify-center gap-5">
          <SodimmModule
            channel="A"
            dimmNumber={1}
            dies={dimmADies}
            hoveredDieKey={hoveredDieKey}
            onHoverDie={(die) => setHoveredDieKey(die ? `${die.channel}-${die.id}` : null)}
            sweepProgress={sweepProgress}
            pmicWatts={hwInfo.pmicWattsA}
            shimmerPhase={shimmerPhase}
          />
          <SodimmModule
            channel="B"
            dimmNumber={2}
            dies={dimmBDies}
            hoveredDieKey={hoveredDieKey}
            onHoverDie={(die) => setHoveredDieKey(die ? `${die.channel}-${die.id}` : null)}
            sweepProgress={sweepProgress}
            pmicWatts={hwInfo.pmicWattsB}
            shimmerPhase={shimmerPhase}
          />
        </div>
      </section>

      {/* LOWER CONSOLE */}
      <footer
        className={`flex-[58] min-h-0 rounded-xl p-3 border flex flex-col justify-between gap-2.5 ${
          isDark ? 'bg-[#181A1F] border-[#272A32]' : 'bg-[#FFFFFF] border-[#E0DFD8]'
        }`}
      >
        {/* APP SHIELDS & PROCESS WHITELIST */}
        <div className={`py-1.5 px-3 rounded-lg border flex items-center justify-between gap-3 text-[9px] font-mono ${
          isDark ? 'bg-[#111215] border-[#272A32]' : 'bg-[#F7F6F2] border-[#E0DFD8]'
        }`}>
          <div className="flex items-center gap-2">
            <span className="font-bold text-emerald-400">APP SHIELDS:</span>
            <span className="text-[#88909C] hidden md:inline">Whitelisted apps exempt from Auto-Trim to prevent memory reloads</span>
          </div>
          <div className="flex items-center gap-1.5">
            {['Antigravity.exe', 'Chrome.exe', 'Code.exe'].map((app) => {
              const isShielded = (hwInfo.shieldedApps || ['antigravity.exe', 'code.exe']).some(
                (a) => a.toLowerCase() === app.toLowerCase()
              );
              return (
                <button
                  key={app}
                  type="button"
                  onClick={async () => {
                    const cur = hwInfo.shieldedApps || ['antigravity.exe', 'code.exe'];
                    const next = isShielded
                      ? cur.filter((a) => a.toLowerCase() !== app.toLowerCase())
                      : [...cur, app.toLowerCase()];
                    try {
                      if (window.__TAURI__?.core?.invoke) {
                        const upd = await window.__TAURI__.core.invoke<HardwareMemoryInfo>('set_shielded_apps', { apps: next });
                        setHwInfo(upd);
                      }
                    } catch {}
                  }}
                  className={`px-2 py-0.5 rounded border text-[9px] font-mono font-bold cursor-pointer transition-all ${
                    isShielded
                      ? 'bg-emerald-500/20 border-emerald-500/60 text-emerald-300'
                      : isDark
                      ? 'bg-[#16181D] border-[#272A32] text-[#64748B] hover:text-white'
                      : 'bg-[#F0EFEB] border-[#D1D5DB] text-[#88909C] hover:text-black'
                  }`}
                >
                  {isShielded ? '🛡️ ' : ''}{app}
                </button>
              );
            })}
          </div>
        </div>

        {/* ROW A — 3 BALANCED COLUMNS */}
        <div className="grid grid-cols-12 gap-3 flex-1 min-h-0">
          {/* COLUMN 1: PRECISION MEMORY GOVERNOR */}
          <div
            className={`col-span-4 rounded-xl p-3 border flex flex-col justify-between ${
              isDark ? 'bg-[#111215] border-[#272A32]' : 'bg-[#F7F6F2] border-[#E0DFD8]'
            }`}
          >
            <div className="grid grid-cols-2 gap-2 items-start">
              <div>
                <div className="flex items-center gap-1.5 mb-0.5">
                  <span className="text-[9px] font-mono tracking-[0.12em] opacity-65">USED</span>
                  <span className="px-1.5 py-[1px] rounded bg-blue-500/20 border border-blue-500/40 text-blue-400 font-mono text-[9px] font-bold tabular-nums">
                    {hwInfo.usedPercent}%
                  </span>
                </div>
                <div className="font-mono tabular-nums text-xl font-bold tracking-tight">
                  {hwInfo.usedGb.toFixed(2)} <span className="text-[11px] font-semibold opacity-65">GB</span>
                </div>
              </div>

              <div>
                <div className="text-[9px] font-mono tracking-[0.12em] opacity-65 mb-0.5">FREE</div>
                <div className="font-mono tabular-nums text-xl font-bold tracking-tight text-emerald-500">
                  {hwInfo.freeGb.toFixed(2)} <span className="text-[11px] font-semibold">GB</span>
                </div>
              </div>
            </div>

            {/* Memory Pool Proportional Bar */}
            <div className="flex flex-col gap-1">
              <div className="flex items-center justify-between text-[8px] font-mono text-[#94A3B8]">
                <span>STANDBY: {hwInfo.standbyGb.toFixed(2)} GB</span>
                <span>POOL: {hwInfo.usablePoolGb.toFixed(1)} GB</span>
              </div>
              <div className="h-[6px] w-full rounded-full bg-[#181F2B] overflow-hidden flex">
                <div style={{ width: `${activeBarPct}%` }} className="bg-[#2563EB] h-full" />
                <div style={{ width: `${standbyBarPct}%` }} className="bg-[#F59E0B] h-full" />
                <div style={{ width: `${freeBarPct}%` }} className="bg-emerald-500/60 h-full" />
              </div>
            </div>

            {/* Target Limit Stepper */}
            <div className="pt-2 border-t border-[#272A32]/60 flex flex-col gap-1.5">
              <div className="flex items-center justify-between">
                <div className="flex flex-col">
                  <span className="text-[9.5px] font-mono font-bold text-blue-400">
                    TARGET LIMIT: {hwInfo.thresholdGb.toFixed(1)} GB
                  </span>
                  <span className="text-[8px] font-mono opacity-65">
                    Hard Ceiling: {hwInfo.emergencyMaxGb.toFixed(1)} GB (+1.0G Buffer)
                  </span>
                </div>

                <button
                  type="button"
                  onClick={() =>
                    syncConfig(
                      hwInfo.trimIntervalSec,
                      hwInfo.deepCleanIntervalSec,
                      hwInfo.thresholdGb,
                      !hwInfo.thresholdEnabled
                    )
                  }
                  className={`px-2 py-[2px] rounded text-[8.5px] font-mono font-bold border cursor-pointer transition-colors ${
                    hwInfo.thresholdEnabled
                      ? 'bg-blue-500/20 border-blue-400 text-blue-300'
                      : 'border-[#333C4A] text-[#64748B]'
                  }`}
                >
                  {hwInfo.thresholdEnabled ? 'ON' : 'OFF'}
                </button>
              </div>

              <div className="grid grid-cols-4 gap-1 font-mono text-[9px]">
                {[-0.5, -0.1, 0.1, 0.5].map((delta) => (
                  <button
                    key={delta}
                    type="button"
                    onClick={() =>
                      syncConfig(
                        hwInfo.trimIntervalSec,
                        hwInfo.deepCleanIntervalSec,
                        hwInfo.thresholdGb + delta,
                        hwInfo.thresholdEnabled
                      )
                    }
                    className={`py-1 rounded border flex items-center justify-center font-bold transition-colors cursor-pointer ${
                      isDark
                        ? 'bg-[#181B22] border-[#272A32] text-[#CBD5E1] hover:border-blue-400 hover:text-white'
                        : 'bg-white border-[#E0DFD8] text-[#333]'
                    }`}
                  >
                    {delta > 0 ? `+${delta}` : delta}
                  </button>
                ))}
              </div>
            </div>
          </div>

          {/* COLUMN 2: AUTO-TRIM & DEEP CLEAN TIMERS */}
          <div
            className={`col-span-4 rounded-xl p-3 border flex flex-col justify-between ${
              isDark ? 'bg-[#111215] border-[#272A32]' : 'bg-[#F7F6F2] border-[#E0DFD8]'
            }`}
          >
            {/* Auto-Trim */}
            <div className="flex flex-col gap-1.5">
              <div className="flex items-center justify-between text-[9px] font-mono">
                <span className="font-semibold tracking-wider opacity-80">AUTO-TRIM TIMER</span>
                <div className="flex items-center gap-1.5">
                  <input
                    type="number"
                    min={3}
                    max={300}
                    value={customTrimInput}
                    onChange={(e) => setCustomTrimInput(e.target.value)}
                    onBlur={() => {
                      const val = Number(customTrimInput);
                      if (Number.isFinite(val) && val >= 3) {
                        syncConfig(val, hwInfo.deepCleanIntervalSec, hwInfo.thresholdGb, hwInfo.thresholdEnabled);
                      }
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        const val = Number(customTrimInput);
                        if (Number.isFinite(val) && val >= 3) {
                          syncConfig(val, hwInfo.deepCleanIntervalSec, hwInfo.thresholdGb, hwInfo.thresholdEnabled);
                        }
                      }
                    }}
                    aria-label="Custom Trim Seconds"
                    className={`w-11 px-1 py-[1px] rounded border text-center text-[9px] font-mono tabular-nums ${
                      isDark ? 'bg-[#181B22] border-[#2C323F] text-amber-300' : 'bg-white border-[#D6D5CD]'
                    }`}
                  />
                  <span className="px-2 py-[1px] rounded-full bg-amber-500/15 border border-amber-500/35 text-amber-400 font-semibold tabular-nums">
                    {hwInfo.trimIntervalSec > 0
                      ? `${String(hwInfo.trimCountdownSec).padStart(2, '0')}s`
                      : 'OFF'}
                  </span>
                </div>
              </div>
              <div className="grid grid-cols-5 gap-1">
                {TRIM_OPTIONS.map((opt) => {
                  const active = hwInfo.trimIntervalSec === opt.sec;
                  return (
                    <button
                      key={opt.label}
                      type="button"
                      onClick={() =>
                        syncConfig(opt.sec, hwInfo.deepCleanIntervalSec, hwInfo.thresholdGb, hwInfo.thresholdEnabled)
                      }
                      className={`py-1 rounded-md text-[9px] font-mono font-semibold border transition-colors cursor-pointer ${
                        active
                          ? 'bg-amber-500/20 border-amber-400 text-amber-300'
                          : isDark
                          ? 'bg-[#181B22] border-[#272A32] text-[#94A3B8] hover:border-[#475569]'
                          : 'bg-[#FFFFFF] border-[#E0DFD8] text-[#4B4E57]'
                      }`}
                    >
                      {opt.label}
                    </button>
                  );
                })}
              </div>
            </div>

            {/* Deep Clean Timer */}
            <div className="flex flex-col gap-1.5">
              <div className="flex items-center justify-between text-[9px] font-mono">
                <span className="font-semibold tracking-wider opacity-80">DEEP CLEAN TIMER</span>
                <div className="flex items-center gap-1.5">
                  <input
                    type="number"
                    min={15}
                    max={3600}
                    value={customDeepInput}
                    onChange={(e) => setCustomDeepInput(e.target.value)}
                    onBlur={() => {
                      const val = Number(customDeepInput);
                      if (Number.isFinite(val) && val >= 15) {
                        syncConfig(hwInfo.trimIntervalSec, val, hwInfo.thresholdGb, hwInfo.thresholdEnabled);
                      }
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        const val = Number(customDeepInput);
                        if (Number.isFinite(val) && val >= 15) {
                          syncConfig(hwInfo.trimIntervalSec, val, hwInfo.thresholdGb, hwInfo.thresholdEnabled);
                        }
                      }
                    }}
                    aria-label="Custom Deep Clean Seconds"
                    className={`w-11 px-1 py-[1px] rounded border text-center text-[9px] font-mono tabular-nums ${
                      isDark ? 'bg-[#181B22] border-[#2C323F] text-emerald-300' : 'bg-white border-[#D6D5CD]'
                    }`}
                  />
                  <span className="px-2 py-[1px] rounded-full bg-emerald-500/15 border border-emerald-500/35 text-emerald-400 font-semibold tabular-nums">
                    {hwInfo.deepCleanIntervalSec > 0
                      ? formatMmSs(hwInfo.deepCleanCountdownSec)
                      : 'OFF'}
                  </span>
                </div>
              </div>
              <div className="grid grid-cols-4 gap-1.5">
                {DEEP_OPTIONS.map((opt) => {
                  const active = hwInfo.deepCleanIntervalSec === opt.sec;
                  return (
                    <button
                      key={opt.label}
                      type="button"
                      onClick={() =>
                        syncConfig(hwInfo.trimIntervalSec, opt.sec, hwInfo.thresholdGb, hwInfo.thresholdEnabled)
                      }
                      className={`py-1 rounded-md text-[9.5px] font-mono font-semibold border transition-colors cursor-pointer ${
                        active
                          ? 'bg-emerald-500/20 border-emerald-400 text-emerald-300'
                          : isDark
                          ? 'bg-[#181B22] border-[#272A32] text-[#94A3B8] hover:border-[#475569]'
                          : 'bg-[#FFFFFF] border-[#E0DFD8] text-[#4B4E57]'
                      }`}
                    >
                      {opt.label}
                    </button>
                  );
                })}
              </div>
            </div>
          </div>

          {/* COLUMN 3: DEEP CLEAN TRIGGER */}
          <div
            className={`col-span-4 rounded-xl p-3 border flex flex-col justify-between gap-2.5 ${
              isDark ? 'bg-[#111215] border-[#272A32]' : 'bg-[#F7F6F2] border-[#E0DFD8]'
            }`}
          >
            <div className="flex items-center justify-between text-[9px] font-mono">
              <span className="opacity-70 tracking-wider">KERNEL MEMORY ENGINE</span>
              <span className="text-emerald-400 font-semibold">ELEVATED</span>
            </div>

            <button
              type="button"
              onClick={triggerDeepClean}
              disabled={cleanPhaseIdx !== 0}
              className="relative overflow-hidden flex-1 min-h-[46px] rounded-lg bg-emerald-500/15 hover:bg-emerald-500/25 border border-emerald-400/60 active:scale-[0.985] text-emerald-300 font-mono font-bold text-[12.5px] tracking-[0.14em] shadow-[0_0_20px_rgba(16,185,129,0.16)] transition-all cursor-pointer disabled:opacity-75 flex flex-col items-center justify-center"
            >
              <span>{cleanPhaseIdx === 0 ? 'DEEP CLEAN NOW' : CLEAN_PHASES[cleanPhaseIdx].toUpperCase()}</span>
              <span className="text-[8.5px] font-medium tracking-wider opacity-75 mt-0.5">
                {cleanPhaseIdx === 0
                  ? 'Kernel Working Sets + Standby + File Cache'
                  : 'Running 4-Stage Kernel Purge...'}
              </span>
            </button>

            <div className="flex items-center justify-between text-[9.5px] font-mono tabular-nums pt-1 border-t border-[#272A32]/60">
              <span className="text-emerald-400 font-semibold">
                Last: +{hwInfo.lastCleanReclaimedGb.toFixed(2)} GB
              </span>
              <span className="opacity-75">
                Session: +{hwInfo.sessionTotalReclaimedGb.toFixed(1)} GB Saved
              </span>
            </div>
          </div>
        </div>

        {/* ROW B — WAVEFORM */}
        <PressureWaveform
          history={pressureHistory}
          cleanPulses={cleanPulses}
          thresholdPct={thresholdPct}
          thresholdGb={hwInfo.thresholdGb}
          thresholdEnabled={hwInfo.thresholdEnabled}
          isDark={isDark}
        />
      </footer>
        </>
      )}
    </div>
  );
}

// Subcomponents: SodimmModule, DramPackageCard, PressureWaveform
interface SodimmModuleProps {
  channel: 'A' | 'B';
  dimmNumber: 1 | 2;
  dies: DramDieTelemetry[];
  hoveredDieKey: string | null;
  onHoverDie: (die: DramDieTelemetry | null) => void;
  sweepProgress: number | null;
  pmicWatts: number;
  shimmerPhase: number;
}

function SodimmModule({
  channel,
  dimmNumber,
  dies,
  hoveredDieKey,
  onHoverDie,
  sweepProgress,
  pmicWatts,
  shimmerPhase,
}: SodimmModuleProps) {
  const topRow = dies.slice(0, 4);
  const bottomRow = dies.slice(4, 8);

  return (
    <div className="relative flex-1 max-w-[500px] h-[190px] rounded-[10px] bg-[#0A0D12] border border-[#273245] shadow-[0_12px_28px_rgba(0,0,0,0.85)] flex flex-col justify-between p-2 select-none">
      {/* Laser Sweep Beam */}
      {sweepProgress !== null && (
        <div
          className="absolute inset-y-0 w-16 bg-gradient-to-r from-transparent via-emerald-400/35 to-transparent pointer-events-none z-30"
          style={{
            left: `${sweepProgress * 100}%`,
            transform: 'translateX(-50%)',
          }}
        />
      )}

      {/* TOP HEADER OF SODIMM */}
      <div className="flex items-center justify-between px-1 text-[8px] font-mono text-[#64748B]">
        <div className="flex items-center gap-1.5">
          <span className="w-1.5 h-1.5 rounded-full bg-emerald-400" />
          <span className="font-bold text-[#CBD5E1]">
            CH {channel} • DIMM {dimmNumber}
          </span>
        </div>
        <span>DDR5-4800B • 1RX8 • 8GB</span>
      </div>

      {/* ROW 1 DIES (U1 - U4) */}
      <div className="grid grid-cols-4 gap-1.5">
        {topRow.map((die) => (
          <DramPackageCard
            key={die.id}
            die={die}
            isHovered={hoveredDieKey === `${die.channel}-${die.id}`}
            onHover={() => onHoverDie(die)}
            onLeave={() => onHoverDie(null)}
            shimmerPhase={shimmerPhase}
          />
        ))}
      </div>

      {/* PCB CENTER SPINE (PMIC & SPDS) */}
      <div className="h-[18px] rounded bg-[#10151E] border border-[#212936] px-2 flex items-center justify-between text-[7.5px] font-mono text-[#64748B]">
        <span>MSI-A15-B7UCX</span>
        <span className="text-emerald-400 font-semibold">PMIC {pmicWatts.toFixed(2)}W</span>
        <span>SPD5118</span>
      </div>

      {/* ROW 2 DIES (U5 - U8) */}
      <div className="grid grid-cols-4 gap-1.5">
        {bottomRow.map((die) => (
          <DramPackageCard
            key={die.id}
            die={die}
            isHovered={hoveredDieKey === `${die.channel}-${die.id}`}
            onHover={() => onHoverDie(die)}
            onLeave={() => onHoverDie(null)}
            shimmerPhase={shimmerPhase}
          />
        ))}
      </div>

      {/* BOTTOM CONTACT PINS WITH NOTCH */}
      <div className="h-[6px] w-full bg-[#0D1017] px-2 flex items-center justify-between border-t border-[#1C2330]">
        <div className="flex-1 flex justify-between px-0.5">
          {Array.from({ length: 48 }).map((_, i) => (
            <div
              key={i}
              className={`w-[2px] h-[4px] rounded-[0.5px] ${
                i === 28 ? 'opacity-0' : 'bg-gradient-to-b from-[#E6C665] to-[#B8922C]'
              }`}
            />
          ))}
        </div>
      </div>
    </div>
  );
}

interface DramPackageCardProps {
  die: DramDieTelemetry;
  isHovered: boolean;
  onHover: () => void;
  onLeave: () => void;
  shimmerPhase: number;
}

function DramPackageCard({ die, isHovered, onHover, onLeave }: DramPackageCardProps) {
  return (
    <div
      onMouseEnter={onHover}
      onMouseLeave={onLeave}
      className={`relative h-[56px] rounded bg-[#0E131C] border p-1 flex flex-col justify-between transition-all cursor-pointer ${
        isHovered
          ? 'border-emerald-400 shadow-[0_0_12px_rgba(16,185,129,0.35)] scale-[1.02] z-20'
          : 'border-[#212A38] hover:border-[#3B4860]'
      }`}
    >
      <div className="flex items-center justify-between text-[7px] font-mono leading-none">
        <span className="font-bold text-[#CBD5E1]">{die.id}</span>
        <span className="text-[#64748B]">{die.bankGroup}</span>
      </div>

      {die.isIgpuReserved ? (
        <div className="flex-1 flex flex-col items-center justify-center bg-[#151922] rounded border border-[#232938]">
          <span className="text-[7.5px] font-mono font-bold text-amber-400">813MB iGPU</span>
          <span className="text-[6.5px] font-mono text-[#64748B]">RESERVED</span>
        </div>
      ) : (
        <div className="grid grid-cols-8 grid-rows-8 gap-[1px] p-[1px] bg-[#0A0D13] rounded">
          {die.cells.map((st, i) => (
            <div
              key={i}
              className={`w-[2.5px] h-[2.5px] rounded-[0.5px] transition-colors duration-200 ${
                st === 1
                  ? 'bg-[#2563EB] shadow-[0_0_2px_#2563EB]'
                  : st === 2
                  ? 'bg-[#F59E0B] shadow-[0_0_2px_#F59E0B]'
                  : 'bg-[#181F2B]'
              }`}
            />
          ))}
        </div>
      )}
    </div>
  );
}

interface PressureWaveformProps {
  history: number[];
  cleanPulses: boolean[];
  thresholdPct: number;
  thresholdGb: number;
  thresholdEnabled: boolean;
  isDark: boolean;
}

function PressureWaveform({
  history,
  cleanPulses,
  thresholdPct,
  thresholdGb,
  thresholdEnabled,
  isDark,
}: PressureWaveformProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const dpr = window.devicePixelRatio || 1;
    const rect = canvas.getBoundingClientRect();
    canvas.width = rect.width * dpr;
    canvas.height = rect.height * dpr;
    ctx.scale(dpr, dpr);

    const w = rect.width;
    const h = rect.height;

    ctx.clearRect(0, 0, w, h);

    // Draw Target Limit Line if enabled
    if (thresholdEnabled && thresholdPct > 0) {
      const limitY = h - (thresholdPct / 100) * h;
      ctx.beginPath();
      ctx.strokeStyle = '#2563EB';
      ctx.lineWidth = 1;
      ctx.setLineDash([4, 4]);
      ctx.moveTo(0, limitY);
      ctx.lineTo(w, limitY);
      ctx.stroke();
      ctx.setLineDash([]);
    }

    // Draw Reclaim Pulses (vertical glowing lines)
    cleanPulses.forEach((pulse, i) => {
      if (pulse) {
        const x = (i / (history.length - 1)) * w;
        ctx.beginPath();
        ctx.strokeStyle = '#10B981';
        ctx.lineWidth = 1.5;
        ctx.moveTo(x, 0);
        ctx.lineTo(x, h);
        ctx.stroke();
      }
    });

    // Draw History Waveform
    if (history.length > 1) {
      ctx.beginPath();
      history.forEach((val, i) => {
        const x = (i / (history.length - 1)) * w;
        const y = h - (val / 100) * h;
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      });
      ctx.strokeStyle = isDark ? '#10B981' : '#059669';
      ctx.lineWidth = 2;
      ctx.stroke();

      // Area fill underneath
      ctx.lineTo(w, h);
      ctx.lineTo(0, h);
      ctx.closePath();
      const grad = ctx.createLinearGradient(0, 0, 0, h);
      grad.addColorStop(0, 'rgba(16, 185, 129, 0.25)');
      grad.addColorStop(1, 'rgba(16, 185, 129, 0.0)');
      ctx.fillStyle = grad;
      ctx.fill();
    }
  }, [history, cleanPulses, thresholdPct, thresholdEnabled, isDark]);

  return (
    <div className="relative h-[48px] w-full rounded-lg bg-[#0E1218] border border-[#232833] overflow-hidden flex flex-col justify-between p-1">
      <div className="flex items-center justify-between text-[7.5px] font-mono text-[#64748B] px-1">
        <span>60S LIVE MEMORY PRESSURE WAVEFORM</span>
        <div className="flex items-center gap-2">
          {thresholdEnabled && (
            <span className="text-blue-400">
              LIMIT: {thresholdGb.toFixed(1)} GB ({thresholdPct}%)
            </span>
          )}
          <span className="text-emerald-400">| RECLAIM PULSE</span>
        </div>
        <span>WIN32 POLL • 500 MS</span>
      </div>
      <div className="relative flex-1 w-full">
        <canvas ref={canvasRef} className="absolute inset-0 w-full h-full" />
      </div>
    </div>
  );
}

export default App;

