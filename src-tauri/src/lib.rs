mod audio;
mod history;
mod kde_shortcut;
mod live_typer;
mod overlay_window;
mod paste;
mod settings;
mod sound;
mod state;
mod wayland_paste;

use crate::history::HistoryEntry;
use crate::paste::{PasteOutcome, PasteToolReport};
use crate::settings::{AppSettings, OverlayStyle};
use crate::sound::SoundCue;
use crate::state::{ActiveDictation, AppState, CatalogItemView, SessionPhase, StatusSnapshot};
use serde::Serialize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_autostart::ManagerExt as AutostartExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tinyvoice_core::download;
use tinyvoice_core::ipc::LanguageModelSpec;
use tinyvoice_core::pack;
use tinyvoice_core::recognition::{self, UpdateKind};
use tinyvoice_core::worker::WorkerEvent;

const TRAY_ID: &str = "tinyvoice-tray";

static ICON_IDLE: &[u8] = include_bytes!("../resources/tray_idle_dark.png");
static ICON_REC: &[u8] = include_bytes!("../resources/tray_recording_dark.png");
static ICON_TRANS: &[u8] = include_bytes!("../resources/tray_transcribing_dark.png");
static ICON_WARN: &[u8] = include_bytes!("../resources/tray_idle_warning_dark.png");

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PartialPayload {
    committed: String,
    tentative: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FinalPayload {
    text: String,
    language: String,
    outcome: PasteOutcome,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DownloadProgressPayload {
    id: String,
    downloaded: u64,
    total: u64,
    done: bool,
    error: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FileProgressPayload {
    progress: f32,
    text: Option<String>,
    done: bool,
    canceled: bool,
    error: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PillPayload {
    mode: &'static str,
    label: String,
}

#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct OverlayConfigPayload {
    style: OverlayStyle,
    language: String,
    show_overlay_text: bool,
    secondary_language: Option<String>,
}

fn overlay_config_from_settings(s: &AppSettings) -> OverlayConfigPayload {
    let secondary_language = if s.mixed_languages {
        s.secondary_language
            .as_deref()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
    } else {
        None
    };
    OverlayConfigPayload {
        style: s.overlay_style,
        language: s.language.clone(),
        show_overlay_text: s.show_overlay_text,
        secondary_language,
    }
}

fn play_sound(state: &AppState, cue: SoundCue) {
    let enabled = state
        .settings
        .lock()
        .map(|s| s.sound_effects)
        .unwrap_or(true);
    if enabled {
        sound::play(cue);
    }
}

fn saved_overlay_pos(ox: Option<i32>, oy: Option<i32>) -> Option<(i32, i32)> {
    match (ox, oy) {
        // Legacy Wayland outerPosition() wrote (0, 0) on every drag; treat that sentinel as unset
        // so the overlay defaults to bottom-center / top-center instead of stuck at top-left.
        (Some(0), Some(0)) => None,
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    }
}

fn emit_overlay_config(app: &AppHandle, state: &AppState) {
    let (cfg, ox, oy) = state
        .settings
        .lock()
        .map(|s| (overlay_config_from_settings(&s), s.overlay_x, s.overlay_y))
        .unwrap_or_else(|_| {
            (
                OverlayConfigPayload {
                    style: OverlayStyle::MonoTitaniumPill,
                    language: "en".into(),
                    show_overlay_text: true,
                    secondary_language: None,
                },
                None,
                None,
            )
        });
    let (w, h) = cfg.style.dimensions();
    if let Ok(mut sz) = state.overlay_size.lock() {
        *sz = (w, h);
    }
    if let Some(win) = app.get_webview_window("status_pill") {
        if cfg.style == OverlayStyle::None {
            overlay_window::hide_overlay(&win);
        } else {
            overlay_window::resize_overlay(&win, w, h);
            if let Some((x, y)) = saved_overlay_pos(ox, oy) {
                overlay_window::move_overlay(app, &win, x, y, w, h);
            }
        }
    }
    let _ = app.emit("tinyvoice://overlay-config", cfg);
}

fn show_pill(app: &AppHandle, state: &AppState, mode: &'static str, label: &str) {
    state.pill_generation.fetch_add(1, Ordering::SeqCst);
    let (cfg, ox, oy) = state
        .settings
        .lock()
        .map(|s| (overlay_config_from_settings(&s), s.overlay_x, s.overlay_y))
        .unwrap_or_else(|_| {
            (
                OverlayConfigPayload {
                    style: OverlayStyle::MonoTitaniumPill,
                    language: "en".into(),
                    show_overlay_text: true,
                    secondary_language: None,
                },
                None,
                None,
            )
        });
    if cfg.style == OverlayStyle::None {
        return;
    }
    let (w, h) = cfg.style.dimensions();
    if let Ok(mut sz) = state.overlay_size.lock() {
        *sz = (w, h);
    }
    let _ = app.emit("tinyvoice://overlay-config", cfg.clone());
    let _ = app.emit(
        "tinyvoice://pill",
        PillPayload {
            mode,
            label: label.to_string(),
        },
    );
    if let Some(win) = app.get_webview_window("status_pill") {
        overlay_window::show_overlay(
            app,
            &win,
            cfg.style.is_top_edge(),
            w,
            h,
            saved_overlay_pos(ox, oy),
        );
    }
}

fn hide_pill_later(app: AppHandle, state: Arc<AppState>, delay_ms: u64) {
    let expected_gen = state.pill_generation.load(Ordering::SeqCst);
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(delay_ms));
        if state.pill_generation.load(Ordering::SeqCst) != expected_gen {
            return;
        }
        let still_idle = state
            .phase
            .lock()
            .map(|p| *p == SessionPhase::Idle)
            .unwrap_or(true);
        if still_idle {
            if let Some(win) = app.get_webview_window("status_pill") {
                overlay_window::hide_overlay(&win);
            }
        }
    });
}

fn set_tray_icon(app: &AppHandle, phase: SessionPhase, warn: bool) {
    let (bytes, tip) = match (phase, warn) {
        (SessionPhase::Listening, _) => (ICON_REC, "TinyVoice — Recording…"),
        (SessionPhase::Loading, _) => (ICON_TRANS, "TinyVoice — Loading model…"),
        (SessionPhase::Finalizing, _) => (ICON_TRANS, "TinyVoice — Processing…"),
        (SessionPhase::Idle, true) => (ICON_WARN, "TinyVoice — Model missing"),
        (SessionPhase::Idle, false) => (ICON_IDLE, "TinyVoice — Offline Voice Dictation"),
    };
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        if let Ok(img) = Image::from_bytes(bytes) {
            let _ = tray.set_icon(Some(img));
        }
        let _ = tray.set_tooltip(Some(tip));
    }
}

fn emit_status(app: &AppHandle, state: &AppState) {
    let snap = state.snapshot();
    let missing_vad = !snap.vad_installed;
    set_tray_icon(app, snap.phase, missing_vad);
    let _ = app.emit("tinyvoice://status", snap);
}

fn show_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

fn start_dictation_inner(app: &AppHandle, state: &AppState) -> Result<(), String> {
    let (pack_id, language, device_name, auto_lang, min_prob, mixed_languages, secondary_pack, secondary_lang) = {
        let s = state
            .settings
            .lock()
            .map_err(|_| "settings lock poisoned")?;
        let pack = s.active_pack_id.clone().ok_or_else(|| {
            "No language pack selected. Open Models to install or pick one.".to_string()
        })?;
        (
            pack,
            s.language.clone(),
            s.input_device.clone(),
            s.auto_language,
            s.min_lid_confidence,
            s.mixed_languages,
            s.secondary_pack_id.clone(),
            s.secondary_language.clone(),
        )
    };

    {
        let active = state.active.lock().map_err(|_| "active lock poisoned")?;
        if active.is_some() {
            return Err("Dictation is already active.".into());
        }
    }

    let mdir = settings::models_dir();
    let effective_lang =
        if auto_lang && state.catalog.verified_asset_path("tiny-lid", &mdir).is_ok() {
            language.clone()
        } else {
            language.clone()
        };
    let _ = min_prob;

    state
        .catalog
        .verified_language_paths(&pack_id, &effective_lang, &mdir)
        .map_err(|e| format!("Model check failed: {e}"))?;

    let (extra_models, session_lang) = resolve_mixed_models(
        app,
        &state.catalog,
        &mdir,
        &effective_lang,
        mixed_languages,
        secondary_pack.as_deref(),
        secondary_lang.as_deref(),
    );

    // The worker reports `Loading` only when it actually has to load weights, and
    // `Listening` once the session is live. Setting `Loading` here eagerly made an
    // already-loaded model flash "Loading model…" on every hotkey toggle.
    let start_res = if extra_models.is_empty() {
        state
            .worker
            .start_installed(mdir, &pack_id, &effective_lang)
    } else {
        state
            .worker
            .start_mixed_installed(mdir, &pack_id, &effective_lang, &extra_models)
    };
    let generation = match start_res {
        Ok(generation) => generation,
        Err(err) => {
            if let Ok(mut phase) = state.phase.lock() {
                *phase = SessionPhase::Idle;
            }
            show_pill(app, state, "error", "Model error");
            let st_arc = Arc::clone(app.state::<Arc<AppState>>().inner());
            hide_pill_later(app.clone(), st_arc, 1800);
            emit_status(app, state);
            return Err(format!("Could not start TinyASR worker: {err:?}"));
        }
    };

    let (tx, rx) = mpsc::sync_channel::<Vec<f32>>(64);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    let audio_stop = Arc::new(AtomicBool::new(false));
    let capture_stop = Arc::clone(&audio_stop);
    let dev_for_thread = device_name;
    thread::Builder::new()
        .name("tinyvoice-audio-capture".into())
        .spawn(move || {
            let handle = match crate::audio::start_capture(dev_for_thread.as_deref(), tx) {
                Ok(h) => {
                    let _ = ready_tx.send(Ok(()));
                    h
                }
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return;
                }
            };
            while !capture_stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(25));
            }
            drop(handle);
        })
        .map_err(|e| format!("spawn audio capture: {e}"))?;

    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            audio_stop.store(true, Ordering::Relaxed);
            let _ = state.worker.cancel(generation);
            if let Ok(mut phase) = state.phase.lock() {
                *phase = SessionPhase::Idle;
            }
            show_pill(app, state, "error", "Mic error");
            let st_arc = Arc::clone(app.state::<Arc<AppState>>().inner());
            hide_pill_later(app.clone(), st_arc, 1800);
            emit_status(app, state);
            return Err(err);
        }
        Err(_) => {
            audio_stop.store(true, Ordering::Relaxed);
            let _ = state.worker.cancel(generation);
            if let Ok(mut phase) = state.phase.lock() {
                *phase = SessionPhase::Idle;
            }
            emit_status(app, state);
            return Err("Timed out opening microphone.".into());
        }
    }

    let feed_stop = Arc::clone(&audio_stop);
    let worker = Arc::clone(&state.worker);
    let app_level = app.clone();
    thread::Builder::new()
        .name("tinyvoice-audio-feed".into())
        .spawn(move || {
            let mut last_level_emit = std::time::Instant::now();
            while !feed_stop.load(Ordering::Relaxed) {
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(chunk) => {
                        if last_level_emit.elapsed() >= Duration::from_millis(65) {
                            let sum_sq: f32 = chunk.iter().map(|s| s * s).sum();
                            let rms = (sum_sq / chunk.len().max(1) as f32).sqrt();
                            let norm = (rms * 5.0).clamp(0.0, 1.0);
                            let _ = app_level.emit("tinyvoice://level", norm);
                            last_level_emit = std::time::Instant::now();
                        }
                        let _ = worker.feed(generation, &chunk);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            let _ = app_level.emit("tinyvoice://level", 0.0f32);
        })
        .map_err(|e| format!("spawn audio feeder: {e}"))?;

    let live_typer_gen = if state
        .settings
        .lock()
        .map(|s| s.live_typing && s.paste_method != settings::PasteMethod::CopyOnly)
        .unwrap_or(false)
    {
        state
            .live_typer
            .lock()
            .ok()
            .map(|mut typer| typer.begin_session())
    } else {
        None
    };

    if let Ok(mut active) = state.active.lock() {
        *active = Some(ActiveDictation {
            generation,
            language: session_lang,
            cancel_requested: false,
            audio_stop,
            live_typer_gen,
        });
    }
    emit_status(app, state);
    Ok(())
}

fn stop_dictation_inner(app: &AppHandle, state: &AppState) -> Result<(), String> {
    let generation = {
        let mut active = state.active.lock().map_err(|_| "active lock poisoned")?;
        let Some(sess) = active.as_mut() else {
            return Ok(());
        };
        sess.audio_stop.store(true, Ordering::Relaxed);
        sess.generation
    };
    play_sound(state, SoundCue::Stop);
    if let Ok(mut phase) = state.phase.lock() {
        *phase = SessionPhase::Finalizing;
    }
    show_pill(app, state, "processing", "Processing…");
    emit_status(app, state);
    state
        .worker
        .stop(generation)
        .map_err(|e| format!("stop worker: {e:?}"))
}

fn cancel_dictation_inner(app: &AppHandle, state: &AppState) -> Result<(), String> {
    let (generation, lt_gen) = {
        let mut active = state.active.lock().map_err(|_| "active lock poisoned")?;
        let Some(sess) = active.as_mut() else {
            return Ok(());
        };
        sess.cancel_requested = true;
        sess.audio_stop.store(true, Ordering::Relaxed);
        (sess.generation, sess.live_typer_gen)
    };
    if let Some(g) = lt_gen {
        if let Ok(mut typer) = state.live_typer.lock() {
            if typer.current_generation() == g {
                typer.cancel();
            }
        }
    }
    play_sound(state, SoundCue::Cancel);
    let _ = state.worker.cancel(generation);
    emit_status(app, state);
    Ok(())
}

fn toggle_dictation(app: &AppHandle) {
    let state = app.state::<Arc<AppState>>();
    let is_active = state.active.lock().map(|g| g.is_some()).unwrap_or(false);
    let result = if is_active {
        stop_dictation_inner(app, &state)
    } else {
        start_dictation_inner(app, &state)
    };
    match result {
        Ok(()) => {
            if let Ok(mut last_error) = state.action_error.lock() {
                *last_error = None;
            }
        }
        Err(err) => {
            eprintln!("TinyVoice dictation action failed: {err}");
            if let Ok(mut last_error) = state.action_error.lock() {
                *last_error = Some(err.clone());
            }
            show_main_window(app);
            let _ = app.emit("tinyvoice://notice", err);
        }
    }
    emit_status(app, &state);
}

fn spawn_event_forwarder(app: AppHandle, state: Arc<AppState>) {
    let _ = thread::Builder::new()
        .name("tinyvoice-events".into())
        .spawn(move || {
            loop {
                let Some(event) = state.worker.recv_event_timeout(Duration::from_millis(250))
                else {
                    continue;
                };
                match event {
                    WorkerEvent::Loading { .. } => {
                        if let Ok(mut p) = state.phase.lock() {
                            *p = SessionPhase::Loading;
                        }
                        show_pill(&app, &state, "loading", "Loading model…");
                        emit_status(&app, &state);
                    }
                    WorkerEvent::Listening { .. } => {
                        if let Ok(mut p) = state.phase.lock() {
                            *p = SessionPhase::Listening;
                        }
                        play_sound(&state, SoundCue::Start);
                        show_pill(&app, &state, "recording", "Recording");
                        emit_status(&app, &state);
                    }
                    WorkerEvent::Text {
                        kind,
                        committed,
                        tentative,
                        ..
                    } => {
                        let (is_canceled, lt_gen) = state
                            .active
                            .lock()
                            .ok()
                            .and_then(|g| {
                                g.as_ref().map(|a| (a.cancel_requested, a.live_typer_gen))
                            })
                            .unwrap_or((true, None));
                        if !is_canceled
                            && matches!(
                                kind,
                                UpdateKind::Partial | UpdateKind::Commit | UpdateKind::Replace
                            )
                        {
                            // Always push live overlay update first so UI never waits on input IPC.
                            let _ = app.emit(
                                "tinyvoice://partial",
                                PartialPayload {
                                    committed: committed.clone(),
                                    tentative,
                                },
                            );
                            // Stream committed clauses into the focused input field (append-only,
                            // UTF-8 clipboard chunk paste on Wayland so Malayalam & ML+EN never
                            // drop characters or spam fragile Backspaces).
                            if kind == UpdateKind::Commit && !committed.is_empty() {
                                if let Some(g) = lt_gen {
                                    let paste_method = state
                                        .settings
                                        .lock()
                                        .map(|s| s.paste_method)
                                        .unwrap_or_default();
                                    if let Ok(mut typer) = state.live_typer.lock() {
                                        let _ = typer.append_committed_for_generation(
                                            g,
                                            &committed,
                                            paste_method,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    WorkerEvent::Final { text, .. } => {
                        let (canceled, lang, lt_gen) = if let Ok(mut active) = state.active.lock() {
                            if let Some(sess) = active.take() {
                                sess.audio_stop.store(true, Ordering::Relaxed);
                                (sess.cancel_requested, sess.language, sess.live_typer_gen)
                            } else {
                                (true, String::new(), None)
                            }
                        } else {
                            (true, String::new(), None)
                        };
                        if let Ok(mut p) = state.phase.lock() {
                            *p = SessionPhase::Idle;
                        }
                        emit_status(&app, &state);
                        if canceled {
                            if let Some(g) = lt_gen {
                                if let Ok(mut typer) = state.live_typer.lock() {
                                    if typer.current_generation() == g {
                                        typer.cancel();
                                    }
                                }
                            }
                        } else {
                            let (paste_method, restore_cb, history_on) = state
                                .settings
                                .lock()
                                .map(|s| (s.paste_method, s.restore_clipboard, s.history_enabled))
                                .unwrap_or_default();
                            let app_clone = app.clone();
                            let state_clone = Arc::clone(&state);
                            let final_text = text.clone();
                            let final_lang = lang.clone();
                            thread::spawn(move || {
                                let outcome = if let Some(g) = lt_gen {
                                    if let Ok(mut typer) = state_clone.live_typer.lock() {
                                        if typer.current_generation() == g {
                                            typer.finish(&final_text, paste_method, restore_cb)
                                        } else {
                                            paste::insert_final_text(
                                                &final_text,
                                                paste_method,
                                                restore_cb,
                                            )
                                        }
                                    } else {
                                        paste::insert_final_text(
                                            &final_text,
                                            paste_method,
                                            restore_cb,
                                        )
                                    }
                                } else {
                                    paste::insert_final_text(
                                        &final_text,
                                        paste_method,
                                        restore_cb,
                                    )
                                };
                                let _ = history::append_history(
                                    history_on,
                                    &final_lang,
                                    "dictation",
                                    &final_text,
                                );
                                let done_label = if outcome.inserted {
                                    "Inserted"
                                } else if outcome.copied_to_clipboard {
                                    "Copied"
                                } else {
                                    "No speech"
                                };
                                show_pill(&app_clone, &state_clone, "done", done_label);
                                hide_pill_later(app_clone.clone(), state_clone, 1300);
                                let _ = app_clone.emit(
                                    "tinyvoice://final",
                                    FinalPayload {
                                        text: final_text,
                                        language: final_lang,
                                        outcome,
                                    },
                                );
                            });
                        }
                    }
                    WorkerEvent::Canceled { .. } => {
                        let lt_gen = if let Ok(mut active) = state.active.lock() {
                            if let Some(sess) = active.take() {
                                sess.audio_stop.store(true, Ordering::Relaxed);
                                sess.live_typer_gen
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(g) = lt_gen {
                            if let Ok(mut typer) = state.live_typer.lock() {
                                if typer.current_generation() == g {
                                    typer.cancel();
                                }
                            }
                        }
                        if let Ok(mut p) = state.phase.lock() {
                            *p = SessionPhase::Idle;
                        }
                        show_pill(&app, &state, "canceled", "Canceled");
                        hide_pill_later(app.clone(), Arc::clone(&state), 900);
                        let _ = app.emit(
                            "tinyvoice://partial",
                            PartialPayload {
                                committed: String::new(),
                                tentative: String::new(),
                            },
                        );
                        emit_status(&app, &state);
                    }
                    WorkerEvent::Error { message, .. } => {
                        let lt_gen = if let Ok(mut active) = state.active.lock() {
                            if let Some(sess) = active.take() {
                                sess.audio_stop.store(true, Ordering::Relaxed);
                                sess.live_typer_gen
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(g) = lt_gen {
                            if let Ok(mut typer) = state.live_typer.lock() {
                                if typer.current_generation() == g {
                                    typer.cancel();
                                }
                            }
                        }
                        if let Ok(mut p) = state.phase.lock() {
                            *p = SessionPhase::Idle;
                        }
                        show_pill(&app, &state, "error", "Error");
                        hide_pill_later(app.clone(), Arc::clone(&state), 1800);
                        let _ = app.emit("tinyvoice://notice", message);
                        emit_status(&app, &state);
                    }
                    WorkerEvent::Unloaded => {
                        emit_status(&app, &state);
                    }
                }
            }
        });
}

fn normalize_shortcut(shortcut_str: &str) -> String {
    shortcut_str
        .split('+')
        .map(|part| match part.trim().to_ascii_lowercase().as_str() {
            "meta" | "win" | "windows" | "os" => "Super".to_string(),
            #[cfg(target_os = "macos")]
            "cmd" | "command" => "Super".to_string(),
            "control" => "Ctrl".to_string(),
            #[cfg(target_os = "macos")]
            "option" => "Alt".to_string(),
            _ => part.trim().to_string(),
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("+")
}

fn register_shortcut(app: &AppHandle, shortcut_str: &str) -> Result<(), String> {
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();
    let normalized = normalize_shortcut(shortcut_str);
    // On KDE Plasma Wayland, register directly with kglobalaccel so Meta/Super combos work
    // globally across every app with zero manual System Settings steps.
    if kde_shortcut::is_kde_plasma() {
        return kde_shortcut::sync_shortcut(&normalized).map(|_| ());
    }
    if normalized.is_empty() {
        return Ok(());
    }
    gs.on_shortcut(normalized.as_str(), |app, _shortcut, event| {
        if event.state() == ShortcutState::Pressed {
            toggle_dictation(app);
        }
    })
    .map_err(|e| format!("register shortcut '{normalized}': {e}"))
}

fn record_shortcut_state(state: &AppState, active: bool, error: Option<String>) {
    if let Ok(mut registered) = state.shortcut_active.lock() {
        *registered = active;
    }
    if let Ok(mut last_error) = state.shortcut_error.lock() {
        *last_error = error;
    }
}

#[tauri::command]
fn install_wayland_toggle_entry() -> Result<String, String> {
    kde_shortcut::write_toggle_entry()
}

#[tauri::command]
fn get_overlay_config(state: State<'_, Arc<AppState>>) -> OverlayConfigPayload {
    state
        .settings
        .lock()
        .map(|s| overlay_config_from_settings(&s))
        .unwrap_or(OverlayConfigPayload {
            style: OverlayStyle::MonoTitaniumPill,
            language: "en".into(),
            show_overlay_text: true,
            secondary_language: None,
        })
}

#[tauri::command]
fn resize_overlay(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    width: f64,
    height: f64,
) -> Result<(), String> {
    if !width.is_finite() || !height.is_finite() {
        return Err("invalid overlay dimensions".into());
    }
    let w = width.clamp(1.0, 720.0);
    let h = height.clamp(1.0, 600.0);
    if let Ok(mut sz) = state.overlay_size.lock() {
        *sz = (w, h);
    }
    if let Some(win) = app.get_webview_window("status_pill") {
        overlay_window::resize_overlay(&win, w, h);
    }
    Ok(())
}

#[tauri::command]
fn move_overlay(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    x: i32,
    y: i32,
    save: Option<bool>,
) -> Result<(i32, i32), String> {
    let (w, h) = state.overlay_size.lock().map(|sz| *sz).unwrap_or((268.0, 96.0));
    let (final_x, final_y) = if let Some(win) = app.get_webview_window("status_pill") {
        overlay_window::move_overlay(&app, &win, x, y, w, h);
        overlay_window::current_position()
    } else {
        (x, y)
    };
    let mut guard = state
        .settings
        .lock()
        .map_err(|_| "settings lock poisoned")?;
    guard.overlay_x = Some(final_x);
    guard.overlay_y = Some(final_y);
    if save.unwrap_or(true) {
        settings::save_settings(&guard)?;
    }
    Ok((final_x, final_y))
}

#[tauri::command]
fn move_overlay_by(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    dx: i32,
    dy: i32,
) -> Result<(i32, i32), String> {
    let (w, h) = state.overlay_size.lock().map(|sz| *sz).unwrap_or((268.0, 96.0));
    let (final_x, final_y) = if let Some(win) = app.get_webview_window("status_pill") {
        overlay_window::move_overlay_by(&app, &win, dx, dy, w, h)
    } else {
        overlay_window::current_position()
    };
    if let Ok(mut guard) = state.settings.lock() {
        guard.overlay_x = Some(final_x);
        guard.overlay_y = Some(final_y);
    }
    Ok((final_x, final_y))
}

#[tauri::command]
fn set_overlay_input_region(
    app: AppHandle,
    rect: Option<(i32, i32, i32, i32)>,
) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("status_pill") {
        overlay_window::set_input_region(&win, rect);
    }
    Ok(())
}

#[tauri::command]
fn save_overlay_position(state: State<'_, Arc<AppState>>, x: i32, y: i32) -> Result<(), String> {
    let mut guard = state
        .settings
        .lock()
        .map_err(|_| "settings lock poisoned")?;
    guard.overlay_x = Some(x);
    guard.overlay_y = Some(y);
    settings::save_settings(&guard)
}

#[tauri::command]
fn preview_overlay(app: AppHandle, state: State<'_, Arc<AppState>>) {
    show_pill(&app, &state, "recording", "Recording");
    let _ = app.emit(
        "tinyvoice://partial",
        PartialPayload {
            committed: "Drag to position — ".into(),
            tentative: "live text appears here…".into(),
        },
    );
    let _ = app.emit("tinyvoice://level", 0.65f32);
    let app_clone = app.clone();
    let st_arc = Arc::clone(state.inner());
    hide_pill_later(app_clone, st_arc, 6000);
}

#[tauri::command]
fn enable_wayland_autopaste() -> Result<(), String> {
    wayland_paste::connect_portal()
}

// ---------------------------------------------------------------------------
// IPC Commands
// ---------------------------------------------------------------------------

#[tauri::command]
fn set_shortcut_paused(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    paused: bool,
) -> Result<(), String> {
    let shortcut = state
        .settings
        .lock()
        .map(|s| s.shortcut.clone())
        .unwrap_or_default();
    let result = if kde_shortcut::is_kde_plasma() {
        kde_shortcut::set_paused(paused, &shortcut).map(|_| ())
    } else if paused {
        let _ = app.global_shortcut().unregister_all();
        Ok(())
    } else {
        register_shortcut(&app, &shortcut)
    };
    match &result {
        Ok(()) => record_shortcut_state(&state, !paused && !shortcut.trim().is_empty(), None),
        Err(err) => record_shortcut_state(&state, false, Some(err.clone())),
    }
    emit_status(&app, &state);
    result
}

#[tauri::command]
fn get_status(state: State<'_, Arc<AppState>>) -> StatusSnapshot {
    state.snapshot()
}

#[tauri::command]
fn get_settings(state: State<'_, Arc<AppState>>) -> AppSettings {
    state.settings.lock().map(|g| g.clone()).unwrap_or_default()
}

#[tauri::command]
fn update_settings(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    mut next: AppSettings,
) -> Result<AppSettings, String> {
    next.idle_unload_secs = next.idle_unload_secs.clamp(30, 3600);
    next.threads = next.threads.clamp(1, 16);
    next.min_lid_confidence = next.min_lid_confidence.clamp(0.1, 0.99);
    let prev = state.settings.lock().map(|s| s.clone()).unwrap_or_default();
    let prev_shortcut = prev.shortcut.clone();
    if next.shortcut != prev_shortcut {
        if let Err(err) = register_shortcut(&app, &next.shortcut) {
            let restored = register_shortcut(&app, &prev_shortcut).is_ok();
            record_shortcut_state(
                &state,
                restored && !prev_shortcut.trim().is_empty(),
                Some(err.clone()),
            );
            emit_status(&app, &state);
            return Err(err);
        }
        record_shortcut_state(&state, !next.shortcut.trim().is_empty(), None);
    }
    if next.autostart != prev.autostart {
        if next.autostart {
            let _ = app.autolaunch().enable();
        } else {
            let _ = app.autolaunch().disable();
        }
    }
    if next.idle_unload_secs != prev.idle_unload_secs {
        state
            .worker
            .set_idle_timeout(Some(Duration::from_secs(next.idle_unload_secs)));
    }
    settings::save_settings(&next)?;
    let overlay_changed = overlay_config_from_settings(&prev)
        != overlay_config_from_settings(&next)
        || prev.overlay_x != next.overlay_x
        || prev.overlay_y != next.overlay_y;
    if let Ok(mut guard) = state.settings.lock() {
        *guard = next.clone();
    }
    if overlay_changed {
        emit_overlay_config(&app, &state);
    }
    emit_status(&app, &state);
    Ok(next)
}

#[tauri::command]
fn list_devices() -> Vec<String> {
    crate::audio::list_input_devices()
}

#[tauri::command]
fn start_dictation(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    start_dictation_inner(&app, &state)
}

#[tauri::command]
fn stop_dictation(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    stop_dictation_inner(&app, &state)
}

#[tauri::command]
fn cancel_dictation(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    cancel_dictation_inner(&app, &state)
}

#[tauri::command]
fn unload_worker(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state
        .worker
        .unload_now()
        .map_err(|e| format!("unload worker: {e:?}"))?;
    emit_status(&app, &state);
    Ok(())
}

#[tauri::command]
fn list_catalog(state: State<'_, Arc<AppState>>) -> Vec<CatalogItemView> {
    state.catalog_view()
}

#[tauri::command]
fn download_asset(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<(), String> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut map = state
            .download_cancels
            .lock()
            .map_err(|_| "download lock poisoned")?;
        if map.contains_key(&id) {
            return Err("Download already in progress.".into());
        }
        map.insert(id.clone(), Arc::clone(&cancel));
    }
    let st = Arc::clone(&state);
    thread::spawn(move || {
        let mdir = settings::models_dir();
        let entry = st.catalog.find_entry(&id);
        let total_hint = entry.as_ref().map(|e| e.bytes).unwrap_or(0);
        let app_prog = app.clone();
        let id_prog = id.clone();
        let res =
            download::download_official(&st.catalog, &id, &mdir, &cancel, move |done, total| {
                let _ = app_prog.emit(
                    "tinyvoice://download-progress",
                    DownloadProgressPayload {
                        id: id_prog.clone(),
                        downloaded: done,
                        total: if total > 0 { total } else { total_hint },
                        done: false,
                        error: None,
                    },
                );
            });
        let outcome = match res {
            Ok(compressed_path) => {
                // Install & verify into uncompressed runtime file + atomic receipt.
                let install_res = if let Some(asset) = st
                    .catalog
                    .required_assets
                    .iter()
                    .chain(st.catalog.optional_assets.iter())
                    .find(|a| a.id == id)
                {
                    pack::install_asset(&compressed_path, &mdir, asset, &st.catalog.model_revision)
                } else if let Some(p) = st.catalog.packs.iter().find(|p| p.id == id) {
                    pack::install_pack(&compressed_path, &mdir, p, &st.catalog.model_revision)
                } else {
                    Err(pack::InstallError::InvalidName)
                };
                match install_res {
                    Ok(_) => {
                        let _ = std::fs::remove_file(&compressed_path);
                        Ok(())
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
            Err(e) => Err(e.to_string()),
        };
        if let Ok(mut map) = st.download_cancels.lock() {
            map.remove(&id);
        }
        let _ = app.emit(
            "tinyvoice://download-progress",
            DownloadProgressPayload {
                id,
                downloaded: total_hint,
                total: total_hint,
                done: true,
                error: outcome.err(),
            },
        );
        emit_status(&app, &st);
    });
    Ok(())
}

#[tauri::command]
fn cancel_download(state: State<'_, Arc<AppState>>, id: String) {
    if let Ok(map) = state.download_cancels.lock() {
        if let Some(flag) = map.get(&id) {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

#[tauri::command]
fn delete_asset(app: AppHandle, state: State<'_, Arc<AppState>>, id: String) -> Result<(), String> {
    let mdir = settings::models_dir();
    let entry = state
        .catalog
        .find_entry(&id)
        .ok_or_else(|| "Unknown asset.".to_string())?;
    let unpacked = entry.filename.strip_suffix(".gz").unwrap_or(entry.filename);
    let target = mdir.join(unpacked);
    let receipt = pack::receipt_path(&target);
    if target.exists() {
        std::fs::remove_file(&target).map_err(|e| format!("remove {}: {e}", target.display()))?;
    }
    if receipt.exists() {
        let _ = std::fs::remove_file(&receipt);
    }
    emit_status(&app, &state);
    Ok(())
}

#[tauri::command]
fn import_local_file(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    id: String,
    source_path: String,
) -> Result<(), String> {
    let mdir = settings::models_dir();
    let src = Path::new(&source_path);
    if let Some(asset) = state
        .catalog
        .required_assets
        .iter()
        .chain(state.catalog.optional_assets.iter())
        .find(|a| a.id == id)
    {
        pack::install_asset(src, &mdir, asset, &state.catalog.model_revision)
            .map_err(|e| e.to_string())?;
    } else if let Some(p) = state.catalog.packs.iter().find(|p| p.id == id) {
        pack::install_pack(src, &mdir, p, &state.catalog.model_revision)
            .map_err(|e| e.to_string())?;
    } else {
        return Err(format!("Unknown TinyASR asset: {id}"));
    }
    emit_status(&app, &state);
    Ok(())
}

fn resolve_mixed_models(
    app: &AppHandle,
    catalog: &tinyvoice_core::catalog::Catalog,
    mdir: &Path,
    primary_lang: &str,
    mixed_enabled: bool,
    secondary_pack: Option<&str>,
    secondary_lang: Option<&str>,
) -> (Vec<LanguageModelSpec>, String) {
    if !mixed_enabled {
        return (Vec::new(), primary_lang.to_string());
    }
    let (Some(sec_pack), Some(sec_lang)) = (
        secondary_pack.filter(|p| !p.trim().is_empty()),
        secondary_lang.filter(|l| !l.trim().is_empty()),
    ) else {
        let _ = app.emit(
            "tinyvoice://notice",
            format!(
                "Mixed-language mode needs a second pack and language selected; continuing with '{primary_lang}'."
            ),
        );
        return (Vec::new(), primary_lang.to_string());
    };
    if sec_lang.eq_ignore_ascii_case(primary_lang) {
        return (Vec::new(), primary_lang.to_string());
    }
    if catalog.verified_asset_path("tiny-lid", mdir).is_err() {
        let _ = app.emit(
            "tinyvoice://notice",
            format!(
                "Mixed-language mode needs 'tiny-lid' installed (Models tab); continuing with '{primary_lang}'."
            ),
        );
        return (Vec::new(), primary_lang.to_string());
    }
    if let Err(err) = catalog.verified_language_paths(sec_pack, sec_lang, mdir) {
        let _ = app.emit(
            "tinyvoice://notice",
            format!(
                "Mixed-language second pack '{sec_pack}' ({sec_lang}) unavailable ({err}); continuing with '{primary_lang}'."
            ),
        );
        return (Vec::new(), primary_lang.to_string());
    }
    (
        vec![LanguageModelSpec {
            pack_id: sec_pack.to_string(),
            lang: sec_lang.to_string(),
        }],
        format!("{primary_lang}+{sec_lang}"),
    )
}

#[tauri::command]
fn transcribe_file(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    path: String,
) -> Result<(), String> {
    let (pack_id, language, auto_lang, min_prob, history_on, mixed_languages, secondary_pack, secondary_lang) = {
        let s = state
            .settings
            .lock()
            .map_err(|_| "settings lock poisoned")?;
        let pack = s
            .active_pack_id
            .clone()
            .ok_or_else(|| "Select a language pack first.".to_string())?;
        (
            pack,
            s.language.clone(),
            s.auto_language,
            s.min_lid_confidence,
            s.history_enabled,
            s.mixed_languages,
            s.secondary_pack_id.clone(),
            s.secondary_language.clone(),
        )
    };
    let mdir = settings::models_dir();
    let (model, vad) = state
        .catalog
        .verified_language_paths(&pack_id, &language, &mdir)
        .map_err(|e| format!("Model verification failed: {e}"))?;

    let (extra_models, mixed_label) = resolve_mixed_models(
        &app,
        &state.catalog,
        &mdir,
        &language,
        mixed_languages,
        secondary_pack.as_deref(),
        secondary_lang.as_deref(),
    );

    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut fc = state.file_cancel.lock().map_err(|_| "file lock poisoned")?;
        *fc = Some(Arc::clone(&cancel));
    }

    let st = Arc::clone(&state);
    thread::spawn(move || {
        let pcm = match crate::audio::load_wav_16k_mono(Path::new(&path)) {
            Ok(p) => p,
            Err(err) => {
                let _ = app.emit(
                    "tinyvoice://file-progress",
                    FileProgressPayload {
                        progress: 0.0,
                        text: None,
                        done: true,
                        canceled: false,
                        error: Some(err),
                    },
                );
                return;
            }
        };
        let total = pcm.len();
        let app_p = app.clone();
        let chunks: Vec<Vec<f32>> = pcm.chunks(16_000).map(Vec::from).collect();
        let (res, resolved_lang) = if !extra_models.is_empty() {
            let r = recognition::decode_file_mixed_installed_with_progress(
                &st.catalog,
                &mdir,
                &pack_id,
                &language,
                &extra_models,
                chunks,
                total,
                Some(&cancel),
                |progress| {
                    let _ = app_p.emit(
                        "tinyvoice://file-progress",
                        FileProgressPayload {
                            progress,
                            text: None,
                            done: false,
                            canceled: false,
                            error: None,
                        },
                    );
                },
            );
            (r, mixed_label)
        } else {
            let mut resolved_lang = language.clone();
            let mut resolved_model = model;
            if auto_lang && st.catalog.verified_asset_path("tiny-lid", &mdir).is_ok() {
                let probe_len = pcm.len().min(30 * 16_000);
                if probe_len > 0 {
                    if let Ok(Some((detected, _conf))) = recognition::detect_installed_language(
                        &st.catalog,
                        &mdir,
                        &pcm[..probe_len],
                        min_prob,
                    ) {
                        if let Some(p) = st.catalog.packs.iter().find(|p| {
                            p.languages
                                .iter()
                                .any(|l| l.eq_ignore_ascii_case(&detected))
                        }) {
                            if let Ok((dm, _)) =
                                st.catalog.verified_language_paths(&p.id, &detected, &mdir)
                            {
                                resolved_lang = detected;
                                resolved_model = dm;
                            }
                        }
                    }
                }
            }
            let r = recognition::decode_file_with_progress(
                &resolved_model,
                &vad,
                &resolved_lang,
                chunks,
                total,
                Some(&cancel),
                |progress| {
                    let _ = app_p.emit(
                        "tinyvoice://file-progress",
                        FileProgressPayload {
                            progress,
                            text: None,
                            done: false,
                            canceled: false,
                            error: None,
                        },
                    );
                },
            );
            (r, resolved_lang)
        };
        if let Ok(mut fc) = st.file_cancel.lock() {
            *fc = None;
        }
        match res {
            Ok(text) => {
                let _ = history::append_history(history_on, &resolved_lang, "file", &text);
                let _ = app.emit(
                    "tinyvoice://file-progress",
                    FileProgressPayload {
                        progress: 1.0,
                        text: Some(text),
                        done: true,
                        canceled: false,
                        error: None,
                    },
                );
            }
            Err(recognition::DecodeError::Canceled) => {
                let _ = app.emit(
                    "tinyvoice://file-progress",
                    FileProgressPayload {
                        progress: 0.0,
                        text: None,
                        done: true,
                        canceled: true,
                        error: None,
                    },
                );
            }
            Err(err) => {
                let _ = app.emit(
                    "tinyvoice://file-progress",
                    FileProgressPayload {
                        progress: 0.0,
                        text: None,
                        done: true,
                        canceled: false,
                        error: Some(err.to_string()),
                    },
                );
            }
        }
    });
    Ok(())
}

#[tauri::command]
fn cancel_file_job(state: State<'_, Arc<AppState>>) {
    if let Ok(fc) = state.file_cancel.lock() {
        if let Some(flag) = fc.as_ref() {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

#[tauri::command]
fn list_history(state: State<'_, Arc<AppState>>) -> Vec<HistoryEntry> {
    let on = state
        .settings
        .lock()
        .map(|s| s.history_enabled)
        .unwrap_or(false);
    if !on {
        return Vec::new();
    }
    history::load_history()
}

#[tauri::command]
fn clear_history() -> Result<(), String> {
    history::clear_history()
}

#[tauri::command]
fn copy_text(text: String) -> Result<(), String> {
    paste::write_clipboard(&text)
}

#[cfg(target_os = "macos")]
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MacosPermissions {
    accessibility_granted: bool,
    keyboard_events_allowed: bool,
}

#[cfg(target_os = "macos")]
#[tauri::command]
fn check_macos_permissions() -> MacosPermissions {
    MacosPermissions {
        accessibility_granted: paste::is_macos_accessibility_trusted(),
        keyboard_events_allowed: paste::can_post_keyboard_events(),
    }
}

#[cfg(target_os = "macos")]
#[tauri::command]
fn request_macos_accessibility() -> bool {
    let trusted = paste::prompt_macos_accessibility();
    if !trusted {
        let _ = std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .spawn();
    }
    trusted
}

#[cfg(target_os = "macos")]
#[tauri::command]
fn restart_after_accessibility(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let permissions = check_macos_permissions();
    if !permissions.accessibility_granted || permissions.keyboard_events_allowed {
        return Ok(());
    }
    if !matches!(
        *state
            .phase
            .lock()
            .map_err(|_| "Cannot check recording status")?,
        SessionPhase::Idle
    ) || state
        .file_cancel
        .lock()
        .map_err(|_| "Cannot check file status")?
        .is_some()
        || !state
            .download_cancels
            .lock()
            .map_err(|_| "Cannot check downloads")?
            .is_empty()
    {
        return Err("Finish dictation, file transcription and downloads before restarting.".into());
    }
    app.request_restart();
    Ok(())
}

#[cfg(target_os = "macos")]
#[tauri::command]
fn request_macos_microphone() -> Result<(), String> {
    // Briefly open and close default capture stream so macOS triggers the native Mic dialog.
    let (tx, _rx) = mpsc::sync_channel::<Vec<f32>>(2);
    match crate::audio::start_capture(None, tx) {
        Ok(handle) => {
            drop(handle);
            Ok(())
        }
        Err(err) => {
            let _ = std::process::Command::new("open")
                .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone")
                .spawn();
            Err(err)
        }
    }
}

#[cfg(target_os = "macos")]
#[tauri::command]
fn open_macos_privacy_pane(pane: String) -> Result<(), String> {
    let url = match pane.as_str() {
        "microphone" => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
        }
        _ => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
    };
    std::process::Command::new("open")
        .arg(url)
        .spawn()
        .map_err(|e| format!("open System Settings: {e}"))?;
    Ok(())
}

#[tauri::command]
fn probe_paste_tools() -> PasteToolReport {
    paste::probe_paste_tools()
}

#[tauri::command]
fn open_models_dir() -> Result<(), String> {
    let dir = settings::models_dir();
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(&dir).spawn();
    #[cfg(not(target_os = "macos"))]
    let _ = std::process::Command::new("xdg-open").arg(&dir).spawn();
    Ok(())
}

pub fn run() {
    let state = match AppState::new() {
        Ok(s) => Arc::new(s),
        Err(err) => {
            eprintln!("Failed to initialize TinyVoice: {err}");
            std::process::exit(1);
        }
    };

    let state_for_setup = Arc::clone(&state);

    tauri::Builder::default()
        .manage(state)
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if args.iter().any(|a| a == "--toggle-dictation") {
                toggle_dictation(app);
            } else if args.iter().any(|a| a == "--cancel-dictation") {
                let st = app.state::<Arc<AppState>>();
                let _ = cancel_dictation_inner(app, &st);
            } else {
                show_main_window(app);
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .setup(move |app| {
            let handle = app.handle().clone();
            sound::prewarm();

            // Initialize Wayland layer-shell before status_pill is ever mapped/shown.
            if let Some(pill_win) = handle.get_webview_window("status_pill") {
                overlay_window::init_overlay(&pill_win);
                eprintln!(
                    "TinyVoice overlay layer-shell active: {}",
                    overlay_window::is_layer_shell_active()
                );
            }

            let open_item =
                MenuItem::with_id(&handle, "open", "Open TinyVoice", true, None::<&str>)?;
            let toggle_item = MenuItem::with_id(
                &handle,
                "toggle",
                "Start / Stop Dictation",
                true,
                None::<&str>,
            )?;
            let cancel_item =
                MenuItem::with_id(&handle, "cancel", "Cancel Dictation", true, None::<&str>)?;
            let quit_item =
                MenuItem::with_id(&handle, "quit", "Quit TinyVoice", true, None::<&str>)?;
            let menu = Menu::with_items(
                &handle,
                &[&open_item, &toggle_item, &cancel_item, &quit_item],
            )?;

            let init_bytes = if state_for_setup.snapshot().vad_installed {
                ICON_IDLE
            } else {
                ICON_WARN
            };
            let tray_img = Image::from_bytes(init_bytes)?;
            let _tray = TrayIconBuilder::with_id(TRAY_ID)
                .icon(tray_img)
                .tooltip("TinyVoice — Offline Voice Dictation")
                .menu(&menu)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => show_main_window(app),
                    "toggle" => toggle_dictation(app),
                    "cancel" => {
                        let st = app.state::<Arc<AppState>>();
                        let _ = cancel_dictation_inner(app, &st);
                    }
                    "quit" => {
                        let st = app.state::<Arc<AppState>>();
                        let _ = st.worker.unload_now();
                        app.exit(0);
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
                        show_main_window(tray.app_handle());
                    }
                })
                .build(&handle)?;

            let shortcut = state_for_setup
                .settings
                .lock()
                .map(|s| s.shortcut.clone())
                .unwrap_or_default();
            match register_shortcut(&handle, &shortcut) {
                Ok(()) => {
                    record_shortcut_state(&state_for_setup, !shortcut.trim().is_empty(), None)
                }
                Err(err) => {
                    eprintln!("TinyVoice shortcut unavailable: {err}");
                    record_shortcut_state(&state_for_setup, false, Some(err.clone()));
                    let _ = handle.emit("tinyvoice://notice", err);
                }
            }

            spawn_event_forwarder(handle.clone(), Arc::clone(&state_for_setup));
            // Silently restore Wayland RemoteDesktop auto-paste session if user previously approved it.
            if wayland_paste::has_saved_token() {
                thread::spawn(|| {
                    let _ = wayland_paste::connect_portal();
                });
            }
            if std::env::args().any(|a| a == "--toggle-dictation") {
                let app_toggle = handle.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(250));
                    toggle_dictation(&app_toggle);
                });
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // Keep app running in system tray when user closes the window.
            if let WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_status,
            get_settings,
            update_settings,
            list_devices,
            start_dictation,
            stop_dictation,
            cancel_dictation,
            unload_worker,
            list_catalog,
            download_asset,
            cancel_download,
            delete_asset,
            import_local_file,
            transcribe_file,
            cancel_file_job,
            list_history,
            clear_history,
            copy_text,
            #[cfg(target_os = "macos")]
            check_macos_permissions,
            #[cfg(target_os = "macos")]
            request_macos_accessibility,
            #[cfg(target_os = "macos")]
            restart_after_accessibility,
            #[cfg(target_os = "macos")]
            request_macos_microphone,
            #[cfg(target_os = "macos")]
            open_macos_privacy_pane,
            probe_paste_tools,
            open_models_dir,
            set_shortcut_paused,
            install_wayland_toggle_entry,
            enable_wayland_autopaste,
            get_overlay_config,
            resize_overlay,
            move_overlay,
            move_overlay_by,
            set_overlay_input_region,
            save_overlay_position,
            preview_overlay,
        ])
        .run(tauri::generate_context!())
        .expect("error running TinyVoice desktop application");
}
