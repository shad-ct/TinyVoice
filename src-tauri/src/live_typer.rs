use crate::paste::{self, PasteOutcome};
use crate::settings::PasteMethod;
#[cfg(not(target_os = "macos"))]
use enigo::{Direction, Enigo, Key, Keyboard, Settings};
use std::io::Write;
use std::process::{Command, Stdio};

const MAX_BACKSPACES_PER_UPDATE: usize = 128;
const MAX_INSERT_CHARS_PER_UPDATE: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextDiff {
    pub common_prefix_chars: usize,
    pub backspace_count: usize,
    pub insert_text: String,
}

/// Compute the minimal edit from `prev` to `next` using longest common prefix by Unicode `char`.
pub fn compute_text_diff(prev: &str, next: &str) -> TextDiff {
    let common_prefix_chars = prev
        .chars()
        .zip(next.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let prev_chars = prev.chars().count();
    let backspace_count = prev_chars.saturating_sub(common_prefix_chars);
    let insert_text: String = next.chars().skip(common_prefix_chars).collect();
    TextDiff {
        common_prefix_chars,
        backspace_count,
        insert_text,
    }
}

fn take_first_chars(text: &str, max_chars: usize) -> (&str, &str) {
    if max_chars == 0 {
        return ("", text);
    }
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => text.split_at(byte_idx),
        None => (text, ""),
    }
}

fn dotool_escape_text(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

trait TextEmitter {
    fn emit_backspaces(&mut self, count: usize, method: PasteMethod) -> Result<(), String>;
    fn emit_text(&mut self, text: &str, method: PasteMethod) -> Result<(), String>;
}

struct SystemTextEmitter;

impl SystemTextEmitter {
    fn emit_backspaces_wayland(count: usize) -> Result<(), String> {
        if count == 0 {
            return Ok(());
        }
        if paste::wtype_usable() {
            let mut cmd = Command::new("wtype");
            for _ in 0..count {
                cmd.args(["-k", "BackSpace"]);
            }
            if cmd.status().is_ok_and(|s| s.success()) {
                return Ok(());
            }
        }
        if paste::cmd_exists("dotool") {
            let mut script = String::with_capacity(count * 14);
            for _ in 0..count {
                script.push_str("key backspace\n");
            }
            if let Ok(mut child) = Command::new("dotool")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(script.as_bytes());
                }
                if child.wait().is_ok_and(|s| s.success()) {
                    return Ok(());
                }
            }
        }
        crate::wayland_paste::send_backspaces(count)
    }

    fn emit_text_wayland(text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        // On KDE/GNOME Wayland, `NotifyKeyboardKeysym` returns Ok(()) while silently dropping
        // non-keymap Unicode characters (like Malayalam U+0D00..U+0D7F). Always use UTF-8
        // clipboard chunk paste on Wayland when `wtype`/`dotool` cannot reliably type the text.
        if !text.is_ascii() {
            if paste::wtype_usable() {
                if Command::new("wtype")
                    .args(["--", text])
                    .status()
                    .is_ok_and(|s| s.success())
                {
                    return Ok(());
                }
            }
            return paste::paste_chunk(text, PasteMethod::CtrlV);
        }
        if paste::wtype_usable() {
            if Command::new("wtype")
                .args(["--", text])
                .status()
                .is_ok_and(|s| s.success())
            {
                return Ok(());
            }
        }
        if paste::cmd_exists("dotool") {
            let sanitized = dotool_escape_text(text);
            let script = format!("type {sanitized}\n");
            if let Ok(mut child) = Command::new("dotool")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(script.as_bytes());
                }
                if child.wait().is_ok_and(|s| s.success()) {
                    return Ok(());
                }
            }
        }
        crate::wayland_paste::send_text_keysyms(text)
    }
}

impl TextEmitter for SystemTextEmitter {
    fn emit_backspaces(&mut self, count: usize, method: PasteMethod) -> Result<(), String> {
        if count == 0 || method == PasteMethod::CopyOnly {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            paste::send_macos_backspaces(count)
        }
        #[cfg(not(target_os = "macos"))]
        {
            if paste::is_wayland() {
                Self::emit_backspaces_wayland(count)
            } else {
                let mut enigo =
                    Enigo::new(&Settings::default()).map_err(|e| format!("enigo init: {e}"))?;
                for _ in 0..count {
                    enigo
                        .key(Key::Backspace, Direction::Click)
                        .map_err(|e| format!("enigo backspace: {e}"))?;
                }
                Ok(())
            }
        }
    }

    fn emit_text(&mut self, text: &str, method: PasteMethod) -> Result<(), String> {
        if text.is_empty() || method == PasteMethod::CopyOnly {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            if method == PasteMethod::DirectType {
                paste::direct_type_text(text)
            } else {
                paste::send_macos_unicode_text(text)
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            if paste::is_wayland() {
                Self::emit_text_wayland(text)
            } else {
                let mut enigo =
                    Enigo::new(&Settings::default()).map_err(|e| format!("enigo init: {e}"))?;
                enigo.text(text).map_err(|e| format!("enigo text: {e}"))
            }
        }
    }
}

/// Generation-checked live incremental typer that diffs against what was previously typed into
/// the focused input field and reconciles cleanly on `finish()` without duplicating text.
pub struct LiveTyper {
    generation: u64,
    prev_typed: String,
    active: bool,
    failed: bool,
    last_error: Option<String>,
}

impl Default for LiveTyper {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveTyper {
    pub fn new() -> Self {
        Self {
            generation: 0,
            prev_typed: String::new(),
            active: false,
            failed: false,
            last_error: None,
        }
    }

    /// Start a new live-typing session, resetting previously-typed text and bumping generation.
    pub fn begin_session(&mut self) -> u64 {
        self.generation = self.generation.saturating_add(1);
        self.prev_typed.clear();
        self.active = true;
        self.failed = false;
        self.last_error = None;
        self.generation
    }

    /// Cancel the current session without emitting further keystrokes.
    pub fn cancel(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.prev_typed.clear();
        self.active = false;
        self.failed = false;
        self.last_error = None;
    }

    pub fn current_generation(&self) -> u64 {
        self.generation
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn prev_typed(&self) -> &str {
        &self.prev_typed
    }

    /// Incrementally update the focused input field to match `full_text`.
    pub fn update(&mut self, full_text: &str, paste_method: PasteMethod) -> Result<(), String> {
        let mut emitter = SystemTextEmitter;
        self.update_with_emitter(full_text, paste_method, &mut emitter)
    }

    /// Append only newly committed clauses (append-only, zero destructive backspaces).
    /// On Wayland, uses UTF-8 clipboard chunk paste (`paste::paste_chunk`) so Malayalam,
    /// Indic conjuncts, and mixed ML+EN text are NEVER silently dropped by XKB keysyms.
    pub fn append_committed_for_generation(
        &mut self,
        expected_generation: u64,
        committed: &str,
        paste_method: PasteMethod,
    ) -> Result<(), String> {
        if expected_generation != self.generation
            || !self.active
            || paste_method == PasteMethod::CopyOnly
            || committed.is_empty()
        {
            return Ok(());
        }
        if self.failed {
            return Err(self
                .last_error
                .clone()
                .unwrap_or_else(|| "live typing unavailable for this session".into()));
        }
        let Some(new_suffix) = committed.strip_prefix(&self.prev_typed) else {
            // Committed text was revised/replaced (e.g. punctuation/paragraph pass): avoid
            // destructive backspaces in Indic scripts; let finish() handle final clipboard.
            return Ok(());
        };
        if new_suffix.is_empty() {
            return Ok(());
        }
        let res = if paste::is_wayland() {
            paste::paste_chunk(new_suffix, paste_method)
        } else {
            let mut emitter = SystemTextEmitter;
            emitter.emit_text(new_suffix, paste_method)
        };
        match res {
            Ok(()) => {
                self.prev_typed.push_str(new_suffix);
                Ok(())
            }
            Err(err) => {
                self.failed = true;
                self.last_error = Some(err.clone());
                Err(err)
            }
        }
    }

    /// Same as `update`, ignoring stale updates whose `expected_generation` does not match.
    #[allow(dead_code)]
    pub fn update_for_generation(
        &mut self,
        expected_generation: u64,
        full_text: &str,
        paste_method: PasteMethod,
    ) -> Result<(), String> {
        if expected_generation != self.generation || !self.active {
            return Ok(());
        }
        self.update(full_text, paste_method)
    }

    fn update_with_emitter<E: TextEmitter>(
        &mut self,
        full_text: &str,
        paste_method: PasteMethod,
        emitter: &mut E,
    ) -> Result<(), String> {
        if !self.active || paste_method == PasteMethod::CopyOnly {
            return Ok(());
        }
        if self.failed {
            return Err(self
                .last_error
                .clone()
                .unwrap_or_else(|| "live typing unavailable for this session".into()));
        }

        let diff = compute_text_diff(&self.prev_typed, full_text);
        if diff.backspace_count == 0 && diff.insert_text.is_empty() {
            return Ok(());
        }
        if diff.backspace_count > MAX_BACKSPACES_PER_UPDATE {
            return Err("live typing correction exceeds burst limit; deferring to stop".into());
        }

        if diff.backspace_count > 0 {
            if let Err(err) = emitter.emit_backspaces(diff.backspace_count, paste_method) {
                self.failed = true;
                self.last_error = Some(err.clone());
                return Err(err);
            }
            // Keep `prev_typed` aligned with the prefix still in the input field.
            let prefix: String = self
                .prev_typed
                .chars()
                .take(diff.common_prefix_chars)
                .collect();
            self.prev_typed = prefix;
        }

        if !diff.insert_text.is_empty() {
            let (chunk, _rest) = take_first_chars(&diff.insert_text, MAX_INSERT_CHARS_PER_UPDATE);
            if let Err(err) = emitter.emit_text(chunk, paste_method) {
                self.failed = true;
                self.last_error = Some(err.clone());
                return Err(err);
            }
            self.prev_typed.push_str(chunk);
        }

        Ok(())
    }

    /// Reconcile `final_text` against whatever was already live-typed and return a `PasteOutcome`.
    /// Never duplicates already-typed text; falls back cleanly to `paste::insert_final_text` when
    /// live typing wasn't active or failed mid-session.
    pub fn finish(
        &mut self,
        final_text: &str,
        paste_method: PasteMethod,
        restore_clipboard: bool,
    ) -> PasteOutcome {
        let mut emitter = SystemTextEmitter;
        self.finish_with_emitter(
            final_text,
            paste_method,
            restore_clipboard,
            &mut emitter,
            paste::insert_final_text,
            paste::write_clipboard,
        )
    }

    fn finish_with_emitter<E, P, W>(
        &mut self,
        final_text: &str,
        paste_method: PasteMethod,
        restore_clipboard: bool,
        emitter: &mut E,
        paste_fn: P,
        copy_fn: W,
    ) -> PasteOutcome
    where
        E: TextEmitter,
        P: FnOnce(&str, PasteMethod, bool) -> PasteOutcome,
        W: FnOnce(&str) -> Result<(), String>,
    {
        let was_active = self.active;
        let was_failed = self.failed;
        let prior_err = self.last_error.take();
        let prev = std::mem::take(&mut self.prev_typed);
        self.active = false;
        self.failed = false;
        self.generation = self.generation.saturating_add(1);

        if !was_active || prev.is_empty() || paste_method == PasteMethod::CopyOnly {
            return paste_fn(final_text, paste_method, restore_clipboard);
        }

        if final_text.trim().is_empty() {
            if !was_failed && prev.chars().count() <= MAX_BACKSPACES_PER_UPDATE {
                let _ = emitter.emit_backspaces(prev.chars().count(), paste_method);
            }
            return PasteOutcome {
                inserted: false,
                copied_to_clipboard: false,
                message: "No speech detected.".into(),
            };
        }

        // Successful direct typing must leave the clipboard alone, even in live mode.
        let copy_on_success = !restore_clipboard;
        #[cfg(target_os = "macos")]
        let copy_on_success = copy_on_success && paste_method != PasteMethod::DirectType;
        let diff = compute_text_diff(&prev, final_text);
        if diff.backspace_count == 0 && diff.insert_text.is_empty() {
            let copied = if copy_on_success {
                copy_fn(final_text).is_ok()
            } else {
                false
            };
            return PasteOutcome {
                inserted: true,
                copied_to_clipboard: copied,
                message: "Transcript inserted (live-typed).".into(),
            };
        }

        // Pure append tail (common case after committed clause streaming): paste ONLY the tail
        // cleanly via UTF-8 clipboard paste (zero dropped Malayalam glyphs, zero backspaces!),
        // then wait briefly so Electron/Chromium finishes reading `tail` before placing the full
        // transcript on the clipboard.
        if diff.backspace_count == 0 && !diff.insert_text.is_empty() {
            let out = paste_fn(&diff.insert_text, paste_method, restore_clipboard);
            if copy_on_success && out.inserted {
                std::thread::sleep(std::time::Duration::from_millis(250));
                let _ = copy_fn(final_text);
            }
            return out;
        }

        // If `prev` contained non-ASCII (e.g., Malayalam conjuncts), NEVER send blind Backspaces
        // across GTK/Qt/Chromium apps where 1 BackSpace may erase a grapheme cluster instead of
        // a single codepoint. Copy the full transcript safely instead.
        if !prev.is_ascii() || !final_text.is_ascii() {
            let copied = copy_fn(final_text).is_ok();
            return PasteOutcome {
                inserted: false,
                copied_to_clipboard: copied,
                message: "Copied full transcript (live text was revised). Check field before pasting.".into(),
            };
        }

        if !was_failed && diff.backspace_count <= MAX_BACKSPACES_PER_UPDATE {
            let backspace_ok = if diff.backspace_count > 0 {
                emitter.emit_backspaces(diff.backspace_count, paste_method)
            } else {
                Ok(())
            };
            match backspace_ok {
                Ok(()) => {
                    let mut remaining = diff.insert_text.as_str();
                    while !remaining.is_empty() {
                        let (chunk, rest) =
                            take_first_chars(remaining, MAX_INSERT_CHARS_PER_UPDATE);
                        if let Err(_err) = emitter.emit_text(chunk, paste_method) {
                            // Suffix was already backspaced; paste ONLY the remaining tail.
                            return paste_fn(remaining, paste_method, restore_clipboard);
                        }
                        remaining = rest;
                    }
                    let copied = if copy_on_success {
                        copy_fn(final_text).is_ok()
                    } else {
                        false
                    };
                    return PasteOutcome {
                        inserted: true,
                        copied_to_clipboard: copied,
                        message: "Transcript inserted (live-typed).".into(),
                    };
                }
                Err(err) => {
                    let copied = copy_fn(final_text).is_ok();
                    return PasteOutcome {
                        inserted: false,
                        copied_to_clipboard: copied,
                        message: format!(
                            "Copied full transcript ({err}). Partial live text remains in field."
                        ),
                    };
                }
            }
        }

        // Live typing failed earlier or diff was too large: if only a suffix remains, paste that
        // tail without duplicating `prev`.
        if diff.backspace_count == 0 && !diff.insert_text.is_empty() {
            return paste_fn(&diff.insert_text, paste_method, restore_clipboard);
        }

        let copied = copy_fn(final_text).is_ok();
        let reason = prior_err.unwrap_or_else(|| "live typing stopped early".into());
        PasteOutcome {
            inserted: false,
            copied_to_clipboard: copied,
            message: format!("Copied full transcript ({reason}). Check field before pasting."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct FakeEmitter {
        buffer: String,
        ops: Vec<String>,
        fail_backspace: Option<String>,
        fail_text_on_call: Option<usize>,
        text_calls: usize,
    }

    impl FakeEmitter {
        fn new() -> Self {
            Self {
                buffer: String::new(),
                ops: Vec::new(),
                fail_backspace: None,
                fail_text_on_call: None,
                text_calls: 0,
            }
        }
    }

    impl TextEmitter for FakeEmitter {
        fn emit_backspaces(&mut self, count: usize, _method: PasteMethod) -> Result<(), String> {
            if let Some(err) = &self.fail_backspace {
                return Err(err.clone());
            }
            for _ in 0..count {
                self.buffer.pop();
            }
            self.ops.push(format!("BS:{count}"));
            Ok(())
        }

        fn emit_text(&mut self, text: &str, _method: PasteMethod) -> Result<(), String> {
            self.text_calls += 1;
            if self.fail_text_on_call == Some(self.text_calls) {
                return Err("portal dropped keysym".into());
            }
            self.buffer.push_str(text);
            self.ops.push(format!("TX:{text}"));
            Ok(())
        }
    }

    #[test]
    fn lcp_diff_handles_ascii_and_malayalam_unicode_chars() {
        let d = compute_text_diff("hello wor", "hello world!");
        assert_eq!(
            d,
            TextDiff {
                common_prefix_chars: 9,
                backspace_count: 0,
                insert_text: "ld!".into(),
            }
        );

        // Malayalam: "നമസ്കാരം" -> "നമസ്കാരം world"
        let d_ml = compute_text_diff("നമസ്കാരം", "നമസ്കാരം world");
        assert_eq!(d_ml.backspace_count, 0);
        assert_eq!(d_ml.insert_text, " world");

        // Vowel sign / char correction in Malayalam: "നമസ്കാര" -> "നമസ്കാരം"
        let d_fix = compute_text_diff("നമസ്കരി", "നമസ്കാരം");
        // Common prefix: ന മ സ ് ക (5 chars); delete "രി" (2 chars), type "ാരം"
        assert_eq!(d_fix.common_prefix_chars, 5);
        assert_eq!(d_fix.backspace_count, 2);
        assert_eq!(d_fix.insert_text, "ാരം");

        // Mixed Malayalam + English revision
        let d_mix = compute_text_diff("ഇന്ന് meeting bad", "ഇന്ന് meeting good");
        assert_eq!(d_mix.backspace_count, 3);
        assert_eq!(d_mix.insert_text, "good");
    }

    #[test]
    fn incremental_updates_and_finish_reconcile_without_duplication() {
        let mut typer = LiveTyper::new();
        let mut em = FakeEmitter::new();
        let g = typer.begin_session();

        typer
            .update_with_emitter("നമസ്", PasteMethod::CtrlV, &mut em)
            .unwrap();
        typer
            .update_with_emitter("നമസ്കാരം bro", PasteMethod::CtrlV, &mut em)
            .unwrap();
        // Revision of trailing word
        typer
            .update_with_emitter("നമസ്കാരം brother", PasteMethod::CtrlV, &mut em)
            .unwrap();
        assert_eq!(em.buffer, "നമസ്കാരം brother");
        assert_eq!(typer.current_generation(), g);

        let pasted = Rc::new(RefCell::new(Vec::<String>::new()));
        let copied = Rc::new(RefCell::new(Vec::<String>::new()));
        let p_ref = Rc::clone(&pasted);
        let c_ref = Rc::clone(&copied);
        let out = typer.finish_with_emitter(
            "നമസ്കാരം brother!",
            PasteMethod::CtrlV,
            false,
            &mut em,
            |txt, _, _| {
                p_ref.borrow_mut().push(txt.to_string());
                PasteOutcome {
                    inserted: true,
                    copied_to_clipboard: true,
                    message: "pasted".into(),
                }
            },
            |txt| {
                c_ref.borrow_mut().push(txt.to_string());
                Ok(())
            },
        );
        assert!(out.inserted);
        assert!(out.copied_to_clipboard);
        assert_eq!(em.buffer, "നമസ്കാരം brother");
        // Pure append tail ("!") is delivered via UTF-8 clipboard paste (never dropped keysyms),
        // and the full transcript is placed on the clipboard afterwards.
        assert_eq!(*pasted.borrow(), vec!["!".to_string()]);
        assert_eq!(*copied.borrow(), vec!["നമസ്കാരം brother!".to_string()]);
        assert!(!typer.is_active());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn live_direct_type_preserves_clipboard() {
        let mut typer = LiveTyper::new();
        let mut em = FakeEmitter::new();
        typer.begin_session();
        typer
            .update_with_emitter("hello", PasteMethod::DirectType, &mut em)
            .unwrap();
        let out = typer.finish_with_emitter(
            "hello",
            PasteMethod::DirectType,
            false,
            &mut em,
            |_, _, _| panic!("already inserted"),
            |_| panic!("direct typing should preserve the clipboard"),
        );
        assert!(out.inserted && !out.copied_to_clipboard);
    }

    #[test]
    fn finish_falls_back_to_full_paste_when_nothing_was_typed() {
        let mut typer = LiveTyper::new();
        let mut em = FakeEmitter::new();
        typer.begin_session();
        em.fail_text_on_call = Some(1);
        assert!(typer
            .update_with_emitter("hello", PasteMethod::CtrlV, &mut em)
            .is_err());
        assert_eq!(typer.prev_typed(), "");

        let mut pasted = String::new();
        let out = typer.finish_with_emitter(
            "hello world",
            PasteMethod::CtrlV,
            false,
            &mut em,
            |txt, _, _| {
                pasted = txt.to_string();
                PasteOutcome {
                    inserted: true,
                    copied_to_clipboard: true,
                    message: "fallback paste".into(),
                }
            },
            |_| Ok(()),
        );
        assert!(out.inserted);
        assert_eq!(pasted, "hello world");
    }

    #[test]
    fn finish_pastes_only_remaining_tail_after_mid_session_failure() {
        let mut typer = LiveTyper::new();
        let mut em = FakeEmitter::new();
        typer.begin_session();
        typer
            .update_with_emitter("hello ", PasteMethod::CtrlV, &mut em)
            .unwrap();
        em.fail_text_on_call = Some(2);
        assert!(typer
            .update_with_emitter("hello world", PasteMethod::CtrlV, &mut em)
            .is_err());

        let mut pasted = String::new();
        let out = typer.finish_with_emitter(
            "hello world!",
            PasteMethod::CtrlV,
            true,
            &mut em,
            |txt, _, _| {
                pasted = txt.to_string();
                PasteOutcome {
                    inserted: true,
                    copied_to_clipboard: true,
                    message: "tail paste".into(),
                }
            },
            |_| Ok(()),
        );
        assert!(out.inserted);
        assert_eq!(pasted, "world!");
    }

    #[test]
    fn finish_with_empty_text_clears_partial_output() {
        let mut typer = LiveTyper::new();
        let mut em = FakeEmitter::new();
        typer.begin_session();
        typer
            .update_with_emitter("oops", PasteMethod::CtrlV, &mut em)
            .unwrap();
        let out = typer.finish_with_emitter(
            "   ",
            PasteMethod::CtrlV,
            true,
            &mut em,
            |_, _, _| panic!("must not paste empty text"),
            |_| Ok(()),
        );
        assert!(!out.inserted);
        assert_eq!(em.buffer, "");
    }

    #[test]
    fn update_caps_huge_insert_burst_and_tracks_emitted_slice() {
        let mut typer = LiveTyper::new();
        let mut em = FakeEmitter::new();
        typer.begin_session();
        let big: String = "a".repeat(MAX_INSERT_CHARS_PER_UPDATE + 40);
        typer
            .update_with_emitter(&big, PasteMethod::CtrlV, &mut em)
            .unwrap();
        assert_eq!(em.buffer.chars().count(), MAX_INSERT_CHARS_PER_UPDATE);
        assert_eq!(typer.prev_typed().chars().count(), MAX_INSERT_CHARS_PER_UPDATE);
        // Second update finishes the remaining 40 chars seamlessly.
        typer
            .update_with_emitter(&big, PasteMethod::CtrlV, &mut em)
            .unwrap();
        assert_eq!(em.buffer, big);
    }

    #[test]
    fn cancel_bumps_generation_and_copy_only_emits_nothing() {
        let mut typer = LiveTyper::new();
        let mut em = FakeEmitter::new();
        let g1 = typer.begin_session();
        typer
            .update_with_emitter("ignored", PasteMethod::CopyOnly, &mut em)
            .unwrap();
        assert!(em.ops.is_empty());
        typer.cancel();
        assert!(!typer.is_active());
        assert!(typer.current_generation() > g1);
    }
}
