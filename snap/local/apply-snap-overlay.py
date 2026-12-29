#!/usr/bin/env python3
"""Apply the minimal strict-snap adjustments to the pinned source, not upstream."""
import pathlib, shutil, sys
root = pathlib.Path(sys.argv[1])
rust = root / "src-tauri/src/lib.rs"
s = rust.read_text()
def replace(old, new):
    global s
    assert s.count(old) == 1, f"Pinned source anchor changed: {old[:90]}"
    s = s.replace(old, new, 1)
replace("mod wayland_paste;", "mod wayland_paste;\nmod snap_instance;")
replace("pub fn run() {", """pub fn run() {
    let snap_bridge = match snap_instance::prepare() {
        Ok(Some(bridge)) => bridge,
        Ok(None) => return,
        Err(err) => { eprintln!("TinyVoice single-instance IPC: {err}"); std::process::exit(1); }
    };""")
start=s.index("        .plugin(tauri_plugin_single_instance::init")
end=s.index("        .plugin(tauri_plugin_opener::init())", start)
s=s[:start]+s[end:]
replace("            let handle = app.handle().clone();\n\n            // Initialize Wayland", """            let handle = app.handle().clone();
            let ipc_handle = handle.clone();
            snap_bridge.start(move |command| {
                let app = ipc_handle.clone();
                let _ = ipc_handle.run_on_main_thread(move || match command {
                    snap_instance::Command::Toggle => toggle_dictation(&app),
                    snap_instance::Command::Cancel => {
                        let st = app.state::<Arc<AppState>>();
                        let _ = cancel_dictation_inner(&app, &st);
                    }
                    snap_instance::Command::Show => show_main_window(&app),
                });
            });

            // Initialize Wayland""")
replace("    if kde_shortcut::is_kde_plasma() {\n        return kde_shortcut::sync_shortcut(&normalized).map(|_| ());\n    }", """    if std::env::var_os("WAYLAND_DISPLAY").is_some() && !normalized.is_empty() {
        return Err("Set a desktop shortcut to snap run tinyvoice --toggle-dictation".into());
    }""")
replace("    kde_shortcut::write_toggle_entry()", """    Err("Set a shortcut in host System Settings to snap run tinyvoice --toggle-dictation".into())""")
replace("    let result = if kde_shortcut::is_kde_plasma() {\n        kde_shortcut::set_paused(paused, &shortcut).map(|_| ())\n    } else if paused {", "    let result = if paused {")
replace("    if next.autostart {\n        let _ = app.autolaunch().enable();\n    } else {\n        let _ = app.autolaunch().disable();\n    }", "    // Host autostart is not writable in strict confinement.\n    next.autostart = false;")
rust.write_text(s)
shutil.copyfile(pathlib.Path(__file__).with_name("snap_instance.rs"), rust.with_name("snap_instance.rs"))
ui = root / "src/App.tsx"
s=ui.read_text()
assert s.count("tinyvoice --toggle-dictation") == 1
s=s.replace("tinyvoice --toggle-dictation", "snap run tinyvoice --toggle-dictation")
ui.write_text(s)
