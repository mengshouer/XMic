use std::{
    os::windows::process::CommandExt,
    process::Command,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WPARAM},
        System::Threading::CreateMutexW,
        UI::WindowsAndMessaging::*,
    },
    core::PCWSTR,
};
use xmic_platform_windows::DESKTOP_ACTIVATION_MESSAGE;

pub struct Instance(HANDLE);
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
#[derive(Clone, Copy)]
struct InstanceIdentity<'a> {
    mutex: &'a str,
    tray_class: &'a str,
    tray_title: &'a str,
}
const PRIMARY_IDENTITY: InstanceIdentity<'static> = InstanceIdentity {
    mutex: "com.mengshouer.xmic-sim",
    tray_class: "XMicNativeTrayWindow",
    tray_title: "XMic tray",
};
const INSTANCE_READY_TIMEOUT: Duration = Duration::from_secs(10);

pub fn primary_instance(
    override_requested: bool,
    autostart: bool,
) -> Result<Option<Instance>, String> {
    primary_instance_for(
        PRIMARY_IDENTITY,
        override_requested,
        autostart,
        INSTANCE_READY_TIMEOUT,
    )
}

fn primary_instance_for(
    identity: InstanceIdentity<'_>,
    override_requested: bool,
    autostart: bool,
    timeout: Duration,
) -> Result<Option<Instance>, String> {
    let wide = |value: &str| value.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let name = wide(identity.mutex);
    let class = wide(identity.tray_class);
    let title = wide(identity.tray_title);
    let deadline = Instant::now() + timeout;
    loop {
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }
            .map_err(|e| e.to_string())?;
        // Capture the creation outcome before making any other Windows calls.
        let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if !exists {
            return Ok(Some(Instance(handle)));
        }
        unsafe {
            let _ = CloseHandle(handle);
        }
        if autostart && !override_requested {
            return Ok(None);
        }
        if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR(title.as_ptr())) } {
            let mut process_id = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut process_id));
            }
            if process_id != 0 {
                unsafe {
                    let _ = AllowSetForegroundWindow(process_id);
                }
            }
            unsafe {
                PostMessageW(
                    Some(hwnd),
                    DESKTOP_ACTIVATION_MESSAGE,
                    WPARAM(usize::from(override_requested)),
                    LPARAM(0),
                )
            }
            .map_err(|e| e.to_string())?;
            return Ok(None);
        }
        if Instant::now() >= deadline {
            return Err("An XMic desktop instance owns the application lock, but its window is not ready to activate. Wait for startup to finish, or exit the existing XMic from its tray and try again. The audio helper is not a second desktop instance.".into());
        }
        // Recheck ownership as well as readiness: an initializing owner may have exited.
        std::thread::sleep(Duration::from_millis(25));
    }
}

pub fn show_main_window(window: &gpui::Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Win32(handle) = handle.as_raw()
    {
        reveal_native_window(windows::Win32::Foundation::HWND(handle.hwnd.get() as *mut _));
    }
    window.activate_window();
}

fn reveal_native_window(hwnd: windows::Win32::Foundation::HWND) {
    unsafe {
        let _ = ShowWindow(
            hwnd,
            if IsIconic(hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_SHOW
            },
        );
    }
}

pub fn open_link(url: &str) -> Result<(), String> {
    if ![
        "https://github.com/mengshouer/XMic",
        "https://vb-audio.com/Cable/",
        "https://www.mozilla.org/MPL/2.0/",
    ]
    .contains(&url)
    {
        return Err("External link is not allowlisted".into());
    }
    Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .creation_flags(0x08000000)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}
pub fn error(message: &str) {
    xmic_platform_windows::show_error_dialog("XMic", message, false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    };
    use windows::Win32::{
        Foundation::{HINSTANCE, HWND, LRESULT},
        System::LibraryLoader::GetModuleHandleW,
    };

    fn names() -> (String, String, String) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = format!(
            "xmic-instance-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        (
            format!("{id}-mutex"),
            format!("{id}-class"),
            format!("{id}-window"),
        )
    }
    fn identity(names: &(String, String, String)) -> InstanceIdentity<'_> {
        InstanceIdentity {
            mutex: &names.0,
            tray_class: &names.1,
            tray_title: &names.2,
        }
    }

    struct TestWindow {
        ready: mpsc::Receiver<isize>,
        wake: mpsc::Receiver<(usize, isize)>,
        hwnd: Option<isize>,
        worker: Option<std::thread::JoinHandle<()>>,
    }
    impl TestWindow {
        fn start(class: String, title: String, delay: Duration) -> Self {
            let (ready_tx, ready) = mpsc::sync_channel(1);
            let (wake_tx, wake) = mpsc::sync_channel(1);
            let worker = std::thread::spawn(move || {
                std::thread::sleep(delay);
                let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
                let class = wide(&class);
                let title = wide(&title);
                let module = unsafe { GetModuleHandleW(None) }.unwrap();
                let description = WNDCLASSW {
                    lpfnWndProc: Some(test_window_proc),
                    hInstance: HINSTANCE(module.0),
                    lpszClassName: PCWSTR(class.as_ptr()),
                    ..Default::default()
                };
                assert_ne!(unsafe { RegisterClassW(&description) }, 0);
                let mut sender = Box::new(wake_tx);
                let hwnd = unsafe {
                    CreateWindowExW(
                        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                        PCWSTR(class.as_ptr()),
                        PCWSTR(title.as_ptr()),
                        WS_OVERLAPPED,
                        0,
                        0,
                        0,
                        0,
                        None,
                        None,
                        Some(HINSTANCE(module.0)),
                        Some((&mut *sender as *mut mpsc::SyncSender<(usize, isize)>).cast()),
                    )
                }
                .unwrap();
                if ready_tx.send(hwnd.0 as isize).is_err() {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    return;
                }
                let mut msg = MSG::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
                    unsafe {
                        DispatchMessageW(&msg);
                    }
                }
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                drop(sender);
            });
            Self {
                ready,
                wake,
                hwnd: None,
                worker: Some(worker),
            }
        }
        fn wait_ready(&mut self) {
            if self.hwnd.is_none() {
                self.hwnd = Some(self.ready.recv_timeout(Duration::from_secs(7)).unwrap());
            }
        }
    }
    impl Drop for TestWindow {
        fn drop(&mut self) {
            if self.hwnd.is_none() {
                self.hwnd = self.ready.recv_timeout(Duration::from_secs(7)).ok();
            }
            if let Some(hwnd) = self.hwnd {
                unsafe {
                    let _ =
                        PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }
    unsafe extern "system" fn test_window_proc(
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
        match msg {
            DESKTOP_ACTIVATION_MESSAGE => {
                let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }
                    as *const mpsc::SyncSender<(usize, isize)>;
                if !pointer.is_null() {
                    let _ = unsafe { &*pointer }.try_send((wparam.0, lparam.0));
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
                unsafe {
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

    #[test]
    fn secondary_waits_for_a_slow_starting_primary_past_three_seconds() {
        let names = names();
        let id = identity(&names);
        let primary = primary_instance_for(id, false, false, Duration::from_secs(1)).unwrap();
        assert!(primary.is_some());
        let window = TestWindow::start(names.1.clone(), names.2.clone(), Duration::from_secs(4));
        let started = Instant::now();
        assert!(
            primary_instance_for(id, false, false, INSTANCE_READY_TIMEOUT)
                .unwrap()
                .is_none()
        );
        assert!(started.elapsed() >= Duration::from_secs(3));
        assert_eq!(
            window.wake.recv_timeout(Duration::from_secs(2)).unwrap(),
            (0, 0)
        );
    }

    #[test]
    fn ordinary_secondary_launch_is_forwarded_without_override_warning() {
        let names = names();
        let id = identity(&names);
        let primary = primary_instance_for(id, false, false, Duration::from_secs(1)).unwrap();
        assert!(primary.is_some());
        let mut window = TestWindow::start(names.1.clone(), names.2.clone(), Duration::ZERO);
        window.wait_ready();
        assert!(
            primary_instance_for(id, false, false, Duration::from_secs(1))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            window.wake.recv_timeout(Duration::from_secs(2)).unwrap(),
            (0, 0)
        );
    }

    #[test]
    fn secondary_can_take_ownership_if_the_starting_primary_exits() {
        let names = names();
        let owned = (names.0.clone(), names.1.clone(), names.2.clone());
        let (ready_tx, ready) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            let guard =
                primary_instance_for(identity(&owned), false, false, Duration::from_secs(1))
                    .unwrap();
            assert!(guard.is_some());
            ready_tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(150));
            drop(guard);
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            primary_instance_for(identity(&names), false, false, Duration::from_secs(2))
                .unwrap()
                .is_some()
        );
        worker.join().unwrap();
    }

    #[test]
    fn autostart_does_not_wait_for_or_wake_an_existing_desktop() {
        let names = names();
        let id = identity(&names);
        let primary = primary_instance_for(id, false, false, Duration::from_secs(1)).unwrap();
        assert!(primary.is_some());
        let started = Instant::now();
        assert!(
            primary_instance_for(id, false, true, Duration::from_secs(1))
                .unwrap()
                .is_none()
        );
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn activation_explicitly_reveals_an_already_hidden_window() {
        let names = names();
        let mut window = TestWindow::start(names.1, names.2, Duration::ZERO);
        window.wait_ready();
        let hwnd = HWND(window.hwnd.unwrap() as *mut _);
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
        reveal_native_window(hwnd);
        assert!(unsafe { IsWindowVisible(hwnd) }.as_bool());
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
        reveal_native_window(hwnd);
        assert!(unsafe { IsWindowVisible(hwnd) }.as_bool());
    }

    #[test]
    fn activation_restores_a_minimized_window() {
        let names = names();
        let mut window = TestWindow::start(names.1, names.2, Duration::ZERO);
        window.wait_ready();
        let hwnd = HWND(window.hwnd.unwrap() as *mut _);
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
        assert!(unsafe { IsIconic(hwnd) }.as_bool());
        reveal_native_window(hwnd);
        assert!(unsafe { IsWindowVisible(hwnd) }.as_bool());
        assert!(!unsafe { IsIconic(hwnd) }.as_bool());
    }

    #[test]
    fn override_launch_is_forwarded_as_a_warning_even_with_autostart() {
        let names = names();
        let id = identity(&names);
        let primary = primary_instance_for(id, false, false, Duration::from_secs(1)).unwrap();
        assert!(primary.is_some());
        let mut window = TestWindow::start(names.1.clone(), names.2.clone(), Duration::ZERO);
        window.wait_ready();
        assert!(
            primary_instance_for(id, true, true, Duration::from_secs(1))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            window.wake.recv_timeout(Duration::from_secs(2)).unwrap(),
            (1, 0)
        );
    }
}
