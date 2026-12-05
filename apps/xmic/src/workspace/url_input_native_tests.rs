//! Exercises Windows key translation against an owned URL editor without clipboard or audio access.
use super::UrlInput;
use gpui::{
    Application, Bounds, Keystroke, Modifiers, Timer, TitlebarOptions, WindowBounds, WindowOptions,
    prelude::*, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{cell::RefCell, rc::Rc, time::Duration};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, MAPVK_VK_TO_VSC, MapVirtualKeyW},
        WindowsAndMessaging::{
            GetForegroundWindow, PostMessageW, SetForegroundWindow, WM_KEYDOWN, WM_KEYUP,
        },
    },
};

#[test]
#[ignore = "requires an interactive Windows desktop; sends keys only to its own URL editor window"]
fn printable_keys_reach_native_url_input() {
    let result = Rc::new(RefCell::new(None));
    let finished = result.clone();
    let previous_foreground = unsafe { GetForegroundWindow() };
    Application::new()
        .with_assets(crate::assets::Assets)
        .run(move |cx| {
            let window = cx
                .open_window(
                    WindowOptions {
                        titlebar: Some(TitlebarOptions {
                            title: Some("XMic isolated URL input regression".into()),
                            ..Default::default()
                        }),
                        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                            None,
                            size(px(600.), px(120.)),
                            cx,
                        ))),
                        ..Default::default()
                    },
                    |window, cx| {
                        let input = cx.new(|cx| {
                            UrlInput::new(
                                "native-url-input",
                                "https://example.test/",
                                Default::default(),
                                cx,
                            )
                        });
                        input.read(cx).focus.focus(window);
                        window.activate_window();
                        input
                    },
                )
                .expect("create owned URL input window");
            cx.spawn(async move |cx| {
                let outcome: Result<(), String> = async {
                    let mut ready = false;
                    for _ in 0..120 {
                        Timer::after(Duration::from_millis(25)).await;
                        ready = window
                            .update(cx, |input, window, _| {
                                input.focused(window) && input.bounds.is_some()
                            })
                            .map_err(|error| error.to_string())?;
                        if ready {
                            break;
                        }
                    }
                    if !ready {
                        return Err("owned URL editor did not acquire focus and paint".into());
                    }
                    let hwnd = window
                        .update(cx, |_, window, _| {
                            match window.window_handle().unwrap().as_raw() {
                                RawWindowHandle::Win32(handle) => HWND(handle.hwnd.get() as *mut _),
                                _ => unreachable!("Windows input regression"),
                            }
                        })
                        .map_err(|error| error.to_string())?;
                    // WM_KEYDOWN must produce WM_CHAR through GPUI and Windows TranslateMessage.
                    // Posting WM_CHAR or KEYEVENTF_UNICODE would skip the key handling being tested.
                    for (key, expected, cursor) in [
                        (0x31, "1", 1),
                        (0x32, "12", 2),
                        (0x08, "1", 1),
                        (0x24, "1", 0),
                        (0x33, "31", 1),
                        (0x2e, "3", 1),
                        (0x34, "34", 2),
                        (0x25, "34", 1),
                        (0x35, "354", 2),
                    ] {
                        if unsafe { GetForegroundWindow() } != hwnd {
                            return Err("owned URL window lost foreground; input stopped".into());
                        }
                        for modifier in [0x10, 0x11, 0x12, 0x5b, 0x5c] {
                            if unsafe { GetAsyncKeyState(modifier) } < 0 {
                                return Err("a physical modifier is held; input stopped".into());
                            }
                        }
                        let scan = unsafe { MapVirtualKeyW(key, MAPVK_VK_TO_VSC) };
                        let down = 1 | (scan << 16);
                        unsafe {
                            PostMessageW(
                                Some(hwnd),
                                WM_KEYDOWN,
                                WPARAM(key as usize),
                                LPARAM(down as isize),
                            )
                            .map_err(|error| error.to_string())?;
                            PostMessageW(
                                Some(hwnd),
                                WM_KEYUP,
                                WPARAM(key as usize),
                                LPARAM((down | 0xc0000000) as isize),
                            )
                            .map_err(|error| error.to_string())?;
                        }
                        let mut matched = false;
                        for _ in 0..80 {
                            Timer::after(Duration::from_millis(25)).await;
                            matched = window
                                .update(cx, |input, window, _| {
                                    input.focused(window)
                                        && input.edit.text == expected
                                        && input.edit.cursor == cursor
                                        && input.edit.anchor == cursor
                                })
                                .map_err(|error| error.to_string())?;
                            if matched {
                                break;
                            }
                        }
                        if !matched {
                            return Err(format!(
                                "URL editor did not acknowledge native virtual key 0x{key:02x}"
                            ));
                        }
                    }
                    let handle: gpui::AnyWindowHandle = window.into();
                    handle
                        .update(cx, |root, window, cx| -> Result<(), String> {
                            window.dispatch_keystroke(
                                Keystroke {
                                    key: "a".into(),
                                    key_char: Some("a".into()),
                                    modifiers: Modifiers::default(),
                                },
                                cx,
                            );
                            let input = root.downcast::<UrlInput>().unwrap();
                            if input.read(cx).edit.text != "35a4" {
                                return Err("printable letters must reach native text input".into());
                            }
                            Ok(())
                        })
                        .map_err(|error| error.to_string())??;
                    Ok(())
                }
                .await;
                *finished.borrow_mut() = Some(outcome);
                let _ = window.update(cx, |_, window, _| {
                    if let Ok(handle) = window.window_handle()
                        && let RawWindowHandle::Win32(handle) = handle.as_raw()
                        && unsafe { GetForegroundWindow() } == HWND(handle.hwnd.get() as *mut _)
                        && !previous_foreground.is_invalid()
                    {
                        let _ = unsafe { SetForegroundWindow(previous_foreground) };
                    }
                });
                let _ = cx.update(|cx| cx.quit());
            })
            .detach();
        });
    result
        .borrow_mut()
        .take()
        .expect("native URL input regression must complete")
        .expect("native URL input regression failed");
}
