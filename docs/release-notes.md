# XMic 0.5.0

XMic 0.5.0 moves the Windows desktop application to native GPUI. The application no longer requires WebView2.

## Changes

- Native desktop settings, device controls, tray integration and About/license views.
- Numeric editing with text selection, clipboard shortcuts and native input/IME handling.
- Selectable, scrollable third-party notices with Copy All.
- Numeric fields preserve fractional values when focus changes, including values such as `1.25` with a whole-number adjustment step.
- Slider dragging ends when the mouse button is released outside the control or window.

## Downloads

- `XMic_0.5.0_x64-setup.exe`: Windows installer.
- `XMic.exe`: standalone executable.
- `XMic_x64-portable.zip`: portable package with a local data directory.
- `SHA256SUMS.txt`: SHA-256 checksums for the release payloads.

The release targets Windows 10 22H2 and Windows 11, x86-64. Binaries are unsigned, so Windows may show an unknown-publisher prompt. Check downloaded files against `SHA256SUMS.txt` before running them.
