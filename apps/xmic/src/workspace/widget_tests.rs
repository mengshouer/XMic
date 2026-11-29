//! Owned native widget integration. Nothing in this module is present in shipping builds.
use super::{
    ApplicationCommand, ApplicationSnapshot, Language, ThemePreference, UiPreferences, Workspace,
    fixture_evidence,
};
use gpui::{
    AnyWindowHandle, Application, Bounds, Keystroke, Modifiers, Timer, TitlebarOptions, Window,
    WindowBounds, WindowOptions, prelude::*, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::VecDeque,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use xmic_app_runtime::service::CommandResult;

const APPLY_FAILURE: &str = "Synthetic asynchronous Apply failure (command 41)";
const NATIVE_TEST: &str = "workspace::widget_tests::native_numeric_copy_async_apply_owned_widgets";

#[derive(Default)]
pub(super) struct FixtureClipboard {
    text: Option<String>,
    writes: Vec<String>,
    reads: usize,
}
impl FixtureClipboard {
    pub(super) fn write(&mut self, text: String) {
        self.text = Some(text.clone());
        self.writes.push(text);
    }
    pub(super) fn read(&mut self) -> Option<String> {
        self.reads += 1;
        self.text.clone()
    }
}

struct SyntheticExecutor {
    next_id: u64,
    commands: VecDeque<(u64, Instant, ApplicationCommand)>,
    results: VecDeque<ApplicationSnapshot>,
    accepted: Vec<Value>,
    published: Vec<Value>,
    delivered: Vec<u64>,
}
impl SyntheticExecutor {
    fn new() -> Self {
        Self {
            next_id: 40,
            commands: VecDeque::new(),
            results: VecDeque::new(),
            accepted: vec![],
            published: vec![],
            delivered: vec![],
        }
    }
    fn dispatch(&mut self, command: ApplicationCommand) -> u64 {
        assert!(self.commands.len() < 8, "bounded synthetic command queue");
        let ApplicationCommand::Apply(settings) = &command else {
            panic!("this fixture accepts only Apply; no service fallback");
        };
        self.next_id += 1;
        self.accepted
            .push(json!({"id":self.next_id,"settings":settings}));
        self.commands
            .push_back((self.next_id, Instant::now(), command));
        self.next_id
    }
    fn poll(&mut self, applied: &ApplicationSnapshot, now: Instant) -> Option<ApplicationSnapshot> {
        if let Some(snapshot) = self.results.pop_front() {
            self.delivered.push(snapshot.completed_command);
            return Some(snapshot);
        }
        if self.commands.front().is_some_and(|(_, at, _)| {
            now.saturating_duration_since(*at) >= Duration::from_millis(2500)
        }) {
            let (id, _, _) = self.commands.pop_front().unwrap();
            let mut failed = applied.clone();
            failed.completed_command = id;
            failed.command_error = Some(APPLY_FAILURE.into());
            failed.command_results.push_back(CommandResult {
                id: id - 1,
                error: Some("An unrelated older result".into()),
            });
            failed.command_results.push_back(CommandResult {
                id,
                error: Some(APPLY_FAILURE.into()),
            });
            self.published.push(json!({"completedCommand":id,"results":failed.command_results.iter().map(|r|json!({"id":r.id,"error":r.error})).collect::<Vec<_>>()}));
            self.results.push_back(failed);
        }
        None
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyboardRequest {
    sequence: u64,
    process_id: u32,
    hwnd: u64,
    expected_focus: String,
    key: String,
    control: bool,
}
impl KeyboardRequest {
    fn keystroke(&self) -> Keystroke {
        Keystroke {
            key: self.key.clone(),
            modifiers: Modifiers {
                control: self.control,
                ..Default::default()
            },
            key_char: None,
        }
    }
}

pub(super) struct NativeFixture {
    directory: PathBuf,
    pub(super) clipboard: FixtureClipboard,
    executor: SyntheticExecutor,
    frame_id: u64,
    input_sequence: u64,
    input_ack: Value,
}
impl NativeFixture {
    fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            clipboard: Default::default(),
            executor: SyntheticExecutor::new(),
            frame_id: 0,
            input_sequence: 0,
            input_ack: Value::Null,
        }
    }
    pub(super) fn dispatch(&mut self, command: ApplicationCommand) -> u64 {
        self.executor.dispatch(command)
    }
    pub(super) fn poll(&mut self, applied: &ApplicationSnapshot) -> Option<ApplicationSnapshot> {
        self.executor.poll(applied, Instant::now())
    }
    fn take_input(
        &self,
        hwnd: u64,
        focus: Option<&str>,
    ) -> Result<Option<KeyboardRequest>, String> {
        let path = self.directory.join("keyboard-request.json");
        if !path.exists() {
            return Ok(None);
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        if bytes.len() > 2048 {
            return Err("oversized keyboard request".into());
        }
        let request: KeyboardRequest = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if !self.valid_input(&request, hwnd, focus) {
            return Err("keyboard sequence, ownership, focus or whitelist mismatch".into());
        }
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
        Ok(Some(request))
    }
    fn valid_input(&self, request: &KeyboardRequest, hwnd: u64, focus: Option<&str>) -> bool {
        request.sequence == self.input_sequence + 1
            && request.process_id == std::process::id()
            && request.hwnd == hwnd
            && focus == Some(request.expected_focus.as_str())
            && request.expected_focus.starts_with("number/dsp/")
            && request.control
            && ["a", "c", "x", "v"].contains(&request.key.as_str())
    }
    fn acknowledge_input(&mut self, request: KeyboardRequest) {
        self.input_sequence = request.sequence;
        self.input_ack = json!({"sequence":request.sequence,"key":request.key,"phase":"Down","control":true,"focus":request.expected_focus,"method":"owned Window::dispatch_keystroke"});
    }
}

fn focus_target(workspace: &Workspace, window: &Window) -> Option<String> {
    workspace
        .focuses
        .borrow()
        .iter()
        .find(|(_, focus)| focus.is_focused(window))
        .map(|(id, _)| id.to_string())
}
fn hwnd(window: &Window) -> u64 {
    match HasWindowHandle::window_handle(window).unwrap().as_raw() {
        RawWindowHandle::Win32(handle) => handle.hwnd.get() as u64,
        _ => unreachable!("Windows native fixture"),
    }
}
fn save(path: &Path, value: &Value) {
    std::fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

impl Workspace {
    pub(super) fn record_widget_fixture_frame(&mut self, window: &Window) {
        let focus = focus_target(self, window);
        if let Some(fixture) = &mut self.widget_fixture {
            fixture.frame_id += 1;
            fixture_evidence::native_test_frame(
                fixture.directory.join("live.geometry.json"),
                json!({
                    "frameId":fixture.frame_id,"processId":std::process::id(),"hwnd":hwnd(window),"focus":focus,
                    "pending":self.pending,"error":self.error,"appliedSettings":self.snapshot.as_ref().map(|s|&s.engine.settings),
                    "completedCommand":self.snapshot.as_ref().map(|s|s.completed_command),
                    "editing":self.editing.as_ref().map(|e|json!({"path":e.path,"text":e.text,"cursor":e.cursor,"selectAll":e.selected_text()==Some(e.text.as_str()),"selectionStart":e.selection_range().start,"selectionEnd":e.selection_range().end})),
                    "clipboard":{"text":fixture.clipboard.text,"writes":fixture.clipboard.writes,"reads":fixture.clipboard.reads,"osAccesses":0},
                    "executor":{"accepted":fixture.executor.accepted,"queuedCommands":fixture.executor.commands.len(),"queuedResults":fixture.executor.results.len(),"published":fixture.executor.published,"delivered":fixture.executor.delivered},
                    "inputAck":fixture.input_ack,"backendStarted":false,"trayStarted":false
                }),
            );
        }
    }
    fn finish_widget_fixture(&self) -> Result<Value, String> {
        let fixture = self.widget_fixture.as_ref().unwrap();
        let exact_draft = fixture.executor.accepted.first().map(|v| &v["settings"])
            == Some(&self.settings_value());
        let copied = fixture.clipboard.text.as_deref() == Some(self.report().as_str());
        if fixture.executor.accepted.len() != 1
            || fixture.executor.published.len() != 1
            || fixture.executor.delivered != [41]
            || self.pending.is_some()
            || self.error.as_deref() != Some(APPLY_FAILURE)
            || !self.draft.dirty
            || !exact_draft
            || self.editing.is_some()
            || !copied
            || fixture.clipboard.writes.len() < 3
            || fixture.clipboard.reads == 0
        {
            return Err("native fixture final Apply/clipboard/draft assertions failed".into());
        }
        Ok(
            json!({"status":"passed","nativeTest":NATIVE_TEST,"processId":std::process::id(),
            "frameId":fixture.frame_id,"inputSequence":fixture.input_sequence,"exactDraftRetained":exact_draft,
            "pending":self.pending,"error":self.error,"dirty":self.draft.dirty,"settings":self.settings_value(),
            "accepted":fixture.executor.accepted,"published":fixture.executor.published,"delivered":fixture.executor.delivered,
            "clipboardWrites":fixture.clipboard.writes,"clipboardReads":fixture.clipboard.reads,"osClipboardAccesses":0,
            "backendStarted":false,"trayStarted":false}),
        )
    }
}

#[test]
fn fixture_clipboards_and_command_queues_are_isolated() {
    let mut first = NativeFixture::new(PathBuf::from("first-unused"));
    let mut second = NativeFixture::new(PathBuf::from("second-unused"));
    first.clipboard.write("isolated".into());
    assert_eq!(first.clipboard.read().as_deref(), Some("isolated"));
    assert_eq!(second.clipboard.read(), None);
    let id = first.dispatch(ApplicationCommand::Apply(Box::default()));
    assert_eq!(id, 41);
    assert!(second.executor.commands.is_empty());
    assert!(second.executor.accepted.is_empty());
}

#[test]
fn modifier_queue_rejects_wrong_order_identity_focus_and_key() {
    let mut fixture = NativeFixture::new(PathBuf::from("unused"));
    let focus = "number/dsp/agc2/fixedGainDb";
    let mut request: KeyboardRequest = serde_json::from_value(json!({"sequence":1,
        "process_id":std::process::id(),"hwnd":7,"expected_focus":focus,
        "key":"a","control":true}))
    .unwrap();
    assert!(fixture.valid_input(&request, 7, Some(focus)));
    assert!(!fixture.valid_input(&request, 8, Some(focus)));
    assert!(!fixture.valid_input(&request, 7, Some("different focus")));
    request.process_id += 1;
    assert!(!fixture.valid_input(&request, 7, Some(focus)));
    request.process_id = std::process::id();
    request.sequence = 2;
    assert!(!fixture.valid_input(&request, 7, Some(focus)));
    request.sequence = 1;
    request.key = "enter".into();
    assert!(!fixture.valid_input(&request, 7, Some(focus)));
    request.key = "a".into();
    fixture.acknowledge_input(request.clone());
    assert!(!fixture.valid_input(&request, 7, Some(focus)));
    request.sequence = 2;
    assert!(fixture.valid_input(&request, 7, Some(focus)));
    assert!(
        serde_json::from_value::<KeyboardRequest>(json!({"sequence":1,"process_id":1,"hwnd":1,
        "expected_focus":focus,"key":"a","phase":"down","control":true,"action":"Apply"}))
        .is_err()
    );
}

#[test]
#[ignore = "requires an interactive Windows desktop, XMIC_NATIVE_FIXTURE_DIR and a native fixture driver; never a headless CI pass"]
fn native_numeric_copy_async_apply_owned_widgets() {
    let output_root = std::env::var_os("XMIC_NATIVE_FIXTURE_DIR")
        .map(PathBuf::from)
        .expect("set XMIC_NATIVE_FIXTURE_DIR to the native fixture driver's output directory");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = output_root.join(format!("native-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let result: Rc<RefCell<Option<Result<Value, String>>>> = Rc::new(RefCell::new(None));
    let finished = result.clone();
    let report_dir = directory.clone();
    Application::new().with_assets(crate::assets::Assets).run(move |cx| {
        let window = cx.open_window(WindowOptions {
            titlebar: Some(TitlebarOptions { title: Some("XMic isolated numeric/copy/Apply test".into()), ..Default::default() }),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(800.), px(600.)), cx))),
            window_min_size: Some(size(px(720.), px(520.))), ..Default::default()
        }, |window, cx| {
            let view = cx.new(|cx| {
                let mut view = Workspace::new(Arc::new(Mutex::new(None)), UiPreferences {
                    language: Language::English, theme: ThemePreference::Dark,
                }, cx);
                // Install the sink before rendering or delivering any copy/paste event.
                view.widget_fixture = Some(NativeFixture::new(directory.clone()));
                view.use_fixture();
                let snapshot = view.snapshot.as_mut().unwrap();
                snapshot.diagnostics["dataDirectory"] = json!("C:\\private-fixture-path\\data");
                snapshot.diagnostics["runtimeDirectory"] = json!("C:\\private-fixture-path\\runtime");
                snapshot.engine.dsp_validation.error = Some("C:\\private-fixture-error\\custom.dll".into());
                view.fixture_view("processing", "agc2");
                view
            });
            view.read(cx).focus_root(window);
            save(&output_root.join("native-launch.json"), &json!({"nativeTest":NATIVE_TEST,
                "processId":std::process::id(),"hwnd":hwnd(window),"directory":directory,
                "executable":std::env::current_exe().unwrap(),"backendStarted":false,"trayStarted":false}));
            view
        }).expect("owned fixture window");
        let any: AnyWindowHandle = window.into();
        cx.spawn(async move |cx| {
            let started = Instant::now();
            loop {
                Timer::after(Duration::from_millis(30)).await;
                let step = any.update(cx, |root, window, cx| -> Result<Option<Value>, String> {
                    let view = root.downcast::<Workspace>().map_err(|_| "unexpected fixture view")?;
                    let input = view.update(cx, |view, cx| {
                        view.tick(true, cx);
                        view.widget_fixture.as_ref().unwrap().take_input(hwnd(window), focus_target(view, window).as_deref())
                    })?;
                    if let Some(request) = input {
                        window.dispatch_keystroke(request.keystroke(), cx);
                        view.update(cx, |view, cx| {
                            view.widget_fixture.as_mut().unwrap().acknowledge_input(request);
                            cx.notify();
                        });
                    }
                    view.update(cx, |view, _| {
                        if view.widget_fixture.as_ref().unwrap().directory.join("driver-complete.json").exists() {
                            view.finish_widget_fixture().map(Some)
                        } else if started.elapsed() > Duration::from_secs(150) {
                            Err("owned driver did not finish within 150 seconds".into())
                        } else { Ok(None) }
                    })
                });
                match step {
                    Ok(Ok(None)) => {},
                    Ok(Ok(Some(value))) => { *finished.borrow_mut() = Some(Ok(value)); break; },
                    Ok(Err(error)) => { *finished.borrow_mut() = Some(Err(error)); break; },
                    Err(error) => { *finished.borrow_mut() = Some(Err(error.to_string())); break; },
                }
            }
            let _ = cx.update(|cx| cx.quit());
        }).detach();
    });
    let result = result.borrow_mut().take().expect("fixture completed");
    match result {
        Ok(value) => save(&report_dir.join("rust-result.json"), &value),
        Err(error) => {
            save(
                &report_dir.join("rust-result.json"),
                &json!({"status":"failed","error":error}),
            );
            panic!("{error}");
        }
    }
}
