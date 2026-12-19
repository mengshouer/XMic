# Contributing to XMic

XMic targets Windows 10 22H2 and Windows 11, x86-64. Use the Rust toolchain in
`rust-toolchain.toml`, Visual Studio C++ build tools, and a Windows SDK with
`fxc.exe`. Release packaging also needs NSIS 3.11 or later. Node, npm and
WebView2 are not part of the application build.

```powershell
cargo xtask prepare
cargo fmt --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo xtask bundle
./scripts/verify-native-release.ps1
```

Set `GPUI_FXC_PATH` to the full path of the SDK shader compiler if auto-detection
is unavailable. Packaging finds `makensis.exe` on PATH or in the standard NSIS
installation directory under Program Files. Set `XMIC_MAKENSIS` to its full
path for a custom installation. CI installs NSIS 3.11 and exports that path
explicitly. All build inputs are included in the repository or resolved from
`Cargo.lock`; `cargo xtask prepare` generates the dependency notices from those
inputs on each checkout.
The UI smoke probe requires an interactive Windows desktop with a usable
Direct3D adapter; headless CI runs the standalone and portable runtime probes
with `verify-native-release.ps1 -SkipUi`. The opt-in native widget fixture also
requires a driver that implements its request/acknowledgement protocol and an
explicit `XMIC_NATIVE_FIXTURE_DIR` for the driver's output files. It is ignored
by ordinary `cargo test` runs.

## Structure

- `apps/xmic`: GPUI workspace and Windows desktop entry point.
- `crates/app-runtime`: renderer-independent engine ownership, helper IPC,
  lifecycle, settings, diagnostic trace and UI model.
- `crates/platform-windows`: WASAPI, endpoint/lifecycle monitors, local IPC,
  native tray and user-level startup registration.
- `xtask`: locked dependency notices, artifact verification and packaging driver.
- `installer/xmic.nsi`: current-user native installer.

Keep UI calls non-blocking. Dispatch Start/Stop/Apply through ApplicationService
and render cached snapshots. The audio helper entry point and runtime self-test
must run before GPUI, single-instance arbitration or graphical initialization.
Explicit Quit must finish engine shutdown before the GPUI event loop exits.

Keep changes scoped. Preserve the DSP preset contract: EchoGuard is exclusive
to Strong. UI controls edit a draft, and Apply commits the complete settings
transaction. Active route labels must represent the applied runtime route.
No microphone samples may be saved or uploaded by Debug mode.
Windows MSVC builds use the static CRT configuration so release EXEs do not
require a separately installed VC Runtime.

## Licenses and release inputs

`cargo xtask prepare` checks the locked WebRTC artifact and generates the full
Cargo notice document under ignored `artifacts/licenses/`. Only use
`prepare --online` when reviewing a new dependency whose package omits its
license file. Review and commit the version-specific text, provenance and
SHA-256 under `third-party/licenses/native/`; ordinary packaging uses those
local reviewed inputs and fails on missing files or hash mismatches.

`cargo xtask bundle` creates the NSIS installer, standalone executable, portable
ZIP, conditional MPL source archive and exact SHA256SUMS.txt. A generated
release manifest is shared by verification and publishing. All binaries are
unsigned. Never commit generated release binaries or personal data.

Write `docs/release-notes.md` as the release body: start with a summary paragraph
and use `##` headings for sections. The release workflow supplies the
`XMic <version>` title separately.

The checked-in WebRTC artifact is rebuilt only when changing the native DSP,
its pinned revision or native build recipe. Use PowerShell 7 with
`scripts/bootstrap-webrtc.ps1` and `scripts/build-webrtc.ps1`. The staged
artifact verifier accepts `cargo xtask artifacts --artifact-root <directory>
--lock <lockfile>` and validates checksums, source overlays and provenance.

Before publishing, exercise native keyboard and mouse controls, high DPI,
light/dark/system themes, Chinese/English text, tray hiding/restoring,
notifications, device changes and sleep/session recovery. Test upgrade and
uninstall in an isolated Windows environment, retaining existing settings and
trusted endpoint pairs. Do not modify the Windows default audio devices.
