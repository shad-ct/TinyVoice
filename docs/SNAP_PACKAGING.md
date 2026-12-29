# TinyVoice Snap preview packaging

Pinned upstream v0.1.6-beta.1, `9059147e72a66a1716c9b60c0b07e6cd677d4bae`.
GPL-3.0-or-later; preserve all upstream notices. Strict confinement. The original source repository is not modified.

## Build, install, and test (amd64)

```sh
sudo snap install snapcraft --classic --channel=9.x/stable
cd ~/Downloads/TinyVoice-Snap
snapcraft
sudo snap install --dangerous ./tinyvoice_0.1.6-beta.1_amd64.snap
sudo snap connect tinyvoice:audio-record
snap run tinyvoice
```
Snapcraft builds from pinned Git source on core26 and downloads locked Rust & pnpm dependencies. Use a supported LXD/Multipass environment; no host binaries are imported. Snapcraft 9.3/core26/gnome-core26 are available stable in the store, as checked 2026-12-29. The store info endpoint did not report an existing public tinyvoice snap (404); name reservation is still required.

Verify microphone capture/default ALSA PulseAudio compatibility, PipeWire/PulseAudio, model downloads, inference offline, idle unloading, tray, fullscreen overlay, live transcription, local data retention, clipboard and remote-desktop permission. Test both X11 and Wayland, quit/reopen and second-launch behavior. Diagnose `snap connections tinyvoice`, journal AppArmor denials, and terminal output before release.

On KDE Wayland, set a custom desktop keyboard shortcut to `snap run tinyvoice --toggle-dictation`; use `snap run tinyvoice --cancel-dictation` for cancel, if wanted. The same confined process can receive these via a private Unix socket bridge instead of the upstream unconfined session D-Bus single-instance / KDE global accelerator calls. Direct host shortcut registration/autostart cannot be guaranteed in strict confinement. Direct raw keyboard injection tools are not bundled. RemoteDesktop portal auto-paste requires user consent and desktop support; clipboard fallback must be tested. Recording needs an explicit audio-record connection (unless granted Store auto-connection approval).

## Publish after QA

```sh
snapcraft login
snapcraft register tinyvoice
snapcraft upload tinyvoice_0.1.6-beta.1_amd64.snap --release=latest/beta
```
Account holder must authenticate and accept any required terms. A beta is graded devel, deliberately not a stable release. No publication or registration has been performed.
