//! macOS focused-field insertion and keyboard-event fallback.
use crate::settings::PasteMethod;
use std::ffi::c_void;
use std::thread;
use std::time::Duration;

// macOS hardware virtual keycodes (HIToolbox Events.h) — avoids Carbon TSM main-thread calls.
const K_VK_ANSI_V: u16 = 0x09;
const K_VK_RETURN: u16 = 0x24;
const K_VK_TAB: u16 = 0x30;
const K_VK_DELETE: u16 = 0x33;

// CGEventFlags masks
const K_CG_EVENT_FLAG_MASK_SHIFT: u64 = 0x0002_0000;
const K_CG_EVENT_FLAG_MASK_COMMAND: u64 = 0x0010_0000;

// Post at the same tap as native keyboard input, before session routing.
const K_CG_HID_EVENT_TAP: u32 = 0;

// CGEventSourceStateID::kCGEventSourceStatePrivate (-1) — isolates synthetic events from
// any physical modifier key (like Option/Alt) still releasing after the dictation hotkey.
const K_CG_EVENT_SOURCE_STATE_PRIVATE: i32 = -1;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    static kAXTrustedCheckOptionPrompt: *const c_void;
    fn AXValueGetTypeID() -> usize;
    fn AXValueGetValue(value: *const c_void, kind: u32, out: *mut TextRange) -> u8;
    fn AXValueCreate(kind: u32, value: *const TextRange) -> *const c_void;
    fn AXUIElementCreateSystemWide() -> *const c_void;
    fn AXUIElementCopyAttributeValue(
        element: *const c_void,
        attribute: *const c_void,
        value: *mut *const c_void,
    ) -> i32;
    fn AXUIElementIsAttributeSettable(
        element: *const c_void,
        attribute: *const c_void,
        settable: *mut u8,
    ) -> i32;
    fn AXUIElementSetAttributeValue(
        element: *const c_void,
        attribute: *const c_void,
        value: *const c_void,
    ) -> i32;
    fn AXUIElementPerformAction(element: *const c_void, action: *const c_void) -> i32;
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
    fn CGRequestPostEventAccess() -> bool;
    fn CGEventSourceFlagsState(state_id: i32) -> u64;
    fn CGEventSourceCreate(state_id: i32) -> *mut c_void;
    fn CGEventCreateKeyboardEvent(
        source: *const c_void,
        virtual_key: u16,
        key_down: bool,
    ) -> *mut c_void;
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventKeyboardSetUnicodeString(
        event: *mut c_void,
        string_length: usize,
        unicode_string: *const u16,
    );
    fn CGEventPost(tap: u32, event: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> *const c_void;
    fn CFStringCreateWithCharacters(
        allocator: *const c_void,
        chars: *const u16,
        count: isize,
    ) -> *const c_void;
    fn CFEqual(a: *const c_void, b: *const c_void) -> u8;
    fn CFGetTypeID(value: *const c_void) -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
    fn CFRetain(value: *const c_void) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

pub(crate) fn is_accessibility_trusted() -> bool {
    unsafe { AXIsProcessTrusted() != 0 }
}

pub(crate) fn prompt_accessibility_permission() -> bool {
    unsafe {
        let keys = [kAXTrustedCheckOptionPrompt];
        let vals = [kCFBooleanTrue];
        let dict = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            vals.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        );
        if dict.is_null() {
            AXIsProcessTrusted() != 0
        } else {
            let t = AXIsProcessTrustedWithOptions(dict) != 0;
            CFRelease(dict);
            t
        }
    }
}

pub(crate) fn can_post_events() -> bool {
    unsafe { CGPreflightPostEventAccess() }
}

pub(crate) fn request_event_access() -> bool {
    can_post_events() || unsafe { CGRequestPostEventAccess() }
}

pub(crate) const NO_EVENTS: &str =
    "Quit TinyVoice from the menu bar and reopen it to refresh Accessibility access";

fn ensure_event_access() -> Result<(), String> {
    if !can_post_events() && !(is_accessibility_trusted() && request_event_access()) {
        return Err(NO_EVENTS.into());
    }
    // The shortcut handler fires on key-down. Don't race a held Option,
    // Command, Control or Shift when the worker finishes immediately.
    const SHORTCUT_FLAGS: u64 = 0x001e_0000;
    for _ in 0..75 {
        if unsafe { CGEventSourceFlagsState(1) } & SHORTCUT_FLAGS == 0 {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err("Release the shortcut keys before insertion".into())
}

// Own the +1 references returned by the Create and Copy APIs.
struct OwnedCf(*const c_void);

impl OwnedCf {
    fn new(ptr: *const c_void) -> Option<Self> {
        (!ptr.is_null()).then(|| Self(ptr))
    }

    fn attribute(&self, name: &str) -> Option<Self> {
        let key = Self::string(name)?;
        let mut value = std::ptr::null();
        if unsafe { AXUIElementCopyAttributeValue(self.0, key.0, &mut value) } != 0 {
            return None;
        }
        Self::new(value)
    }

    fn children(&self) -> Vec<Self> {
        let Some(array) = self.attribute("AXChildren") else {
            return Vec::new();
        };
        unsafe {
            if CFGetTypeID(array.0) != CFArrayGetTypeID() {
                return Vec::new();
            }
            (0..CFArrayGetCount(array.0))
                .filter_map(|i| Self::new(CFRetain(CFArrayGetValueAtIndex(array.0, i))))
                .collect()
        }
    }

    fn matches(&self, name: &str, expected: &str) -> bool {
        self.attribute(name)
            .zip(Self::string(expected))
            .is_some_and(|(value, other)| unsafe { CFEqual(value.0, other.0) != 0 })
    }

    fn string(text: &str) -> Option<Self> {
        let chars: Vec<u16> = text.encode_utf16().collect();
        Self::new(unsafe {
            CFStringCreateWithCharacters(std::ptr::null(), chars.as_ptr(), chars.len() as isize)
        })
    }
}

impl Drop for OwnedCf {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

// Some editors expose neither writable AXSelectedText nor usable key events.
// Use the app's own Edit > Paste only after the normal clipboard fallback.
// Never retry a timed-out selection write, or paste into a newly focused app.
pub(crate) fn paste_from_menu(text: &str) -> Option<()> {
    let system = OwnedCf::new(unsafe { AXUIElementCreateSystemWide() })?;
    let app = system.attribute("AXFocusedApplication")?;
    let field = app.attribute("AXFocusedUIElement")?;
    let edit = app
        .attribute("AXMenuBar")?
        .children()
        .into_iter()
        .find(|item| item.matches("AXTitle", "Edit"))?;
    let menu = edit.children().into_iter().next()?;
    let paste = menu
        .children()
        .into_iter()
        .find(|item| item.matches("AXTitle", "Paste"))?;
    let press = OwnedCf::string("AXPress")?;
    let enabled = paste.attribute("AXEnabled")?;
    let current_app = system.attribute("AXFocusedApplication")?;
    let current_field = current_app.attribute("AXFocusedUIElement")?;
    unsafe {
        if CFEqual(enabled.0, kCFBooleanTrue) == 0
            || CFEqual(app.0, current_app.0) == 0
            || CFEqual(field.0, current_field.0) == 0
            || super::read_clipboard_unlocked().as_deref() != Some(text)
        {
            return None;
        }
        (AXUIElementPerformAction(paste.0, press.0) == 0).then_some(())
    }
}

// AXSelectedTextRange is a CFRange measured in UTF-16 code units.
const AX_VALUE_CF_RANGE: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TextRange {
    location: isize,
    length: isize,
}

impl TextRange {
    fn read(value: &OwnedCf) -> Option<Self> {
        let mut range = Self::default();
        unsafe {
            if CFGetTypeID(value.0) != AXValueGetTypeID()
                || AXValueGetValue(value.0, AX_VALUE_CF_RANGE, &mut range) == 0
                || range.location < 0
                || range.length < 0
            {
                return None;
            }
        }
        Some(range)
    }

    fn caret_after(self, text: &str) -> Option<OwnedCf> {
        // Replacing a selection starts at its lower bound, regardless of
        // how many units were selected. Do not jump to the end of the field.
        let caret = Self {
            location: self
                .location
                .checked_add(isize::try_from(text.encode_utf16().count()).ok()?)?,
            length: 0,
        };
        OwnedCf::new(unsafe { AXValueCreate(AX_VALUE_CF_RANGE, &caret) })
    }
}

// Only use AX replacement when we can also position the insertion point.
// Otherwise let the editor advance its own caret via Unicode key events.
fn insert_selection(text: &str) -> Option<Result<(), String>> {
    let system = OwnedCf::new(unsafe { AXUIElementCreateSystemWide() })?;
    let element = system
        .attribute("AXFocusedApplication")
        .and_then(|app| app.attribute("AXFocusedUIElement"))
        .or_else(|| system.attribute("AXFocusedUIElement"))?;
    let selection = OwnedCf::string("AXSelectedText")?;
    let range = OwnedCf::string("AXSelectedTextRange")?;
    for key in [&selection, &range] {
        let mut writable = 0;
        let status = unsafe { AXUIElementIsAttributeSettable(element.0, key.0, &mut writable) };
        if status != 0 || writable == 0 {
            return None;
        }
    }
    let value = OwnedCf::string(text)?;
    let before = TextRange::read(&element.attribute("AXSelectedTextRange")?)?;
    let caret = before.caret_after(text)?;
    let result =
        selection_result(unsafe { AXUIElementSetAttributeValue(element.0, selection.0, value.0) })?;
    if result.is_ok() {
        // AXSelectedText can leave the caret at the original position.
        // The edit already succeeded, so never replay it if setting the
        // range fails (for example, if the field just lost focus).
        unsafe { AXUIElementSetAttributeValue(element.0, range.0, caret.0) };
    }
    Some(result)
}

#[test]
fn paused_counts_advance_the_native_caret_in_the_middle_of_a_field() {
    let mut field: Vec<u16> = "👋 [old] end".encode_utf16().collect();
    let mut range = TextRange {
        location: 3,
        length: 5,
    };
    for phrase in ["1, 2.", " Three, four.", " 5, 6."] {
        let start = range.location as usize;
        field.splice(start..start + range.length as usize, phrase.encode_utf16());
        range = TextRange::read(&range.caret_after(phrase).unwrap()).unwrap();
        assert_eq!(range.length, 0);
    }
    assert_eq!(
        String::from_utf16(&field).unwrap(),
        "👋 1, 2. Three, four. 5, 6. end"
    );
}

#[test]
fn native_caret_counts_utf16_units_after_replacement() {
    let range = TextRange {
        location: 4,
        length: 8,
    };
    let caret = range.caret_after("👋a").unwrap();
    assert_eq!(
        TextRange::read(&caret),
        Some(TextRange {
            location: 7,
            length: 0
        })
    );
    assert_eq!(TextRange::read(&OwnedCf::string("invalid").unwrap()), None);
}

fn selection_result(status: i32) -> Option<Result<(), String>> {
    match status {
        0 => Some(Ok(())),
        // kAXErrorCannotComplete can mean a timeout after the edit was applied.
        -25204 => Some(Err("The focused app did not confirm insertion".into())),
        _ => None,
    }
}

#[test]
fn selection_write_falls_back_only_on_rejection() {
    assert_eq!(selection_result(0), Some(Ok(())));
    assert_eq!(selection_result(-25205), None); // kAXErrorAttributeUnsupported
    assert!(matches!(selection_result(-25204), Some(Err(_))));
}

#[test]
fn native_strings_round_trip_unicode_and_reject_missing_attributes() {
    let value = OwnedCf::string("ഹലോ 👋").unwrap();
    let other = OwnedCf::string("ഹലോ 👋").unwrap();
    assert_ne!(unsafe { CFEqual(value.0, other.0) }, 0);
    let system = OwnedCf::new(unsafe { AXUIElementCreateSystemWide() }).unwrap();
    assert!(system.attribute("AXTinyVoiceMissingAttribute").is_none());
}

pub(crate) fn insert_transcript(text: &str) -> Result<(), String> {
    if is_accessibility_trusted() {
        if let Some(result) = insert_selection(text) {
            return result;
        }
    }
    send_unicode_text(text)
}

fn post_key_with_source(
    source: *const c_void,
    virtual_key: u16,
    flags: u64,
    key_down: bool,
) -> Result<(), String> {
    unsafe {
        let ev = CGEventCreateKeyboardEvent(source, virtual_key, key_down);
        if ev.is_null() {
            return Err("CGEventCreateKeyboardEvent returned null".into());
        }
        CGEventSetFlags(ev, flags);
        CGEventPost(K_CG_HID_EVENT_TAP, ev);
        CFRelease(ev);
    }
    Ok(())
}

pub(crate) fn send_paste_chord(method: PasteMethod) -> Result<(), String> {
    if matches!(method, PasteMethod::CopyOnly | PasteMethod::DirectType) {
        return Ok(());
    }
    ensure_event_access()?;
    let flags = match method {
        PasteMethod::CtrlV | PasteMethod::ShiftInsert => K_CG_EVENT_FLAG_MASK_COMMAND,
        PasteMethod::CtrlShiftV => K_CG_EVENT_FLAG_MASK_COMMAND | K_CG_EVENT_FLAG_MASK_SHIFT,
        PasteMethod::CopyOnly | PasteMethod::DirectType => return Ok(()),
    };
    let source = unsafe { CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE) };
    let res = (|| -> Result<(), String> {
        post_key_with_source(source.cast_const(), K_VK_ANSI_V, flags, true)?;
        thread::sleep(Duration::from_millis(12));
        post_key_with_source(source.cast_const(), K_VK_ANSI_V, flags, false)?;
        Ok(())
    })();
    if !source.is_null() {
        unsafe { CFRelease(source) };
    }
    res
}

pub(crate) fn send_backspaces(count: usize) -> Result<(), String> {
    if count == 0 {
        return Ok(());
    }
    ensure_event_access()?;
    let source = unsafe { CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE) };
    let res = (|| -> Result<(), String> {
        for _ in 0..count {
            post_key_with_source(source.cast_const(), K_VK_DELETE, 0, true)?;
            thread::sleep(Duration::from_millis(4));
            post_key_with_source(source.cast_const(), K_VK_DELETE, 0, false)?;
            thread::sleep(Duration::from_millis(4));
        }
        Ok(())
    })();
    if !source.is_null() {
        unsafe { CFRelease(source) };
    }
    res
}

pub(crate) fn send_unicode_text(text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    ensure_event_access()?;

    let source = unsafe { CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE) };
    let source_ptr = source.cast_const();
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");

    let res = (|| -> Result<(), String> {
        // Send 1 Unicode character per CGEvent with cleared flags (0) so Chromium/Electron,
        // WebKit, Terminal, and AppKit text views all accept direct typing reliably.
        for ch in normalized.chars() {
            if ch == '\n' {
                post_key_with_source(source_ptr, K_VK_RETURN, 0, true)?;
                thread::sleep(Duration::from_millis(4));
                post_key_with_source(source_ptr, K_VK_RETURN, 0, false)?;
                thread::sleep(Duration::from_millis(4));
                continue;
            }
            if ch == '\t' {
                post_key_with_source(source_ptr, K_VK_TAB, 0, true)?;
                thread::sleep(Duration::from_millis(4));
                post_key_with_source(source_ptr, K_VK_TAB, 0, false)?;
                thread::sleep(Duration::from_millis(4));
                continue;
            }
            let mut utf16 = [0u16; 2];
            let encoded = ch.encode_utf16(&mut utf16);
            unsafe {
                let down = CGEventCreateKeyboardEvent(source_ptr, 0, true);
                if down.is_null() {
                    return Err("CGEventCreateKeyboardEvent returned null".into());
                }
                CGEventSetFlags(down, 0);
                CGEventKeyboardSetUnicodeString(down, encoded.len(), encoded.as_ptr());
                CGEventPost(K_CG_HID_EVENT_TAP, down);
                CFRelease(down);

                let up = CGEventCreateKeyboardEvent(source_ptr, 0, false);
                if !up.is_null() {
                    CGEventSetFlags(up, 0);
                    CGEventKeyboardSetUnicodeString(up, encoded.len(), encoded.as_ptr());
                    CGEventPost(K_CG_HID_EVENT_TAP, up);
                    CFRelease(up);
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    })();

    if !source.is_null() {
        unsafe { CFRelease(source) };
    }
    res
}
