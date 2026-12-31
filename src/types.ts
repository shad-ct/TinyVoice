export type SessionPhase = "idle" | "loading" | "listening" | "finalizing";

export type PasteMethod =
  | "direct_type"
  | "shift_insert"
  | "ctrl_v"
  | "ctrl_shift_v"
  | "copy_only";

export type OverlayStyle =
  | "none"
  | "mono_titanium_pill"
  | "frosted_glass_pill"
  | "live_bars_capsule"
  | "porcelain_light"
  | "titanium_orb"
  | "radar_ripple"
  | "micro_corner_chip"
  | "progress_ring_dial"
  | "dynamic_island"
  | "island_live_text"
  | "top_edge_ribbon"
  | "floating_dock_bar"
  | "live_subtitle_card"
  | "glass_speech_bubble"
  | "split_action_card"
  | "terminal_box"
  | "braun_hardware"
  | "aurora_glow_bar"
  | "vertical_side_rail"
  | "dual_tone_split_pill";

export interface AppSettings {
  activePackId: string | null;
  language: string;
  autoLanguage: boolean;
  minLidConfidence: number;
  historyEnabled: boolean;
  pasteMethod: PasteMethod;
  restoreClipboard: boolean;
  soundEffects: boolean;
  liveTyping: boolean;
  showOverlayText: boolean;
  mixedLanguages: boolean;
  secondaryPackId: string | null;
  secondaryLanguage: string | null;
  overlayStyle: OverlayStyle;
  overlayX: number | null;
  overlayY: number | null;
  idleUnloadSecs: number;
  threads: number;
  shortcut: string;
  autostart: boolean;
  inputDevice: string | null;
  onboardingCompleted?: boolean;
}

export interface MacosPermissions {
  accessibilityGranted: boolean;
  keyboardEventsAllowed: boolean;
}

export interface OverlayConfig {
  style: OverlayStyle;
  language: string;
  showOverlayText: boolean;
  secondaryLanguage?: string | null;
}

export interface StatusSnapshot {
  phase: SessionPhase;
  workerAlive: boolean;
  workerPid: number | null;
  installedLanguages: string[];
  vadInstalled: boolean;
  lidInstalled: boolean;
  activePackId: string | null;
  activeLanguage: string;
  modelsDir: string;
  shortcutError: string | null;
  shortcutActive: boolean;
  actionError: string | null;
}

export interface CatalogItemView {
  id: string;
  kind: "required" | "optional" | "pack";
  displayName: string;
  filename: string;
  languages: string[];
  bytes: number;
  installed: boolean;
}

export interface PasteToolReport {
  sessionType: string;
  desktop: string;
  wlCopy: boolean;
  wtypeUsable: boolean;
  dotool: boolean;
  ydotool: boolean;
  portalReady: boolean;
  portalSavedToken: boolean;
  kdeAutoShortcut: boolean;
  recommendedFallback: string;
}

export interface PasteOutcome {
  inserted: boolean;
  copiedToClipboard: boolean;
  message: string;
}

export interface HistoryEntry {
  id: number;
  timestampMs: number;
  language: string;
  source: string;
  text: string;
}

export interface DownloadProgress {
  id: string;
  downloaded: number;
  total: number;
  done: boolean;
  error: string | null;
}

export interface FileProgress {
  progress: number;
  text: string | null;
  done: boolean;
  canceled: boolean;
  error: string | null;
}
