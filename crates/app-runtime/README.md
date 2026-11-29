# Shared XMic application runtime

This crate contains the audio engine owner, helper IPC/supervision, endpoint cache, configuration validation, runtime directories and lifecycle model. It has no Tauri, WebView or GPUI dependency.

`ApplicationService` is the native-host boundary: commands are serialized on a worker, and UI code reads cached `ApplicationSnapshot` values. The native host must route `--audio-engine` to `engine_process::run_from_environment()` before starting a GUI, perform single-instance arbitration before constructing a runtime, and finish `ApplicationService::shutdown()` before exiting the GUI event loop.

`preferences` and `ui_model` contain renderer-independent theme/language settings, draft handling and scroll navigation calculations. These are tested without opening audio endpoints or changing login-startup registration.

The production host is `apps/xmic`. Its `--ui-self-test` entry point exercises native window startup and rendering without constructing `ApplicationService` or opening audio devices.
