XMic 0.5.2 corrects playback-reference timing and VAD Gate confirmation in the native audio engine.

## Changes

- Expire each VAD detector's confirmation within the configured window so stale evidence cannot keep refreshing the Gate hold.
- Include VAD inputs, Gate confirmation and remaining hold from the same frame in Debug reports.
- Retain the most recent Gate opening with its VAD decision, input/AEC levels and playback-reference context, including when the Debug timeline is off.
- Use a small playback-reference lead for short echo paths when audio is consistently available ahead of the microphone. Microphone processing continues without waiting for more playback audio.
- Preserve echo cancellation across short playback-reference delivery gaps without inserting synthetic silence or replaying frames after their capture slots have passed.
- Keep normalized playback and microphone timing aligned using resampler consumption/output counts when bounded packet timestamp jitter biases clock estimates.
- Report signed normalized-time error separately for playback and microphone streams in Debug reports.
- Report dropped late reference frames in Debug diagnostics.
- Preserve echo cancellation after playback-reference timestamp adjustments by avoiding extra silence ahead of queued audio.
- Keep an invalid audio packet timestamp from blocking later playback references. Retain usable audio during bursts and count references discarded during backlog recovery.
- Distinguish queued references that never reached AEC from silent playback in Debug reports.
- Limit native numeric settings to three fractional digits while preserving useful decimal values such as `1.25`.
- Update host-delay observations from the latest reference frame paired with the current microphone frame.

## Downloads

- `XMic_0.5.2_x64-setup.exe`: Windows installer.
- `XMic.exe`: standalone executable.
- `XMic_x64-portable.zip`: portable package with a local data directory.
- `SHA256SUMS.txt`: SHA-256 checksums for the release payloads.

The release targets Windows 10 22H2 and Windows 11, x86-64. Binaries are unsigned, so Windows may show an unknown-publisher prompt. Check downloaded files against `SHA256SUMS.txt` before running them.
