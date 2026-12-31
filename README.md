<div align="center">

<img src="assets/icons/png/tinyvoice-128.png" alt="TinyVoice logo" width="96" height="96" />

# TinyVoice

**Private, offline, CPU-only voice dictation powered by TinyASR v10.**

![TinyVoice Demo](screenshots/tinyvoice-promo.gif)

<sub>Full HD promo video with audio: <a href="screenshots/tinyvoice-promo.mp4">screenshots/tinyvoice-promo.mp4</a></sub>

</div>

---

## Features

- **100% offline & private**: CPU-only TinyASR v10 running inside an isolated worker process. No cloud API, no account, no telemetry. History is off by default.
- **0 KiB model RAM when idle**: The worker process exits automatically after your configured idle timeout so the OS reclaims 100% of model memory.
- **Tiny ~30–38 MiB language packs**: 38 pinned packs (75+ languages & script variants) downloaded straight from Hugging Face with SHA-256 verification, safe resume, and local import.
- **Use multiple languages at once**: Mix languages inside a single dictation session (e.g., **Malayalam + English**) with automatic pause-based switching via Silero VAD + `tinylid` — zero manual pack switching.
- **20 floating overlay themes**: True Wayland `wlr-layer-shell` overlay (always-on-top, non-focus-stealing, click-through shadow padding) with crisp elevation on light and dark backgrounds, plus wrapped, auto-scrolling full live text.
- **Reliable paste + optional live typing**: Serialized clipboard handling with readback verification so your latest dictation is always copied and pasted, plus opt-in Unicode live typing directly inside the focused input field (`NotifyKeyboardKeysym` on Wayland portal, `enigo`/`wtype`/`dotool`).
- **Subtle sound cues**: Synthesized start, stop, and cancel chimes with zero external audio assets.
- **Global shortcuts that actually work**: Automatic KDE Plasma Wayland `kglobalaccel` registration (`Meta`/`Super` combos included), plus configurable fallback launchers.

---

## Screenshots

### App Tour

| Dictate | Models (`~30–38 MiB` packs) |
| :---: | :---: |
| ![Dictate](screenshots/Dictate.png) | ![Models](screenshots/Models.png) |

| Settings (Shortcut, Overlay & Paste) | Privacy & Creator |
| :---: | :---: |
| ![Settings Overview](screenshots/settings-overview.png) | ![Privacy](screenshots/privacy.png) |

### 20 Floating Overlays (Light & Dark)

Clean shadows and generous transparent padding across all 20 themes — including smoky `frosted_glass_pill`, `porcelain_light`, and wrapped Malayalam + English live-text cards.

| Light Background (`#FFFFFF`) | Dark Background (`#0F1115`) |
| :---: | :---: |
| ![20 Overlays on Light Background](screenshots/overlays-light.png) | ![20 Overlays on Dark Background](screenshots/overlays-dark.png) |

---

## Platforms

- **macOS** (Apple Silicon, experimental) supports direct typing, optional live typing, and a floating recording indicator. [Build from source](#build-on-macos).
- **Linux desktop** (`src/`, `src-tauri/`): Tauri v2 + React; `.deb` package (~6 MiB), 20 floating overlays, Wayland/KDE global shortcuts, optional runtime `libgtk-layer-shell0` (`recommends`) for true floating overlays.
- **Android** (`android/`, `core/tinyvoice-jni/`): Kotlin IME, `minSdk 29`, direct-buffer capture, insert-only on stop, 30 s idle unload.
- **Windows** (`src/`, `src-tauri/`): NSIS setup EXE available; physical QA pending.

---

## How to Install

Download the file for your device from the [v0.1.6 preview release](https://github.com/shad-ct/TinyVoice/releases/tag/v0.1.6-beta.1):

| Device | Download | Install |
| --- | --- | --- |
| Windows 10/11 (x64) | [TinyVoice-Setup-0.1.6.exe](https://github.com/shad-ct/TinyVoice/releases/download/v0.1.6-beta.1/TinyVoice-Setup-0.1.6.exe) | Open the EXE and follow the installer. |
| Debian/Ubuntu Linux (amd64) | [TinyVoice_0.1.6_amd64.deb](https://github.com/shad-ct/TinyVoice/releases/download/v0.1.6-beta.1/TinyVoice_0.1.6_amd64.deb) | Open the DEB in your package manager, or run `sudo apt install ./TinyVoice_0.1.6_amd64.deb` in its download folder. |
| Android 10+ (arm64 or x86_64) | [TinyVoice-Android-0.1.6.apk](https://github.com/shad-ct/TinyVoice/releases/download/v0.1.6-beta.1/TinyVoice-Android-0.1.6.apk) | Open the APK, allow installation from your browser if prompted, then enable and select the TinyVoice keyboard in Android settings. |

This is a preview release. The Windows installer is unsigned and was cross-built on Linux; installation on a Windows PC still needs testing. On Linux Wayland, installing `libgtk-layer-shell0` enables the optional always-on-top floating overlays. All three downloads have SHA-256 hashes in the release's `SHA256SUMS.txt`.

---

## How to Use

1. **Install models**: Open **Models** and download `silero-vad` plus at least one `~30–38 MiB` language pack (e.g., `en-ru-uk`, `ta-te-kn-ml`). Add `tiny-lid` (`~3.7 MiB`) for multi-language mixing or file language detection.
2. **Check your shortcut**: Open **Settings → Global shortcut** (default `Super+O` on KDE Plasma, customizable with `Super`/`Meta` combos). Confirm **Active globally** is green.
3. **Enable auto-paste (Wayland)**: Under **Settings → Paste method**, click **Enable Auto-Paste** once to approve the desktop RemoteDesktop keyboard portal. Leave **Restore clipboard** off if you want the latest dictation to stay copied for manual `Ctrl+V`.
4. **Mix multiple languages at once**: Install two packs (e.g., `en-ru-uk` and `ta-te-kn-ml`) plus `tiny-lid`, then click **Enable ML + EN** (or pick any primary + secondary pack in Settings). Dictate naturally across both languages in one session.
5. **Dictate anywhere**: Focus any text field, press your global shortcut (start chime plays), speak while watching live text in the floating overlay, and press the shortcut again (stop chime plays) to insert your finished transcript.
6. **Optional live typing**: Turn on **Settings → Live typing in input field (Experimental)** to stream characters live into the focused field instead of waiting for stop.

---

## Build on macOS

Install Xcode Command Line Tools, Rust stable, Node.js and pnpm. From the repository root, run

```bash
pnpm install --frozen-lockfile
bash scripts/build-macos-dmg.sh
```

Open the disk image in `dist-macos/`, drag TinyVoice to Applications, eject the image and launch the installed copy. The script builds for the host architecture and uses ad-hoc signing by default. Set `APPLE_SIGNING_IDENTITY` to use an existing signing identity. The script does not notarize the app.

Allow Microphone and Accessibility in **System Settings → Privacy & Security**. If an older local build is already listed, remove its Accessibility entry and add the installed copy. Restart TinyVoice if prompted. Closing its window leaves it running in the menu bar.

The default shortcut is **Option+Space**. To test live typing, enable it in Settings, focus a TextEdit document, start dictation and count in groups with a pause between each group. Stop with the same shortcut and check that the text follows the spoken order.

## How to Contribute

1. Fork the repository and create a feature branch:
   ```bash
   git checkout -b feature/my-change
   ```
2. Make your changes following existing conventions (Rustfmt, Tailwind, TypeScript).
3. Verify frontend, core, and desktop builds/tests:
   ```bash
   pnpm run build
   cargo test --manifest-path core/tinyvoice-core/Cargo.toml --offline
   cargo test --manifest-path src-tauri/Cargo.toml --lib --offline
   python3 scripts/generate-tinyasr-catalog.py --check
   ```
4. Commit with a clear message, push to your fork, and open a pull request.

See [NOTICE.md](NOTICE.md) and [LICENSE](LICENSE) for attribution and licensing details.

---

## Common Commands

```bash
pnpm install                                                          # Install JS dependencies
pnpm tauri build --bundles deb                                        # Build Linux .deb
cargo test --manifest-path core/tinyvoice-core/Cargo.toml --offline   # Core tests
cargo test --manifest-path src-tauri/Cargo.toml --lib --offline       # Desktop tests
python3 scripts/generate-tinyasr-catalog.py --check                   # Verify model catalog
python3 scripts/generate-icons.py                                     # Regenerate app icons
bash scripts/build-android.sh                                         # Build Android APK
```

---

## Creator

Created by **Shad C T**

- GitHub: [github.com/shad-ct](https://github.com/shad-ct/)
- LinkedIn: [in.linkedin.com/in/shad-c-t](https://in.linkedin.com/in/shad-c-t)

---

## License

Combined distribution license: **GPL-3.0-or-later**. See [LICENSE](LICENSE), [NOTICE.md](NOTICE.md), and [vendor/tinyasr/LICENSE](vendor/tinyasr/LICENSE).
