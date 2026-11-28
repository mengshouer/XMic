//! Native tray lifetime independent of any rendering window.
use crate::{join_background_worker, BackgroundWorker};
use std::{
    mem::size_of,
    sync::{
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{
            GetLastError, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT,
            WPARAM,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Shell::{
                Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
                NIM_MODIFY, NOTIFYICONDATAW,
            },
            WindowsAndMessaging::*,
        },
    },
};
use xmic_platform_api::PlatformError;

const CLASS: PCWSTR = w!("XMicNativeTrayWindow");
const TRAY_EVENT: u32 = WM_APP + 1;
const REFRESH: u32 = WM_APP + 2;
/// Secondary-instance activation is separate from shell tray-icon callback packets.
pub const DESKTOP_ACTIVATION_MESSAGE: u32 = WM_APP + 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    ToggleProcessing,
    OverrideWarning,
    Quit,
}

#[derive(Clone, PartialEq, Eq)]
pub struct TrayPresentation {
    pub show: String,
    pub toggle: String,
    pub quit: String,
    pub tooltip: String,
    pub toggle_enabled: bool,
    pub processed: bool,
}

struct State {
    presentation: Arc<Mutex<TrayPresentation>>,
    events: SyncSender<TrayCommand>,
    taskbar_created: u32,
}

pub struct DesktopTray {
    hwnd: isize,
    presentation: Arc<Mutex<TrayPresentation>>,
    events: Receiver<TrayCommand>,
    worker: Option<BackgroundWorker>,
}

impl DesktopTray {
    pub fn start(presentation: TrayPresentation) -> Result<Self, PlatformError> {
        let presentation = Arc::new(Mutex::new(presentation));
        let shared = presentation.clone();
        let (events_tx, events) = mpsc::sync_channel(16);
        let (ready_tx, ready) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("xmic-tray".into())
            .spawn(move || run_tray(shared, events_tx, ready_tx))
            .map_err(|e| PlatformError::Operation(format!("start tray worker: {e}")))?;
        match ready.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(hwnd)) => Ok(Self {
                hwnd,
                presentation,
                events,
                worker: Some(worker),
            }),
            result => {
                // On preparation failure the worker exits without entering its message loop.
                if matches!(result, Ok(Err(_))) {
                    let _ = worker.join();
                }
                Err(PlatformError::Operation(match result {
                    Ok(Err(error)) => error,
                    _ => "tray preparation did not complete".into(),
                }))
            }
        }
    }

    pub fn try_recv(&self) -> Option<TrayCommand> {
        self.events.try_recv().ok()
    }

    pub fn update(&self, presentation: TrayPresentation) {
        let mut current = self.presentation.lock().unwrap_or_else(|e| e.into_inner());
        if *current == presentation {
            return;
        }
        *current = presentation;
        drop(current);
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                REFRESH,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    pub fn notify(&self, title: &str, body: &str) -> bool {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: HWND(self.hwnd as *mut _),
            uID: 1,
            uFlags: NIF_INFO,
            ..Default::default()
        };
        write_utf16(&mut data.szInfoTitle, title);
        write_utf16(&mut data.szInfo, body);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() }
    }

    pub fn stop(mut self) -> Result<(), PlatformError> {
        self.stop_worker()
    }

    fn stop_worker(&mut self) -> Result<(), PlatformError> {
        if let Some(worker) = self.worker.take() {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.hwnd as *mut _)),
                    WM_CANCELMODE,
                    WPARAM(0),
                    LPARAM(0),
                );
                let _ = PostMessageW(
                    Some(HWND(self.hwnd as *mut _)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            join_background_worker(worker, "tray worker")?;
        }
        Ok(())
    }
}
impl Drop for DesktopTray {
    fn drop(&mut self) {
        let _ = self.stop_worker();
    }
}

fn run_tray(
    presentation: Arc<Mutex<TrayPresentation>>,
    events: SyncSender<TrayCommand>,
    ready: SyncSender<Result<isize, String>>,
) -> Result<(), PlatformError> {
    let setup = unsafe {
        let instance = GetModuleHandleW(None).map_err(|e| format!("tray module handle: {e}"));
        instance.and_then(|instance| {
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: HINSTANCE(instance.0),
                lpszClassName: CLASS,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err("register tray window class".into());
            }
            let mut state = Box::new(State {
                presentation,
                events,
                taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CLASS,
                w!("XMic tray"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(HINSTANCE(instance.0)),
                Some((&mut *state as *mut State).cast()),
            )
            .map_err(|e| format!("create tray window: {e}"))?;
            if !notify_icon(hwnd, &state, NIM_ADD) {
                let _ = DestroyWindow(hwnd);
                return Err("register tray icon".into());
            }
            Ok((hwnd, state))
        })
    };
    let (hwnd, state) = match setup {
        Ok(value) => value,
        Err(error) => {
            let _ = ready.send(Err(error.clone()));
            return Err(PlatformError::Operation(error));
        }
    };
    if ready.send(Ok(hwnd.0 as isize)).is_err() {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return Ok(());
    }
    let mut msg = MSG::default();
    let result = loop {
        let received = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if received == 0 {
            break Ok(());
        }
        if received == -1 {
            break Err(PlatformError::Operation("tray message loop failed".into()));
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    };
    // Destroy any surviving HWND before releasing its window-procedure state.
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    drop(state);
    result
}

unsafe fn notify_icon(
    hwnd: HWND,
    state: &State,
    message: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE,
) -> bool {
    let text = state
        .presentation
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: TRAY_EVENT,
        hIcon: unsafe {
            GetModuleHandleW(None)
                .ok()
                .and_then(|module| {
                    LoadIconW(
                        Some(HINSTANCE(module.0)),
                        PCWSTR(if text.processed { 1 as _ } else { 2 as _ }),
                    )
                    .ok()
                })
                .or_else(|| LoadIconW(None, IDI_APPLICATION).ok())
        }
        .unwrap_or_default(),
        ..Default::default()
    };
    write_utf16(&mut data.szTip, &text.tooltip);
    unsafe { Shell_NotifyIconW(message, &data).as_bool() }
}

fn write_utf16<const N: usize>(target: &mut [u16; N], text: &str) {
    target.fill(0);
    for (slot, value) in target
        .iter_mut()
        .take(N.saturating_sub(1))
        .zip(text.encode_utf16())
    {
        *slot = value;
    }
    // A truncated surrogate pair is removed before passing the string to Windows.
    if N > 1 && (0xd800..=0xdbff).contains(&target[N - 2]) {
        target[N - 2] = 0;
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
    }
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const State;
    if pointer.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &*pointer };
    if msg == state.taskbar_created && msg != 0 {
        unsafe {
            notify_icon(hwnd, state, NIM_ADD);
        }
        return LRESULT(0);
    }
    match msg {
        REFRESH => {
            unsafe {
                notify_icon(hwnd, state, NIM_MODIFY);
            }
            LRESULT(0)
        }
        DESKTOP_ACTIVATION_MESSAGE => {
            let command = if wparam.0 == 1 {
                TrayCommand::OverrideWarning
            } else {
                TrayCommand::Show
            };
            let _ = state.events.try_send(command);
            LRESULT(0)
        }
        TRAY_EVENT => {
            if lparam.0 as u32 == WM_LBUTTONUP {
                let _ = state.events.try_send(TrayCommand::Show);
            }
            if lparam.0 as u32 == WM_RBUTTONUP {
                unsafe {
                    show_menu(hwnd, state);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let data = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                ..Default::default()
            };
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn show_menu(hwnd: HWND, state: &State) {
    let labels = state
        .presentation
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let show = wide(&labels.show);
    let toggle = wide(&labels.toggle);
    let quit = wide(&labels.quit);
    unsafe {
        let _ = AppendMenuW(menu, MF_STRING, 1, PCWSTR(show.as_ptr()));
        let _ = AppendMenuW(
            menu,
            MF_STRING
                | if labels.toggle_enabled {
                    MF_ENABLED
                } else {
                    MF_GRAYED
                },
            2,
            PCWSTR(toggle.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_STRING, 3, PCWSTR(quit.as_ptr()));
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let _ = SetForegroundWindow(hwnd);
        let command = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            cursor.x,
            cursor.y,
            None,
            hwnd,
            None,
        )
        .0;
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let event = match command {
            1 => Some(TrayCommand::Show),
            2 => Some(TrayCommand::ToggleProcessing),
            3 => Some(TrayCommand::Quit),
            _ => None,
        };
        if let Some(event) = event {
            let _ = state.events.try_send(event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use windows::Win32::UI::Shell::NIN_BALLOONSHOW;

    struct TestTrayWindow {
        hwnd: HWND,
        instance: HINSTANCE,
        class: Vec<u16>,
        _state: Box<State>,
        events: Receiver<TrayCommand>,
    }

    impl TestTrayWindow {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let class = format!(
                "XMicTrayCallbackTest-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )
            .encode_utf16()
            .chain(Some(0))
            .collect::<Vec<_>>();
            let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
            let description = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: PCWSTR(class.as_ptr()),
                ..Default::default()
            };
            assert_ne!(unsafe { RegisterClassW(&description) }, 0);
            let (sender, events) = mpsc::sync_channel(16);
            let mut state = Box::new(State {
                presentation: Arc::new(Mutex::new(TrayPresentation {
                    show: "Show".into(),
                    toggle: "Toggle".into(),
                    quit: "Quit".into(),
                    tooltip: "Test".into(),
                    toggle_enabled: false,
                    processed: false,
                })),
                events: sender,
                taskbar_created: 0,
            });
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    PCWSTR(class.as_ptr()),
                    w!("Isolated tray callback test"),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(instance),
                    Some((&mut *state as *mut State).cast()),
                )
            }
            .unwrap();
            assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
            Self {
                hwnd,
                instance,
                class,
                _state: state,
                events,
            }
        }

        fn dispatch(&self, message: u32, wparam: usize, lparam: u32) {
            unsafe {
                SendMessageW(
                    self.hwnd,
                    message,
                    Some(WPARAM(wparam)),
                    Some(LPARAM(lparam as isize)),
                );
            }
        }
    }

    impl Drop for TestTrayWindow {
        fn drop(&mut self) {
            // No icon was registered; bypass production icon deletion/WM_QUIT on teardown.
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
                let _ = UnregisterClassW(PCWSTR(self.class.as_ptr()), Some(self.instance));
            }
        }
    }

    #[test]
    fn tray_icon_one_left_click_shows_without_override_warning() {
        let window = TestTrayWindow::new();
        window.dispatch(TRAY_EVENT, 1, WM_LBUTTONUP);
        assert_eq!(window.events.try_recv().unwrap(), TrayCommand::Show);
        assert_eq!(window.events.try_recv(), Err(mpsc::TryRecvError::Empty));
    }

    #[test]
    fn ordinary_desktop_activation_shows() {
        let window = TestTrayWindow::new();
        window.dispatch(DESKTOP_ACTIVATION_MESSAGE, 0, 0);
        assert_eq!(window.events.try_recv().unwrap(), TrayCommand::Show);
        assert_eq!(window.events.try_recv(), Err(mpsc::TryRecvError::Empty));
    }

    #[test]
    fn explicit_desktop_override_activation_warns() {
        let window = TestTrayWindow::new();
        window.dispatch(DESKTOP_ACTIVATION_MESSAGE, 1, 0);
        assert_eq!(
            window.events.try_recv().unwrap(),
            TrayCommand::OverrideWarning
        );
        assert_eq!(window.events.try_recv(), Err(mpsc::TryRecvError::Empty));
    }

    #[test]
    fn unrelated_tray_callbacks_do_not_warn() {
        let window = TestTrayWindow::new();
        for notification in [WM_MOUSEMOVE, WM_LBUTTONDOWN, NIN_BALLOONSHOW] {
            window.dispatch(TRAY_EVENT, 1, notification);
            assert_eq!(window.events.try_recv(), Err(mpsc::TryRecvError::Empty));
        }
    }

    #[test]
    fn tray_text_is_terminated_and_does_not_split_surrogates() {
        let mut text = [0; 4];
        write_utf16(&mut text, "ab😀");
        assert_eq!(text, [b'a' as u16, b'b' as u16, 0, 0]);
    }
}
