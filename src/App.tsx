import { useCallback, useEffect, useMemo, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  Check,
  Copy,
  Cpu,
  Download,
  ExternalLink,
  FileAudio,
  FolderOpen,
  History,
  Info,
  Mic,
  Package,
  Power,
  Search,
  Settings,
  ShieldCheck,
  Square,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import TinyVoiceMark from "./components/icons/TinyVoiceMark";
import ShortcutRecorder from "./components/ShortcutRecorder";
import OverlayPicker from "./components/OverlayPicker";
import OnboardingModal from "./components/OnboardingModal";
import type {
  AppSettings,
  CatalogItemView,
  DownloadProgress,
  FileProgress,
  HistoryEntry,
  PasteMethod,
  PasteOutcome,
  PasteToolReport,
  StatusSnapshot,
} from "./types";

type Tab = "dictate" | "models" | "file" | "history" | "settings" | "about";

function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  }
  return `${Math.max(1, Math.round(bytes / 1024))} KiB`;
}

export default function App() {
  const [tab, setTab] = useState<Tab>("dictate");
  const [status, setStatus] = useState<StatusSnapshot | null>(null);
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [catalog, setCatalog] = useState<CatalogItemView[]>([]);
  const [devices, setDevices] = useState<string[]>([]);
  const [pasteTools, setPasteTools] = useState<PasteToolReport | null>(null);
  const [history, setHistory] = useState<HistoryEntry[]>([]);

  const [partial, setPartial] = useState<{
    committed: string;
    tentative: string;
  }>({ committed: "", tentative: "" });
  const [finalText, setFinalText] = useState("");
  const [lastOutcome, setLastOutcome] = useState<PasteOutcome | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const [modelSearch, setModelSearch] = useState("");
  const [downloads, setDownloads] = useState<Record<string, DownloadProgress>>(
    {},
  );

  const [filePath, setFilePath] = useState<string | null>(null);
  const [fileProgress, setFileProgress] = useState<FileProgress | null>(null);
  const [recSeconds, setRecSeconds] = useState(0);
  const [appVersion, setAppVersion] = useState("0.1.6");

  const refreshAll = useCallback(async () => {
    const [st, cfg, cat, devs, tools, hist] = await Promise.all([
      invoke<StatusSnapshot>("get_status"),
      invoke<AppSettings>("get_settings"),
      invoke<CatalogItemView[]>("list_catalog"),
      invoke<string[]>("list_devices"),
      invoke<PasteToolReport>("probe_paste_tools"),
      invoke<HistoryEntry[]>("list_history"),
    ]);
    setStatus(st);
    setSettings(cfg);
    setCatalog(cat);
    setDevices(devs);
    setPasteTools(tools);
    setHistory(hist);
  }, []);

  useEffect(() => {
    if (status?.actionError) {
      setNotice(status.actionError);
    }
  }, [status?.actionError]);

  useEffect(() => {
    void refreshAll();
    void getVersion()
      .then((v) => setAppVersion(v))
      .catch(() => {});
    const unlisteners: Array<() => void> = [];

    const setup = async () => {
      unlisteners.push(
        await listen<StatusSnapshot>("tinyvoice://status", (e) => {
          setStatus(e.payload);
        }),
      );
      unlisteners.push(
        await listen<{ committed: string; tentative: string }>(
          "tinyvoice://partial",
          (e) => {
            setPartial(e.payload);
          },
        ),
      );
      unlisteners.push(
        await listen<{
          text: string;
          language: string;
          outcome: PasteOutcome;
        }>("tinyvoice://final", (e) => {
          setFinalText(e.payload.text);
          setLastOutcome(e.payload.outcome);
          setPartial({ committed: "", tentative: "" });
          void invoke<HistoryEntry[]>("list_history").then(setHistory);
        }),
      );
      unlisteners.push(
        await listen<string>("tinyvoice://notice", (e) => {
          setNotice(e.payload);
        }),
      );
      unlisteners.push(
        await listen<DownloadProgress>("tinyvoice://download-progress", (e) => {
          const p = e.payload;
          setDownloads((prev) => {
            if (p.done) {
              const next = { ...prev };
              delete next[p.id];
              return next;
            }
            return { ...prev, [p.id]: p };
          });
          if (p.done) {
            if (p.error) {
              setNotice(`Download failed (${p.id}): ${p.error}`);
            } else {
              setNotice(`Installed ${p.id} (SHA-256 verified).`);
            }
            void invoke<CatalogItemView[]>("list_catalog").then(setCatalog);
            void invoke<StatusSnapshot>("get_status").then(setStatus);
          }
        }),
      );
      unlisteners.push(
        await listen<FileProgress>("tinyvoice://file-progress", (e) => {
          setFileProgress(e.payload);
          if (e.payload.done && e.payload.text) {
            void invoke<HistoryEntry[]>("list_history").then(setHistory);
          }
          if (e.payload.error) {
            setNotice(`File transcription error: ${e.payload.error}`);
          }
        }),
      );
    };
    void setup();
    return () => {
      for (const fn of unlisteners) fn();
    };
  }, [refreshAll]);

  const saveSettings = async (patch: Partial<AppSettings>) => {
    if (!settings) return;
    const candidate: AppSettings = { ...settings, ...patch };
    try {
      const saved = await invoke<AppSettings>("update_settings", {
        next: candidate,
      });
      setSettings(saved);
      if ("historyEnabled" in patch) {
        const hist = await invoke<HistoryEntry[]>("list_history");
        setHistory(hist);
      }
      setNotice(null);
    } catch (err) {
      setNotice(String(err));
    }
  };

  const handleCopy = async (text: string) => {
    try {
      await invoke("copy_text", { text });
      setCopied(true);
      setTimeout(() => setCopied(false), 1400);
    } catch (err) {
      setNotice(String(err));
    }
  };

  const handleStart = async () => {
    setNotice(null);
    setLastOutcome(null);
    try {
      await invoke("start_dictation");
    } catch (err) {
      setNotice(String(err));
    }
  };

  const handleStop = async () => {
    try {
      await invoke("stop_dictation");
    } catch (err) {
      setNotice(String(err));
    }
  };

  const handleCancel = async () => {
    try {
      await invoke("cancel_dictation");
      setPartial({ committed: "", tentative: "" });
    } catch (err) {
      setNotice(String(err));
    }
  };

  const handleDownload = async (id: string) => {
    setNotice(null);
    try {
      await invoke("download_asset", { id });
    } catch (err) {
      setNotice(String(err));
    }
  };

  const handleDelete = async (id: string) => {
    try {
      await invoke("delete_asset", { id });
      setCatalog(await invoke<CatalogItemView[]>("list_catalog"));
      setStatus(await invoke<StatusSnapshot>("get_status"));
    } catch (err) {
      setNotice(String(err));
    }
  };

  const handleImport = async (id: string) => {
    const selected = await open({
      multiple: false,
      title: `Select local archive/model for ${id}`,
    });
    if (typeof selected !== "string") return;
    try {
      await invoke("import_local_file", { id, sourcePath: selected });
      setCatalog(await invoke<CatalogItemView[]>("list_catalog"));
      setStatus(await invoke<StatusSnapshot>("get_status"));
      setNotice(`Imported and verified ${id}.`);
    } catch (err) {
      setNotice(String(err));
    }
  };

  const handlePickAudio = async () => {
    const selected = await open({
      multiple: false,
      filters: [{ name: "WAV Audio", extensions: ["wav"] }],
    });
    if (typeof selected === "string") {
      setFilePath(selected);
      setFileProgress(null);
    }
  };

  const handleTranscribeFile = async () => {
    if (!filePath) return;
    setNotice(null);
    setFileProgress({
      progress: 0,
      text: null,
      done: false,
      canceled: false,
      error: null,
    });
    try {
      await invoke("transcribe_file", { path: filePath });
    } catch (err) {
      setNotice(String(err));
      setFileProgress(null);
    }
  };

  const installedPacks = useMemo(
    () => catalog.filter((c) => c.kind === "pack" && c.installed),
    [catalog],
  );

  const filteredCatalog = useMemo(() => {
    const q = modelSearch.trim().toLowerCase();
    if (!q) return catalog;
    return catalog.filter(
      (item) =>
        item.id.toLowerCase().includes(q) ||
        item.displayName.toLowerCase().includes(q) ||
        item.languages.some((l) => l.toLowerCase().includes(q)),
    );
  }, [catalog, modelSearch]);

  const activePack = installedPacks.find(
    (p) => p.id === settings?.activePackId,
  );
  const secondaryPack = installedPacks.find(
    (p) => p.id === settings?.secondaryPackId,
  );
  const hasMlEnPair = useMemo(() => {
    const hasMl = installedPacks.some(
      (p) => p.id === "ta-te-kn-ml" && p.languages.includes("ml"),
    );
    const hasEn = installedPacks.some(
      (p) => p.id === "en-ru-uk" && p.languages.includes("en"),
    );
    return hasMl && hasEn;
  }, [installedPacks]);
  const isMlEnMixed = Boolean(
    settings?.mixedLanguages &&
      ((settings.language === "ml" && settings.secondaryLanguage === "en") ||
        (settings.language === "en" && settings.secondaryLanguage === "ml")),
  );
  const toggleMlEnMix = () => {
    if (!settings) return;
    if (isMlEnMixed) {
      void saveSettings({ mixedLanguages: false });
      return;
    }
    const primaryIsMl = settings.activePackId === "ta-te-kn-ml";
    void saveSettings({
      mixedLanguages: true,
      activePackId: primaryIsMl ? "ta-te-kn-ml" : "en-ru-uk",
      language: primaryIsMl ? "ml" : "en",
      secondaryPackId: primaryIsMl ? "en-ru-uk" : "ta-te-kn-ml",
      secondaryLanguage: primaryIsMl ? "en" : "ml",
    });
  };
  const phase = status?.phase ?? "idle";
  const isBusy = phase !== "idle";

  useEffect(() => {
    if (phase !== "listening") {
      setRecSeconds(0);
      return;
    }
    setRecSeconds(0);
    const id = window.setInterval(() => setRecSeconds((s) => s + 1), 1000);
    return () => window.clearInterval(id);
  }, [phase]);

  const navItems: Array<{ id: Tab; label: string; icon: typeof Mic }> = [
    { id: "dictate", label: "Dictate", icon: Mic },
    { id: "models", label: "Models", icon: Package },
    { id: "file", label: "Transcribe File", icon: FileAudio },
    { id: "history", label: "History", icon: History },
    { id: "settings", label: "Settings", icon: Settings },
    { id: "about", label: "Privacy", icon: Info },
  ];

  return (
    <div className="flex h-screen w-screen overflow-hidden bg-[#0b0c0e] text-zinc-100">
      {pasteTools?.sessionType === "macos" && settings && !settings.onboardingCompleted && (
        <OnboardingModal
          settings={settings}
          status={status}
          catalog={catalog}
          downloads={downloads}
          onSaveSettings={saveSettings}
          onDownload={handleDownload}
          onComplete={async () => {
            await saveSettings({ onboardingCompleted: true });
            setPasteTools(await invoke<PasteToolReport>("probe_paste_tools"));
          }}
        />
      )}
      {/* Sidebar */}
      <aside className="flex w-56 shrink-0 flex-col border-r border-zinc-800/80 bg-[#0e0f12] p-3">
        <div className="mb-5 flex items-center gap-2.5 px-2 pt-1">
          <TinyVoiceMark width={28} height={28} />
          <div>
            <div className="text-sm font-semibold tracking-tight text-zinc-50">
              TinyVoice
            </div>
            <div className="text-[11px] text-zinc-500">Offline · TinyASR</div>
          </div>
        </div>

        <nav className="flex flex-1 flex-col gap-1">
          {navItems.map(({ id, label, icon: Icon }) => {
            const active = tab === id;
            return (
              <button
                key={id}
                onClick={() => setTab(id)}
                className={`flex items-center gap-2.5 rounded-lg px-3 py-2 text-left text-sm font-medium transition ${active
                    ? "bg-zinc-800/90 text-white"
                    : "text-zinc-400 hover:bg-zinc-900 hover:text-zinc-200"
                  }`}
              >
                <Icon className="h-4 w-4 shrink-0" />
                {label}
              </button>
            );
          })}
        </nav>

        {/* Worker status pill */}
        <div className="mt-3 rounded-lg border border-zinc-800/80 bg-[#121318] p-2.5 text-xs">
          <div className="flex items-center justify-between">
            <span className="flex items-center gap-1.5 text-zinc-400">
              <Cpu className="h-3.5 w-3.5" />
              Worker
            </span>
            <span
              className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${status?.workerAlive
                  ? "bg-emerald-500/15 text-emerald-300"
                  : "bg-zinc-800 text-zinc-400"
                }`}
            >
              {status?.workerAlive ? `PID ${status.workerPid}` : "Unloaded"}
            </span>
          </div>
          {status?.workerAlive && !isBusy && (
            <button
              onClick={() => void invoke("unload_worker")}
              className="mt-2 flex w-full items-center justify-center gap-1 rounded border border-zinc-700/70 py-1 text-[11px] text-zinc-300 hover:bg-zinc-800"
            >
              <Power className="h-3 w-3" /> Unload now
            </button>
          )}
        </div>
        <button
          type="button"
          onClick={() => void openUrl("https://github.com/shad-ct/")}
          className="mt-2 px-2 text-left text-[10px] text-zinc-500 transition hover:text-zinc-300"
        >
          Built by Shad C T
        </button>
      </aside>

      {/* Main Content */}
      <main className="flex flex-1 flex-col overflow-hidden">
        {notice && (
          <div className="flex items-center justify-between gap-3 border-b border-zinc-800 bg-zinc-900/90 px-5 py-2.5 text-xs text-zinc-200">
            <span>{notice}</span>
            <button
              onClick={() => setNotice(null)}
              className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-white"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        )}

        <div className="flex-1 overflow-y-auto p-6">
          {tab === "dictate" && (
            <div className="mx-auto flex max-w-2xl flex-col gap-5">
              <div className="flex items-center justify-between">
                <div>
                  <h1 className="text-xl font-semibold tracking-tight">
                    Dictate
                  </h1>
                  <p className="text-xs text-zinc-400">
                    Shortcut:{" "}
                    <kbd className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-zinc-200">
                      {settings?.shortcut || "None"}
                    </kbd>{" "}
                    ·{" "}
                    {settings?.pasteMethod === "direct_type"
                      ? "Types directly into active field"
                      : "Inserts only when you stop"}
                  </p>
                </div>
                <div className="flex items-center gap-2">
                  <select
                    value={settings?.activePackId ?? ""}
                    onChange={(e) => {
                      const pack = installedPacks.find(
                        (p) => p.id === e.target.value,
                      );
                      void saveSettings({
                        activePackId: e.target.value || null,
                        language: pack?.languages[0] ?? settings?.language ?? "en",
                      });
                    }}
                    className="rounded-lg border border-zinc-800 bg-[#131418] px-2.5 py-1.5 text-xs text-zinc-200 outline-none focus:border-zinc-600"
                  >
                    <option value="">Select pack…</option>
                    {installedPacks.map((p) => (
                      <option key={p.id} value={p.id}>
                        {p.displayName}
                      </option>
                    ))}
                  </select>
                  <select
                    value={settings?.language ?? "en"}
                    onChange={(e) =>
                      void saveSettings({ language: e.target.value })
                    }
                    className="rounded-lg border border-zinc-800 bg-[#131418] px-2.5 py-1.5 text-xs text-zinc-200 outline-none focus:border-zinc-600"
                  >
                    {(activePack?.languages ?? [settings?.language ?? "en"]).map(
                      (l) => (
                        <option key={l} value={l}>
                          {l}
                        </option>
                      ),
                    )}
                  </select>
                  {hasMlEnPair && (
                    <button
                      type="button"
                      onClick={toggleMlEnMix}
                      title="Auto-switch between Malayalam and English in a single session"
                      className={`rounded-lg border px-2.5 py-1.5 text-xs font-medium transition ${
                        isMlEnMixed
                          ? "border-sky-400/60 bg-sky-500/20 text-sky-200"
                          : "border-zinc-800 bg-[#131418] text-zinc-300 hover:border-zinc-600 hover:text-white"
                      }`}
                    >
                      {isMlEnMixed ? "ML + EN on" : "Mix ML + EN"}
                    </button>
                  )}
                </div>
              </div>

              {settings?.mixedLanguages && !status?.lidInstalled && (
                <div className="rounded-xl border border-amber-500/30 bg-amber-500/10 p-3 text-xs text-amber-200">
                  Mixed-language mode needs <strong>tiny-lid</strong>. Install it
                  in{" "}
                  <button
                    onClick={() => setTab("models")}
                    className="underline hover:text-white"
                  >
                    Models
                  </button>{" "}
                  or TinyVoice will stay on{" "}
                  <strong>{settings.language}</strong>.
                </div>
              )}

              {settings?.mixedLanguages &&
                status?.lidInstalled &&
                settings.secondaryPackId &&
                settings.secondaryLanguage && (
                  <div className="flex items-center justify-between rounded-xl border border-sky-500/25 bg-sky-500/10 px-3.5 py-2 text-xs text-sky-200">
                    <span>
                      Auto-mixing{" "}
                      <strong className="uppercase">{settings.language}</strong>{" "}
                      +{" "}
                      <strong className="uppercase">
                        {settings.secondaryLanguage}
                      </strong>{" "}
                      on pauses — no pack switching needed.
                    </span>
                    <button
                      type="button"
                      onClick={() => void saveSettings({ mixedLanguages: false })}
                      className="rounded border border-sky-400/40 px-2 py-0.5 text-[11px] hover:bg-sky-500/20"
                    >
                      Single language
                    </button>
                  </div>
                )}

              {!status?.vadInstalled || installedPacks.length === 0 ? (
                <div className="rounded-xl border border-amber-500/30 bg-amber-500/10 p-4 text-xs text-amber-200">
                  Install <strong>silero-vad</strong> and at least one language
                  pack in{" "}
                  <button
                    onClick={() => setTab("models")}
                    className="underline hover:text-white"
                  >
                    Models
                  </button>{" "}
                  to begin offline dictation.
                </div>
              ) : null}

              {/* Record control */}
              <div className="flex flex-col items-center justify-center gap-4 rounded-2xl border border-zinc-800/90 bg-[#111216] py-10">
                <button
                  onClick={() =>
                    void (phase === "idle" ? handleStart() : handleStop())
                  }
                  disabled={phase === "finalizing"}
                  className={`flex h-24 w-24 items-center justify-center rounded-full border transition ${phase === "listening"
                      ? "border-red-400/60 bg-red-500/20 text-red-200 shadow-[0_0_32px_rgba(239,68,68,0.28)]"
                      : phase === "loading" || phase === "finalizing"
                        ? "border-zinc-600 bg-zinc-800 text-zinc-300"
                        : "border-zinc-200/30 bg-zinc-100 text-zinc-950 hover:scale-[1.03] hover:bg-white"
                    }`}
                >
                  {phase === "listening" ? (
                    <Square className="h-8 w-8 fill-current" />
                  ) : (
                    <Mic className="h-9 w-9" />
                  )}
                </button>
                <div className="text-center">
                  <div className="text-sm font-medium capitalize text-zinc-100">
                    {phase === "idle"
                      ? "Ready to dictate"
                      : phase === "loading"
                        ? "Loading model in isolated worker…"
                        : phase === "listening"
                          ? `Recording… ${Math.floor(recSeconds / 60)}:${String(recSeconds % 60).padStart(2, "0")} — click stop to insert`
                          : "Processing transcript…"}
                  </div>
                  {isBusy && (
                    <button
                      onClick={() => void handleCancel()}
                      className="mt-2 rounded-lg border border-zinc-700 px-3 py-1 text-xs text-zinc-300 hover:bg-zinc-800"
                    >
                      Cancel & discard
                    </button>
                  )}
                </div>
              </div>

              {/* Live preview & Final transcript */}
              <div className="rounded-xl border border-zinc-800/90 bg-[#111216] p-4">
                <div className="mb-2 flex items-center justify-between">
                  <span className="text-xs font-medium uppercase tracking-wider text-zinc-500">
                    {isBusy ? "Live preview" : "Last transcript"}
                  </span>
                  {!isBusy && finalText && (
                    <button
                      onClick={() => void handleCopy(finalText)}
                      className="flex items-center gap-1 rounded-md border border-zinc-700 px-2 py-1 text-xs text-zinc-200 hover:bg-zinc-800"
                    >
                      {copied ? (
                        <Check className="h-3.5 w-3.5 text-emerald-400" />
                      ) : (
                        <Copy className="h-3.5 w-3.5" />
                      )}
                      {copied ? "Copied" : "Copy"}
                    </button>
                  )}
                </div>
                <div className="min-h-[84px] whitespace-pre-wrap text-sm leading-relaxed text-zinc-100">
                  {isBusy ? (
                    <>
                      <span>{partial.committed}</span>
                      <span className="text-zinc-400">{partial.tentative}</span>
                      {!partial.committed && !partial.tentative && (
                        <span className="text-zinc-600">
                          Speak into your microphone…
                        </span>
                      )}
                    </>
                  ) : finalText ? (
                    finalText
                  ) : (
                    <span className="text-zinc-600">
                      Final text appears here when dictation stops. Audio never
                      leaves your device.
                    </span>
                  )}
                </div>
                {lastOutcome && (
                  <div className="mt-3 border-t border-zinc-800/70 pt-2 text-[11px] text-zinc-400">
                    {lastOutcome.message}
                  </div>
                )}
              </div>
            </div>
          )}

          {tab === "models" && (
            <div className="mx-auto flex max-w-3xl flex-col gap-4">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div>
                  <h1 className="text-xl font-semibold tracking-tight">
                    Models
                  </h1>
                  <p className="text-xs text-zinc-400">
                    38 pinned TinyASR v10 packs · SHA-256 verified · 128 MiB
                    decompression cap
                  </p>
                </div>
                <button
                  onClick={() => void invoke("open_models_dir")}
                  className="flex items-center gap-1.5 rounded-lg border border-zinc-800 bg-[#131418] px-3 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800"
                >
                  <FolderOpen className="h-3.5 w-3.5" /> Open folder
                </button>
              </div>

              <div className="relative">
                <Search className="absolute left-3 top-2.5 h-4 w-4 text-zinc-500" />
                <input
                  value={modelSearch}
                  onChange={(e) => setModelSearch(e.target.value)}
                  placeholder="Search by language code (en, ml, ta, hi, es…) or pack ID"
                  className="w-full rounded-lg border border-zinc-800 bg-[#111216] py-2 pl-9 pr-3 text-sm text-zinc-100 outline-none placeholder:text-zinc-600 focus:border-zinc-600"
                />
              </div>

              <div className="flex flex-col gap-2">
                {filteredCatalog.map((item) => {
                  const dl = downloads[item.id];
                  const pct =
                    dl && dl.total > 0
                      ? Math.min(
                        100,
                        Math.round((dl.downloaded / dl.total) * 100),
                      )
                      : 0;
                  const isActive =
                    item.kind === "pack" && settings?.activePackId === item.id;
                  return (
                    <div
                      key={item.id}
                      className="flex flex-col gap-2 rounded-xl border border-zinc-800/80 bg-[#111216] p-3.5"
                    >
                      <div className="flex items-center justify-between gap-3">
                        <div className="min-w-0">
                          <div className="flex items-center gap-2">
                            <span className="truncate text-sm font-medium text-zinc-100">
                              {item.displayName}
                            </span>
                            <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] uppercase text-zinc-400">
                              {item.kind}
                            </span>
                            {item.installed && (
                              <span className="rounded bg-emerald-500/15 px-1.5 py-0.5 text-[10px] text-emerald-300">
                                Installed
                              </span>
                            )}
                          </div>
                          <div className="mt-0.5 text-xs text-zinc-500">
                            {formatBytes(item.bytes)}
                            {item.languages.length > 0 &&
                              ` · ${item.languages.join(", ")}`}
                          </div>
                        </div>

                        <div className="flex shrink-0 items-center gap-2">
                          {dl ? (
                            <button
                              onClick={() =>
                                void invoke("cancel_download", { id: item.id })
                              }
                              className="rounded-lg border border-zinc-700 px-2.5 py-1 text-xs text-zinc-300 hover:bg-zinc-800"
                            >
                              Cancel ({pct}%)
                            </button>
                          ) : item.installed ? (
                            <>
                              {item.kind === "pack" && (
                                <button
                                  onClick={() =>
                                    void saveSettings({
                                      activePackId: item.id,
                                      language:
                                        item.languages[0] ??
                                        settings?.language ??
                                        "en",
                                    })
                                  }
                                  className={`rounded-lg px-2.5 py-1 text-xs font-medium ${isActive
                                      ? "bg-zinc-100 text-zinc-950"
                                      : "border border-zinc-700 text-zinc-200 hover:bg-zinc-800"
                                    }`}
                                >
                                  {isActive ? "Active" : "Use"}
                                </button>
                              )}
                              <button
                                onClick={() => void handleDelete(item.id)}
                                className="rounded-lg border border-zinc-800 p-1.5 text-zinc-400 hover:border-red-500/40 hover:text-red-300"
                                title="Delete"
                              >
                                <Trash2 className="h-3.5 w-3.5" />
                              </button>
                            </>
                          ) : (
                            <>
                              <button
                                onClick={() => void handleImport(item.id)}
                                className="flex items-center gap-1 rounded-lg border border-zinc-800 px-2.5 py-1 text-xs text-zinc-300 hover:bg-zinc-800"
                                title="Import local file"
                              >
                                <Upload className="h-3.5 w-3.5" /> Import
                              </button>
                              <button
                                onClick={() => void handleDownload(item.id)}
                                className="flex items-center gap-1 rounded-lg bg-zinc-100 px-2.5 py-1 text-xs font-medium text-zinc-950 hover:bg-white"
                              >
                                <Download className="h-3.5 w-3.5" /> Download
                              </button>
                            </>
                          )}
                        </div>
                      </div>
                      {dl && (
                        <div className="h-1.5 overflow-hidden rounded-full bg-zinc-800">
                          <div
                            className="h-full bg-zinc-100 transition-all"
                            style={{ width: `${pct}%` }}
                          />
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          )}

          {tab === "file" && (
            <div className="mx-auto flex max-w-2xl flex-col gap-4">
              <div>
                <h1 className="text-xl font-semibold tracking-tight">
                  Transcribe File
                </h1>
                <p className="text-xs text-zinc-400">
                  Offline WAV transcription (16 / 44.1 / 48 kHz mono or stereo,
                  plus generic resample fallback).
                </p>
              </div>
              <div className="flex items-center gap-3 rounded-xl border border-zinc-800 bg-[#111216] p-4">
                <button
                  onClick={() => void handlePickAudio()}
                  className="rounded-lg border border-zinc-700 px-3 py-1.5 text-xs text-zinc-200 hover:bg-zinc-800"
                >
                  Choose WAV file
                </button>
                <span className="min-w-0 flex-1 truncate text-xs text-zinc-400">
                  {filePath ?? "No file selected"}
                </span>
                {fileProgress && !fileProgress.done ? (
                  <button
                    onClick={() => void invoke("cancel_file_job")}
                    className="rounded-lg border border-zinc-700 px-3 py-1.5 text-xs text-zinc-200 hover:bg-zinc-800"
                  >
                    Cancel
                  </button>
                ) : (
                  <button
                    onClick={() => void handleTranscribeFile()}
                    disabled={!filePath}
                    className="rounded-lg bg-zinc-100 px-3.5 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white disabled:opacity-40"
                  >
                    Transcribe
                  </button>
                )}
              </div>
              {fileProgress && !fileProgress.done && (
                <div className="h-2 overflow-hidden rounded-full bg-zinc-800">
                  <div
                    className="h-full bg-zinc-100 transition-all"
                    style={{
                      width: `${Math.round(fileProgress.progress * 100)}%`,
                    }}
                  />
                </div>
              )}
              {fileProgress?.text && (
                <div className="rounded-xl border border-zinc-800 bg-[#111216] p-4">
                  <div className="mb-2 flex items-center justify-between">
                    <span className="text-xs uppercase tracking-wider text-zinc-500">
                      Result
                    </span>
                    <button
                      onClick={() => void handleCopy(fileProgress.text!)}
                      className="flex items-center gap-1 rounded border border-zinc-700 px-2 py-1 text-xs text-zinc-200 hover:bg-zinc-800"
                    >
                      <Copy className="h-3.5 w-3.5" /> Copy
                    </button>
                  </div>
                  <p className="whitespace-pre-wrap text-sm leading-relaxed text-zinc-100">
                    {fileProgress.text}
                  </p>
                </div>
              )}
            </div>
          )}

          {tab === "history" && (
            <div className="mx-auto flex max-w-2xl flex-col gap-4">
              <div className="flex items-center justify-between">
                <div>
                  <h1 className="text-xl font-semibold tracking-tight">
                    History
                  </h1>
                  <p className="text-xs text-zinc-400">
                    Off by default for privacy. Stored only locally when turned
                    on.
                  </p>
                </div>
                <div className="flex items-center gap-2">
                  <label className="flex cursor-pointer items-center gap-2 text-xs text-zinc-300">
                    <input
                      type="checkbox"
                      checked={settings?.historyEnabled ?? false}
                      onChange={(e) =>
                        void saveSettings({ historyEnabled: e.target.checked })
                      }
                    />
                    Enable history
                  </label>
                  {history.length > 0 && (
                    <button
                      onClick={async () => {
                        await invoke("clear_history");
                        setHistory([]);
                      }}
                      className="rounded-lg border border-zinc-700 px-2.5 py-1 text-xs text-zinc-300 hover:bg-zinc-800"
                    >
                      Clear all
                    </button>
                  )}
                </div>
              </div>

              {!settings?.historyEnabled ? (
                <div className="rounded-xl border border-zinc-800 bg-[#111216] p-6 text-center text-xs text-zinc-400">
                  History is disabled. Nothing is saved to disk.
                </div>
              ) : history.length === 0 ? (
                <div className="rounded-xl border border-zinc-800 bg-[#111216] p-6 text-center text-xs text-zinc-500">
                  No transcripts saved yet.
                </div>
              ) : (
                history.map((entry) => (
                  <div
                    key={entry.id}
                    className="rounded-xl border border-zinc-800 bg-[#111216] p-3.5"
                  >
                    <div className="mb-1 flex items-center justify-between text-[11px] text-zinc-500">
                      <span>
                        {new Date(entry.timestampMs).toLocaleString()} ·{" "}
                        {entry.language} · {entry.source}
                      </span>
                      <button
                        onClick={() => void handleCopy(entry.text)}
                        className="text-zinc-400 hover:text-white"
                      >
                        Copy
                      </button>
                    </div>
                    <p className="whitespace-pre-wrap text-sm text-zinc-100">
                      {entry.text}
                    </p>
                  </div>
                ))
              )}
            </div>
          )}

          {tab === "settings" && settings && (
            <div className="mx-auto flex max-w-2xl flex-col gap-4">
              <h1 className="text-xl font-semibold tracking-tight">Settings</h1>

              <div className="grid gap-3 rounded-xl border border-zinc-800 bg-[#111216] p-4 text-sm">
                <div className="flex items-start justify-between gap-4">
                  <div>
                    <div className="flex items-center gap-2 font-medium">
                      Global shortcut
                      {status?.shortcutActive && (
                        <span className="rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-medium text-emerald-300">
                          Active globally
                        </span>
                      )}
                    </div>
                    <div className="text-xs text-zinc-500">
                      Click and press keys, or toggle <strong>Meta / Win</strong>{" "}
                      if your desktop grabs it
                    </div>
                    {status?.shortcutError && (
                      <div className="mt-1.5 text-xs text-amber-300" role="alert">
                        {status.shortcutError}
                      </div>
                    )}
                    {pasteTools?.sessionType === "wayland" &&
                      !pasteTools.kdeAutoShortcut && (
                        <div className="mt-1.5 flex flex-wrap items-center gap-2 text-[11px] text-zinc-400">
                          <span>
                            On this Wayland desktop, bind your shortcut to{" "}
                            <code className="rounded bg-zinc-800 px-1 py-0.5 text-zinc-200">
                              tinyvoice --toggle-dictation
                            </code>
                          </span>
                          <button
                            type="button"
                            onClick={async () => {
                              try {
                                const p = await invoke<string>(
                                  "install_wayland_toggle_entry",
                                );
                                setNotice(`Added shortcut launcher at ${p}.`);
                              } catch (err) {
                                setNotice(String(err));
                              }
                            }}
                            className="rounded border border-zinc-700 px-2 py-0.5 text-[10px] text-zinc-200 hover:bg-zinc-800"
                          >
                            Add launcher entry
                          </button>
                        </div>
                      )}
                  </div>
                  <ShortcutRecorder
                    value={settings.shortcut}
                    onSave={async (shortcut) => {
                      await saveSettings({ shortcut });
                    }}
                  />
                </div>

                <div className="border-t border-zinc-800/70 pt-3">
                  <OverlayPicker
                    value={settings.overlayStyle}
                    language={settings.language}
                    onSelect={async (overlayStyle) => {
                      await saveSettings({ overlayStyle });
                    }}
                    onPreviewOnScreen={async () => {
                      await invoke("preview_overlay");
                    }}
                  />
                </div>

                <div className="flex items-center justify-between gap-4 border-t border-zinc-800/70 pt-3">
                  <div>
                    <div className="flex items-center gap-2 font-medium">
                      {pasteTools?.sessionType === "macos" ? "Input method" : "Paste method"}
                      {pasteTools?.sessionType === "wayland" &&
                        !pasteTools.wtypeUsable &&
                        !pasteTools.dotool &&
                        !pasteTools.ydotool &&
                        pasteTools.portalReady && (
                          <span className="rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-medium text-emerald-300">
                            Auto-paste ready
                          </span>
                        )}
                    </div>
                    <div className="text-xs text-zinc-500">
                      {settings.pasteMethod === "direct_type"
                        ? "Types straight at your active cursor without using the clipboard"
                        : "Pastes the finished text straight into your active field on stop"}
                    </div>
                  </div>
                  <div className="flex items-center gap-2">
                    {pasteTools?.sessionType === "wayland" &&
                      !pasteTools.wtypeUsable &&
                      !pasteTools.dotool &&
                      !pasteTools.ydotool &&
                      !pasteTools.portalReady &&
                      settings.pasteMethod !== "copy_only" && (
                        <button
                          type="button"
                          onClick={async () => {
                            try {
                              setNotice(
                                "Approve the desktop keyboard prompt once so TinyVoice can auto-paste.",
                              );
                              await invoke("enable_wayland_autopaste");
                              setPasteTools(
                                await invoke<PasteToolReport>("probe_paste_tools"),
                              );
                              setNotice(
                                "Wayland auto-paste enabled! Dictation will now paste straight into your input field.",
                              );
                            } catch (err) {
                              setNotice(String(err));
                            }
                          }}
                          className="rounded-lg bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white"
                        >
                          Enable Auto-Paste
                        </button>
                      )}
                    <select
                      value={settings.pasteMethod}
                      onChange={(e) =>
                        void saveSettings({
                          pasteMethod: e.target.value as PasteMethod,
                        })
                      }
                      className="rounded-lg border border-zinc-700 bg-[#0b0c0e] px-2.5 py-1.5 text-xs text-zinc-100"
                    >
                      {pasteTools?.sessionType === "macos" && (
                        <option value="direct_type">Direct typing (no clipboard)</option>
                      )}
                      <option value="ctrl_v">
                        {pasteTools?.sessionType === "macos" ? "Cmd+V" : "Ctrl+V"}
                      </option>
                      {pasteTools?.sessionType !== "macos" && (
                        <option value="shift_insert">Shift+Insert</option>
                      )}
                      <option value="ctrl_shift_v">
                        {pasteTools?.sessionType === "macos"
                          ? "Cmd+Shift+V"
                          : "Ctrl+Shift+V"}
                      </option>
                      <option value="copy_only">Copy only</option>
                    </select>
                  </div>
                </div>

                {settings.pasteMethod !== "direct_type" &&
                  (pasteTools?.sessionType !== "macos" || settings.pasteMethod !== "copy_only") && (
                    <label className="flex items-center justify-between gap-4 border-t border-zinc-800/70 pt-3">
                      <div>
                        <div className="font-medium">Restore clipboard</div>
                        <div className="text-xs text-zinc-500">
                          Restores previous text after paste if unchanged
                        </div>
                      </div>
                      <input
                        type="checkbox"
                        checked={settings.restoreClipboard}
                        onChange={(e) =>
                          void saveSettings({
                            restoreClipboard: e.target.checked,
                          })
                        }
                      />
                    </label>
                  )}

                <label className="flex items-center justify-between gap-4 border-t border-zinc-800/70 pt-3">
                  <div>
                    <div className="font-medium">Sound effects</div>
                    <div className="text-xs text-zinc-500">
                      Soft start, stop, and cancel chimes
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    checked={settings.soundEffects}
                    onChange={(e) =>
                      void saveSettings({ soundEffects: e.target.checked })
                    }
                  />
                </label>

                <label className="flex items-center justify-between gap-4 border-t border-zinc-800/70 pt-3">
                  <div>
                    <div className="font-medium">
                      Show live text in overlay
                    </div>
                    <div className="text-xs text-zinc-500">
                      Display the full live transcript in the floating overlay
                      (expands compact styles with a text chip)
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    checked={settings.showOverlayText}
                    onChange={(e) =>
                      void saveSettings({ showOverlayText: e.target.checked })
                    }
                  />
                </label>

                <label className="flex items-center justify-between gap-4 border-t border-zinc-800/70 pt-3">
                  <div>
                    <div className="flex items-center gap-2 font-medium">
                      Live typing in input field
                      <span className="rounded bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-semibold uppercase text-amber-300">
                        Experimental
                      </span>
                    </div>
                    <div className="text-xs text-zinc-500">
                      Streams text into the focused field while speaking. Stay
                      in the same field; some apps handle Malayalam/Unicode
                      better with paste-on-stop.
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    checked={settings.liveTyping}
                    onChange={(e) =>
                      void saveSettings({ liveTyping: e.target.checked })
                    }
                  />
                </label>

                <div className="flex flex-col gap-2.5 border-t border-zinc-800/70 pt-3">
                  <div className="flex items-center justify-between gap-4">
                    <div>
                      <div className="font-medium">
                        Mixed languages (no pack switching)
                      </div>
                      <div className="text-xs text-zinc-500">
                        Auto-switch between your primary language and a second
                        installed pack on natural pauses (requires{" "}
                        <code>tiny-lid</code>)
                      </div>
                    </div>
                    <div className="flex items-center gap-2">
                      {hasMlEnPair && !isMlEnMixed && (
                        <button
                          type="button"
                          onClick={toggleMlEnMix}
                          className="rounded-lg border border-sky-500/40 bg-sky-500/15 px-2.5 py-1 text-xs font-medium text-sky-200 hover:bg-sky-500/25"
                        >
                          Enable ML + EN
                        </button>
                      )}
                      <input
                        type="checkbox"
                        checked={settings.mixedLanguages}
                        onChange={(e) => {
                          const enabled = e.target.checked;
                          if (enabled && !settings.secondaryPackId) {
                            const fallback = installedPacks.find(
                              (p) => p.id !== settings.activePackId,
                            );
                            void saveSettings({
                              mixedLanguages: true,
                              secondaryPackId: fallback?.id ?? null,
                              secondaryLanguage:
                                fallback?.languages[0] ?? null,
                            });
                          } else {
                            void saveSettings({ mixedLanguages: enabled });
                          }
                        }}
                      />
                    </div>
                  </div>
                  {settings.mixedLanguages && (
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-xs text-zinc-400">
                        Second pack:
                      </span>
                      <select
                        value={settings.secondaryPackId ?? ""}
                        onChange={(e) => {
                          const pack = installedPacks.find(
                            (p) => p.id === e.target.value,
                          );
                          void saveSettings({
                            secondaryPackId: e.target.value || null,
                            secondaryLanguage:
                              pack?.languages[0] ?? null,
                          });
                        }}
                        className="rounded-lg border border-zinc-700 bg-[#0b0c0e] px-2.5 py-1.5 text-xs text-zinc-100"
                      >
                        <option value="">Select pack…</option>
                        {installedPacks.map((p) => (
                          <option key={p.id} value={p.id}>
                            {p.displayName}
                          </option>
                        ))}
                      </select>
                      <select
                        value={settings.secondaryLanguage ?? ""}
                        onChange={(e) =>
                          void saveSettings({
                            secondaryLanguage: e.target.value || null,
                          })
                        }
                        className="rounded-lg border border-zinc-700 bg-[#0b0c0e] px-2.5 py-1.5 text-xs text-zinc-100"
                      >
                        {(
                          secondaryPack?.languages ??
                          (settings.secondaryLanguage
                            ? [settings.secondaryLanguage]
                            : [])
                        ).map((l) => (
                          <option key={l} value={l}>
                            {l}
                          </option>
                        ))}
                      </select>
                      {!status?.lidInstalled && (
                        <span className="text-xs text-amber-300">
                          Install tiny-lid in Models to enable auto-mixing.
                        </span>
                      )}
                    </div>
                  )}
                </div>

                <label className="flex items-center justify-between gap-4 border-t border-zinc-800/70 pt-3">
                  <div>
                    <div className="font-medium">Microphone</div>
                    <div className="text-xs text-zinc-500">
                      Capture input device (16/44.1/48 kHz)
                    </div>
                  </div>
                  <select
                    value={settings.inputDevice ?? ""}
                    onChange={(e) =>
                      void saveSettings({
                        inputDevice: e.target.value || null,
                      })
                    }
                    className="max-w-[260px] rounded-lg border border-zinc-700 bg-[#0b0c0e] px-2.5 py-1.5 text-xs text-zinc-100"
                  >
                    <option value="">System default</option>
                    {devices.map((d) => (
                      <option key={d} value={d}>
                        {d}
                      </option>
                    ))}
                  </select>
                </label>

                <label className="flex items-center justify-between gap-4 border-t border-zinc-800/70 pt-3">
                  <div>
                    <div className="font-medium">
                      Auto language detect (file transcribe)
                    </div>
                    <div className="text-xs text-zinc-500">
                      Manual by default; opt-in TinyLID when installed
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    checked={settings.autoLanguage}
                    onChange={(e) =>
                      void saveSettings({ autoLanguage: e.target.checked })
                    }
                  />
                </label>

                <div className="flex items-center justify-between gap-4 border-t border-zinc-800/70 pt-3">
                  <div>
                    <div className="font-medium">Idle unload (minutes)</div>
                    <div className="text-xs text-zinc-500">
                      Worker process exits after idle time to return 100% RAM
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5">
                    {[1, 2, 5, 15, 30].map((m) => {
                      const active =
                        Math.round(settings.idleUnloadSecs / 60) === m;
                      return (
                        <button
                          key={m}
                          type="button"
                          onClick={() =>
                            void saveSettings({ idleUnloadSecs: m * 60 })
                          }
                          className={`rounded-md border px-2 py-1 text-[11px] font-medium transition ${active
                              ? "border-zinc-200 bg-zinc-100 text-zinc-950"
                              : "border-zinc-800 bg-[#0b0c0e] text-zinc-400 hover:border-zinc-600 hover:text-zinc-200"
                            }`}
                        >
                          {m}m
                        </button>
                      );
                    })}
                    <input
                      type="number"
                      min={1}
                      max={60}
                      value={Math.max(1, Math.round(settings.idleUnloadSecs / 60))}
                      onChange={(e) => {
                        const mins = Math.min(
                          60,
                          Math.max(1, Number(e.target.value) || 1),
                        );
                        void saveSettings({ idleUnloadSecs: mins * 60 });
                      }}
                      className="w-16 rounded-lg border border-zinc-700 bg-[#0b0c0e] px-2 py-1 text-center text-xs text-zinc-100"
                    />
                    <span className="text-xs text-zinc-500">min</span>
                  </div>
                </div>

                <label className="flex items-center justify-between gap-4 border-t border-zinc-800/70 pt-3">
                  <div>
                    <div className="font-medium">Start on login</div>
                    <div className="text-xs text-zinc-500">
                      Opt-in desktop autostart
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    checked={settings.autostart}
                    onChange={(e) =>
                      void saveSettings({ autostart: e.target.checked })
                    }
                  />
                </label>
              </div>

              {pasteTools?.sessionType === "macos" && (
                <div className="rounded-xl border border-zinc-800 bg-[#111216] p-4 text-xs text-zinc-400">
                  <div className="mb-1.5 flex items-center justify-between gap-3">
                    <span className="font-medium text-zinc-200">
                      macOS Direct Typing & Permissions
                    </span>
                    <button
                      type="button"
                      onClick={() => void saveSettings({ onboardingCompleted: false })}
                      className="rounded-md border border-zinc-700 px-2.5 py-1 text-[11px] text-zinc-200 hover:bg-zinc-800"
                    >
                      Run setup guide
                    </button>
                  </div>
                  If typing falls back to the clipboard, allow TinyVoice in
                  System Settings → Privacy &amp; Security → Accessibility,
                  then quit and reopen the app.
                </div>
              )}
              {pasteTools && pasteTools.sessionType !== "macos" && (
                <div className="rounded-xl border border-zinc-800 bg-[#111216] p-4 text-xs text-zinc-400">
                  <div className="mb-1.5 font-medium text-zinc-200">
                    Detected desktop paste tools
                  </div>
                  <div>
                    Session: <span className="text-zinc-200">{pasteTools.sessionType}</span> ·{" "}
                    wl-copy:{" "}
                    <span className="text-zinc-200">
                      {pasteTools.wlCopy ? "yes" : "no"}
                    </span>{" "}
                    · wtype:{" "}
                    <span className="text-zinc-200">
                      {pasteTools.wtypeUsable ? "usable" : "skipped/missing"}
                    </span>{" "}
                    · dotool:{" "}
                    <span className="text-zinc-200">
                      {pasteTools.dotool ? "yes" : "no"}
                    </span>{" "}
                    · ydotool:{" "}
                    <span className="text-zinc-200">
                      {pasteTools.ydotool ? "yes" : "no"}
                    </span>
                  </div>
                  <div className="mt-1 text-zinc-300">
                    Fallback: {pasteTools.recommendedFallback}
                  </div>
                </div>
              )}
            </div>
          )}

          {tab === "about" && (
            <div className="mx-auto flex max-w-2xl flex-col gap-4">
              <div className="flex items-center gap-3">
                <TinyVoiceMark width={48} height={48} />
                <div>
                  <h1 className="text-xl font-semibold tracking-tight">
                    TinyVoice {appVersion}
                  </h1>
                  <p className="text-xs text-zinc-400">
                    dev.shadCT.tinyvoice · CPU-only · Offline-first
                  </p>
                </div>
              </div>
              <div className="flex items-start gap-3 rounded-xl border border-zinc-800 bg-[#111216] p-4 text-xs leading-relaxed text-zinc-300">
                <ShieldCheck className="mt-0.5 h-4 w-4 shrink-0 text-emerald-400" />
                <div>
                  Audio stays on your device. There is no cloud API, no
                  telemetry, and no account. Network requests happen only when
                  you explicitly download a pinned SHA-256-verified TinyASR
                  model pack from Hugging Face. History is off by default.
                </div>
              </div>
              <div className="rounded-xl border border-zinc-800 bg-[#111216] p-4 text-xs leading-relaxed text-zinc-400">
                <div className="mb-1 font-medium text-zinc-200">Licenses</div>
                Distributed under <strong>GPL-3.0-or-later</strong>. Speech
                engine powered by TinyASR v10 (GPL-3.0-or-later) with Silero VAD
                (MIT). Full license and third-party attributions are in{" "}
                <code>LICENSE</code> and <code>NOTICE.md</code>.
              </div>
              <div className="rounded-xl border border-zinc-800 bg-[#111216] p-4 text-xs text-zinc-300">
                <div className="mb-1 font-medium text-zinc-100">Creator</div>
                <p className="mb-3 text-zinc-400">
                  Built by <strong className="text-zinc-200">Shad C T</strong>.
                </p>
                <div className="flex flex-wrap gap-2">
                  <button
                    type="button"
                    onClick={() => void openUrl("https://github.com/shad-ct/")}
                    className="flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-900 px-3 py-1.5 text-xs font-medium text-zinc-100 hover:bg-zinc-800"
                  >
                    GitHub <ExternalLink className="h-3.5 w-3.5 text-zinc-400" />
                  </button>
                  <button
                    type="button"
                    onClick={() =>
                      void openUrl("https://in.linkedin.com/in/shad-c-t")
                    }
                    className="flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-900 px-3 py-1.5 text-xs font-medium text-zinc-100 hover:bg-zinc-800"
                  >
                    LinkedIn{" "}
                    <ExternalLink className="h-3.5 w-3.5 text-zinc-400" />
                  </button>
                </div>
              </div>
            </div>
          )}
        </div>
      </main>
    </div>
  );
}
