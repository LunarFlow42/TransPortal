//! Side effects of capture orchestration. Services retain all state and guards;
//! this port only supplies the application, queues and native observations.
use super::monitor::{MonitorService, MonitorUpdate};
use super::region::{RegionSelection, RegionService};
use super::{OCR_EVENT, OcrEvent, OcrService};
use crate::platform::window::WindowOps;
use crate::platform::{PlatformWindow, capabilities};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

pub(super) type CaptureTask = Box<dyn FnOnce(Arc<dyn CaptureHost>) + Send>;
pub(super) type CaptureFailure = Box<dyn FnOnce(Arc<dyn CaptureHost>, String) + Send>;
pub(super) type MonitorTask = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

pub(super) struct UiTaskReceipt {
    result: std::sync::mpsc::Receiver<Result<(), String>>,
    host: Arc<dyn CaptureHost>,
}

impl UiTaskReceipt {
    /// Blocking worker only; a UI/native callback must never wait for its own drain.
    pub fn wait(self) -> Result<(), String> {
        if self.host.region().ui.running_here() {
            return Err("cannot wait for a UI task from its own drain".into());
        }
        self.result.recv().unwrap_or_else(|error| {
            Err(format!(
                "UI task lost its completion acknowledgement: {error}"
            ))
        })
    }
}

struct UiEntry {
    run: Option<CaptureTask>,
    failed: Option<CaptureFailure>,
    complete: Option<std::sync::mpsc::Sender<Result<(), String>>>,
}

impl UiEntry {
    fn execute(mut self, host: Arc<dyn CaptureHost>) {
        let callback = host.region().ui.callback_scope();
        (self.run.take().expect("UI task body already consumed"))(host.clone());
        let _ = self
            .complete
            .take()
            .expect("UI task replied twice")
            .send(Ok(()));
        // The unused failure closure may own reentrant destructors too. Drop it
        // before leaving the callback scope, including on the success path.
        drop(self);
        drop(callback);
    }

    fn reject(mut self, host: Arc<dyn CaptureHost>, error: String) {
        let callback = host.region().ui.callback_scope();
        drop(self.run.take());
        (self
            .failed
            .take()
            .expect("UI failure handler already consumed"))(host.clone(), error.clone());
        let _ = self
            .complete
            .take()
            .expect("UI task replied twice")
            .send(Err(error));
        drop(self);
        drop(callback);
    }
}

#[derive(Default)]
struct UiQueue {
    tasks: VecDeque<UiEntry>,
    scheduled: bool,
    running: Option<std::thread::ThreadId>,
}

impl UiQueue {
    fn enqueue(
        &mut self,
        task: CaptureTask,
        failed: CaptureFailure,
        complete: std::sync::mpsc::Sender<Result<(), String>>,
    ) -> bool {
        self.tasks.push_back(UiEntry {
            run: Some(task),
            failed: Some(failed),
            complete: Some(complete),
        });
        let owns_dispatch = !self.scheduled;
        self.scheduled = true;
        owns_dispatch
    }

    fn take_next(&mut self) -> Option<UiEntry> {
        let entry = self.tasks.pop_front();
        if entry.is_some() {
            self.running = Some(std::thread::current().id());
        } else {
            self.running = None;
            self.scheduled = false;
        }
        entry
    }

    fn finish_task(&mut self) {
        self.running = None;
    }

    fn detach_failed(&mut self) -> Vec<UiEntry> {
        let rejected = self.tasks.drain(..).collect();
        self.scheduled = false;
        rejected
    }
}

#[derive(Default)]
pub(super) struct CaptureUi(Mutex<UiQueue>);

thread_local! {
    static CAPTURE_CALLBACKS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}
struct CaptureCallback(usize);
impl Drop for CaptureCallback {
    fn drop(&mut self) {
        CAPTURE_CALLBACKS.with_borrow_mut(|stack| assert_eq!(stack.pop(), Some(self.0)));
    }
}

impl CaptureUi {
    fn callback_scope(&self) -> CaptureCallback {
        let key = std::ptr::from_ref(self) as usize;
        CAPTURE_CALLBACKS.with_borrow_mut(|stack| stack.push(key));
        CaptureCallback(key)
    }

    pub fn running_here(&self) -> bool {
        CAPTURE_CALLBACKS.with_borrow(|stack| stack.contains(&(std::ptr::from_ref(self) as usize)))
            || self.0.lock().unwrap().running == Some(std::thread::current().id())
    }
}

/// `run_on_main_thread` may execute immediately. Nested native callbacks can
/// enqueue capture effects, but must finish before those effects are drained.
/// No service/queue lock is held while dispatching or invoking a task.
pub(super) fn post_capture_ui(
    host: Arc<dyn CaptureHost>,
    task: CaptureTask,
) -> Result<UiTaskReceipt, String> {
    post_capture_ui_with_failure(
        host,
        task,
        Box::new(|_, error| eprintln!("[capture-ui] {error}")),
    )
}

pub(super) fn post_capture_ui_with_failure(
    host: Arc<dyn CaptureHost>,
    task: CaptureTask,
    failed: CaptureFailure,
) -> Result<UiTaskReceipt, String> {
    let (complete, received) = std::sync::mpsc::channel();
    let owns_dispatch = host
        .region()
        .ui
        .0
        .lock()
        .unwrap()
        .enqueue(task, failed, complete);
    if !owns_dispatch {
        #[cfg(test)]
        host.checkpoint("CoalescedUi");
        return Ok(UiTaskReceipt {
            result: received,
            host,
        });
    }
    #[cfg(test)]
    host.checkpoint("CaptureUiQueued");
    let result = host.post_ui(Box::new(move |host| {
        loop {
            let task = {
                let mut queue = host.region().ui.0.lock().unwrap();
                match queue.take_next() {
                    Some(task) => task,
                    None => return,
                }
            };
            task.execute(host.clone());
            host.region().ui.0.lock().unwrap().finish_task();
        }
    }));
    if let Err(error) = &result {
        let rejected = host.region().ui.0.lock().unwrap().detach_failed();
        // Failure handlers may enqueue a new batch. Never invoke them while
        // holding UiQueue, or clear tasks submitted by their reentrant work.
        for task in rejected {
            task.reject(host.clone(), error.clone());
        }
    }
    match result {
        Ok(()) => Ok(UiTaskReceipt {
            result: received,
            host,
        }),
        Err(error) => Err(error),
    }
}

#[async_trait::async_trait]
pub(super) trait CaptureHost: Send + Sync {
    fn spawn_monitor(&self, task: MonitorTask);
    fn monitor_provider(
        &self,
        options: &super::monitor::MonitorOptions,
    ) -> Arc<dyn crate::core::translation::Translator> {
        crate::core::translation::create(&options.provider, options.openai_config.clone())
    }
    async fn monitor_capture(
        &self,
        region: crate::platform::desktop::ScreenRect,
    ) -> Result<image::RgbaImage, String>;
    async fn monitor_recognize(
        &self,
        image: image::RgbaImage,
        cancel: super::picture::Cancellation,
    ) -> Result<(super::picture::OcrPicture, String, u64), String>;
    async fn monitor_delay(&self, duration: std::time::Duration) {
        tokio::time::sleep(duration).await;
    }
    fn ocr(&self) -> &OcrService;
    fn monitor(&self) -> &MonitorService;
    fn region(&self) -> &RegionService;
    fn desktop(&self) -> Arc<dyn crate::platform::desktop::DesktopCapture> {
        self.region().desktop()
    }
    fn native_app(&self) -> Result<&AppHandle, String>;
    fn screen_capture_supported(&self) -> bool;
    fn post_ui(&self, task: CaptureTask) -> Result<(), String>;
    fn post_delayed_ui(&self, task: CaptureTask);
    fn spawn_capture(&self, task: CaptureTask);
    fn emit_ocr(&self, event: &OcrEvent);
    fn emit_notice(&self, message: &str) {
        if let Ok(app) = self.native_app() {
            let _ = app.emit_to("shell", "transportal://notice", message);
        }
    }
    fn emit_monitor(&self, event: &MonitorUpdate);
    fn foreground(&self) -> Option<usize>;
    fn restore_foreground(&self, window: usize);
    fn hide_shell(&self);
    fn show_shell(&self);
    fn exclude_windows(&self, enabled: bool) -> Result<(), String>;
    fn stage_selector(&self, selection: &RegionSelection) -> Result<(), String>;
    fn show_selector(&self) -> Result<(), String>;
    fn hide_selector(&self);
    #[cfg(test)]
    fn checkpoint(&self, _step: &str) {}
}

struct TauriCaptureHost(AppHandle);

pub(super) fn tauri_host(app: &AppHandle) -> Arc<dyn CaptureHost> {
    Arc::new(TauriCaptureHost(app.clone()))
}

#[async_trait::async_trait]
impl CaptureHost for TauriCaptureHost {
    fn spawn_monitor(&self, task: MonitorTask) {
        tauri::async_runtime::spawn(task);
    }
    async fn monitor_capture(
        &self,
        region: crate::platform::desktop::ScreenRect,
    ) -> Result<image::RgbaImage, String> {
        let desktop = self.desktop();
        tauri::async_runtime::spawn_blocking(move || desktop.capture(region))
            .await
            .map_err(|e| e.to_string())?
    }
    async fn monitor_recognize(
        &self,
        image: image::RgbaImage,
        cancel: super::picture::Cancellation,
    ) -> Result<(super::picture::OcrPicture, String, u64), String> {
        let app = self.0.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let input = super::OcrImage {
                width: image.width(),
                height: image.height(),
                rgba: image.as_raw(),
            };
            let (result, engine, elapsed) =
                app.state::<OcrService>().recognize_frame(input, &cancel)?;
            Ok((
                super::picture::OcrPicture::new(input, result.blocks)?,
                engine,
                elapsed,
            ))
        })
        .await
        .map_err(|e| e.to_string())?
    }
    fn ocr(&self) -> &OcrService {
        self.0.state::<OcrService>().inner()
    }
    fn monitor(&self) -> &MonitorService {
        self.0.state::<MonitorService>().inner()
    }
    fn region(&self) -> &RegionService {
        self.0.state::<RegionService>().inner()
    }
    fn native_app(&self) -> Result<&AppHandle, String> {
        Ok(&self.0)
    }
    fn screen_capture_supported(&self) -> bool {
        capabilities().screen_capture
    }
    fn post_ui(&self, task: CaptureTask) -> Result<(), String> {
        let host = tauri_host(&self.0);
        self.0
            .run_on_main_thread(move || task(host))
            .map_err(|error| error.to_string())
    }
    fn post_delayed_ui(&self, task: CaptureTask) {
        let host = tauri_host(&self.0);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
            let _ = host.post_ui(task);
        });
    }
    fn spawn_capture(&self, task: CaptureTask) {
        let host = tauri_host(&self.0);
        tauri::async_runtime::spawn_blocking(move || task(host));
    }
    fn emit_ocr(&self, event: &OcrEvent) {
        let _ = self.0.emit_to("shell", OCR_EVENT, event);
    }
    fn emit_monitor(&self, event: &MonitorUpdate) {
        let _ = self
            .0
            .emit_to("shell", super::monitor::MONITOR_EVENT, event);
    }
    fn foreground(&self) -> Option<usize> {
        PlatformWindow::get_foreground_window()
    }
    fn restore_foreground(&self, window: usize) {
        PlatformWindow::restore_foreground_window(window);
    }
    fn hide_shell(&self) {
        crate::core::shell::hide_now(&self.0);
    }
    fn show_shell(&self) {
        crate::core::shortcut::show_shell(&self.0);
    }
    fn exclude_windows(&self, enabled: bool) -> Result<(), String> {
        self.region().exclude_windows(&self.0, enabled)
    }
    fn stage_selector(&self, selection: &RegionSelection) -> Result<(), String> {
        RegionService::stage_selector(&self.0, selection)
    }
    fn show_selector(&self) -> Result<(), String> {
        RegionService::show_selector(&self.0)
    }
    fn hide_selector(&self) {
        RegionService::hide_window(&self.0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) enum CaptureFeature {
    Ocr,
    Monitor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct CaptureTicket {
    pub epoch: u64,
    pub feature: CaptureFeature,
    pub id: u64,
}

#[derive(Default)]
pub(super) struct CaptureControl {
    epoch: u64,
    pub current: Option<CaptureTicket>,
}

impl CaptureControl {
    pub fn begin(&mut self, feature: CaptureFeature, id: u64) -> CaptureTicket {
        self.epoch += 1;
        let ticket = CaptureTicket {
            epoch: self.epoch,
            feature,
            id,
        };
        self.current = Some(ticket);
        ticket
    }
    pub fn invalidate(&mut self, feature: CaptureFeature, id: u64) -> Option<CaptureTicket> {
        if self
            .current
            .is_some_and(|ticket| ticket.feature == feature && ticket.id == id)
        {
            Some(self.begin(feature, id))
        } else {
            None
        }
    }
    pub fn accepts(&self, ticket: CaptureTicket) -> bool {
        self.current == Some(ticket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ocr::OcrMode;
    use crate::core::ocr::assets::OnnxAssets;
    use crate::core::ocr::monitor::MonitorOptions;
    use crate::core::ocr::picture::Cancellation;
    use crate::core::ocr::region::{RegionPurpose, confirm_on};
    use crate::platform::desktop::{DesktopCapture, ScreenRect};
    use std::collections::VecDeque;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    };
    use std::time::Duration;

    const TIMEOUT: Duration = Duration::from_secs(5);

    struct Engine;
    impl super::super::OcrEngine for Engine {
        fn id(&self) -> &'static str {
            "test-capture"
        }
        fn info(&self) -> Result<super::super::OcrEngineInfo, String> {
            Ok(super::super::OcrEngineInfo {
                id: self.id().into(),
                label: "test engine".into(),
                languages: vec![],
                available: true,
                error: None,
            })
        }
        fn recognize(
            &self,
            input: super::super::OcrImage<'_>,
            _: Option<&str>,
        ) -> Result<super::super::RecognizedText, String> {
            input.validate()?;
            Ok(super::super::RecognizedText {
                text: "sample".into(),
                language: "en".into(),
                blocks: vec![super::super::picture::OcrBlock {
                    id: 0,
                    text: "sample".into(),
                    x: 0.,
                    y: 0.,
                    width: 2.,
                    height: 2.,
                }],
            })
        }
    }

    struct Provider(std::sync::Weak<Host>);
    #[async_trait::async_trait]
    impl crate::core::translation::Translator for Provider {
        async fn translate(
            &self,
            query: &crate::core::translation::TranslateQuery,
        ) -> Result<
            crate::core::translation::TranslateResult,
            crate::core::translation::ProviderError,
        > {
            let host = self.0.upgrade().unwrap();
            host.provider_calls.fetch_add(1, Ordering::SeqCst);
            host.checkpoint("MonitorProvider");
            if host.fail_provider.swap(false, Ordering::SeqCst) {
                return Err(crate::core::translation::ProviderError::Execution(
                    "injected provider failure".into(),
                ));
            }
            Ok(crate::core::translation::TranslateResult {
                original_text: query.text.clone(),
                translated_text: "translated".into(),
                detected_source_lang: Some("en".into()),
                target_lang: "ja".into(),
                provider_name: "test".into(),
                details: None,
            })
        }
    }

    struct Desktop {
        fail: AtomicBool,
    }
    impl DesktopCapture for Desktop {
        fn bounds(&self) -> Result<ScreenRect, String> {
            Ok(ScreenRect {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
            })
        }
        fn capture(&self, _: ScreenRect) -> Result<image::RgbaImage, String> {
            if self.fail.swap(false, Ordering::SeqCst) {
                Err("injected capture failure".into())
            } else {
                Ok(image::RgbaImage::new(2, 2))
            }
        }
        fn exclude(&self, _: &tauri::WebviewWindow, _: bool) -> Result<(), String> {
            unreachable!("no real window in tests")
        }
    }

    struct Host {
        this: std::sync::Weak<Host>,
        inline_ui: AtomicBool,
        reentry: Mutex<Option<(&'static str, CaptureTask)>>,
        ocr: OcrService,
        monitor: MonitorService,
        region: RegionService,
        desktop: Arc<Desktop>,
        ui: Mutex<VecDeque<CaptureTask>>,
        delayed: Mutex<VecDeque<CaptureTask>>,
        workers: Mutex<VecDeque<CaptureTask>>,
        monitor_tasks: Mutex<VecDeque<MonitorTask>>,
        monitor_events: Mutex<Vec<MonitorUpdate>>,
        capture_calls: AtomicU64,
        recognize_calls: AtomicU64,
        provider_calls: AtomicU64,
        fail_provider: AtomicBool,
        changing_frames: AtomicBool,
        stop_after_checks: AtomicU64,
        shell: AtomicBool,
        excluded: AtomicBool,
        selector: AtomicBool,
        fail_present: AtomicBool,
        fail_post: AtomicBool,
        delayed_fail_post: AtomicBool,
        all_posts_fail: AtomicBool,
        notices: mpsc::Sender<String>,
        pauses: Mutex<Vec<(&'static str, mpsc::Receiver<()>)>>,
    }

    impl Host {
        fn new() -> (Arc<Self>, mpsc::Receiver<String>) {
            let desktop = Arc::new(Desktop {
                fail: AtomicBool::new(false),
            });
            let (notices, receiver) = mpsc::channel();
            let host = Arc::new_cyclic(|this| Self {
                this: this.clone(),
                inline_ui: AtomicBool::new(false),
                reentry: Mutex::new(None),
                ocr: OcrService::new(
                    Arc::new(OnnxAssets::new(
                        None,
                        std::path::PathBuf::from("unused-assets"),
                        std::path::PathBuf::from("unused-cache"),
                    )),
                    Some(Arc::new(Engine)),
                ),
                monitor: MonitorService::with_desktop(desktop.clone()),
                region: RegionService::with_desktop(desktop.clone()),
                desktop,
                ui: Mutex::new(VecDeque::new()),
                delayed: Mutex::new(VecDeque::new()),
                workers: Mutex::new(VecDeque::new()),
                monitor_tasks: Mutex::new(VecDeque::new()),
                monitor_events: Mutex::new(Vec::new()),
                capture_calls: AtomicU64::new(0),
                recognize_calls: AtomicU64::new(0),
                provider_calls: AtomicU64::new(0),
                fail_provider: AtomicBool::new(false),
                changing_frames: AtomicBool::new(false),
                stop_after_checks: AtomicU64::new(0),
                shell: AtomicBool::new(true),
                excluded: AtomicBool::new(false),
                selector: AtomicBool::new(false),
                fail_present: AtomicBool::new(false),
                fail_post: AtomicBool::new(false),
                delayed_fail_post: AtomicBool::new(false),
                all_posts_fail: AtomicBool::new(false),
                notices,
                pauses: Mutex::new(Vec::new()),
            });
            (host, receiver)
        }

        fn assert_unlocked(&self, op: &str) {
            assert!(
                self.region.capture_locks_available()
                    && self.ocr.capture_locks_available()
                    && self.monitor.capture_locks_available(),
                "capture locks held across {op}; synchronous reentry would deadlock"
            );
        }

        fn native(&self, op: &'static str, action: impl FnOnce()) {
            self.assert_unlocked(op);
            action();
        }

        fn reenter(&self, op: &'static str) {
            let task = {
                let mut reentry = self.reentry.lock().unwrap();
                reentry
                    .as_ref()
                    .is_some_and(|(on, _)| *on == op)
                    .then(|| reentry.take().unwrap().1)
            };
            if let Some(task) = task {
                self.assert_unlocked(op);
                task(self.this.upgrade().unwrap());
            }
        }

        fn on_native(&self, op: &'static str, task: CaptureTask) {
            *self.reentry.lock().unwrap() = Some((op, task));
        }

        fn gate(&self, step: &'static str) -> mpsc::Sender<()> {
            let (tx, rx) = mpsc::channel();
            self.pauses.lock().unwrap().push((step, rx));
            tx
        }

        fn wait(rx: &mpsc::Receiver<String>, step: &str) {
            while {
                let seen = rx.recv_timeout(TIMEOUT).expect("missed checkpoint");
                seen != step && !(step == "UiQueued" && seen == "CoalescedUi")
            } {}
        }

        fn drain_ui(self: &Arc<Self>) {
            while let Some(task) = self.ui.lock().unwrap().pop_front() {
                task(self.clone());
            }
        }

        fn worker(self: &Arc<Self>) -> std::thread::JoinHandle<()> {
            let task = self.workers.lock().unwrap().pop_front().expect("worker");
            let host = self.clone();
            std::thread::spawn(move || task(host))
        }

        fn finish_queued_worker(self: &Arc<Self>, notices: &mpsc::Receiver<String>) {
            let w = self.worker();
            if !self.inline_ui.load(Ordering::SeqCst) {
                Self::wait(notices, "Reserve");
                Self::wait(notices, "UiQueued");
                self.drain_ui();
            }
            w.join().unwrap();
            self.drain_ui();
        }

        fn monitor_worker(self: &Arc<Self>) -> std::thread::JoinHandle<()> {
            let task = self
                .monitor_tasks
                .lock()
                .unwrap()
                .pop_front()
                .expect("monitor task");
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(task)
            })
        }

        fn start_monitor(self: &Arc<Self>) -> std::thread::JoinHandle<Result<u64, String>> {
            let host = self.clone();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(host.monitor.begin_on(
                        host.clone(),
                        MonitorOptions {
                            provider: "bing_free".into(),
                            openai_config: None,
                            target_lang: "en".into(),
                            interval_ms: 500,
                        },
                    ))
            })
        }

        fn selected_monitor(self: &Arc<Self>, notices: &mpsc::Receiver<String>) -> u64 {
            let pending = self.start_monitor();
            Self::wait(notices, "WorkerQueued");
            self.drain_ui();
            self.finish_queued_worker(notices);
            let id = pending.join().unwrap().unwrap();
            self.drain_ui();
            id
        }

        fn confirm_monitor(self: &Arc<Self>, id: u64) {
            let sel = self.region.selection().unwrap();
            let confirmed = self
                .region
                .take_on(self.clone(), sel.id, sel.bounds)
                .unwrap();
            assert_eq!(confirmed.owner, id);
            self.monitor
                .confirm_on(self.clone(), id, confirmed.region)
                .unwrap();
        }
    }

    #[async_trait::async_trait]
    impl CaptureHost for Host {
        fn monitor_provider(
            &self,
            _: &MonitorOptions,
        ) -> Arc<dyn crate::core::translation::Translator> {
            Arc::new(Provider(self.this.clone()))
        }
        fn spawn_monitor(&self, task: MonitorTask) {
            self.monitor_tasks.lock().unwrap().push_back(task);
        }
        async fn monitor_capture(&self, region: ScreenRect) -> Result<image::RgbaImage, String> {
            let count = self.capture_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let mut image = self.desktop.capture(region)?;
            if self.changing_frames.load(Ordering::SeqCst) {
                image.put_pixel(0, 0, image::Rgba([count as u8, 0, 0, 255]));
            }
            Ok(image)
        }
        async fn monitor_recognize(
            &self,
            image: image::RgbaImage,
            cancel: Cancellation,
        ) -> Result<(super::super::picture::OcrPicture, String, u64), String> {
            self.checkpoint("MonitorRecognizeInput");
            self.recognize_calls.fetch_add(1, Ordering::SeqCst);
            let input = super::super::OcrImage {
                width: image.width(),
                height: image.height(),
                rgba: image.as_raw(),
            };
            let (res, engine, ms) = self.ocr.recognize_frame(input, &cancel)?;
            Ok((
                super::super::picture::OcrPicture::new(input, res.blocks)?,
                engine,
                ms,
            ))
        }
        async fn monitor_delay(&self, duration: Duration) {
            if duration != Duration::from_millis(120) {
                let target = self.stop_after_checks.load(Ordering::SeqCst);
                if target > 0 && self.monitor.latest().checks >= target {
                    self.monitor.stop_on(self.this.upgrade().unwrap(), false);
                }
                tokio::task::yield_now().await;
            }
        }
        fn ocr(&self) -> &OcrService {
            &self.ocr
        }
        fn monitor(&self) -> &MonitorService {
            &self.monitor
        }
        fn region(&self) -> &RegionService {
            &self.region
        }
        fn native_app(&self) -> Result<&AppHandle, String> {
            Err("no native app in unit test".into())
        }
        fn screen_capture_supported(&self) -> bool {
            true
        }
        fn post_ui(&self, task: CaptureTask) -> Result<(), String> {
            if self.delayed_fail_post.swap(false, Ordering::SeqCst) {
                self.checkpoint("DispatchPending");
                return Err("injected delayed UI dispatch failure".into());
            }
            if self.all_posts_fail.load(Ordering::SeqCst)
                || self.fail_post.swap(false, Ordering::SeqCst)
            {
                return Err("injected UI queue failure".into());
            }
            if self.inline_ui.load(Ordering::SeqCst) {
                self.assert_unlocked("inline UI dispatch");
                task(self.this.upgrade().unwrap());
                return Ok(());
            }
            self.ui.lock().unwrap().push_back(task);
            let _ = self.notices.send("UiQueued".into());
            Ok(())
        }
        fn post_delayed_ui(&self, task: CaptureTask) {
            self.delayed.lock().unwrap().push_back(task);
        }
        fn spawn_capture(&self, task: CaptureTask) {
            self.workers.lock().unwrap().push_back(task);
            let _ = self.notices.send("WorkerQueued".into());
        }
        fn emit_ocr(&self, _: &OcrEvent) {
            self.native("EmitOcr", || self.reenter("EmitOcr"));
        }
        fn emit_monitor(&self, update: &MonitorUpdate) {
            self.native("EmitMonitor", || {
                self.monitor_events.lock().unwrap().push(update.clone());
                let stage = match update.stage.as_str() {
                    "watching" => "EmitWatching",
                    "paused" => "EmitPaused",
                    "recognizing" => "EmitRecognizing",
                    "translating" => "EmitTranslating",
                    "error" => "EmitMonitorError",
                    _ => "EmitMonitor",
                };
                self.reenter(stage);
                if stage != "EmitMonitor" {
                    self.reenter("EmitMonitor");
                }
            });
        }
        fn foreground(&self) -> Option<usize> {
            None
        }
        fn restore_foreground(&self, _: usize) {}
        fn hide_shell(&self) {
            self.native("HideShell", || {
                self.shell.store(false, Ordering::SeqCst);
                self.reenter("HideShell");
                self.shell.store(false, Ordering::SeqCst);
            });
        }
        fn show_shell(&self) {
            self.native("ShowShell", || {
                self.shell.store(true, Ordering::SeqCst);
                self.reenter("ShowShell");
                self.shell.store(true, Ordering::SeqCst);
            });
        }
        fn exclude_windows(&self, enabled: bool) -> Result<(), String> {
            self.native("Exclude", || {
                self.excluded.store(enabled, Ordering::SeqCst);
                self.reenter("Exclude");
            });
            Ok(())
        }
        fn stage_selector(&self, _: &RegionSelection) -> Result<(), String> {
            self.native("StageSelector", || self.reenter("StageSelector"));
            if self.fail_present.swap(false, Ordering::SeqCst) {
                Err("injected present failure".into())
            } else {
                Ok(())
            }
        }
        fn show_selector(&self) -> Result<(), String> {
            self.native("ShowSelector", || {
                self.selector.store(true, Ordering::SeqCst);
                self.reenter("ShowSelector");
                self.selector.store(true, Ordering::SeqCst);
            });
            Ok(())
        }
        fn hide_selector(&self) {
            self.native("HideSelector", || {
                self.selector.store(false, Ordering::SeqCst);
                self.reenter("HideSelector");
            });
        }
        fn checkpoint(&self, step: &str) {
            if step == "CaptureUiQueued" || step == "CoalescedUi" {
                self.assert_unlocked("capture UI dispatch");
            }
            if step == "WaitForUi" {
                assert!(!self.region.ui.running_here());
            }
            let pause = {
                let mut pauses = self.pauses.lock().unwrap();
                pauses
                    .iter()
                    .position(|(s, _)| *s == step)
                    .map(|i| pauses.remove(i).1)
            };
            let _ = self.notices.send(step.into());
            if let Some(release) = pause {
                release.recv_timeout(TIMEOUT).expect("gate not released");
            }
        }
    }

    #[test]
    fn stale_ocr_and_monitor_cleanup_never_override_newer_owner() {
        // 1) Queued OCR cancel & old owner cancel cannot touch a newer OCR session.
        let (host, notices) = Host::new();
        host.ocr
            .start_on(host.clone(), OcrMode::Picture, None)
            .unwrap();
        host.ocr.cancel_on(host.clone());
        host.ocr
            .start_on(host.clone(), OcrMode::Picture, None)
            .unwrap();
        host.worker().join().unwrap();
        host.finish_queued_worker(&notices);
        host.ocr.cancel_owner_on(host.clone(), 1);
        assert_eq!(host.ocr.capture_snapshot().1, 2);
        assert_eq!(host.region.capture_snapshot().1, 1);
        assert!(host.excluded.load(Ordering::SeqCst));

        // 2) Delayed monitor pixels and fallback timer cannot override a newer monitor or OCR.
        let (host, notices) = Host::new();
        let old = host.start_monitor();
        Host::wait(&notices, "WorkerQueued");
        host.drain_ui();
        let release = host.gate("Capture");
        let old_worker = host.worker();
        Host::wait(&notices, "Reserve");
        Host::wait(&notices, "UiQueued");
        host.drain_ui();
        Host::wait(&notices, "Capture");

        host.monitor.stop_on(host.clone(), true);
        let second = host.selected_monitor(&notices);
        assert_eq!(second, 2);
        release.send(()).unwrap();
        old_worker.join().unwrap();
        assert!(old.join().unwrap().is_err());
        host.drain_ui();
        assert_eq!(host.region.capture_snapshot().4, 2);
        assert!(host.monitor.capture_snapshot().1);

        let stale_fallback = host.delayed.lock().unwrap().pop_front().unwrap();
        host.ocr
            .start_on(host.clone(), OcrMode::Card, None)
            .unwrap();
        host.finish_queued_worker(&notices);
        stale_fallback(host.clone());
        host.drain_ui();
        assert!(!host.selector.load(Ordering::SeqCst));
        assert_eq!(host.region.capture_snapshot().3, 1);
        assert!(!host.monitor.capture_snapshot().1);
    }

    #[test]
    fn concurrent_ocr_and_monitor_starts_serialize_commit_and_supersede_old_worker() {
        for monitor_first in [false, true] {
            let (host, notices) = Host::new();
            let allow_ocr = host.gate("ValidatedOcr");
            let allow_monitor = host.gate("ValidatedMonitor");
            let other = host.clone();
            let ocr =
                std::thread::spawn(move || other.ocr.start_on(other.clone(), OcrMode::Card, None));
            Host::wait(&notices, "ValidatedOcr");
            let monitor = host.start_monitor();
            Host::wait(&notices, "ValidatedMonitor");

            if monitor_first {
                allow_monitor.send(()).unwrap();
                Host::wait(&notices, "BeginMonitor");
                Host::wait(&notices, "WorkerQueued");
                allow_ocr.send(()).unwrap();
                assert!(ocr.join().unwrap().is_ok());
                host.drain_ui();
                host.worker().join().unwrap();
                assert!(monitor.join().unwrap().is_err());
                host.drain_ui();
                host.finish_queued_worker(&notices);
                assert!(!host.monitor.capture_snapshot().1);
                assert_eq!(host.ocr.capture_snapshot().1, 1);
                assert_eq!(host.region.capture_snapshot().1, 1);
            } else {
                allow_ocr.send(()).unwrap();
                assert_eq!(ocr.join().unwrap().unwrap(), 1);
                allow_monitor.send(()).unwrap();
                Host::wait(&notices, "BeginMonitor");
                Host::wait(&notices, "WorkerQueued");
                host.drain_ui();
                host.worker().join().unwrap();
                host.finish_queued_worker(&notices);
                assert!(monitor.join().unwrap().is_ok());
                host.drain_ui();
                assert_eq!(host.ocr.capture_snapshot().1, 0);
                assert!(host.monitor.capture_snapshot().1);
            }
        }
    }

    #[test]
    fn capture_present_and_ui_queue_failures_roll_back_cleanly() {
        for present_failure in [false, true] {
            let (host, notices) = Host::new();
            if present_failure {
                host.fail_present.store(true, Ordering::SeqCst);
            } else {
                host.desktop.fail.store(true, Ordering::SeqCst);
            }
            host.ocr
                .start_on(host.clone(), OcrMode::Picture, None)
                .unwrap();
            host.drain_ui();
            host.finish_queued_worker(&notices);
            assert_eq!(host.ocr.capture_snapshot().1, 0);
            assert!(!host.excluded.load(Ordering::SeqCst));
            assert!(host.shell.load(Ordering::SeqCst));
        }

        // Monitor presentation dispatch failure rolls back pending selection and exclusion.
        let (host, notices) = Host::new();
        let monitor = host.start_monitor();
        Host::wait(&notices, "WorkerQueued");
        host.drain_ui();
        let release = host.gate("Capture");
        let w = host.worker();
        Host::wait(&notices, "Reserve");
        Host::wait(&notices, "UiQueued");
        host.drain_ui();
        Host::wait(&notices, "Capture");
        host.fail_post.store(true, Ordering::SeqCst);
        release.send(()).unwrap();
        w.join().unwrap();
        assert!(monitor.join().unwrap().is_err());
        host.drain_ui();
        assert!(!host.monitor.capture_snapshot().1);
        assert_eq!(host.region.capture_snapshot().3, 0);
        assert!(!host.excluded.load(Ordering::SeqCst));
        assert!(host.shell.load(Ordering::SeqCst));
    }

    #[test]
    fn confirmed_ocr_survives_late_presentation_or_dispatch_error() {
        for dispatch_error in [false, true] {
            let (host, notices) = Host::new();
            host.inline_ui.store(true, Ordering::SeqCst);
            let allow_present = host.gate("QueueOcr");
            host.ocr
                .start_on(host.clone(), OcrMode::Card, None)
                .unwrap();
            let select_worker = host.worker();
            Host::wait(&notices, "QueueOcr");

            let sel = host.region.selection().unwrap();
            confirm_on(host.clone(), sel.id, sel.bounds).unwrap();
            if dispatch_error {
                host.fail_post.store(true, Ordering::SeqCst);
            } else {
                host.fail_present.store(true, Ordering::SeqCst);
            }
            allow_present.send(()).unwrap();
            select_worker.join().unwrap();

            host.worker().join().unwrap();
            host.drain_ui();
            assert_eq!(host.ocr.capture_snapshot().3, 3);
            assert_eq!(host.ocr.latest().unwrap().text, "sample");
        }
    }

    #[test]
    fn cancelled_ocr_cannot_publish_or_clear_new_monitor() {
        let (host, notices) = Host::new();
        host.inline_ui.store(true, Ordering::SeqCst);
        host.ocr
            .start_on(host.clone(), OcrMode::Card, None)
            .unwrap();
        Host::wait(&notices, "WorkerQueued");
        host.worker().join().unwrap();

        let sel = host.region.selection().unwrap();
        confirm_on(host.clone(), sel.id, sel.bounds).unwrap();
        Host::wait(&notices, "WorkerQueued");
        let stale_recognize = host.workers.lock().unwrap().pop_front().unwrap();

        host.ocr.cancel_on(host.clone());
        let monitor_id = host.selected_monitor(&notices);
        assert_eq!(host.region.capture_snapshot().1, 2);

        stale_recognize(host.clone());
        host.drain_ui();
        assert_eq!(host.ocr.capture_snapshot().3, 4);
        assert!(host.monitor.latest().active);
        assert_eq!(host.monitor.latest().id, monitor_id);
        assert_eq!(host.region.capture_snapshot().1, 2);
    }

    #[test]
    fn synchronous_native_reentry_defers_cleanup_and_rejects_self_wait() {
        // HideShell callback cancelling the freezing OCR does not deadlock.
        let (host, _) = Host::new();
        host.inline_ui.store(true, Ordering::SeqCst);
        host.on_native("HideShell", Box::new(|h| h.ocr().cancel_on(h.clone())));
        host.ocr
            .start_on(host.clone(), OcrMode::Picture, None)
            .unwrap();
        host.worker().join().unwrap();
        assert_eq!(host.ocr.capture_snapshot().1, 0);
        assert!(!host.excluded.load(Ordering::SeqCst));

        // ShowSelector callback cancelling defers hide until show returns; blocking freeze is rejected.
        let (host, _) = Host::new();
        host.inline_ui.store(true, Ordering::SeqCst);
        host.ocr
            .start_on(host.clone(), OcrMode::Picture, None)
            .unwrap();
        host.worker().join().unwrap();
        host.on_native(
            "ShowSelector",
            Box::new(|h| {
                let err = h
                    .region()
                    .freeze_on(
                        h.clone(),
                        RegionPurpose::Monitor,
                        1,
                        Cancellation::default(),
                    )
                    .unwrap_err();
                assert!(err.contains("同步窗口回调"));
                h.ocr().cancel_on(h.clone());
            }),
        );
        host.delayed.lock().unwrap().pop_front().unwrap()(host.clone());
        assert_eq!(host.ocr.capture_snapshot().1, 0);
        assert!(!host.selector.load(Ordering::SeqCst));

        // StageSelector callback cancelling and starting a fresh OCR keeps the new session intact.
        let (host, _) = Host::new();
        host.inline_ui.store(true, Ordering::SeqCst);
        host.on_native(
            "StageSelector",
            Box::new(|h| {
                h.ocr().cancel_on(h.clone());
                h.ocr().start_on(h.clone(), OcrMode::Card, None).unwrap();
            }),
        );
        host.ocr
            .start_on(host.clone(), OcrMode::Picture, None)
            .unwrap();
        host.worker().join().unwrap();
        host.worker().join().unwrap();
        assert_eq!(host.ocr.capture_snapshot().1, 2);
        assert_eq!(host.region.capture_snapshot().4, 2);
        assert!(host.excluded.load(Ordering::SeqCst));
    }

    #[test]
    fn synchronous_monitor_reentry_stops_cleanly_across_stages() {
        // Stop during initial EmitMonitor, confirm EmitWatching, and frame EmitRecognizing/EmitTranslating.
        let (host, notices) = Host::new();
        host.inline_ui.store(true, Ordering::SeqCst);
        host.on_native(
            "EmitMonitor",
            Box::new(|h| h.monitor().stop_on(h.clone(), true)),
        );
        let m = host.start_monitor();
        Host::wait(&notices, "WorkerQueued");
        host.worker().join().unwrap();
        assert!(m.join().unwrap().is_err());
        assert!(!host.monitor.capture_snapshot().1);

        for stage in [
            "EmitWatching",
            "EmitRecognizing",
            "EmitTranslating",
            "EmitMonitorError",
        ] {
            let (host, notices) = Host::new();
            host.inline_ui.store(true, Ordering::SeqCst);
            let id = host.selected_monitor(&notices);
            if stage == "EmitWatching" {
                host.on_native(stage, Box::new(|h| h.monitor().stop_on(h.clone(), true)));
                host.confirm_monitor(id);
                assert!(!host.monitor.latest().active);
                assert!(host.monitor_tasks.lock().unwrap().is_empty());
                continue;
            }
            host.confirm_monitor(id);
            if stage == "EmitMonitorError" {
                host.desktop.fail.store(true, Ordering::SeqCst);
            }
            if stage == "EmitTranslating" {
                host.on_native(
                    stage,
                    Box::new(|h| {
                        h.ocr().start_on(h.clone(), OcrMode::Card, None).unwrap();
                    }),
                );
            } else {
                host.on_native(stage, Box::new(|h| h.monitor().stop_on(h.clone(), false)));
            }
            host.monitor_worker().join().unwrap();
            assert!(!host.monitor.latest().active);
            assert_eq!(host.provider_calls.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn monitor_late_recognition_and_provider_cannot_mutate_newer_generation() {
        // Late recognition after pause/resume does not overwrite newer generation.
        let (host, notices) = Host::new();
        host.inline_ui.store(true, Ordering::SeqCst);
        let id = host.selected_monitor(&notices);
        host.confirm_monitor(id);
        let release = host.gate("MonitorRecognizeInput");
        let old = host.monitor_worker();
        Host::wait(&notices, "MonitorRecognizeInput");
        host.monitor.pause_on(host.clone(), true).unwrap();
        host.monitor.pause_on(host.clone(), false).unwrap();
        host.stop_after_checks.store(2, Ordering::SeqCst);
        host.monitor_worker().join().unwrap();
        let latest = host.monitor.latest();
        assert!(
            latest
                .frame
                .as_ref()
                .unwrap()
                .translation
                .as_ref()
                .unwrap()
                .succeeded()
        );
        release.send(()).unwrap();
        old.join().unwrap();
        assert_eq!(host.monitor.latest().revision, latest.revision);
        assert_eq!(host.provider_calls.load(Ordering::SeqCst), 1);

        // Late provider completion after restart & queued pause snapshot after resume are ignored.
        let (host, notices) = Host::new();
        host.inline_ui.store(true, Ordering::SeqCst);
        let id = host.selected_monitor(&notices);
        host.confirm_monitor(id);
        let release = host.gate("MonitorProvider");
        let old = host.monitor_worker();
        Host::wait(&notices, "MonitorProvider");
        host.monitor.stop_on(host.clone(), true);
        let id2 = host.selected_monitor(&notices);
        host.confirm_monitor(id2);
        host.stop_after_checks.store(1, Ordering::SeqCst);
        host.monitor_worker().join().unwrap();
        let latest = host.monitor.latest();
        assert_eq!(latest.id, 2);
        release.send(()).unwrap();
        old.join().unwrap();
        assert_eq!(host.monitor.latest().revision, latest.revision);
    }

    #[test]
    fn monitor_caches_unchanged_frames_and_retries_failed_translations() {
        for changed in [false, true] {
            let (host, notices) = Host::new();
            host.inline_ui.store(true, Ordering::SeqCst);
            let id = host.selected_monitor(&notices);
            host.confirm_monitor(id);
            host.changing_frames.store(changed, Ordering::SeqCst);
            host.stop_after_checks.store(2, Ordering::SeqCst);
            host.monitor_worker().join().unwrap();
            let latest = host.monitor.latest();
            assert_eq!(latest.checks, 2);
            assert_eq!(
                host.recognize_calls.load(Ordering::SeqCst),
                if changed { 2 } else { 1 }
            );
            assert_eq!(host.provider_calls.load(Ordering::SeqCst), 1);
        }

        // Failed translation retries on next tick until a successful frame is fingerprinted.
        let (host, notices) = Host::new();
        host.inline_ui.store(true, Ordering::SeqCst);
        let id = host.selected_monitor(&notices);
        host.confirm_monitor(id);
        host.fail_provider.store(true, Ordering::SeqCst);
        host.stop_after_checks.store(2, Ordering::SeqCst);
        host.monitor_worker().join().unwrap();
        assert_eq!(host.provider_calls.load(Ordering::SeqCst), 2);
        assert!(
            host.monitor
                .latest()
                .frame
                .unwrap()
                .translation
                .unwrap()
                .succeeded()
        );

        // Unchanged check bumps revision so older queued snapshots are rejected.
        let (host, notices) = Host::new();
        host.inline_ui.store(true, Ordering::SeqCst);
        let id = host.selected_monitor(&notices);
        host.confirm_monitor(id);
        host.inline_ui.store(false, Ordering::SeqCst);
        host.stop_after_checks.store(2, Ordering::SeqCst);
        let release = host.gate("MonitorUnchanged");
        let worker = host.monitor_worker();
        Host::wait(&notices, "MonitorUnchanged");
        host.drain_ui();
        assert!(
            host.monitor_events.lock().unwrap().last().unwrap().revision
                < host.monitor.latest().revision
        );
        release.send(()).unwrap();
        worker.join().unwrap();
        host.drain_ui();
        assert_eq!(
            host.monitor_events.lock().unwrap().last().unwrap().checks,
            2
        );
    }

    #[test]
    fn ui_queue_settles_accepted_tasks_on_dispatch_failure_and_preserves_reentrant_batch() {
        let (host, notices) = Host::new();
        host.delayed_fail_post.store(true, Ordering::SeqCst);
        let release = host.gate("DispatchPending");
        let other = host.clone();
        let first = std::thread::spawn(move || post_capture_ui(other, Box::new(|_| {})));
        Host::wait(&notices, "DispatchPending");
        let (reply, completion) = mpsc::channel();
        let failed = post_capture_ui_with_failure(
            host.clone(),
            Box::new(|_| panic!("failed batch must not run task")),
            Box::new(move |h, err| {
                assert!(err.contains("delayed UI dispatch failure"));
                reply
                    .send(post_capture_ui(h, Box::new(|_| {})).unwrap())
                    .unwrap();
            }),
        )
        .unwrap();
        release.send(()).unwrap();
        assert!(first.join().unwrap().is_err());
        assert!(
            failed
                .wait()
                .unwrap_err()
                .contains("delayed UI dispatch failure")
        );
        host.drain_ui();
        completion.try_recv().unwrap().wait().unwrap();
    }

    #[test]
    fn ui_queue_rejects_self_batch_wait_in_callback_and_destructor() {
        struct DropWait(
            Arc<Mutex<Option<UiTaskReceipt>>>,
            mpsc::Sender<Result<(), String>>,
        );
        impl Drop for DropWait {
            fn drop(&mut self) {
                if let Some(r) = self.0.lock().unwrap().take() {
                    self.1.send(r.wait()).unwrap();
                }
            }
        }
        for in_destructor in [false, true] {
            let (host, notices) = Host::new();
            host.delayed_fail_post.store(true, Ordering::SeqCst);
            let release = host.gate("DispatchPending");
            let pending = Arc::new(Mutex::new(None));
            let (reply, result) = mpsc::channel();
            let other = host.clone();
            let first = if in_destructor {
                let witness = DropWait(pending.clone(), reply);
                std::thread::spawn(move || post_capture_ui(other, Box::new(move |_| drop(witness))))
            } else {
                let pending = pending.clone();
                std::thread::spawn(move || {
                    post_capture_ui_with_failure(
                        other,
                        Box::new(|_| {}),
                        Box::new(move |_, _| {
                            reply
                                .send(pending.lock().unwrap().take().unwrap().wait())
                                .unwrap();
                        }),
                    )
                })
            };
            Host::wait(&notices, "DispatchPending");
            let second_failed = Arc::new(AtomicBool::new(false));
            let observed = second_failed.clone();
            *pending.lock().unwrap() = Some(
                post_capture_ui_with_failure(
                    host.clone(),
                    Box::new(|_| panic!("failed task ran")),
                    Box::new(move |_, _| observed.store(true, Ordering::SeqCst)),
                )
                .unwrap(),
            );
            release.send(()).unwrap();
            assert!(first.join().unwrap().is_err());
            assert!(
                result
                    .try_recv()
                    .unwrap()
                    .unwrap_err()
                    .contains("cannot wait")
            );
            assert!(second_failed.load(Ordering::SeqCst));
        }

        // Nested failure return preserves the outer callback wait guard.
        let (host, _) = Host::new();
        host.all_posts_fail.store(true, Ordering::SeqCst);
        let still_guarded = Arc::new(AtomicBool::new(false));
        let observed = still_guarded.clone();
        assert!(
            post_capture_ui_with_failure(
                host.clone(),
                Box::new(|_| {}),
                Box::new(move |h, _| {
                    assert!(post_capture_ui(h.clone(), Box::new(|_| {})).is_err());
                    observed.store(h.region().ui.running_here(), Ordering::SeqCst);
                }),
            )
            .is_err()
        );
        assert!(still_guarded.load(Ordering::SeqCst));
        assert!(!host.region().ui.running_here());
    }

    #[test]
    fn capture_waiters_and_presentation_settle_when_ui_dispatch_unavailable() {
        for monitor in [false, true] {
            // Freeze preparation waiter settles when UI dispatch stays unavailable.
            let (host, notices) = Host::new();
            host.delayed_fail_post.store(true, Ordering::SeqCst);
            let release = host.gate("DispatchPending");
            let other = host.clone();
            let first = std::thread::spawn(move || post_capture_ui(other, Box::new(|_| {})));
            Host::wait(&notices, "DispatchPending");
            let pending = if monitor {
                let start = host.start_monitor();
                Host::wait(&notices, "WorkerQueued");
                Some(start)
            } else {
                host.ocr
                    .start_on(host.clone(), OcrMode::Card, None)
                    .unwrap();
                None
            };
            let w = host.worker();
            Host::wait(&notices, "WaitForUi");
            host.all_posts_fail.store(true, Ordering::SeqCst);
            release.send(()).unwrap();
            assert!(first.join().unwrap().is_err());
            w.join().unwrap();
            if let Some(start) = pending {
                assert!(start.join().unwrap().is_err());
            }
            assert!(!host.monitor.latest().active && host.ocr.capture_snapshot().1 == 0);
            assert_eq!(host.region.capture_snapshot().1, 0);

            // Accepted presentation task settles service cleanly if its batch fails without UI.
            let (host, notices) = Host::new();
            host.inline_ui.store(true, Ordering::SeqCst);
            let gate = if monitor { "QueueMonitor" } else { "QueueOcr" };
            let allow = host.gate(gate);
            let pending = if monitor {
                let start = host.start_monitor();
                Host::wait(&notices, "WorkerQueued");
                Some(start)
            } else {
                host.ocr
                    .start_on(host.clone(), OcrMode::Card, None)
                    .unwrap();
                None
            };
            let w = host.worker();
            Host::wait(&notices, gate);
            host.delayed_fail_post.store(true, Ordering::SeqCst);
            let release = host.gate("DispatchPending");
            let other = host.clone();
            let first = std::thread::spawn(move || post_capture_ui(other, Box::new(|_| {})));
            Host::wait(&notices, "DispatchPending");
            allow.send(()).unwrap();
            w.join().unwrap();
            if let Some(start) = pending {
                assert!(start.join().unwrap().is_ok());
            }
            host.all_posts_fail.store(true, Ordering::SeqCst);
            release.send(()).unwrap();
            assert!(first.join().unwrap().is_err());
            assert!(!host.monitor.latest().active && host.ocr.capture_snapshot().1 == 0);
            assert_eq!(host.region.capture_snapshot().1, 0);
        }
    }
}
