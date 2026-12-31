import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  ArrowRight,
  Check,
  Download,
  Keyboard,
  Mic,
  ShieldCheck,
  Sparkles,
} from "lucide-react";
import TinyVoiceMark from "./icons/TinyVoiceMark";
import ShortcutRecorder from "./ShortcutRecorder";
import type {
  AppSettings,
  CatalogItemView,
  DownloadProgress,
  MacosPermissions,
  PasteMethod,
  StatusSnapshot,
} from "../types";

interface Props {
  settings: AppSettings;
  status: StatusSnapshot | null;
  catalog: CatalogItemView[];
  downloads: Record<string, DownloadProgress>;
  onSaveSettings: (patch: Partial<AppSettings>) => Promise<void>;
  onDownload: (id: string) => Promise<void>;
  onComplete: () => Promise<void>;
}

const STARTER_PACKS: Array<{
  id: string;
  label: string;
  sub: string;
  defaultLang: string;
}> = [
  {
    id: "en-ru-uk",
    label: "English",
    sub: "Fast & accurate · en, ru, uk",
    defaultLang: "en",
  },
  {
    id: "ta-te-kn-ml",
    label: "Malayalam / South Indian",
    sub: "ml, ta, te, kn",
    defaultLang: "ml",
  },
  {
    id: "hi-mr-ne",
    label: "Hindi / Marathi / Nepali",
    sub: "hi, mr, ne",
    defaultLang: "hi",
  },
];

function formatMiB(bytes: number): string {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
}

export default function OnboardingModal({
  settings,
  status,
  catalog,
  downloads,
  onSaveSettings,
  onDownload,
  onComplete,
}: Props) {
  const [perms, setPerms] = useState<MacosPermissions | null>(null);
  const [step, setStep] = useState<0 | 1 | 2>(0);
  const [grantRequested, setGrantRequested] = useState(false);
  const [restartError, setRestartError] = useState<string | null>(null);
  const needsRestart = perms?.accessibilityGranted && !perms.keyboardEventsAllowed;
  const [micReady, setMicReady] = useState(false);
  const [micError, setMicError] = useState<string | null>(null);
  const [packQuery, setPackQuery] = useState("");
  const [pendingPackId, setPendingPackId] = useState<string | null>(null);
  const [testText, setTestText] = useState("");

  const refreshPerms = useCallback(async () => {
    try {
      const p = await invoke<MacosPermissions>("check_macos_permissions");
      setPerms(p);
    } catch {
      setGrantRequested(true);
    }
  }, []);

  useEffect(() => {
    void refreshPerms();
  }, [refreshPerms]);

  // Poll Accessibility permission while on Step 1 so the green check lights up automatically.
  useEffect(() => {
    if (step !== 0) return;
    const onFocus = () => void refreshPerms();
    window.addEventListener("focus", onFocus);
    const id = window.setInterval(() => void refreshPerms(), 1200);
    return () => {
      window.removeEventListener("focus", onFocus);
      window.clearInterval(id);
    };
  }, [step, refreshPerms]);

  const installedPacks = useMemo(
    () => catalog.filter((c) => c.kind === "pack" && c.installed),
    [catalog],
  );

  // Auto-select newly installed starter pack once its download finishes.
  useEffect(() => {
    if (!pendingPackId) return;
    const pack = installedPacks.find((p) => p.id === pendingPackId);
    if (pack) {
      const starter = STARTER_PACKS.find((s) => s.id === pack.id);
      const lang =
        starter && pack.languages.includes(starter.defaultLang)
          ? starter.defaultLang
          : pack.languages[0] ?? "en";
      void onSaveSettings({ activePackId: pack.id, language: lang });
      setPendingPackId(null);
    }
  }, [pendingPackId, installedPacks, onSaveSettings]);

  const vadReady = Boolean(status?.vadInstalled);
  const modelsReady = vadReady && installedPacks.length > 0;

  const filteredExtraPacks = useMemo(() => {
    const q = packQuery.trim().toLowerCase();
    if (!q) return [];
    return catalog
      .filter(
        (item) =>
          item.kind === "pack" &&
          (item.id.toLowerCase().includes(q) ||
            item.displayName.toLowerCase().includes(q) ||
            item.languages.some((l) => l.toLowerCase().includes(q))),
      )
      .slice(0, 5);
  }, [catalog, packQuery]);

  const handleGrantAccessibility = async () => {
    if (needsRestart) {
      setRestartError(null);
      try {
        await invoke("restart_after_accessibility");
        await refreshPerms();
      } catch (error) {
        setRestartError(String(error));
      }
      return;
    }
    try {
      setGrantRequested(true);
      await invoke("request_macos_accessibility");
      await refreshPerms();
    } catch {
      await invoke("open_macos_privacy_pane", { pane: "accessibility" });
    }
  };

  const handleAllowMic = async () => {
    setMicError(null);
    try {
      await invoke("request_macos_microphone");
      setMicReady(true);
    } catch (err) {
      setMicError(String(err));
    }
  };

  const handleInstallPack = async (packId: string) => {
    setPendingPackId(packId);
    if (!vadReady && !downloads["silero-vad"]) {
      await onDownload("silero-vad");
    }
    const existing = catalog.find((c) => c.id === packId);
    if (existing && !existing.installed && !downloads[packId]) {
      await onDownload(packId);
    } else if (existing?.installed) {
      const starter = STARTER_PACKS.find((s) => s.id === packId);
      const lang =
        starter && existing.languages.includes(starter.defaultLang)
          ? starter.defaultLang
          : existing.languages[0] ?? "en";
      await onSaveSettings({ activePackId: packId, language: lang });
      setPendingPackId(null);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-[#090a0c]/95 p-6 backdrop-blur-md">
      <div className="flex w-full max-w-lg flex-col rounded-2xl border border-zinc-800/90 bg-[#111216] p-7 shadow-2xl">
        {/* Top bar */}
        <div className="mb-6 flex items-center justify-between">
          <div className="flex items-center gap-2.5">
            <TinyVoiceMark width={26} height={26} />
            <span className="text-sm font-semibold tracking-tight text-zinc-100">
              TinyVoice
            </span>
          </div>

          <div className="flex items-center gap-1.5">
            {Array.from({ length: 3 }).map((_, i) => (
              <span
                key={i}
                className={`h-1.5 rounded-full transition-all ${
                  i === step
                    ? "w-6 bg-zinc-100"
                    : i < step
                      ? "w-3 bg-emerald-400/70"
                      : "w-3 bg-zinc-800"
                }`}
              />
            ))}
          </div>

          <button
            type="button"
            onClick={() => void onComplete()}
            className="text-xs text-zinc-500 transition hover:text-zinc-200"
          >
            Skip
          </button>
        </div>

        {/* Step 0: Permissions (macOS) */}
        {step === 0 && (
          <div className="flex flex-col gap-5">
            <div>
              <h2 className="text-lg font-semibold tracking-tight text-zinc-50">
                Quick setup
              </h2>
              <p className="mt-1 text-xs leading-relaxed text-zinc-400">
                Allow two macOS permissions so TinyVoice can hear you and type
                directly into any active app — 100% offline.
              </p>
            </div>

            <div className="flex flex-col gap-2.5">
              {/* Accessibility */}
              <div className="flex items-center justify-between gap-3 rounded-xl border border-zinc-800/90 bg-[#0d0e11] p-3.5">
                <div className="flex items-start gap-3">
                  <div className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-zinc-800/80 text-zinc-200">
                    <Keyboard className="h-4 w-4" />
                  </div>
                  <div>
                    <div className="flex items-center gap-2 text-sm font-medium text-zinc-100">
                      Accessibility
                      {perms?.accessibilityGranted && (
                        <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-medium text-emerald-300">
                          <Check className="h-3 w-3" /> Granted
                        </span>
                      )}
                    </div>
                    <p className="mt-0.5 text-xs text-zinc-500">
                      {needsRestart
                        ? restartError ?? "Access is granted. Restart TinyVoice to refresh keyboard access. Closing the window leaves the app running."
                        : grantRequested && !perms?.accessibilityGranted
                          ? "Already enabled? Remove the old TinyVoice entry in Accessibility, add the app you just installed, then quit and reopen it."
                          : "Types at your cursor without using the clipboard."}
                    </p>
                  </div>
                </div>
                {perms && (!perms.accessibilityGranted || needsRestart) && (
                  <button
                    type="button"
                    onClick={() => void handleGrantAccessibility()}
                    className="shrink-0 rounded-lg bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-white"
                  >
                    {needsRestart ? "Restart TinyVoice" : grantRequested ? "Open Settings" : "Grant"}
                  </button>
                )}
              </div>

              {/* Microphone */}
              <div className="flex items-center justify-between gap-3 rounded-xl border border-zinc-800/90 bg-[#0d0e11] p-3.5">
                <div className="flex items-start gap-3">
                  <div className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-zinc-800/80 text-zinc-200">
                    <Mic className="h-4 w-4" />
                  </div>
                  <div>
                    <div className="flex items-center gap-2 text-sm font-medium text-zinc-100">
                      Microphone
                      {micReady && (
                        <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-medium text-emerald-300">
                          <Check className="h-3 w-3" /> Ready
                        </span>
                      )}
                    </div>
                    <p className="mt-0.5 text-xs text-zinc-500">
                      On-device speech capture. Audio never leaves your Mac.
                    </p>
                    {micError && (
                      <p className="mt-1 text-[11px] text-amber-300">
                        Enable TinyVoice in System Settings → Microphone.
                      </p>
                    )}
                  </div>
                </div>
                {!micReady && (
                  <button
                    type="button"
                    onClick={() => void handleAllowMic()}
                    className="shrink-0 rounded-lg border border-zinc-700 px-3 py-1.5 text-xs font-medium text-zinc-200 transition hover:bg-zinc-800"
                  >
                    Allow
                  </button>
                )}
              </div>
            </div>

            <div className="flex items-center gap-2 rounded-lg bg-zinc-900/60 px-3 py-2 text-[11px] text-zinc-400">
              <ShieldCheck className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
              No account, no cloud API, no telemetry.
            </div>
          </div>
        )}

        {/* Step 1: Voice Model */}
        {step === 1 && (
          <div className="flex flex-col gap-4">
            <div>
              <h2 className="text-lg font-semibold tracking-tight text-zinc-50">
                Choose your language
              </h2>
              <p className="mt-1 text-xs leading-relaxed text-zinc-400">
                Pick a compact offline voice model. Required voice detection (
                <span className="text-zinc-300">silero-vad</span>) installs
                automatically.
              </p>
            </div>

            {modelsReady && (
              <div className="flex items-center justify-between rounded-xl border border-emerald-500/25 bg-emerald-500/10 px-3.5 py-2.5 text-xs text-emerald-200">
                <span className="flex items-center gap-2">
                  <Check className="h-4 w-4 text-emerald-400" />
                  Ready with{" "}
                  <strong>
                    {settings.activePackId ?? installedPacks[0]?.id}
                  </strong>{" "}
                  ({settings.language})
                </span>
              </div>
            )}

            <div className="flex flex-col gap-2">
              {STARTER_PACKS.map((starter) => {
                const item = catalog.find((c) => c.id === starter.id);
                const dl = downloads[starter.id];
                const vadDl = downloads["silero-vad"];
                const pct =
                  dl && dl.total > 0
                    ? Math.min(100, Math.round((dl.downloaded / dl.total) * 100))
                    : vadDl && vadDl.total > 0 && pendingPackId === starter.id
                      ? Math.min(
                          100,
                          Math.round((vadDl.downloaded / vadDl.total) * 100),
                        )
                      : 0;
                const isDownloading = Boolean(
                  dl || (pendingPackId === starter.id && vadDl),
                );
                const isActive =
                  item?.installed && settings.activePackId === starter.id;

                return (
                  <div
                    key={starter.id}
                    className="flex flex-col gap-2 rounded-xl border border-zinc-800/90 bg-[#0d0e11] p-3"
                  >
                    <div className="flex items-center justify-between gap-3">
                      <div className="min-w-0">
                        <div className="flex items-center gap-2 text-sm font-medium text-zinc-100">
                          {starter.label}
                          {item && (
                            <span className="text-[11px] font-normal text-zinc-500">
                              {formatMiB(item.bytes)}
                            </span>
                          )}
                        </div>
                        <div className="text-xs text-zinc-500">
                          {starter.sub}
                        </div>
                      </div>
                      {isDownloading ? (
                        <span className="text-xs tabular-nums text-zinc-300">
                          {pct}%
                        </span>
                      ) : isActive ? (
                        <span className="inline-flex items-center gap-1 rounded-lg bg-zinc-100 px-2.5 py-1 text-xs font-medium text-zinc-950">
                          <Check className="h-3.5 w-3.5" /> Selected
                        </span>
                      ) : item?.installed ? (
                        <button
                          type="button"
                          onClick={() => void handleInstallPack(starter.id)}
                          className="rounded-lg border border-zinc-700 px-2.5 py-1 text-xs text-zinc-200 hover:bg-zinc-800"
                        >
                          Use
                        </button>
                      ) : (
                        <button
                          type="button"
                          onClick={() => void handleInstallPack(starter.id)}
                          className="inline-flex items-center gap-1 rounded-lg bg-zinc-100 px-2.5 py-1 text-xs font-medium text-zinc-950 hover:bg-white"
                        >
                          <Download className="h-3.5 w-3.5" /> Install
                        </button>
                      )}
                    </div>
                    {isDownloading && (
                      <div className="h-1 overflow-hidden rounded-full bg-zinc-800">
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

            {/* Optional search for other 38 packs */}
            <div>
              <input
                value={packQuery}
                onChange={(e) => setPackQuery(e.target.value)}
                placeholder="Need another language? Search (es, fr, de, ar, ja…)"
                className="w-full rounded-lg border border-zinc-800 bg-[#0b0c0e] px-3 py-1.5 text-xs text-zinc-100 outline-none placeholder:text-zinc-600 focus:border-zinc-600"
              />
              {filteredExtraPacks.length > 0 && (
                <div className="mt-2 flex flex-col gap-1.5">
                  {filteredExtraPacks.map((item) => {
                    const dl = downloads[item.id];
                    const pct =
                      dl && dl.total > 0
                        ? Math.min(
                            100,
                            Math.round((dl.downloaded / dl.total) * 100),
                          )
                        : 0;
                    return (
                      <div
                        key={item.id}
                        className="flex items-center justify-between rounded-lg border border-zinc-800/70 bg-[#0d0e11] px-3 py-2 text-xs"
                      >
                        <div className="min-w-0 truncate">
                          <span className="text-zinc-200">
                            {item.displayName}
                          </span>{" "}
                          <span className="text-zinc-500">
                            · {item.languages.join(", ")}
                          </span>
                        </div>
                        {dl ? (
                          <span className="text-zinc-400">{pct}%</span>
                        ) : (
                          <button
                            type="button"
                            onClick={() => void handleInstallPack(item.id)}
                            className="ml-2 shrink-0 rounded bg-zinc-800 px-2 py-1 text-[11px] text-zinc-100 hover:bg-zinc-700"
                          >
                            {item.installed ? "Use" : "Install"}
                          </button>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          </div>
        )}

        {/* Step 2: Shortcut, Direct Typing & Live Test */}
        {step === 2 && (
          <div className="flex flex-col gap-4">
            <div>
              <h2 className="text-lg font-semibold tracking-tight text-zinc-50">
                You’re ready
              </h2>
              <p className="mt-1 text-xs leading-relaxed text-zinc-400">
                Press your shortcut anywhere to start speaking, then press again
                to type straight into your active field.
              </p>
            </div>

            <div className="flex flex-col gap-3 rounded-xl border border-zinc-800/90 bg-[#0d0e11] p-3.5">
              <div className="flex items-center justify-between gap-3">
                <div>
                  <div className="text-xs font-medium text-zinc-200">
                    Global shortcut
                  </div>
                  <div className="text-[11px] text-zinc-500">
                    Click to customize
                  </div>
                </div>
                <ShortcutRecorder
                  value={settings.shortcut}
                  onSave={async (shortcut) => {
                    await onSaveSettings({ shortcut });
                  }}
                />
              </div>

              <div className="flex items-center justify-between gap-3 border-t border-zinc-800/70 pt-3">
                <div>
                  <div className="text-xs font-medium text-zinc-200">
                    Input style
                  </div>
                  <div className="text-[11px] text-zinc-500">
                    Direct typing leaves your clipboard untouched
                  </div>
                </div>
                <div className="flex rounded-lg border border-zinc-800 bg-[#090a0c] p-0.5 text-[11px]">
                  {(
                    [
                      ["direct_type", "Direct type"],
                      ["ctrl_v", "Cmd+V"],
                    ] as Array<[PasteMethod, string]>
                  ).map(([val, label]) => (
                    <button
                      key={val}
                      type="button"
                      onClick={() => void onSaveSettings({ pasteMethod: val })}
                      className={`rounded-md px-2.5 py-1 font-medium transition ${
                        settings.pasteMethod === val
                          ? "bg-zinc-100 text-zinc-950"
                          : "text-zinc-400 hover:text-zinc-200"
                      }`}
                    >
                      {label}
                    </button>
                  ))}
                </div>
              </div>
            </div>

            {/* Try it box */}
            <div>
              <div className="mb-1.5 flex items-center gap-1.5 text-[11px] font-medium text-zinc-400">
                <Sparkles className="h-3 w-3 text-zinc-300" />
                Try dictating right here
              </div>
              <textarea
                rows={3}
                value={testText}
                onChange={(e) => setTestText(e.target.value)}
                placeholder={`Click here, press ${settings.shortcut || "your shortcut"}, speak a sentence, and press again…`}
                className="w-full resize-none rounded-xl border border-zinc-800 bg-[#0b0c0e] p-3 text-sm text-zinc-100 outline-none placeholder:text-zinc-600 focus:border-zinc-600"
              />
            </div>
          </div>
        )}

        {/* Footer navigation */}
        <div className="mt-6 flex items-center justify-between border-t border-zinc-800/70 pt-4">
          {step > 0 ? (
            <button
              type="button"
              onClick={() => setStep((s) => (s > 0 ? ((s - 1) as 0 | 1 | 2) : s))}
              className="rounded-lg px-3 py-1.5 text-xs text-zinc-400 transition hover:bg-zinc-800 hover:text-zinc-100"
            >
              Back
            </button>
          ) : (
            <span />
          )}

          {step < 2 ? (
            <button
              type="button"
              onClick={() => {
                setStep((s) => ((s + 1) as 0 | 1 | 2));
              }}
              className="inline-flex items-center gap-1.5 rounded-lg bg-zinc-100 px-4 py-2 text-xs font-medium text-zinc-950 transition hover:bg-white"
            >
              Continue <ArrowRight className="h-3.5 w-3.5" />
            </button>
          ) : (
            <button
              type="button"
              onClick={() => void onComplete()}
              className="inline-flex items-center gap-1.5 rounded-lg bg-zinc-100 px-4 py-2 text-xs font-medium text-zinc-950 transition hover:bg-white"
            >
              Start using TinyVoice <ArrowRight className="h-3.5 w-3.5" />
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
