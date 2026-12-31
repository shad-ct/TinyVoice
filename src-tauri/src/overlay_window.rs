//! Cross-platform floating dictation overlay window controller.
//!
//! On Linux Wayland compositors that implement `zwlr_layer_shell_v1` (KDE Plasma
//! KWin, Sway, Hyprland, etc.), this module dynamically loads
//! `libgtk-layer-shell.so.0` at runtime with `dlopen`/`dlsym` — so there is zero
//! build-time link dependency on `libgtk-layer-shell-dev` — and promotes the
//! `status_pill` window to an overlay-layer surface that:
//! - always floats above normal windows (`GTK_LAYER_SHELL_LAYER_OVERLAY`),
//! - never steals keyboard focus (`GTK_LAYER_SHELL_KEYBOARD_MODE_NONE`),
//! - does not shift panels or tiled windows (`exclusive_zone = -1`),
//! - restricts pointer hit-testing via `gdk_window_input_shape_combine_region`
//!   so transparent shadow margins never interfere with the app underneath.
//!
//! On X11, GNOME Wayland (without layer-shell), Windows, and macOS it falls
//! back cleanly to Tauri's standard window APIs (`always_on_top`,
//! `skip_taskbar`, `set_focusable(false)`, `LogicalPosition`/`LogicalSize`).

use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, WebviewWindow};

const DEFAULT_TOP_MARGIN: i32 = 12;
const DEFAULT_BOTTOM_MARGIN: i32 = 80;
const FALLBACK_MONITOR_WIDTH: i32 = 1920;
const FALLBACK_MONITOR_HEIGHT: i32 = 1080;
const MAX_OVERLAY_DIM: i32 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OverlayGeometry {
    /// Logical coordinates relative to the active monitor's top-left corner.
    x: i32,
    y: i32,
    /// Logical window dimensions in pixels.
    width: i32,
    height: i32,
    /// True when anchored to the bottom edge (default non-top-edge styles) so
    /// vertical growth expands upward instead of clipping off the bottom.
    anchor_bottom: bool,
    /// True once initialized with an explicit or default position.
    positioned: bool,
    /// Pending input region: `None` = whole window interactive;
    /// `Some((0, 0, 0, 0))` = empty / fully click-through;
    /// `Some((x, y, w, h))` = only that logical rect receives pointer events.
    input_region: Option<(i32, i32, i32, i32)>,
}

impl Default for OverlayGeometry {
    fn default() -> Self {
        Self {
            x: 0,
            y: 0,
            width: 248,
            height: 68,
            anchor_bottom: true,
            positioned: false,
            input_region: None,
        }
    }
}

static OVERLAY_STATE: OnceLock<Mutex<OverlayGeometry>> = OnceLock::new();

fn overlay_state() -> &'static Mutex<OverlayGeometry> {
    OVERLAY_STATE.get_or_init(|| Mutex::new(OverlayGeometry::default()))
}

fn normalize_size(width: f64, height: f64) -> (i32, i32) {
    let w = if width.is_finite() && width > 0.0 {
        (width.ceil() as i32).clamp(1, MAX_OVERLAY_DIM)
    } else {
        1
    };
    let h = if height.is_finite() && height > 0.0 {
        (height.ceil() as i32).clamp(1, MAX_OVERLAY_DIM)
    } else {
        1
    };
    (w, h)
}

fn clamp_position(x: i32, y: i32, width: i32, height: i32, mon_w: i32, mon_h: i32) -> (i32, i32) {
    let max_x = (mon_w - width.max(1)).max(0);
    let max_y = (mon_h - height.max(1)).max(0);
    (x.clamp(0, max_x), y.clamp(0, max_y))
}

fn default_position(
    style_top_edge: bool,
    width: i32,
    height: i32,
    mon_w: i32,
    mon_h: i32,
) -> (i32, i32) {
    let x = ((mon_w - width.max(1)) / 2).max(0);
    let max_y = (mon_h - height.max(1)).max(0);
    let y = if style_top_edge {
        DEFAULT_TOP_MARGIN.min(max_y)
    } else {
        (mon_h - height.max(1) - DEFAULT_BOTTOM_MARGIN).max(0)
    };
    clamp_position(x, y, width, height, mon_w, mon_h)
}

/// Normalizes an input region rectangle. Returns `None` when the rectangle has
/// non-positive width or height (meaning an empty, fully click-through region).
fn normalize_input_rect(rect: (i32, i32, i32, i32)) -> Option<(i32, i32, i32, i32)> {
    let (x, y, w, h) = rect;
    if w <= 0 || h <= 0 {
        None
    } else {
        Some((x, y, w, h))
    }
}

/// Returns the overlay's current tracked logical `(x, y)` coordinates relative
/// to the active monitor origin.
pub fn current_position() -> (i32, i32) {
    overlay_state()
        .lock()
        .map(|g| (g.x, g.y))
        .unwrap_or((0, 0))
}

/// Returns `true` if the `status_pill` window was successfully initialized as a
/// Wayland `zwlr_layer_shell_v1` overlay surface.
pub fn is_layer_shell_active() -> bool {
    #[cfg(target_os = "linux")]
    {
        linux::is_active()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Initializes `status_pill` for overlay display.
///
/// On Linux Wayland with `libgtk-layer-shell.so.0` and compositor support, this
/// **must** be called before the window is first realized/shown (e.g. in
/// Tauri's `.setup()` hook while `"visible": false`).
pub fn init_overlay(win: &WebviewWindow) {
    #[cfg(target_os = "linux")]
    {
        linux::init(win);
    }
    #[cfg(target_os = "macos")]
    {
        apply_fallback_hints(win);
        macos::configure_window(win);
    }
    #[cfg(all(not(target_os = "linux"), not(target_os = "macos")))]
    {
        apply_fallback_hints(win);
    }
}

/// Sizes, positions, and displays the overlay without stealing focus.
///
/// `saved_pos` is interpreted as logical `(x, y)` coordinates relative to the
/// active monitor origin. When `None`, `TopEdgeRibbon` (`style_top_edge = true`)
/// anchors top-center (`margin_top = 12`) and all other styles anchor
/// bottom-center (`margin_bottom = 80`) so upward height growth stays visible.
pub fn show_overlay(
    app: &AppHandle,
    win: &WebviewWindow,
    style_top_edge: bool,
    width: f64,
    height: f64,
    saved_pos: Option<(i32, i32)>,
) {
    let (w, h) = normalize_size(width, height);
    #[cfg(target_os = "linux")]
    {
        linux::show(app, win, style_top_edge, w, h, saved_pos);
    }
    #[cfg(not(target_os = "linux"))]
    {
        fallback_show(app, win, style_top_edge, w, h, saved_pos);
    }
}

/// Resizes the overlay window cleanly for both growing and shrinking (e.g.
/// expanding live-text cards). When bottom-anchored, the bottom edge stays
/// fixed and the card expands upward; when explicitly positioned, coordinates
/// are re-clamped to keep the full window inside monitor bounds.
pub fn resize_overlay(win: &WebviewWindow, width: f64, height: f64) {
    let (w, h) = normalize_size(width, height);
    #[cfg(target_os = "linux")]
    {
        linux::resize(win, w, h);
    }
    #[cfg(not(target_os = "linux"))]
    {
        fallback_resize(win, w, h);
    }
}

/// Moves the overlay to logical `(x, y)` coordinates relative to the active
/// monitor origin, clamped to monitor bounds. Switches to top-left anchoring
/// so dragging across Wayland layer-shell works smoothly without `startDragging`.
pub fn move_overlay(
    app: &AppHandle,
    win: &WebviewWindow,
    x: i32,
    y: i32,
    width: f64,
    height: f64,
) {
    let (w, h) = normalize_size(width, height);
    #[cfg(target_os = "linux")]
    {
        linux::move_to(app, win, x, y, w, h);
    }
    #[cfg(not(target_os = "linux"))]
    {
        fallback_move_to(app, win, x, y, w, h);
    }
}

/// Moves the overlay by a relative logical `(dx, dy)` delta from its current
/// tracked position, clamped to monitor bounds, and returns the new `(x, y)`.
///
/// Ideal for Wayland pointer-drag loops where `window.screenX`/`screenY` do not
/// reflect compositor surface coordinates.
pub fn move_overlay_by(
    app: &AppHandle,
    win: &WebviewWindow,
    dx: i32,
    dy: i32,
    width: f64,
    height: f64,
) -> (i32, i32) {
    let (w, h) = normalize_size(width, height);
    let (cur_x, cur_y) = current_position();
    let (mon_x, mon_y, mon_w, mon_h) = fallback_monitor_rect(app, win);
    let _ = (mon_x, mon_y);
    let (nx, ny) = clamp_position(
        cur_x.saturating_add(dx),
        cur_y.saturating_add(dy),
        w,
        h,
        mon_w,
        mon_h,
    );
    move_overlay(app, win, nx, ny, f64::from(w), f64::from(h));
    (nx, ny)
}

/// Restricts the overlay's pointer input hit-test region (logical surface
/// coordinates):
/// - `None`: entire window is interactive (use during preview / dragging).
/// - `Some((_, _, w, h))` with `w <= 0 || h <= 0`: empty region — 100%
///   click-through so hovering or clicking passes straight to the app below.
/// - `Some((x, y, w, h))`: only that logical rectangle accepts pointer events;
///   transparent shadow/padding margins are click-through.
pub fn set_input_region(win: &WebviewWindow, rect: Option<(i32, i32, i32, i32)>) {
    if let Ok(mut g) = overlay_state().lock() {
        g.input_region = rect;
    }
    #[cfg(target_os = "linux")]
    {
        linux::apply_input_region_async(win, rect);
    }
    #[cfg(target_os = "macos")]
    {
        let ignore = matches!(rect, Some((_, _, w, h)) if w <= 0 || h <= 0);
        let _ = win.set_ignore_cursor_events(ignore);
    }
    #[cfg(all(not(target_os = "linux"), not(target_os = "macos")))]
    {
        let _ = win;
    }
}

/// Hides the overlay window.
pub fn hide_overlay(win: &WebviewWindow) {
    #[cfg(target_os = "linux")]
    {
        linux::hide(win);
    }
    #[cfg(target_os = "macos")]
    {
        macos::order_out(win);
    }
    #[cfg(all(not(target_os = "linux"), not(target_os = "macos")))]
    {
        let _ = win.hide();
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_char, c_void};
    use tauri::WebviewWindow;

    // NSStatusWindowLevel (25) floats above normal app windows across all Spaces.
    const NS_STATUS_WINDOW_LEVEL: isize = 25;
    // NSWindowCollectionBehaviorCanJoinAllSpaces | Stationary | FullScreenAuxiliary
    const NS_COLLECTION_BEHAVIOR: usize = (1 << 0) | (1 << 4) | (1 << 8);

    #[link(name = "objc")]
    unsafe extern "C" {
        fn sel_registerName(name: *const c_char) -> *const c_void;
        fn objc_msgSend();
    }

    pub(super) fn configure_window(win: &WebviewWindow) {
        let win_clone = win.clone();
        let _ = win.run_on_main_thread(move || {
            let Ok(ns_win) = win_clone.ns_window() else {
                return;
            };
            if ns_win.is_null() {
                return;
            }
            unsafe {
                let set_level: unsafe extern "C" fn(*mut c_void, *const c_void, isize) =
                    std::mem::transmute(objc_msgSend as *const c_void);
                set_level(
                    ns_win,
                    sel_registerName(c"setLevel:".as_ptr()),
                    NS_STATUS_WINDOW_LEVEL,
                );

                let set_behavior: unsafe extern "C" fn(*mut c_void, *const c_void, usize) =
                    std::mem::transmute(objc_msgSend as *const c_void);
                set_behavior(
                    ns_win,
                    sel_registerName(c"setCollectionBehavior:".as_ptr()),
                    NS_COLLECTION_BEHAVIOR,
                );

                let set_hides: unsafe extern "C" fn(*mut c_void, *const c_void, i8) =
                    std::mem::transmute(objc_msgSend as *const c_void);
                set_hides(
                    ns_win,
                    sel_registerName(c"setHidesOnDeactivate:".as_ptr()),
                    0,
                );
            }
        });
    }

    /// Shows the floating pill WITHOUT activating TinyVoice or stealing keyboard focus
    /// from the user's active input field in another app.
    pub(super) fn order_front_non_activating(win: &WebviewWindow) {
        let win_clone = win.clone();
        let _ = win.run_on_main_thread(move || {
            let Ok(ns_win) = win_clone.ns_window() else {
                let _ = win_clone.show();
                return;
            };
            if ns_win.is_null() {
                let _ = win_clone.show();
                return;
            }
            unsafe {
                let set_level: unsafe extern "C" fn(*mut c_void, *const c_void, isize) =
                    std::mem::transmute(objc_msgSend as *const c_void);
                set_level(
                    ns_win,
                    sel_registerName(c"setLevel:".as_ptr()),
                    NS_STATUS_WINDOW_LEVEL,
                );

                let set_behavior: unsafe extern "C" fn(*mut c_void, *const c_void, usize) =
                    std::mem::transmute(objc_msgSend as *const c_void);
                set_behavior(
                    ns_win,
                    sel_registerName(c"setCollectionBehavior:".as_ptr()),
                    NS_COLLECTION_BEHAVIOR,
                );

                let order_front: unsafe extern "C" fn(*mut c_void, *const c_void) =
                    std::mem::transmute(objc_msgSend as *const c_void);
                order_front(ns_win, sel_registerName(c"orderFrontRegardless".as_ptr()));
            }
        });
    }

    pub(super) fn order_out(win: &WebviewWindow) {
        let win_clone = win.clone();
        let _ = win.run_on_main_thread(move || {
            let Ok(ns_win) = win_clone.ns_window() else {
                let _ = win_clone.hide();
                return;
            };
            if ns_win.is_null() {
                let _ = win_clone.hide();
                return;
            }
            unsafe {
                let order_out: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void) =
                    std::mem::transmute(objc_msgSend as *const c_void);
                order_out(
                    ns_win,
                    sel_registerName(c"orderOut:".as_ptr()),
                    std::ptr::null(),
                );
            }
        });
    }
}

fn apply_fallback_hints(win: &WebviewWindow) {
    let _ = win.set_always_on_top(true);
    let _ = win.set_skip_taskbar(true);
    let _ = win.set_focusable(false);
}

fn fallback_monitor_rect(app: &AppHandle, win: &WebviewWindow) -> (i32, i32, i32, i32) {
    let mon = win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| app.primary_monitor().ok().flatten());
    if let Some(m) = mon {
        let scale = m.scale_factor().max(0.5);
        let pos = m.position();
        let size = m.size();
        (
            (f64::from(pos.x) / scale).round() as i32,
            (f64::from(pos.y) / scale).round() as i32,
            (f64::from(size.width) / scale).round() as i32,
            (f64::from(size.height) / scale).round() as i32,
        )
    } else {
        (0, 0, FALLBACK_MONITOR_WIDTH, FALLBACK_MONITOR_HEIGHT)
    }
}

#[cfg(not(target_os = "linux"))]
fn fallback_show(
    app: &AppHandle,
    win: &WebviewWindow,
    style_top_edge: bool,
    w: i32,
    h: i32,
    saved_pos: Option<(i32, i32)>,
) {
    apply_fallback_hints(win);
    let (mon_x, mon_y, mon_w, mon_h) = fallback_monitor_rect(app, win);
    let (x, y, anchor_bottom) = match saved_pos {
        Some((sx, sy)) => {
            let (cx, cy) = clamp_position(sx, sy, w, h, mon_w, mon_h);
            (cx, cy, false)
        }
        None => {
            let (dx, dy) = default_position(style_top_edge, w, h, mon_w, mon_h);
            (dx, dy, !style_top_edge)
        }
    };
    if let Ok(mut g) = overlay_state().lock() {
        g.x = x;
        g.y = y;
        g.width = w;
        g.height = h;
        g.anchor_bottom = anchor_bottom;
        g.positioned = true;
    }
    let _ = win.set_size(tauri::LogicalSize::new(f64::from(w), f64::from(h)));
    let _ = win.set_position(tauri::LogicalPosition::new(
        f64::from(mon_x + x),
        f64::from(mon_y + y),
    ));
    #[cfg(target_os = "macos")]
    {
        macos::order_front_non_activating(win);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = win.show();
    }
}

#[cfg(not(target_os = "linux"))]
fn fallback_resize(win: &WebviewWindow, w: i32, h: i32) {
    let prev = overlay_state().lock().map(|g| *g).unwrap_or_default();
    let (x, y) = if prev.positioned && prev.anchor_bottom {
        (prev.x, (prev.y + prev.height - h).max(0))
    } else {
        (prev.x, prev.y)
    };
    if let Ok(mut g) = overlay_state().lock() {
        g.x = x;
        g.y = y;
        g.width = w;
        g.height = h;
    }
    let _ = win.set_size(tauri::LogicalSize::new(f64::from(w), f64::from(h)));
    if prev.positioned && prev.anchor_bottom {
        if let Ok(Some(m)) = win.current_monitor() {
            let scale = m.scale_factor().max(0.5);
            let mon_x = (f64::from(m.position().x) / scale).round() as i32;
            let mon_y = (f64::from(m.position().y) / scale).round() as i32;
            let _ = win.set_position(tauri::LogicalPosition::new(
                f64::from(mon_x + x),
                f64::from(mon_y + y),
            ));
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn fallback_move_to(app: &AppHandle, win: &WebviewWindow, x: i32, y: i32, w: i32, h: i32) {
    let (mon_x, mon_y, mon_w, mon_h) = fallback_monitor_rect(app, win);
    let (cx, cy) = clamp_position(x, y, w, h, mon_w, mon_h);
    if let Ok(mut g) = overlay_state().lock() {
        g.x = cx;
        g.y = cy;
        g.width = w;
        g.height = h;
        g.anchor_bottom = false;
        g.positioned = true;
    }
    let _ = win.set_position(tauri::LogicalPosition::new(
        f64::from(mon_x + cx),
        f64::from(mon_y + cy),
    ));
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};

    // dlfcn.h constants on glibc Linux (verified against <dlfcn.h>).
    const RTLD_LAZY: c_int = 1;
    const RTLD_DEFAULT: *mut c_void = ptr::null_mut();

    // Exact enum values verified against /usr/include/gtk-layer-shell/gtk-layer-shell.h (0.10.0).
    const GTK_LAYER_SHELL_LAYER_OVERLAY: c_int = 3;
    const GTK_LAYER_SHELL_EDGE_LEFT: c_int = 0;
    const GTK_LAYER_SHELL_EDGE_RIGHT: c_int = 1;
    const GTK_LAYER_SHELL_EDGE_TOP: c_int = 2;
    const GTK_LAYER_SHELL_EDGE_BOTTOM: c_int = 3;
    const GTK_LAYER_SHELL_KEYBOARD_MODE_NONE: c_int = 0;

    const LAYER_NAMESPACE: &CStr = c"tinyvoice-overlay";

    // Opaque C types.
    #[repr(C)]
    struct GtkWindow {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct CairoRegion {
        _private: [u8; 0],
    }

    // Matches both `cairo_rectangle_int_t` and `GdkRectangle` (verified: size 16, offsets 0/4/8/12).
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub(super) struct CairoRectangleInt {
        x: c_int,
        y: c_int,
        width: c_int,
        height: c_int,
    }

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    // Process-resident GTK / GDK / Cairo / GLib symbols resolved via RTLD_DEFAULT.
    struct GtkSyms {
        gtk_window_get_type: unsafe extern "C" fn() -> usize,
        g_type_check_instance_is_a: unsafe extern "C" fn(*mut c_void, usize) -> c_int,
        g_main_context_default: unsafe extern "C" fn() -> *mut c_void,
        g_main_context_is_owner: unsafe extern "C" fn(*mut c_void) -> c_int,
        gtk_widget_get_window: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        gtk_widget_get_realized: unsafe extern "C" fn(*mut c_void) -> c_int,
        gtk_widget_set_size_request: unsafe extern "C" fn(*mut c_void, c_int, c_int),
        gtk_widget_show_all: unsafe extern "C" fn(*mut c_void),
        gtk_widget_hide: unsafe extern "C" fn(*mut c_void),
        gtk_window_resize: unsafe extern "C" fn(*mut GtkWindow, c_int, c_int),
        gdk_window_input_shape_combine_region:
            unsafe extern "C" fn(*mut c_void, *const CairoRegion, c_int, c_int),
        gdk_display_get_default: unsafe extern "C" fn() -> *mut c_void,
        gdk_display_get_monitor_at_window:
            unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void,
        gdk_display_get_primary_monitor: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        gdk_display_get_monitor: unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void,
        gdk_monitor_get_geometry: unsafe extern "C" fn(*mut c_void, *mut CairoRectangleInt),
        cairo_region_create: unsafe extern "C" fn() -> *mut CairoRegion,
        cairo_region_create_rectangle:
            unsafe extern "C" fn(*const CairoRectangleInt) -> *mut CairoRegion,
        cairo_region_destroy: unsafe extern "C" fn(*mut CairoRegion),
    }

    // Dynamically loaded `libgtk-layer-shell.so.0` symbols.
    struct LayerShellSyms {
        // Keep handle alive for the lifetime of the process (never dlclose).
        _handle: *mut c_void,
        gtk_layer_is_supported: unsafe extern "C" fn() -> c_int,
        gtk_layer_init_for_window: unsafe extern "C" fn(*mut GtkWindow),
        gtk_layer_is_layer_window: unsafe extern "C" fn(*mut GtkWindow) -> c_int,
        gtk_layer_set_namespace: unsafe extern "C" fn(*mut GtkWindow, *const c_char),
        gtk_layer_set_layer: unsafe extern "C" fn(*mut GtkWindow, c_int),
        gtk_layer_set_anchor: unsafe extern "C" fn(*mut GtkWindow, c_int, c_int),
        gtk_layer_set_margin: unsafe extern "C" fn(*mut GtkWindow, c_int, c_int),
        gtk_layer_set_exclusive_zone: unsafe extern "C" fn(*mut GtkWindow, c_int),
        gtk_layer_set_keyboard_mode: unsafe extern "C" fn(*mut GtkWindow, c_int),
        gtk_layer_set_respect_close: Option<unsafe extern "C" fn(*mut GtkWindow, c_int)>,
    }

    // SAFETY: Function pointers loaded from process-global shared libraries
    // (`RTLD_DEFAULT` / `libgtk-layer-shell.so.0`) that are never unloaded.
    // All invocations are strictly gated to run on the GTK main thread.
    unsafe impl Send for GtkSyms {}
    unsafe impl Sync for GtkSyms {}
    unsafe impl Send for LayerShellSyms {}
    unsafe impl Sync for LayerShellSyms {}

    static GTK_SYMS: OnceLock<Option<GtkSyms>> = OnceLock::new();
    static LAYER_SYMS: OnceLock<Option<LayerShellSyms>> = OnceLock::new();
    static LAYER_ACTIVE: AtomicBool = AtomicBool::new(false);

    unsafe fn load_sym<T>(handle: *mut c_void, name: &CStr) -> Option<T> {
        let ptr = unsafe { dlsym(handle, name.as_ptr()) };
        if ptr.is_null() {
            None
        } else {
            // SAFETY: Caller supplies the exact C function pointer signature matching `name`.
            Some(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&ptr) })
        }
    }

    fn gtk_syms() -> Option<&'static GtkSyms> {
        GTK_SYMS
            .get_or_init(|| unsafe {
                Some(GtkSyms {
                    gtk_window_get_type: load_sym(RTLD_DEFAULT, c"gtk_window_get_type")?,
                    g_type_check_instance_is_a: load_sym(
                        RTLD_DEFAULT,
                        c"g_type_check_instance_is_a",
                    )?,
                    g_main_context_default: load_sym(RTLD_DEFAULT, c"g_main_context_default")?,
                    g_main_context_is_owner: load_sym(RTLD_DEFAULT, c"g_main_context_is_owner")?,
                    gtk_widget_get_window: load_sym(RTLD_DEFAULT, c"gtk_widget_get_window")?,
                    gtk_widget_get_realized: load_sym(RTLD_DEFAULT, c"gtk_widget_get_realized")?,
                    gtk_widget_set_size_request: load_sym(
                        RTLD_DEFAULT,
                        c"gtk_widget_set_size_request",
                    )?,
                    gtk_widget_show_all: load_sym(RTLD_DEFAULT, c"gtk_widget_show_all")?,
                    gtk_widget_hide: load_sym(RTLD_DEFAULT, c"gtk_widget_hide")?,
                    gtk_window_resize: load_sym(RTLD_DEFAULT, c"gtk_window_resize")?,
                    gdk_window_input_shape_combine_region: load_sym(
                        RTLD_DEFAULT,
                        c"gdk_window_input_shape_combine_region",
                    )?,
                    gdk_display_get_default: load_sym(RTLD_DEFAULT, c"gdk_display_get_default")?,
                    gdk_display_get_monitor_at_window: load_sym(
                        RTLD_DEFAULT,
                        c"gdk_display_get_monitor_at_window",
                    )?,
                    gdk_display_get_primary_monitor: load_sym(
                        RTLD_DEFAULT,
                        c"gdk_display_get_primary_monitor",
                    )?,
                    gdk_display_get_monitor: load_sym(RTLD_DEFAULT, c"gdk_display_get_monitor")?,
                    gdk_monitor_get_geometry: load_sym(RTLD_DEFAULT, c"gdk_monitor_get_geometry")?,
                    cairo_region_create: load_sym(RTLD_DEFAULT, c"cairo_region_create")?,
                    cairo_region_create_rectangle: load_sym(
                        RTLD_DEFAULT,
                        c"cairo_region_create_rectangle",
                    )?,
                    cairo_region_destroy: load_sym(RTLD_DEFAULT, c"cairo_region_destroy")?,
                })
            })
            .as_ref()
    }

    fn layer_syms() -> Option<&'static LayerShellSyms> {
        LAYER_SYMS
            .get_or_init(|| unsafe {
                let handle = dlopen(c"libgtk-layer-shell.so.0".as_ptr(), RTLD_LAZY);
                if handle.is_null() {
                    return None;
                }
                let Some(gtk_layer_is_supported) = load_sym(handle, c"gtk_layer_is_supported")
                else {
                    return None;
                };
                let Some(gtk_layer_init_for_window) =
                    load_sym(handle, c"gtk_layer_init_for_window")
                else {
                    return None;
                };
                let Some(gtk_layer_is_layer_window) =
                    load_sym(handle, c"gtk_layer_is_layer_window")
                else {
                    return None;
                };
                let Some(gtk_layer_set_namespace) = load_sym(handle, c"gtk_layer_set_namespace")
                else {
                    return None;
                };
                let Some(gtk_layer_set_layer) = load_sym(handle, c"gtk_layer_set_layer") else {
                    return None;
                };
                let Some(gtk_layer_set_anchor) = load_sym(handle, c"gtk_layer_set_anchor") else {
                    return None;
                };
                let Some(gtk_layer_set_margin) = load_sym(handle, c"gtk_layer_set_margin") else {
                    return None;
                };
                let Some(gtk_layer_set_exclusive_zone) =
                    load_sym(handle, c"gtk_layer_set_exclusive_zone")
                else {
                    return None;
                };
                let Some(gtk_layer_set_keyboard_mode) =
                    load_sym(handle, c"gtk_layer_set_keyboard_mode")
                else {
                    return None;
                };
                let gtk_layer_set_respect_close = load_sym(handle, c"gtk_layer_set_respect_close");

                Some(LayerShellSyms {
                    _handle: handle,
                    gtk_layer_is_supported,
                    gtk_layer_init_for_window,
                    gtk_layer_is_layer_window,
                    gtk_layer_set_namespace,
                    gtk_layer_set_layer,
                    gtk_layer_set_anchor,
                    gtk_layer_set_margin,
                    gtk_layer_set_exclusive_zone,
                    gtk_layer_set_keyboard_mode,
                    gtk_layer_set_respect_close,
                })
            })
            .as_ref()
    }

    pub(super) fn is_active() -> bool {
        LAYER_ACTIVE.load(Ordering::Acquire)
    }

    fn is_main_thread(gtk: &GtkSyms) -> bool {
        unsafe {
            let ctx = (gtk.g_main_context_default)();
            !ctx.is_null() && (gtk.g_main_context_is_owner)(ctx) != 0
        }
    }

    /// Runs `f` inline when already on the GTK main thread, or dispatches it
    /// to the main thread via Tauri otherwise.
    fn on_main_thread<F: FnOnce() + Send + 'static>(win: &WebviewWindow, f: F) {
        if let Some(gtk) = gtk_syms() {
            if is_main_thread(gtk) {
                f();
                return;
            }
        }
        let _ = win.run_on_main_thread(f);
    }

    /// Extracts the raw `*mut GtkWindow` pointer from `win.gtk_window()`,
    /// verifying both compile-time pointer size and runtime GType identity.
    fn with_gtk_window<R>(
        win: &WebviewWindow,
        gtk: &GtkSyms,
        f: impl FnOnce(*mut GtkWindow) -> R,
    ) -> Option<R> {
        let app_win = win.gtk_window().ok()?;
        // `gtk::ApplicationWindow` is `#[repr(transparent)]` over
        // `glib::object::TypedObjectRef` -> `ObjectRef` -> `NonNull<GObject>`.
        if std::mem::size_of_val(&app_win) != std::mem::size_of::<*mut GtkWindow>() {
            return None;
        }
        let ptr = unsafe {
            let raw_ptr: *mut GtkWindow =
                std::ptr::read(&app_win as *const _ as *const *mut GtkWindow);
            if raw_ptr.is_null() {
                return None;
            }
            let win_gtype = (gtk.gtk_window_get_type)();
            if (gtk.g_type_check_instance_is_a)(raw_ptr.cast::<c_void>(), win_gtype) == 0 {
                return None;
            }
            raw_ptr
        };
        let result = f(ptr);
        // Keep `app_win` alive for the full duration of `f`.
        drop(app_win);
        Some(result)
    }

    fn monitor_size_logical(
        gtk: &GtkSyms,
        gtk_win: *mut GtkWindow,
        app: Option<&AppHandle>,
        win: &WebviewWindow,
    ) -> (i32, i32) {
        unsafe {
            let display = (gtk.gdk_display_get_default)();
            if !display.is_null() {
                let gdk_win = (gtk.gtk_widget_get_window)(gtk_win.cast::<c_void>());
                let mut mon = if !gdk_win.is_null() {
                    (gtk.gdk_display_get_monitor_at_window)(display, gdk_win)
                } else {
                    ptr::null_mut()
                };
                if mon.is_null() {
                    mon = (gtk.gdk_display_get_primary_monitor)(display);
                }
                if mon.is_null() {
                    mon = (gtk.gdk_display_get_monitor)(display, 0);
                }
                if !mon.is_null() {
                    let mut geom = CairoRectangleInt::default();
                    (gtk.gdk_monitor_get_geometry)(mon, &mut geom);
                    if geom.width > 0 && geom.height > 0 {
                        return (geom.width, geom.height);
                    }
                }
            }
        }
        if let Some(app_handle) = app {
            let (_, _, w, h) = fallback_monitor_rect(app_handle, win);
            return (w.max(1), h.max(1));
        }
        if let Ok(Some(m)) = win.current_monitor() {
            let scale = m.scale_factor().max(0.5);
            let w = (f64::from(m.size().width) / scale).round() as i32;
            let h = (f64::from(m.size().height) / scale).round() as i32;
            if w > 0 && h > 0 {
                return (w, h);
            }
        }
        (FALLBACK_MONITOR_WIDTH, FALLBACK_MONITOR_HEIGHT)
    }

    fn apply_layer_size(gtk: &GtkSyms, gtk_win: *mut GtkWindow, w: i32, h: i32) {
        // Per gtk-layer-shell.h docs: set_size_request + resize(1, 1) forces
        // both growing and shrinking on Wayland compositors (including KWin).
        unsafe {
            (gtk.gtk_widget_set_size_request)(gtk_win.cast::<c_void>(), w.max(1), h.max(1));
            (gtk.gtk_window_resize)(gtk_win, 1, 1);
        }
    }

    fn apply_layer_anchors_and_margins(
        layer: &LayerShellSyms,
        gtk_win: *mut GtkWindow,
        anchor_bottom: bool,
        x: i32,
        y: i32,
        h: i32,
        mon_h: i32,
    ) {
        unsafe {
            if anchor_bottom {
                let margin_bottom = (mon_h - h - y).max(0);
                (layer.gtk_layer_set_anchor)(gtk_win, GTK_LAYER_SHELL_EDGE_LEFT, 1);
                (layer.gtk_layer_set_anchor)(gtk_win, GTK_LAYER_SHELL_EDGE_RIGHT, 0);
                (layer.gtk_layer_set_anchor)(gtk_win, GTK_LAYER_SHELL_EDGE_TOP, 0);
                (layer.gtk_layer_set_anchor)(gtk_win, GTK_LAYER_SHELL_EDGE_BOTTOM, 1);
                (layer.gtk_layer_set_margin)(gtk_win, GTK_LAYER_SHELL_EDGE_LEFT, x.max(0));
                (layer.gtk_layer_set_margin)(gtk_win, GTK_LAYER_SHELL_EDGE_RIGHT, 0);
                (layer.gtk_layer_set_margin)(gtk_win, GTK_LAYER_SHELL_EDGE_TOP, 0);
                (layer.gtk_layer_set_margin)(gtk_win, GTK_LAYER_SHELL_EDGE_BOTTOM, margin_bottom);
            } else {
                (layer.gtk_layer_set_anchor)(gtk_win, GTK_LAYER_SHELL_EDGE_LEFT, 1);
                (layer.gtk_layer_set_anchor)(gtk_win, GTK_LAYER_SHELL_EDGE_RIGHT, 0);
                (layer.gtk_layer_set_anchor)(gtk_win, GTK_LAYER_SHELL_EDGE_TOP, 1);
                (layer.gtk_layer_set_anchor)(gtk_win, GTK_LAYER_SHELL_EDGE_BOTTOM, 0);
                (layer.gtk_layer_set_margin)(gtk_win, GTK_LAYER_SHELL_EDGE_LEFT, x.max(0));
                (layer.gtk_layer_set_margin)(gtk_win, GTK_LAYER_SHELL_EDGE_RIGHT, 0);
                (layer.gtk_layer_set_margin)(gtk_win, GTK_LAYER_SHELL_EDGE_TOP, y.max(0));
                (layer.gtk_layer_set_margin)(gtk_win, GTK_LAYER_SHELL_EDGE_BOTTOM, 0);
            }
        }
    }

    fn apply_input_region_now(
        gtk: &GtkSyms,
        gtk_win: *mut GtkWindow,
        rect: Option<(i32, i32, i32, i32)>,
    ) {
        unsafe {
            let gdk_win = (gtk.gtk_widget_get_window)(gtk_win.cast::<c_void>());
            if gdk_win.is_null() {
                return;
            }
            match rect {
                None => {
                    // NULL resets the input shape so the entire window is interactive.
                    (gtk.gdk_window_input_shape_combine_region)(gdk_win, ptr::null(), 0, 0);
                }
                Some(r) => match normalize_input_rect(r) {
                    None => {
                        let empty = (gtk.cairo_region_create)();
                        if !empty.is_null() {
                            (gtk.gdk_window_input_shape_combine_region)(gdk_win, empty, 0, 0);
                            (gtk.cairo_region_destroy)(empty);
                        }
                    }
                    Some((x, y, w, h)) => {
                        let cr = CairoRectangleInt {
                            x,
                            y,
                            width: w,
                            height: h,
                        };
                        let region = (gtk.cairo_region_create_rectangle)(&cr);
                        if !region.is_null() {
                            (gtk.gdk_window_input_shape_combine_region)(gdk_win, region, 0, 0);
                            (gtk.cairo_region_destroy)(region);
                        }
                    }
                },
            }
        }
    }

    pub(super) fn init(win: &WebviewWindow) {
        apply_fallback_hints(win);
        let win_clone = win.clone();
        on_main_thread(win, move || {
            let Some(gtk) = gtk_syms() else {
                return;
            };
            let Some(layer) = layer_syms() else {
                eprintln!(
                    "[overlay_window] libgtk-layer-shell.so.0 not available; using standard window fallback"
                );
                return;
            };
            let supported = unsafe { (layer.gtk_layer_is_supported)() != 0 };
            if !supported {
                eprintln!(
                    "[overlay_window] zwlr_layer_shell_v1 not supported on this display; using fallback"
                );
                return;
            }
            let activated = with_gtk_window(&win_clone, gtk, |gtk_win| unsafe {
                if (layer.gtk_layer_is_layer_window)(gtk_win) == 0 {
                    if (gtk.gtk_widget_get_realized)(gtk_win.cast::<c_void>()) != 0 {
                        eprintln!(
                            "[overlay_window] status_pill already realized before layer-shell init; using fallback"
                        );
                        return false;
                    }
                    (layer.gtk_layer_init_for_window)(gtk_win);
                }
                (layer.gtk_layer_set_namespace)(gtk_win, LAYER_NAMESPACE.as_ptr());
                (layer.gtk_layer_set_layer)(gtk_win, GTK_LAYER_SHELL_LAYER_OVERLAY);
                (layer.gtk_layer_set_keyboard_mode)(gtk_win, GTK_LAYER_SHELL_KEYBOARD_MODE_NONE);
                (layer.gtk_layer_set_exclusive_zone)(gtk_win, -1);
                if let Some(set_respect_close) = layer.gtk_layer_set_respect_close {
                    set_respect_close(gtk_win, 0);
                }
                true
            })
            .unwrap_or(false);

            LAYER_ACTIVE.store(activated, Ordering::Release);
            if activated {
                eprintln!("[overlay_window] initialized gtk-layer-shell overlay surface");
            }
        });
    }

    pub(super) fn show(
        app: &AppHandle,
        win: &WebviewWindow,
        style_top_edge: bool,
        w: i32,
        h: i32,
        saved_pos: Option<(i32, i32)>,
    ) {
        let app_clone = app.clone();
        let win_clone = win.clone();
        on_main_thread(win, move || {
            let Some(gtk) = gtk_syms() else {
                let _ = win_clone.set_size(tauri::LogicalSize::new(f64::from(w), f64::from(h)));
                let _ = win_clone.show();
                return;
            };
            if is_active() {
                if let Some(layer) = layer_syms() {
                    let pending_input = overlay_state().lock().ok().and_then(|g| g.input_region);
                    let done = with_gtk_window(&win_clone, gtk, |gtk_win| {
                        let (mon_w, mon_h) =
                            monitor_size_logical(gtk, gtk_win, Some(&app_clone), &win_clone);
                        let (x, y, anchor_bottom) = match saved_pos {
                            Some((sx, sy)) => {
                                let (cx, cy) = clamp_position(sx, sy, w, h, mon_w, mon_h);
                                (cx, cy, false)
                            }
                            None => {
                                let (dx, dy) =
                                    default_position(style_top_edge, w, h, mon_w, mon_h);
                                (dx, dy, !style_top_edge)
                            }
                        };
                        if let Ok(mut g) = overlay_state().lock() {
                            g.x = x;
                            g.y = y;
                            g.width = w;
                            g.height = h;
                            g.anchor_bottom = anchor_bottom;
                            g.positioned = true;
                        }
                        apply_layer_size(gtk, gtk_win, w, h);
                        apply_layer_anchors_and_margins(
                            layer,
                            gtk_win,
                            anchor_bottom,
                            x,
                            y,
                            h,
                            mon_h,
                        );
                        unsafe {
                            (gtk.gtk_widget_show_all)(gtk_win.cast::<c_void>());
                        }
                        // Re-apply input region now that the GdkWindow is guaranteed realized.
                        apply_input_region_now(gtk, gtk_win, pending_input);
                    });
                    if done.is_some() {
                        return;
                    }
                }
            }

            // Fallback path (X11 / compositors without zwlr_layer_shell_v1).
            apply_fallback_hints(&win_clone);
            let (mon_x, mon_y, mon_w, mon_h) = fallback_monitor_rect(&app_clone, &win_clone);
            let (x, y, anchor_bottom) = match saved_pos {
                Some((sx, sy)) => {
                    let (cx, cy) = clamp_position(sx, sy, w, h, mon_w, mon_h);
                    (cx, cy, false)
                }
                None => {
                    let (dx, dy) = default_position(style_top_edge, w, h, mon_w, mon_h);
                    (dx, dy, !style_top_edge)
                }
            };
            let pending_input = overlay_state().lock().ok().map(|mut g| {
                g.x = x;
                g.y = y;
                g.width = w;
                g.height = h;
                g.anchor_bottom = anchor_bottom;
                g.positioned = true;
                g.input_region
            });
            let _ = win_clone.set_size(tauri::LogicalSize::new(f64::from(w), f64::from(h)));
            let _ = win_clone.set_position(tauri::LogicalPosition::new(
                f64::from(mon_x + x),
                f64::from(mon_y + y),
            ));
            let _ = with_gtk_window(&win_clone, gtk, |gtk_win| unsafe {
                (gtk.gtk_widget_show_all)(gtk_win.cast::<c_void>());
                apply_input_region_now(gtk, gtk_win, pending_input.flatten());
            });
        });
    }

    pub(super) fn resize(win: &WebviewWindow, w: i32, h: i32) {
        let win_clone = win.clone();
        on_main_thread(win, move || {
            let Some(gtk) = gtk_syms() else {
                let _ = win_clone.set_size(tauri::LogicalSize::new(f64::from(w), f64::from(h)));
                return;
            };
            if is_active() {
                if let Some(layer) = layer_syms() {
                    let done = with_gtk_window(&win_clone, gtk, |gtk_win| {
                        let (mon_w, mon_h) = monitor_size_logical(gtk, gtk_win, None, &win_clone);
                        let prev = overlay_state().lock().map(|g| *g).unwrap_or_default();
                        let (x, y) = if prev.positioned && prev.anchor_bottom {
                            let bottom_margin = (mon_h - prev.height - prev.y).max(0);
                            let ny = (mon_h - h - bottom_margin).max(0);
                            clamp_position(prev.x, ny, w, h, mon_w, mon_h)
                        } else if prev.positioned {
                            clamp_position(prev.x, prev.y, w, h, mon_w, mon_h)
                        } else {
                            (prev.x, prev.y)
                        };
                        if let Ok(mut g) = overlay_state().lock() {
                            g.x = x;
                            g.y = y;
                            g.width = w;
                            g.height = h;
                        }
                        apply_layer_size(gtk, gtk_win, w, h);
                        if prev.positioned {
                            apply_layer_anchors_and_margins(
                                layer,
                                gtk_win,
                                prev.anchor_bottom,
                                x,
                                y,
                                h,
                                mon_h,
                            );
                        }
                    });
                    if done.is_some() {
                        return;
                    }
                }
            }

            let prev = overlay_state().lock().map(|g| *g).unwrap_or_default();
            let (x, y) = if prev.positioned && prev.anchor_bottom {
                (prev.x, (prev.y + prev.height - h).max(0))
            } else {
                (prev.x, prev.y)
            };
            if let Ok(mut g) = overlay_state().lock() {
                g.x = x;
                g.y = y;
                g.width = w;
                g.height = h;
            }
            let _ = win_clone.set_size(tauri::LogicalSize::new(f64::from(w), f64::from(h)));
            if prev.positioned && prev.anchor_bottom {
                if let Ok(Some(m)) = win_clone.current_monitor() {
                    let scale = m.scale_factor().max(0.5);
                    let mon_x = (f64::from(m.position().x) / scale).round() as i32;
                    let mon_y = (f64::from(m.position().y) / scale).round() as i32;
                    let _ = win_clone.set_position(tauri::LogicalPosition::new(
                        f64::from(mon_x + x),
                        f64::from(mon_y + y),
                    ));
                }
            }
        });
    }

    pub(super) fn move_to(
        app: &AppHandle,
        win: &WebviewWindow,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    ) {
        let app_clone = app.clone();
        let win_clone = win.clone();
        on_main_thread(win, move || {
            let Some(gtk) = gtk_syms() else {
                return;
            };
            if is_active() {
                if let Some(layer) = layer_syms() {
                    let done = with_gtk_window(&win_clone, gtk, |gtk_win| {
                        let (mon_w, mon_h) =
                            monitor_size_logical(gtk, gtk_win, Some(&app_clone), &win_clone);
                        let (cx, cy) = clamp_position(x, y, w, h, mon_w, mon_h);
                        if let Ok(mut g) = overlay_state().lock() {
                            g.x = cx;
                            g.y = cy;
                            g.width = w;
                            g.height = h;
                            g.anchor_bottom = false;
                            g.positioned = true;
                        }
                        apply_layer_anchors_and_margins(layer, gtk_win, false, cx, cy, h, mon_h);
                    });
                    if done.is_some() {
                        return;
                    }
                }
            }

            let (mon_x, mon_y, mon_w, mon_h) = fallback_monitor_rect(&app_clone, &win_clone);
            let (cx, cy) = clamp_position(x, y, w, h, mon_w, mon_h);
            if let Ok(mut g) = overlay_state().lock() {
                g.x = cx;
                g.y = cy;
                g.width = w;
                g.height = h;
                g.anchor_bottom = false;
                g.positioned = true;
            }
            let _ = win_clone.set_position(tauri::LogicalPosition::new(
                f64::from(mon_x + cx),
                f64::from(mon_y + cy),
            ));
        });
    }

    pub(super) fn apply_input_region_async(
        win: &WebviewWindow,
        rect: Option<(i32, i32, i32, i32)>,
    ) {
        let win_clone = win.clone();
        on_main_thread(win, move || {
            let Some(gtk) = gtk_syms() else {
                return;
            };
            let _ = with_gtk_window(&win_clone, gtk, |gtk_win| {
                apply_input_region_now(gtk, gtk_win, rect);
            });
        });
    }

    pub(super) fn hide(win: &WebviewWindow) {
        let win_clone = win.clone();
        on_main_thread(win, move || {
            if let Some(gtk) = gtk_syms() {
                let done = with_gtk_window(&win_clone, gtk, |gtk_win| unsafe {
                    (gtk.gtk_widget_hide)(gtk_win.cast::<c_void>());
                });
                if done.is_some() {
                    return;
                }
            }
            let _ = win_clone.hide();
        });
    }

    #[cfg(test)]
    pub(super) fn abi_constants() -> (i32, i32, i32, i32, i32, i32, usize) {
        (
            RTLD_LAZY,
            GTK_LAYER_SHELL_LAYER_OVERLAY,
            GTK_LAYER_SHELL_EDGE_LEFT,
            GTK_LAYER_SHELL_EDGE_RIGHT,
            GTK_LAYER_SHELL_EDGE_TOP,
            GTK_LAYER_SHELL_EDGE_BOTTOM,
            std::mem::size_of::<CairoRectangleInt>(),
        )
    }

    #[cfg(test)]
    pub(super) fn keyboard_mode_none() -> i32 {
        GTK_LAYER_SHELL_KEYBOARD_MODE_NONE
    }

    #[cfg(test)]
    pub(super) fn rtld_default_is_null() -> bool {
        RTLD_DEFAULT.is_null()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_size_handles_edges_and_rounding() {
        assert_eq!(normalize_size(248.2, 68.0), (249, 68));
        assert_eq!(normalize_size(0.0, -10.0), (1, 1));
        assert_eq!(normalize_size(f64::NAN, f64::INFINITY), (1, 1));
        assert_eq!(normalize_size(9999.0, 5000.0), (4096, 4096));
    }

    #[test]
    fn clamp_position_keeps_overlay_inside_monitor() {
        assert_eq!(clamp_position(-50, -20, 200, 60, 1920, 1080), (0, 0));
        assert_eq!(clamp_position(2500, 1500, 200, 60, 1920, 1080), (1720, 1020));
        assert_eq!(clamp_position(300, 400, 200, 60, 1920, 1080), (300, 400));
        // Oversized window clamps cleanly to origin without negative values.
        assert_eq!(clamp_position(100, 100, 2400, 1200, 1920, 1080), (0, 0));
    }

    #[test]
    fn default_position_top_and_bottom_centered() {
        // Bottom-center default: (1920 - 250)/2 = 835, 1080 - 70 - 80 = 930.
        assert_eq!(default_position(false, 250, 70, 1920, 1080), (835, 930));
        // Top-edge ribbon default: (1920 - 410)/2 = 755, y = 12.
        assert_eq!(default_position(true, 410, 56, 1920, 1080), (755, 12));
        // Tiny monitor does not go negative.
        assert_eq!(default_position(false, 300, 100, 200, 120), (0, 0));
    }

    #[test]
    fn normalize_input_rect_maps_empty_to_none() {
        assert_eq!(normalize_input_rect((0, 0, 0, 0)), None);
        assert_eq!(normalize_input_rect((10, 10, -5, 40)), None);
        assert_eq!(normalize_input_rect((10, 10, 100, 0)), None);
        assert_eq!(
            normalize_input_rect((12, 8, 220, 44)),
            Some((12, 8, 220, 44))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn layer_shell_and_cairo_abi_match_system_headers() {
        // Values verified via C probe against /usr/include/gtk-layer-shell/gtk-layer-shell.h (0.10.0),
        // <dlfcn.h>, and <cairo/cairo.h>.
        assert_eq!(linux::abi_constants(), (1, 3, 0, 1, 2, 3, 16));
        assert_eq!(linux::keyboard_mode_none(), 0);
        assert!(linux::rtld_default_is_null());
    }
}
