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

## Updates and direct executable links

About → Updates keeps two independent paths:

- **Official update** checks the configured stable-release manifest and offers its
  selected package only when a newer eligible version exists.
- **From link**, inside the default-collapsed **Advanced options**, accepts a
  complete HTTPS URL to the XMic x64 main executable. It does not need the official
  manifest, a version template, a mirror prefix or a companion JSON file. The URL
  can include a query string and need not end in `.exe`; redirects must remain
  HTTPS. Downloads stream to an isolated cache and can be paused/resumed only
  when a strong ETag safely identifies the same file.

Existing transfer status, pause/resume and **Restart and install** controls stay
in the main Updates area when Advanced options are collapsed.

The downloaded file is inspected without executing it. The check validates the
PE architecture/layout, XMic version resources, update-protocol compatibility,
version direction, actual size and SHA-256. Official downloads are compared with
the manifest's expected size/hash. A direct link has no trusted expected hash by
default, so a computed hash is only an integrity identifier; it does not prove
official authorship. A valid Authenticode signature does not by itself identify
XMic as the publisher. Do not treat a direct link as an official update.

The direct URL is saved only after the user starts a download and is restored
when Advanced options are opened, including after application restarts and
upgrades using the same configuration. Official check preferences and candidates
remain separate from direct-file task state, so an official check failure cannot
block or overwrite a direct-link task. No direct file downloads or installations
occur automatically at startup.

Advanced options retain the startup-check toggle, an optional HTTPS official
manifest URL, and an update-only proxy mode (System, Direct or an explicit HTTP
proxy). The proxy is scoped to update requests; failures do not silently bypass
an explicitly selected proxy. Legacy mirror-prefix settings are backed up and
migrated to a concrete manifest URL where applicable; they are not converted to
proxy settings. Legacy fixed download links may be prefilled as direct links,
but are never downloaded automatically. URL templates are not applied.

The Ready file survives restart while its cached bytes remain available. **Restart
and install** explicitly starts a helper copied from the current trusted
executable, stops the application, replaces only its main EXE, and launches the
new version in the original user context. The helper retains a durable program
and application-settings backup until critical initialization completes and the
actual interface/tray event loop sends a single startup confirmation. It then
commits the update immediately. There is no continuing heartbeat, observation
period or startup deadline; slow or unresponsive startup alone does not trigger
automatic rollback. A failed replacement, an explicit unsuccessful exit before
confirmation, or an interrupted uncommitted update restores the previous program
and settings. Portable data and unrelated files are retained; a registered
installation's DisplayVersion is updated or restored with its executable.
Administrator permission is requested only if a registered installation requires
it.

Quitting XMic normally before startup confirmation rolls the unconfirmed update
back without recording that version as a failed-start target. A confirmed update
remains installed after normal exit. While a live new process is awaiting
confirmation, the helper retains recovery data and waits for confirmation or an
explicit exit; it does not terminate the process after a time limit. Update
protocol 2 identifies this one-time confirmation contract; executables using a
different protocol are rejected before installation. None of these steps run
until the user chooses Restart and install.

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
