# Native desktop runtime

XMic uses bare GPUI 0.2.2 with Windows default features disabled. The application
provides its own Common Controls v6 / PerMonitorV2 manifest, version resources,
icons, controls, assets and native tray integration. Windows MSVC builds
statically link the CRT, and release builds enforce this configuration. It does not include a
WebView, JavaScript runtime or third-party GPUI control library.

## Ownership and threads

The GUI renders cached application snapshots. `ApplicationService` serializes
user commands and performs endpoint-aware status polling on a worker. Windows
session and power events have an independent lifecycle listener so a slow
ordinary command does not prevent receiving those events. Audio capture, DSP
and virtual output remain in the separately supervised helper process.

The GUI creates its graphical window before starting the application service.
Closing that window hides it and preserves its draft, scroll position and
bounded trace. Explicit Quit stops the service/helper before ending GPUI's
message loop. The background tray and lifecycle windows are independent of
the visible window.

`--audio-engine` and `--runtime-self-test <report>` are dispatched before GPUI
initialization and single-instance arbitration. Runtime probes validate the
embedded DSP and cleanup without opening a graphical window or audio stream.

## Settings and privacy

Audio settings, trusted endpoint pairs, identifiers and Portable mode retain
their existing storage and validation. Language/theme live in
`app-preferences.json`; missing fields use Chinese and System defaults.
The native application does not read or remove the previous WebView profile.
When reverting to an older executable that rejects unknown preference keys,
restore the older preference file or remove the new `language`/`theme` keys.

Controls edit a draft. Status refreshes do not overwrite dirty edits. Commands
have monotonic IDs and bounded result history, so a later tray command cannot
hide a failed Apply. Active route labels use applied runtime endpoints.

Debug captures typed numeric metrics and structured reason codes only, with
180 snapshots and 100 events. The redacted report omits paths, endpoint IDs
and free-text errors. Device diagnostics are a separate explicit copy action
with friendly names and stable identifier hashes. No trace records audio.

## Reproducible validation

```powershell
cargo xtask prepare
cargo fmt --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo audit
cargo xtask bundle
./scripts/verify-native-release.ps1
```

The bundler validates the runtime payloads without initializing graphics.
The final command additionally runs the native GUI render probe and therefore
needs an interactive desktop and a usable Direct3D driver. CI deliberately
uses `-SkipUi` for the runtime verification on hosted runners.

For hardware-free layout inspection:

```powershell
target/release/xmic.exe --ui-self-test ui.json --hold-ms=10000 --theme=dark --locale=zh-CN --view=monitor
target/release/xmic.exe --ui-self-test ui.json --hold-ms=10000 --theme=light --locale=en --view=processing --stage=agc2
```

This mode uses explicitly labeled synthetic metrics, does not construct the
audio service, and exits automatically. It is a layout probe, not an acoustic
AEC acceptance test.

GPUI's dependency graph has transitive maintenance advisories. The migration
updates the baseline rustix, Tokio and async-executor patch releases to remove
the two reported I/O-safety warnings and the withdrawn executor version.
Maintenance notices and the proc-macro-error2 future-compatibility warning
still need monitoring when upgrading the pinned toolchain/framework.

Windows 10/RDP behavior, multi-monitor DPI transitions, Narrator/UI Automation
parity and upgrade/uninstall against existing installations require target-
environment acceptance testing. Keyboard navigation, resource embedding and
runtime probes do not by themselves establish those guarantees. Performance
claims require an application-level comparison rather than assuming that a
native renderer is necessarily cheaper.
