use crate::settings::PasteMethod;
#[cfg(not(target_os = "macos"))]
use enigo::{Direction, Enigo, Key, Keyboard, Settings};
use serde::Serialize;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const PRE_PASTE_MIN_SETTLE: Duration = Duration::from_millis(140);
const CLIPBOARD_VERIFY_TIMEOUT: Duration = Duration::from_millis(320);
const CLIPBOARD_VERIFY_POLL: Duration = Duration::from_millis(25);
const RESTORE_DELAY: Duration = Duration::from_millis(1500);
const UTF8_MIME: &str = "text/plain;charset=utf-8";

#[derive(Default)]
struct ClipboardState {
    generation: u64,
    last_dictated_text: Option<String>,
    saved_original: Option<Option<String>>,
    saved_original_primary: Option<Option<String>>,
}

static COORDINATOR: OnceLock<Mutex<ClipboardState>> = OnceLock::new();

fn coordinator() -> &'static Mutex<ClipboardState> {
    COORDINATOR.get_or_init(|| Mutex::new(ClipboardState::default()))
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PasteToolReport {
    pub session_type: String,
    pub desktop: String,
    pub wl_copy: bool,
    pub wtype_usable: bool,
    pub dotool: bool,
    pub ydotool: bool,
    pub portal_ready: bool,
    pub portal_saved_token: bool,
    pub kde_auto_shortcut: bool,
    pub recommended_fallback: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PasteOutcome {
    pub inserted: bool,
    pub copied_to_clipboard: bool,
    pub message: String,
}

pub(crate) fn cmd_exists(name: &str) -> bool {
    Command::new("which")
        .arg(name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub(crate) fn is_wayland() -> bool {
    std::env::var("XDG_SESSION_TYPE")
        .map(|v| v.eq_ignore_ascii_case("wayland"))
        .unwrap_or(false)
        || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

fn desktop_env() -> String {
    std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default()
}

pub(crate) fn wtype_usable() -> bool {
    if !cmd_exists("wtype") {
        return false;
    }
    let de = desktop_env().to_ascii_lowercase();
    // Known upstream limitation: KDE Plasma and GNOME Wayland reject wtype virtual keyboard.
    !(de.contains("kde") || de.contains("gnome"))
}

#[cfg(target_os = "macos")]
#[path = "macos_input.rs"]
mod macos_input;

#[cfg(target_os = "macos")]
pub(crate) use macos_input::{
    can_post_events as can_post_keyboard_events, insert_transcript as direct_type_text,
    is_accessibility_trusted as is_macos_accessibility_trusted,
    prompt_accessibility_permission as prompt_macos_accessibility,
    send_backspaces as send_macos_backspaces, send_unicode_text as send_macos_unicode_text,
};

#[cfg(target_os = "macos")]
pub fn probe_paste_tools() -> PasteToolReport {
    let trusted = macos_input::is_accessibility_trusted();
    PasteToolReport {
        session_type: "macos".into(),
        desktop: "macOS".into(),
        wl_copy: false,
        wtype_usable: false,
        dotool: false,
        ydotool: false,
        portal_ready: trusted,
        portal_saved_token: trusted,
        kde_auto_shortcut: false,
        recommended_fallback: if trusted {
            "macOS Direct Typing (Accessibility active)".into()
        } else {
            "Grant Accessibility access in System Settings -> Privacy & Security -> Accessibility"
                .into()
        },
    }
}

#[cfg(not(target_os = "macos"))]
pub fn probe_paste_tools() -> PasteToolReport {
    let wayland = is_wayland();
    let de = desktop_env();
    let wl_copy = wayland && cmd_exists("wl-copy");
    let wt = wayland && wtype_usable();
    let dt = cmd_exists("dotool");
    let yt = cmd_exists("ydotool");
    let portal_ready = crate::wayland_paste::is_ready();
    let portal_saved_token = crate::wayland_paste::has_saved_token();
    let kde_auto_shortcut = crate::kde_shortcut::is_kde_plasma();
    let recommended_fallback = if !wayland {
        "X11 direct paste (enigo)".into()
    } else if wt {
        "wtype".into()
    } else if dt {
        "dotool".into()
    } else if yt {
        "ydotool".into()
    } else if portal_ready {
        "Wayland RemoteDesktop Portal (active)".into()
    } else {
        "Wayland RemoteDesktop Portal (click Enable Auto-Paste once — zero sudo)".into()
    };
    PasteToolReport {
        session_type: if wayland { "wayland".into() } else { "x11".into() },
        desktop: if de.is_empty() { "unknown".into() } else { de },
        wl_copy,
        wtype_usable: wt,
        dotool: dt,
        ydotool: yt,
        portal_ready,
        portal_saved_token,
        kde_auto_shortcut,
        recommended_fallback,
    }
}

fn write_wl_copy(text: &str, primary: bool) -> Result<(), String> {
    let mut cmd = Command::new("wl-copy");
    if primary {
        cmd.arg("--primary");
    }
    if text.is_empty() {
        cmd.arg("--clear");
        let status = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("wl-copy --clear: {e}"))?;
        if status.success() {
            return Ok(());
        }
        return Err(format!("wl-copy --clear exited with {status}"));
    }

    cmd.args(["--type", UTF8_MIME]);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn wl-copy: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| format!("write wl-copy: {e}"))?;
    }
    let status = child.wait().map_err(|e| format!("wait wl-copy: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("wl-copy exited with {status}"))
    }
}

fn write_clipboard_unlocked(text: &str) -> Result<(), String> {
    if is_wayland() && cmd_exists("wl-copy") && write_wl_copy(text, false).is_ok() {
        return Ok(());
    }
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("clipboard init: {e}"))?;
    cb.set_text(text.to_string())
        .map_err(|e| format!("clipboard write: {e}"))
}

fn read_wl_paste(primary: bool) -> Option<String> {
    if !is_wayland() || !cmd_exists("wl-paste") {
        return None;
    }
    let mut cmd = Command::new("wl-paste");
    if primary {
        cmd.arg("--primary");
    }
    cmd.args(["--no-newline", "--type", UTF8_MIME]);
    let out = cmd.stderr(Stdio::null()).output().ok()?;
    if out.status.success() {
        return String::from_utf8(out.stdout).ok();
    }
    // Retry without explicit MIME filter in case the selection owner offers plain text differently.
    let mut fallback = Command::new("wl-paste");
    if primary {
        fallback.arg("--primary");
    }
    fallback.arg("--no-newline");
    let out = fallback.stderr(Stdio::null()).output().ok()?;
    if out.status.success() {
        String::from_utf8(out.stdout).ok()
    } else {
        None
    }
}

fn read_clipboard_unlocked() -> Option<String> {
    if is_wayland() && cmd_exists("wl-paste") {
        // On Wayland prefer native wl-paste exclusively when available so XWayland never masks it.
        return read_wl_paste(false);
    }
    let mut cb = arboard::Clipboard::new().ok()?;
    cb.get_text().ok()
}

fn write_primary_wayland(text: &str) {
    if is_wayland() && cmd_exists("wl-copy") {
        let _ = write_wl_copy(text, true);
    }
}

fn read_primary_wayland() -> Option<String> {
    read_wl_paste(true)
}

/// Wait until clipboard reads back `expected` (bounded by `max_wait`) and at least `min_settle`
/// has elapsed so KDE Klipper / Wayland data-control / XWayland propagation finishes before Ctrl+V.
fn wait_for_clipboard_settle_with<F, S>(
    expected: &str,
    min_settle: Duration,
    max_wait: Duration,
    poll_interval: Duration,
    mut read_fn: F,
    mut sleep_fn: S,
) -> bool
where
    F: FnMut() -> Option<String>,
    S: FnMut(Duration),
{
    let mut elapsed = Duration::ZERO;
    let mut matched = false;
    loop {
        if !matched && read_fn().as_deref() == Some(expected) {
            matched = true;
        }
        if matched && elapsed >= min_settle {
            return true;
        }
        if elapsed >= max_wait {
            return matched;
        }
        let next_step = poll_interval.min(max_wait.saturating_sub(elapsed));
        if next_step.is_zero() {
            return matched;
        }
        sleep_fn(next_step);
        elapsed = elapsed.saturating_add(next_step);
    }
}

fn wait_for_clipboard_settle(expected: &str) -> bool {
    let start = Instant::now();
    let matched = wait_for_clipboard_settle_with(
        expected,
        PRE_PASTE_MIN_SETTLE,
        CLIPBOARD_VERIFY_TIMEOUT,
        CLIPBOARD_VERIFY_POLL,
        read_clipboard_unlocked,
        |d| thread::sleep(d),
    );
    let elapsed = start.elapsed();
    if elapsed < PRE_PASTE_MIN_SETTLE {
        thread::sleep(PRE_PASTE_MIN_SETTLE.saturating_sub(elapsed));
    }
    matched
}

fn should_restore_clipboard(
    expected_gen: u64,
    current_gen: u64,
    expected_text: &str,
    current_text: Option<&str>,
    previous_text: Option<&str>,
) -> bool {
    if expected_gen != current_gen {
        return false;
    }
    let Some(old) = previous_text else {
        return false;
    };
    if old == expected_text {
        return false;
    }
    current_text == Some(expected_text)
}

fn resolve_restore_previous(
    current_clipboard: Option<String>,
    current_primary: Option<String>,
    last_dictated: Option<&str>,
    saved_original: Option<&Option<String>>,
    saved_original_primary: Option<&Option<String>>,
    track_primary: bool,
) -> (Option<String>, Option<String>) {
    let reusing_previous_dictation = current_clipboard.is_some()
        && last_dictated.is_some()
        && current_clipboard.as_deref() == last_dictated;
    if reusing_previous_dictation {
        let orig_cb = saved_original.cloned().flatten();
        let orig_primary = if track_primary {
            saved_original_primary.cloned().flatten()
        } else {
            None
        };
        (orig_cb, orig_primary)
    } else {
        let orig_primary = if track_primary {
            current_primary
        } else {
            None
        };
        (current_clipboard, orig_primary)
    }
}

/// Write `text` directly to the system clipboard, serialized against pastes and canceling any
/// pending clipboard restore from an earlier dictation.
pub fn write_clipboard(text: &str) -> Result<(), String> {
    let mut state = coordinator()
        .lock()
        .map_err(|_| "clipboard coordinator lock poisoned".to_string())?;
    state.generation = state.generation.saturating_add(1);
    state.last_dictated_text = None;
    state.saved_original = None;
    state.saved_original_primary = None;
    write_clipboard_unlocked(text)
}

/// Paste a single incremental UTF-8 chunk (used by live mode for reliable Malayalam/Unicode
/// delivery on Wayland where `NotifyKeyboardKeysym` silently drops non-keymap characters).
/// Serialized against all clipboard operations and never schedules a restore timer mid-session.
pub fn paste_chunk(text: &str, method: PasteMethod) -> Result<(), String> {
    if text.is_empty() || method == PasteMethod::CopyOnly {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if method == PasteMethod::DirectType {
        return macos_input::insert_transcript(text);
    }
    let mut state = coordinator()
        .lock()
        .map_err(|_| "clipboard coordinator lock poisoned".to_string())?;
    state.generation = state.generation.saturating_add(1);
    write_clipboard_unlocked(text)?;
    if method == PasteMethod::ShiftInsert {
        write_primary_wayland(text);
    }
    if !wait_for_clipboard_settle(text) {
        // Retry wl-copy once if clipboard daemon lagged behind before sending Ctrl+V.
        let _ = write_clipboard_unlocked(text);
        let _ = wait_for_clipboard_settle(text);
    }
    let res = if is_wayland() {
        run_key_chord_wayland(method)
    } else {
        run_key_chord_enigo(method)
    };
    if res.is_ok() {
        // Give the focused app time to read this chunk before any subsequent chunk overwrites it.
        thread::sleep(Duration::from_millis(90));
    }
    res
}

fn run_key_chord_wayland(method: PasteMethod) -> Result<(), String> {
    if wtype_usable() {
        let args: &[&str] = match method {
            PasteMethod::ShiftInsert => &["-M", "shift", "-k", "Insert", "-m", "shift"],
            PasteMethod::CtrlV => &["-M", "ctrl", "-k", "v", "-m", "ctrl"],
            PasteMethod::CtrlShiftV => &[
                "-M", "ctrl", "-M", "shift", "-k", "v", "-m", "shift", "-m", "ctrl",
            ],
            #[cfg(target_os = "macos")]
            PasteMethod::DirectType => return Ok(()),
            PasteMethod::CopyOnly => return Ok(()),
        };
        let status = Command::new("wtype")
            .args(args)
            .status()
            .map_err(|e| format!("wtype: {e}"))?;
        if status.success() {
            return Ok(());
        }
    }
    if cmd_exists("dotool") {
        let chord = match method {
            PasteMethod::ShiftInsert => "key shift+insert\n",
            PasteMethod::CtrlV => "key ctrl+v\n",
            PasteMethod::CtrlShiftV => "key ctrl+shift+v\n",
            #[cfg(target_os = "macos")]
            PasteMethod::DirectType => return Ok(()),
            PasteMethod::CopyOnly => return Ok(()),
        };
        let mut child = Command::new("dotool")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("dotool: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(chord.as_bytes());
        }
        let status = child.wait().map_err(|e| format!("dotool wait: {e}"))?;
        if status.success() {
            return Ok(());
        }
    }
    if cmd_exists("ydotool") {
        // Linux input keycodes: Shift=42, Ctrl=29, Insert=110, V=47
        let args: &[&str] = match method {
            PasteMethod::ShiftInsert => &["key", "42:1", "110:1", "110:0", "42:0"],
            PasteMethod::CtrlV => &["key", "29:1", "47:1", "47:0", "29:0"],
            PasteMethod::CtrlShiftV => &["key", "29:1", "42:1", "47:1", "47:0", "42:0", "29:0"],
            #[cfg(target_os = "macos")]
            PasteMethod::DirectType => return Ok(()),
            PasteMethod::CopyOnly => return Ok(()),
        };
        let status = Command::new("ydotool")
            .args(args)
            .status()
            .map_err(|e| format!("ydotool: {e}"))?;
        if status.success() {
            return Ok(());
        }
    }
    crate::wayland_paste::send_paste_chord(method)
}

#[cfg(target_os = "macos")]
fn run_key_chord_enigo(method: PasteMethod) -> Result<(), String> {
    macos_input::send_paste_chord(method)
}

#[cfg(not(target_os = "macos"))]
fn run_key_chord_enigo(method: PasteMethod) -> Result<(), String> {
    let mut enigo = Enigo::new(&Settings::default()).map_err(|e| format!("enigo init: {e}"))?;
    match method {
        PasteMethod::ShiftInsert => {
            enigo
                .key(Key::Shift, Direction::Press)
                .map_err(|e| e.to_string())?;
            let res = enigo
                .key(Key::Other(0xFF63), Direction::Click)
                .map_err(|e| e.to_string());
            let _ = enigo.key(Key::Shift, Direction::Release);
            res
        }
        PasteMethod::CtrlV => {
            enigo
                .key(Key::Control, Direction::Press)
                .map_err(|e| e.to_string())?;
            let res = enigo
                .key(Key::Unicode('v'), Direction::Click)
                .map_err(|e| e.to_string());
            let _ = enigo.key(Key::Control, Direction::Release);
            res
        }
        PasteMethod::CtrlShiftV => {
            enigo
                .key(Key::Control, Direction::Press)
                .map_err(|e| e.to_string())?;
            if let Err(e) = enigo
                .key(Key::Shift, Direction::Press)
                .map_err(|e| e.to_string())
            {
                let _ = enigo.key(Key::Control, Direction::Release);
                return Err(e);
            }
            let res = enigo
                .key(Key::Unicode('v'), Direction::Click)
                .map_err(|e| e.to_string());
            let _ = enigo.key(Key::Shift, Direction::Release);
            let _ = enigo.key(Key::Control, Direction::Release);
            res
        }
        PasteMethod::CopyOnly => Ok(()),
    }
}

/// Insert transcript on dictation stop. Serialized across concurrent stops and guarded by a
/// monotonic generation counter so a stale clipboard restore never overwrites a newer transcript.
pub fn insert_final_text(
    text: &str,
    method: PasteMethod,
    restore_clipboard: bool,
) -> PasteOutcome {
    if text.trim().is_empty() {
        return PasteOutcome {
            inserted: false,
            copied_to_clipboard: false,
            message: "No speech detected.".into(),
        };
    }

    #[cfg(target_os = "macos")]
    if method == PasteMethod::DirectType {
        match direct_type_text(text) {
            Ok(()) => {
                return PasteOutcome {
                    inserted: true,
                    copied_to_clipboard: false,
                    message: "Typed directly into active field.".into(),
                };
            }
            Err(err) => {
                let copied = write_clipboard(text).is_ok();
                if copied && err == macos_input::NO_EVENTS && macos_input::is_accessibility_trusted()
                    && macos_input::paste_from_menu(text).is_some()
                {
                    return PasteOutcome {
                        inserted: true,
                        copied_to_clipboard: true,
                        message: "Used the active app’s Edit → Paste command.".into(),
                    };
                }
                let hint = "Check the field before pasting with Cmd+V.";
                return PasteOutcome {
                    inserted: false,
                    copied_to_clipboard: copied,
                    message: if copied {
                        format!("Copied to clipboard ({err}). {hint}")
                    } else {
                        format!("Direct typing failed ({err}). {hint}")
                    },
                };
            }
        }
    }

    let Ok(mut state) = coordinator().lock() else {
        return PasteOutcome {
            inserted: false,
            copied_to_clipboard: false,
            message: "Clipboard coordinator lock poisoned.".into(),
        };
    };

    state.generation = state.generation.saturating_add(1);
    let current_gen = state.generation;

    let (previous, previous_primary) = if restore_clipboard && method != PasteMethod::CopyOnly {
        let cur_cb = read_clipboard_unlocked();
        let cur_primary = if method == PasteMethod::ShiftInsert {
            read_primary_wayland()
        } else {
            None
        };
        resolve_restore_previous(
            cur_cb,
            cur_primary,
            state.last_dictated_text.as_deref(),
            state.saved_original.as_ref(),
            state.saved_original_primary.as_ref(),
            method == PasteMethod::ShiftInsert,
        )
    } else {
        (None, None)
    };

    if let Err(err) = write_clipboard_unlocked(text) {
        return PasteOutcome {
            inserted: false,
            copied_to_clipboard: false,
            message: format!("Could not copy transcript to clipboard: {err}"),
        };
    }
    if method == PasteMethod::ShiftInsert {
        write_primary_wayland(text);
    }

    if restore_clipboard && method != PasteMethod::CopyOnly {
        state.last_dictated_text = Some(text.to_string());
        state.saved_original = Some(previous.clone());
        state.saved_original_primary = Some(previous_primary.clone());
    } else {
        state.last_dictated_text = None;
        state.saved_original = None;
        state.saved_original_primary = None;
    }

    if method == PasteMethod::CopyOnly {
        return PasteOutcome {
            inserted: false,
            copied_to_clipboard: true,
            message: "Copied transcript to clipboard (copy-only mode).".into(),
        };
    }

    let _verified = wait_for_clipboard_settle(text);
    let paste_res = if is_wayland() {
        run_key_chord_wayland(method)
    } else {
        run_key_chord_enigo(method)
    };

    match paste_res {
        Ok(()) => {
            if restore_clipboard && (previous.is_some() || previous_primary.is_some()) {
                let expected = text.to_string();
                let prev = previous;
                let prev_primary = previous_primary;
                let restore_primary = method == PasteMethod::ShiftInsert;
                thread::Builder::new()
                    .name("tinyvoice-clipboard-restore".into())
                    .spawn(move || {
                        thread::sleep(RESTORE_DELAY);
                        let Ok(mut st) = coordinator().lock() else {
                            return;
                        };
                        if st.generation != current_gen {
                            return;
                        }
                        let current_cb = read_clipboard_unlocked();
                        let restored_cb = should_restore_clipboard(
                            current_gen,
                            st.generation,
                            &expected,
                            current_cb.as_deref(),
                            prev.as_deref(),
                        );
                        if restored_cb {
                            if let Some(old) = prev.as_deref() {
                                let _ = write_clipboard_unlocked(old);
                            }
                        }
                        if restore_primary {
                            let current_primary = read_primary_wayland();
                            if should_restore_clipboard(
                                current_gen,
                                st.generation,
                                &expected,
                                current_primary.as_deref(),
                                prev_primary.as_deref(),
                            ) {
                                if let Some(old_p) = prev_primary.as_deref() {
                                    write_primary_wayland(old_p);
                                }
                            }
                        }
                        st.generation = st.generation.saturating_add(1);
                        st.last_dictated_text = None;
                        st.saved_original = None;
                        st.saved_original_primary = None;
                    })
                    .ok();
            }
            PasteOutcome {
                inserted: true,
                copied_to_clipboard: true,
                message: "Transcript inserted.".into(),
            }
        }
        Err(err) => {
            // Keep the transcript on the clipboard so the user can paste manually right away.
            state.last_dictated_text = None;
            state.saved_original = None;
            state.saved_original_primary = None;
            let hint = if cfg!(target_os = "macos") {
                "Press Cmd+V to paste (grant Accessibility access in System Settings for auto-paste)."
            } else {
                "Press Ctrl+V or Shift+Insert to paste."
            };
            PasteOutcome {
                inserted: false,
                copied_to_clipboard: true,
                message: format!("Copied to clipboard ({err}). {hint}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_guard_rejects_stale_generation() {
        assert!(!should_restore_clipboard(
            1,
            2,
            "new transcript",
            Some("new transcript"),
            Some("old clipboard"),
        ));
    }

    #[test]
    fn restore_guard_rejects_modified_clipboard() {
        assert!(!should_restore_clipboard(
            5,
            5,
            "dictated",
            Some("user copied something else"),
            Some("old clipboard"),
        ));
    }

    #[test]
    fn restore_guard_accepts_matching_generation_and_content() {
        assert!(should_restore_clipboard(
            5,
            5,
            "നമസ്കാരം world",
            Some("നമസ്കാരം world"),
            Some("previous text"),
        ));
        assert!(!should_restore_clipboard(
            5,
            5,
            "same",
            Some("same"),
            Some("same"),
        ));
        assert!(!should_restore_clipboard(5, 5, "new", Some("new"), None));
    }

    #[test]
    fn rapid_consecutive_dictations_preserve_original_clipboard() {
        let saved_cb = Some(Some("original user text".to_string()));
        let saved_primary = Some(Some("original primary".to_string()));
        let (orig_cb, orig_primary) = resolve_restore_previous(
            Some("first dictation".to_string()),
            Some("first dictation".to_string()),
            Some("first dictation"),
            saved_cb.as_ref(),
            saved_primary.as_ref(),
            true,
        );
        assert_eq!(orig_cb.as_deref(), Some("original user text"));
        assert_eq!(orig_primary.as_deref(), Some("original primary"));

        // If user manually copied something else between dictations, capture that instead.
        let (manual_cb, manual_primary) = resolve_restore_previous(
            Some("manually copied".to_string()),
            Some("manual primary".to_string()),
            Some("first dictation"),
            saved_cb.as_ref(),
            saved_primary.as_ref(),
            true,
        );
        assert_eq!(manual_cb.as_deref(), Some("manually copied"));
        assert_eq!(manual_primary.as_deref(), Some("manual primary"));
    }

    #[test]
    fn clipboard_settle_waits_for_match_and_min_settle() {
        let mut reads = 0usize;
        let mut slept = Duration::ZERO;
        let ok = wait_for_clipboard_settle_with(
            "latest",
            Duration::from_millis(120),
            Duration::from_millis(300),
            Duration::from_millis(25),
            || {
                reads += 1;
                if reads >= 3 {
                    Some("latest".to_string())
                } else {
                    Some("stale".to_string())
                }
            },
            |d| slept += d,
        );
        assert!(ok);
        assert!(reads >= 3);
        assert!(slept >= Duration::from_millis(120));
    }

    #[test]
    fn clipboard_settle_times_out_cleanly_on_mismatch() {
        let mut slept = Duration::ZERO;
        let ok = wait_for_clipboard_settle_with(
            "latest",
            Duration::from_millis(120),
            Duration::from_millis(100),
            Duration::from_millis(25),
            || Some("stale".to_string()),
            |d| slept += d,
        );
        assert!(!ok);
        assert_eq!(slept, Duration::from_millis(100));
    }
}
