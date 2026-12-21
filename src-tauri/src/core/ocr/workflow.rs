use super::assets::{OnnxAssets, OnnxInstallStatus};
use super::capture_host::{
    CaptureControl, CaptureFeature, CaptureHost, CaptureTask, CaptureTicket, post_capture_ui,
    post_capture_ui_with_failure, tauri_host,
};
use super::onnx::OnnxOcrEngine;
use super::picture::{Cancellation, OcrPicture};
use super::region::{ConfirmedRegion, RegionService};
use super::registry::{OcrConfig, OcrRegistry};
use super::{OCR_EVENT, OcrEngine, OcrEngineInfo, OcrEvent, OcrImage, OcrMode, OcrStage};
use crate::platform::clipboard::ClipboardOps;
use crate::platform::clipboard::ClipboardOrigin;
use crate::platform::gestures::{GestureEvent, GestureObserver, GestureSource};
use crate::platform::{PlatformClipboard, PlatformGestures, capabilities};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_clipboard_manager::ClipboardExt;

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug, Serialize)]
pub struct OcrStatus {
    pub supported: bool,
    pub monitoring_supported: bool,
    pub compositor_selection: bool,
    pub engine: OcrEngineInfo,
    pub engines: Vec<OcrEngineInfo>,
    pub config: OcrConfig,
    pub onnx: OnnxInstallStatus,
    pub observing_shortcut: bool,
    pub shortcut_error: Option<String>,
    pub translate_shortcut_error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct OcrBenchmark {
    pub config: OcrConfig,
    pub warmup_ms: u64,
    pub median_ms: u64,
}

#[derive(Default)]
struct SessionState {
    next_id: u64,
    active: Option<OcrEvent>,
    latest: Option<OcrEvent>,
    foreground: Option<usize>,
}

impl SessionState {
    fn begin(&mut self, mode: OcrMode, engine: &str) -> Result<OcrEvent, String> {
        if self.active.is_some() {
            return Err("已有截图正在处理，请完成或按 Esc 取消后重试。".into());
        }
        self.next_id += 1;
        self.foreground = None;
        let event = OcrEvent {
            id: self.next_id,
            mode,
            stage: OcrStage::Capturing,
            text: String::new(),
            language: None,
            engine: engine.into(),
            image_path: None,
            picture: None,
            elapsed_ms: None,
            copied: false,
            copy_error: None,
            error: None,
        };
        self.active = Some(event.clone());
        self.latest = Some(event.clone());
        Ok(event)
    }

    fn is_current(&self, id: u64) -> bool {
        self.active.as_ref().is_some_and(|event| event.id == id)
    }

    fn update(&mut self, event: OcrEvent) -> bool {
        if !self.is_current(event.id) {
            return false;
        }
        self.active = match event.stage {
            OcrStage::Capturing | OcrStage::Recognizing => Some(event.clone()),
            _ => None,
        };
        self.latest = Some(event);
        true
    }

    fn update_with_foreground(&mut self, event: OcrEvent) -> Option<Option<usize>> {
        let terminal = matches!(
            event.stage,
            OcrStage::Ready | OcrStage::Error | OcrStage::Cancelled
        );
        let restore = terminal
            && (event.stage == OcrStage::Error
                || matches!(event.mode, OcrMode::Silent | OcrMode::Search));
        if !self.update(event) {
            return None;
        }
        Some(if restore {
            self.foreground.take()
        } else {
            None
        })
    }
}
/// One explicit screenshot at a time. No image/history listener runs while idle.
pub struct OcrService {
    registry: OcrRegistry,
    pub assets: Arc<OnnxAssets>,
    gestures: PlatformGestures,
    clipboard: PlatformClipboard,
    sessions: Mutex<SessionState>,
    /// Cancelled native inference cannot be forcibly interrupted; serialize it
    /// with the next request so rapid retries cannot accumulate model instances.
    inference: Mutex<()>,
    observer: Mutex<Option<Box<dyn GestureObserver>>>,
    observer_error: Mutex<Option<String>>,
    translate_shortcut_error: Mutex<Option<String>>,
    translation: Mutex<Cancellation>,
    /// Cancels the native region selection of the active session.
    capture_cancel: Mutex<Cancellation>,
}

impl OcrService {
    #[cfg(test)]
    pub(super) fn capture_locks_available(&self) -> bool {
        self.sessions.try_lock().is_ok()
            && self.capture_cancel.try_lock().is_ok()
            && self.translation.try_lock().is_ok()
    }
    #[cfg(test)]
    pub(super) fn capture_snapshot(&self) -> (u64, u64, bool, u64) {
        let sessions = self.sessions.lock().unwrap();
        (
            sessions.next_id,
            sessions.active.as_ref().map_or(0, |event| event.id),
            self.capture_cancel.lock().unwrap().is_cancelled(),
            sessions
                .latest
                .as_ref()
                .map_or(0, |event| match event.stage {
                    OcrStage::Capturing => 1,
                    OcrStage::Recognizing => 2,
                    OcrStage::Ready => 3,
                    OcrStage::Cancelled => 4,
                    OcrStage::Error => 5,
                }),
        )
    }
    /// `native` is the OS recognizer, if the platform has one; it becomes the
    /// default engine ahead of ONNX.
    pub fn new(assets: Arc<OnnxAssets>, native: Option<Arc<dyn OcrEngine>>) -> Self {
        let default_engine = native
            .as_ref()
            .map_or(super::onnx::ENGINE_ID, |native| native.id());
        let mut engines: Vec<Arc<dyn OcrEngine>> =
            vec![Arc::new(OnnxOcrEngine::new(assets.clone()))];
        if let Some(native) = native {
            engines.insert(0, native);
        }
        Self {
            registry: OcrRegistry::new(engines, default_engine),
            assets,
            gestures: PlatformGestures::default(),
            clipboard: PlatformClipboard::default(),
            sessions: Mutex::new(SessionState::default()),
            inference: Mutex::new(()),
            observer: Mutex::new(None),
            observer_error: Mutex::new(None),
            translate_shortcut_error: Mutex::new(None),
            translation: Mutex::new(Cancellation::default()),
            capture_cancel: Mutex::new(Cancellation::default()),
        }
    }
}

impl OcrService {
    /// Screenshot OCR needs desktop capture; image files work everywhere.
    pub fn supported(&self) -> bool {
        capabilities().screen_capture
    }

    pub fn config(&self) -> OcrConfig {
        self.registry.config()
    }

    pub fn status(&self) -> OcrStatus {
        let config = self.registry.config();
        let engines = self.registry.infos();
        let engine = engines
            .iter()
            .find(|engine| engine.id == config.engine)
            .cloned()
            .or_else(|| engines.first().cloned())
            .unwrap_or_else(|| OcrEngineInfo {
                id: config.engine.clone(),
                label: "未知引擎".into(),
                languages: Vec::new(),
                available: false,
                error: Some("未找到所配置的 OCR 识别引擎".into()),
            });
        OcrStatus {
            supported: self.supported(),
            monitoring_supported: crate::platform::desktop().supports_monitoring() && self.supported(),
            compositor_selection: self.supported() && <crate::platform::PlatformShortcuts as crate::platform::shortcuts::ShortcutOps>::uses_portal(),
            engine,
            engines,
            config,
            onnx: self.assets.status(),
            observing_shortcut: self.observer.lock().unwrap().is_some(),
            shortcut_error: self.observer_error.lock().unwrap().clone(),
            translate_shortcut_error: self.translate_shortcut_error.lock().unwrap().clone(),
        }
    }

    pub fn set_translate_shortcut_error(&self, error: Option<String>) {
        *self.translate_shortcut_error.lock().unwrap() = error;
    }

    pub fn observer_status(&self) -> (bool, Option<String>) {
        (
            self.observer.lock().unwrap().is_some(),
            self.observer_error.lock().unwrap().clone(),
        )
    }

    pub fn set_language(&self, language: Option<String>) -> Result<(), String> {
        let mut config = self.registry.config();
        config.language = language;
        self.configure(config).map(|_| ())
    }

    pub fn configure(&self, config: OcrConfig) -> Result<OcrConfig, String> {
        let _inference = self.inference.lock().unwrap();
        let sessions = self.sessions.lock().unwrap();
        if sessions.active.is_some() {
            return Err("请先完成或取消当前 OCR，再切换引擎或识别语言。".into());
        }
        self.registry.configure(config)
    }

    pub fn latest(&self) -> Option<OcrEvent> {
        self.sessions.lock().unwrap().latest.clone()
    }

    pub fn picture_translation(
        &self,
        id: u64,
        texts: Option<Vec<String>>,
    ) -> Result<(OcrPicture, Cancellation), String> {
        let sessions = self.sessions.lock().unwrap();
        let event = sessions
            .latest
            .as_ref()
            .filter(|e| e.id == id && e.stage == OcrStage::Ready)
            .ok_or("图片已更换，请重新识别后翻译。")?;
        let mut picture = event.picture.clone().ok_or("识别结果没有图片坐标。")?;
        if let Some(texts) = texts {
            if texts.len() != picture.blocks.len()
                || texts.iter().any(|t| t.chars().count() > 10000)
            {
                return Err("文字块数量不匹配或文字过长。".into());
            }
            for (block, text) in picture.blocks.iter_mut().zip(texts) {
                block.text = text;
            }
        }
        let mut previous = self.translation.lock().unwrap();
        previous.cancel();
        *previous = Cancellation::default();
        Ok((picture, previous.clone()))
    }

    /// The monitor shares the same inference lock and engine registry as snips.
    pub fn recognize_frame(
        &self,
        image: OcrImage<'_>,
        cancel: &Cancellation,
    ) -> Result<(super::RecognizedText, String, u64), String> {
        let _inference = self.inference.lock().unwrap();
        if cancel.is_cancelled() {
            return Err("已停止自动翻译".into());
        }
        let (engine, config) = self.registry.snapshot()?;
        let start = Instant::now();
        let result =
            recognize_with_chinese_retry(engine.as_ref(), image, config.language.as_deref())?;
        if cancel.is_cancelled() {
            return Err("已停止自动翻译".into());
        }
        Ok((
            result,
            engine.id().into(),
            start.elapsed().as_millis() as u64,
        ))
    }

    pub fn benchmark(&self) -> Result<OcrBenchmark, String> {
        // A settings benchmark should not queue behind a user's screenshot.
        let _inference = self
            .inference
            .try_lock()
            .map_err(|_| "OCR 正在使用中，请稍后再测速。")?;
        let (engine, config) = self.registry.snapshot()?;
        let sample = image::load_from_memory(include_bytes!(
            "../../../tests/fixtures/ocr/english-light.png"
        ))
        .map_err(|e| format!("无法读取 OCR 测速样图：{e}"))?
        .into_rgba8();
        let image = OcrImage {
            width: sample.width(),
            height: sample.height(),
            rgba: sample.as_raw(),
        };
        // The first real recognition warms lazy model loads, native language packs
        // and the executor. The IPC result is the median of three warm calls (ms).
        let recognize = || -> Result<u64, String> {
            let start = Instant::now();
            let result = engine.recognize(image, config.language.as_deref())?;
            let ms = start.elapsed().as_millis() as u64;
            if result.text.trim().is_empty() {
                return Err("当前引擎未能识别英文测速样图。".into());
            }
            Ok(ms)
        };
        let warmup_ms = recognize()?;
        let mut samples = [0; 3];
        for elapsed in &mut samples {
            *elapsed = recognize()?;
        }
        samples.sort_unstable();
        Ok(OcrBenchmark {
            config,
            warmup_ms,
            median_ms: samples[1],
        })
    }

    pub fn show_start_error(&self, app: &AppHandle, mode: OcrMode, error: String) {
        let host = tauri_host(app);
        let event = {
            let mut control = host.region().control.lock().unwrap();
            if host.monitor().latest().active {
                return;
            }
            let Ok((engine, _)) = self.registry.snapshot() else {
                return;
            };
            let Ok(event) = self.sessions.lock().unwrap().begin(mode, engine.id()) else {
                return;
            };
            control.begin(CaptureFeature::Ocr, event.id);
            event
        };
        self.finish_error_on(host, event, error);
    }

    pub fn install_observer(&self, app: &AppHandle) {
        if (!capabilities().keyboard_gestures && !PlatformGestures::discovers_availability())
            || self.observer.lock().unwrap().is_some()
        {
            return;
        }
        let (sender, receiver) = mpsc::sync_channel(16);
        match self.gestures.observe(sender) {
            Ok(observer) => {
                *self.observer.lock().unwrap() = Some(observer);
                *self.observer_error.lock().unwrap() = None;
                let app = app.clone();
                std::thread::spawn(move || {
                    while let Ok(event) = receiver.recv() {
                        let service = app.state::<OcrService>();
                        match event {
                            GestureEvent::DoubleCopy {
                                clipboard_revision,
                                window,
                            } => {
                                let app = app.clone();
                                tauri::async_runtime::spawn_blocking(move || {
                                    crate::core::shortcut::on_double_copy(
                                        &app,
                                        clipboard_revision,
                                        window,
                                    )
                                });
                            }
                            GestureEvent::InkTranslate { window: _ } => {
                                let app = app.clone();
                                tauri::async_runtime::spawn_blocking(move || {
                                    crate::core::shortcut::on_hotkey(&app)
                                });
                            }
                            GestureEvent::Snip { clipboard_revision } => {
                                crate::core::shortcut::on_system_snip(&app, clipboard_revision);
                            }
                            GestureEvent::CompositorSelection {
                                double_copy,
                                process,
                                epoch,
                            } => {
                                let app = app.clone();
                                tauri::async_runtime::spawn_blocking(move || {
                                    crate::core::shortcut::on_compositor_gesture(
                                        &app,
                                        double_copy,
                                        process,
                                        epoch,
                                    );
                                });
                            }
                            GestureEvent::AvailabilityChanged => {
                                crate::core::shortcut::gesture_availability_changed(&app)
                            }
                            GestureEvent::Cancel => {
                                service.cancel(&app);
                                let monitor = app.state::<super::monitor::MonitorService>();
                                if monitor.latest().active {
                                    monitor.stop(&app, false);
                                }
                            }
                        }
                    }
                });
            }
            Err(error) => {
                eprintln!("[ocr] {error}");
                *self.observer_error.lock().unwrap() = Some(error);
            }
        }
    }

    pub fn shutdown(&self, app: &AppHandle) {
        self.cancel(app);
        self.observer.lock().unwrap().take();
    }

    /// Without a clipboard revision the built-in region selector freezes the
    /// desktop and crops the user's rectangle locally. A supplied revision means
    /// the user pressed the OS-owned Win+Shift+S chord that they explicitly bound
    /// to OCR, so the system screenshot tool is already opening and its clipboard
    /// image is awaited instead.
    pub fn start(
        &self,
        app: &AppHandle,
        mode: OcrMode,
        revision: Option<u32>,
    ) -> Result<u64, String> {
        self.start_on(tauri_host(app), mode, revision)
    }

    pub(super) fn start_on(
        &self,
        host: Arc<dyn CaptureHost>,
        mode: OcrMode,
        revision: Option<u32>,
    ) -> Result<u64, String> {
        if !host.screen_capture_supported() {
            return Err("当前桌面没有可用的原生截图能力；可打开本地图片进行 OCR。".into());
        }
        if revision.is_some() && self.observer.lock().unwrap().is_none() {
            return Err("截图快捷键监听不可用，请重启 TransPortal 后重试。".into());
        }
        #[cfg(test)]
        host.checkpoint("ValidatedOcr");
        let (engine, config, event, cancel, stopped) = {
            let mut control = host.region().control.lock().unwrap();
            let mut sessions = self.sessions.lock().unwrap();
            let (engine, config) = self.registry.snapshot()?;
            if sessions.active.is_some() {
                return Err("已有截图正在处理，请完成或按 Esc 取消后重试。".into());
            }
            let stopped = host.monitor().stop_state(&mut control, true);
            let event = sessions.begin(mode, engine.id())?;
            self.translation.lock().unwrap().cancel();
            let cancel = Cancellation::default();
            *self.capture_cancel.lock().unwrap() = cancel.clone();
            control.begin(CaptureFeature::Ocr, event.id);
            (engine, config, event, cancel, stopped)
        };
        stopped(host.clone());
        let id = event.id;
        host.emit_ocr(&event);
        match revision {
            Some(baseline) => {
                eprintln!("[ocr] session={id} mode={mode:?} waiting for a new system screenshot");
                let language = config.language;
                host.spawn_capture(Box::new(move |host| {
                    let service = host.ocr();
                    let Ok(app) = host.native_app() else {
                        return;
                    };
                    if let Err(error) =
                        service.run_capture(app, event.clone(), baseline, engine, language)
                    {
                        service.finish_error(app, event, error);
                    }
                }));
            }
            None => {
                eprintln!("[ocr] session={id} mode={mode:?} selecting a screen region");
                host.spawn_capture(Box::new(move |host| {
                    let service = host.ocr();
                    if let Err(error) = service.select_region_on(host.clone(), &event, cancel) {
                        let owner = event.id;
                        RegionService::release_owner_on(host.clone(), CaptureFeature::Ocr, owner);
                        service.finish_error_on(host.clone(), event, error);
                    }
                }));
            }
        }
        Ok(id)
    }

    /// Freeze the desktop and open the selector over it. The session stays in
    /// `Capturing` until the selector confirms or cancels.
    fn select_region_on(
        &self,
        host: Arc<dyn CaptureHost>,
        event: &OcrEvent,
        cancel: Cancellation,
    ) -> Result<(), String> {
        if cancel.is_cancelled() || !self.is_current(event.id) {
            return Ok(());
        }
        let desktop = host.desktop();
        if !desktop.supports_monitoring()
            && !self.prepare_external_capture(host.clone(), event.id, cancel.clone())?
        {
            return Ok(());
        }
        if let Some(image) = desktop.select_image(&|| cancel.is_cancelled()) {
            let image = match image {
                Err(_) if cancel.is_cancelled() || !self.is_current(event.id) => return Ok(()),
                result => result?,
            };
            if cancel.is_cancelled() || !self.is_current(event.id) {
                return Ok(());
            }
            let (engine, config) = self.registry.snapshot()?;
            let mut progress = event.clone();
            progress.stage = OcrStage::Recognizing;
            let app = host.native_app()?;
            self.publish(app, progress, true);
            return self.recognize_image(
                app,
                event.clone(),
                OcrImage {
                    width: image.width(),
                    height: image.height(),
                    rgba: image.as_raw(),
                },
                self.clipboard.revision(),
                engine,
                config.language,
            );
        }
        let region = host.region();
        let selection = region.freeze_on(host.clone(), event.mode.into(), event.id, cancel)?;
        if let Some(foreground) = region.get_saved_foreground(selection) {
            let mut sessions = self.sessions.lock().unwrap();
            if sessions.is_current(event.id) {
                sessions.foreground = Some(foreground);
            }
        }
        if !self.is_current(event.id) {
            region.dismiss_owner_on(host.clone(), |purpose, owner| {
                purpose.is_snip() && owner == event.id
            });
            return Ok(());
        }
        let owner = event.id;
        #[cfg(test)]
        host.checkpoint("QueueOcr");
        let _ = post_capture_ui_with_failure(
            host.clone(),
            Box::new(move |host| {
                let region = host.region();
                if let Err(error) = region.present_on(host.clone(), selection)
                    && region
                        .dismiss_owner_on(host.clone(), |purpose, id| {
                            purpose.is_snip() && id == owner
                        })
                        .is_some()
                {
                    RegionService::release_owner_on(host.clone(), CaptureFeature::Ocr, owner);
                    let service = host.ocr();
                    let active = service.sessions.lock().unwrap().active.clone();
                    if let Some(event) = active.filter(|event| event.id == owner) {
                        service.finish_error_on(host.clone(), event, error);
                    }
                }
            }),
            Box::new(move |host, error| {
                host.ocr()
                    .selection_dispatch_failed_on(host.clone(), owner, error)
            }),
        );
        // The per-task failure handler owns presentation failure, including an
        // immediate dispatch error. Propagating it to the capture worker would
        // fail a session whose selector has already been confirmed/consumed.
        Ok(())
    }

    fn selection_dispatch_failed_on(&self, host: Arc<dyn CaptureHost>, owner: u64, error: String) {
        let selecting = host
            .region()
            .dismiss_owner_on(host.clone(), |purpose, id| purpose.is_snip() && id == owner)
            .is_some();
        RegionService::release_owner_on(host.clone(), CaptureFeature::Ocr, owner);
        // A confirmed rectangle has moved to its recognition worker. A late
        // presentation/dispatch failure no longer owns that session's outcome.
        if !selecting {
            return;
        }
        let active = self.sessions.lock().unwrap().active.clone();
        if let Some(event) = active.filter(|event| event.id == owner) {
            self.finish_error_on(host, event, error);
        }
    }

    /// The selector confirmed a rectangle for session `confirmed.owner`.
    pub(super) fn finish_capture_on(&self, host: Arc<dyn CaptureHost>, confirmed: ConfirmedRegion) {
        debug_assert!(confirmed.purpose.is_snip());
        host.spawn_capture(Box::new(move |host| {
            let service = host.ocr();
            RegionService::release_owner_on(host.clone(), CaptureFeature::Ocr, confirmed.owner);
            if let Some(hwnd) = confirmed.foreground {
                let mut sessions = service.sessions.lock().unwrap();
                if sessions.is_current(confirmed.owner) {
                    sessions.foreground = Some(hwnd);
                }
            }
            let active = service.sessions.lock().unwrap().active.clone();
            let Some(mut event) = active.filter(|event| event.id == confirmed.owner) else {
                return;
            };
            event.stage = OcrStage::Recognizing;
            service.publish_on(host.clone(), event.clone(), true);
            let result = (|| {
                let (engine, config) = service.registry.snapshot()?;
                let image = confirmed.crop()?;
                // Sampled after the selection so a copy made while selecting
                // still counts as newer than the screenshot.
                let revision = service.clipboard.revision();
                service.recognize_image_on(
                    host.clone(),
                    event.clone(),
                    OcrImage {
                        width: image.width(),
                        height: image.height(),
                        rgba: image.as_raw(),
                    },
                    revision,
                    engine,
                    config.language,
                )
            })();
            if let Err(error) = result {
                service.finish_error_on(host.clone(), event, error);
            }
        }));
    }

    /// Local image input also makes the ONNX engine usable on platforms whose
    /// screen-selection adapter has not been implemented yet.
    pub fn start_image(
        &self,
        app: &AppHandle,
        mode: OcrMode,
        path: PathBuf,
    ) -> Result<u64, String> {
        let host = tauri_host(app);
        let (engine, config, mut event, stopped, cancelled) = {
            let mut control = host.region().control.lock().unwrap();
            let (engine, config) = self.registry.snapshot()?;
            let stopped = host.monitor().stop_state(&mut control, true);
            let cancelled = self.cancel_state(&mut control);
            let mut sessions = self.sessions.lock().unwrap();
            let event = sessions.begin(mode, engine.id())?;
            control.begin(CaptureFeature::Ocr, event.id);
            *self.capture_cancel.lock().unwrap() = Cancellation::default();
            (engine, config, event, stopped, cancelled)
        };
        stopped(host.clone());
        cancelled(host);
        self.translation.lock().unwrap().cancel();
        event.image_path = Some(path.to_string_lossy().into_owned());
        self.sessions.lock().unwrap().update(event.clone());
        let id = event.id;
        let revision = self.clipboard.revision();
        let _ = app.emit_to("shell", OCR_EVENT, &event);
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let service = app.state::<OcrService>();
            let result = (|| {
                let mut progress = event.clone();
                progress.stage = OcrStage::Recognizing;
                service.publish(&app, progress, true);
                let mut reader = image::ImageReader::open(&path)
                    .map_err(|e| format!("无法读取图片：{e}"))?
                    .with_guessed_format()
                    .map_err(|e| e.to_string())?;
                let mut limits = image::Limits::default();
                limits.max_image_width = Some(16000);
                limits.max_image_height = Some(16000);
                limits.max_alloc = Some(128_000_000);
                reader.limits(limits);
                let image = reader
                    .decode()
                    .map_err(|e| format!("无法解码图片或图片过大：{e}"))?
                    .into_rgba8();
                service.recognize_image(
                    &app,
                    event.clone(),
                    OcrImage {
                        width: image.width(),
                        height: image.height(),
                        rgba: image.as_raw(),
                    },
                    revision,
                    engine,
                    config.language,
                )
            })();
            if let Err(error) = result {
                service.finish_error(&app, event, error);
            }
        });
        Ok(id)
    }

    pub fn cancel(&self, app: &AppHandle) {
        self.cancel_on(tauri_host(app));
    }

    pub(super) fn cancel_owner_on(&self, host: Arc<dyn CaptureHost>, id: u64) {
        let effect = {
            let mut control = host.region().control.lock().unwrap();
            if self
                .sessions
                .lock()
                .unwrap()
                .latest
                .as_ref()
                .is_none_or(|event| event.id != id)
            {
                return;
            }
            self.cancel_state(&mut control)
        };
        effect(host);
    }

    fn prepare_external_capture(
        &self,
        host: Arc<dyn CaptureHost>,
        id: u64,
        cancel: Cancellation,
    ) -> Result<bool, String> {
        if host.region().ui.running_here() {
            return Err("不能在同步窗口回调中等待截图；请使用后台捕获任务。".into());
        }
        let (reply, wait) = std::sync::mpsc::sync_channel(1);
        let receipt = post_capture_ui(
            host,
            Box::new(move |host| {
                let control = host.region().control.lock().unwrap();
                let owns = !cancel.is_cancelled()
                    && host.ocr().is_current(id)
                    && control.current.is_some_and(|ticket| {
                        ticket.feature == CaptureFeature::Ocr && ticket.id == id
                    });
                drop(control);
                if owns {
                    host.hide_shell();
                }
                let _ = reply.send(owns && !cancel.is_cancelled());
            }),
        )?;
        // A blocking worker can wait; a native callback inside the drain was
        // rejected before queueing, so it never waits for its own continuation.
        receipt.wait()?;
        wait.recv().map_err(|error| error.to_string())
    }

    pub(super) fn cancel_on(&self, host: Arc<dyn CaptureHost>) {
        let effect = {
            let mut control = host.region().control.lock().unwrap();
            self.cancel_state(&mut control)
        };
        effect(host);
    }

    pub(super) fn cancel_state(&self, control: &mut CaptureControl) -> CaptureTask {
        let cancelled = {
            let mut sessions = self.sessions.lock().unwrap();
            self.translation.lock().unwrap().cancel();
            self.capture_cancel.lock().unwrap().cancel();
            let was_active = sessions.active.is_some();
            let foreground = sessions.foreground.take();
            let Some(mut event) = sessions.active.clone().or_else(|| {
                sessions
                    .latest
                    .clone()
                    .filter(|event| event.stage == OcrStage::Ready)
            }) else {
                return Box::new(move |host| {
                    if let Some(hwnd) = foreground {
                        host.restore_foreground(hwnd);
                    }
                });
            };
            event.stage = OcrStage::Cancelled;
            event.picture = None;
            event.text.clear();
            sessions.active = None;
            sessions.latest = Some(event.clone());
            let ticket = control.invalidate(CaptureFeature::Ocr, event.id);
            (event, was_active, foreground, ticket)
        };
        Box::new(move |host| {
            let (event, was_active, foreground, ticket) = cancelled;
            let owner = event.id;
            host.region()
                .dismiss_owner_on(host.clone(), |purpose, id| purpose.is_snip() && id == owner);
            RegionService::release_owner_on(host.clone(), CaptureFeature::Ocr, owner);
            host.emit_ocr(&event);
            if was_active {
                Self::update_window_on(host.clone(), &event, ticket);
            }
            if let Some(hwnd) = foreground {
                host.restore_foreground(hwnd);
            }
        })
    }

    fn is_current(&self, id: u64) -> bool {
        self.sessions.lock().unwrap().is_current(id)
    }

    fn publish(&self, app: &AppHandle, event: OcrEvent, show: bool) -> bool {
        self.publish_on(tauri_host(app), event, show)
    }

    fn publish_on(&self, host: Arc<dyn CaptureHost>, event: OcrEvent, show: bool) -> bool {
        let Some(foreground) = self
            .sessions
            .lock()
            .unwrap()
            .update_with_foreground(event.clone())
        else {
            return false;
        };
        if let Some(hwnd) = foreground {
            host.restore_foreground(hwnd);
        }
        host.emit_ocr(&event);
        if show && event.mode != OcrMode::Silent && event.mode != OcrMode::Search {
            let ticket = host.region().control.lock().unwrap().current;
            Self::update_window_on(host, &event, ticket);
        }
        true
    }

    /// Validate again on the UI thread: a queued show from an older result must
    /// not reopen the overlay over a new snip or after the user cancels it.
    fn update_window_on(
        host: Arc<dyn CaptureHost>,
        event: &OcrEvent,
        ticket: Option<CaptureTicket>,
    ) {
        let (id, stage) = (event.id, event.stage);
        let _ = post_capture_ui(
            host,
            Box::new(move |host| {
                let control = host.region().control.lock().unwrap();
                if !ticket.is_some_and(|ticket| {
                    ticket.feature == CaptureFeature::Ocr
                        && ticket.id == id
                        && control.accepts(ticket)
                }) {
                    return;
                }
                let service = host.ocr();
                let sessions = service.sessions.lock().unwrap();
                if !sessions
                    .latest
                    .as_ref()
                    .is_some_and(|latest| latest.id == id && latest.stage == stage)
                {
                    return;
                }
                drop(sessions);
                drop(control);
                if stage == OcrStage::Cancelled {
                    host.hide_shell();
                } else {
                    host.show_shell();
                }
            }),
        );
    }

    fn finish_error(&self, app: &AppHandle, mut event: OcrEvent, error: String) {
        eprintln!("[ocr] session={} failed: {error}", event.id);
        event.stage = OcrStage::Error;
        event.error = Some(error);
        let search = event.mode == OcrMode::Search;
        if self.publish(app, event, true) && search {
            let _ = app.emit_to(
                "shell",
                "transportal://notice",
                "未识别到文字，请重新框选。",
            );
        }
    }

    fn finish_error_on(&self, host: Arc<dyn CaptureHost>, mut event: OcrEvent, error: String) {
        event.stage = OcrStage::Error;
        event.error = Some(error);
        let (foreground, ticket) = {
            let control = host.region().control.lock().unwrap();
            let Some(foreground) = self
                .sessions
                .lock()
                .unwrap()
                .update_with_foreground(event.clone())
            else {
                return;
            };
            (foreground, control.current)
        };
        if let Some(hwnd) = foreground {
            host.restore_foreground(hwnd);
        }
        host.emit_ocr(&event);
        if !matches!(event.mode, OcrMode::Silent | OcrMode::Search) {
            Self::update_window_on(host.clone(), &event, ticket);
        }
        if event.mode == OcrMode::Search {
            host.emit_notice("未识别到文字，请重新框选。");
        }
    }

    /// Legacy path: wait for the image the system screenshot tool publishes.
    fn run_capture(
        &self,
        app: &AppHandle,
        event: OcrEvent,
        baseline: u32,
        engine: Arc<dyn OcrEngine>,
        language: Option<String>,
    ) -> Result<(), String> {
        if !self.is_current(event.id) {
            return Ok(());
        }
        let token = self.capture_cancel.lock().unwrap().clone();
        if !self.prepare_external_capture(tauri_host(app), event.id, token)? {
            return Ok(());
        }
        if baseline == 0 {
            return Err("无法读取剪贴板版本，已停止截图识别以避免读取旧图片。".into());
        }

        let wait_start = Instant::now();
        let mut image_pending_since = None;
        let (image, image_revision) = loop {
            if !self.is_current(event.id) {
                return Ok(());
            }
            if wait_start.elapsed() >= CAPTURE_TIMEOUT {
                return Err(
                    "截图等待已超时。请重新截图，并确认 Windows 截图工具已开启自动复制到剪贴板。"
                        .into(),
                );
            }
            let revision = self.clipboard.revision();
            if revision != 0 && revision != baseline {
                match self.clipboard.origin() {
                    ClipboardOrigin::Other => {
                        // A later unrelated copy ends this request instead of
                        // silently feeding its contents into OCR/translation.
                        eprintln!(
                            "[ocr] session={} cancelled after an unrelated clipboard update",
                            event.id
                        );
                        self.cancel_owner_on(tauri_host(app), event.id);
                        return Ok(());
                    }
                    ClipboardOrigin::SnippingTool => {
                        if let Ok(image) = app.clipboard().read_image()
                            && self.clipboard.revision() == revision
                        {
                            break (image, revision);
                        }
                        let pending = image_pending_since.get_or_insert_with(Instant::now);
                        if pending.elapsed() > Duration::from_secs(3) {
                            return Err("截图工具未提供可读取的图片。请开启自动复制到剪贴板，再重新框选文字。".into());
                        }
                    }
                    ClipboardOrigin::Unavailable => {}
                }
            }
            std::thread::sleep(POLL_INTERVAL);
        };

        self.recognize_image(
            app,
            event,
            OcrImage {
                width: image.width(),
                height: image.height(),
                rgba: image.rgba(),
            },
            image_revision,
            engine,
            language,
        )
    }
}

fn recognize_with_chinese_retry(
    engine: &dyn OcrEngine,
    image: OcrImage<'_>,
    language: Option<&str>,
) -> Result<super::RecognizedText, String> {
    let mut result = engine.recognize(image, language)?;
    if result.text.trim().is_empty()
        && let Ok(info) = engine.info()
    {
        let chinese_tag = info
            .languages
            .iter()
            .find(|l| l.tag.eq_ignore_ascii_case("zh-Hans-CN"))
            .or_else(|| {
                info.languages
                    .iter()
                    .find(|l| l.tag.to_ascii_lowercase().starts_with("zh-hans"))
            })
            .or_else(|| {
                info.languages
                    .iter()
                    .find(|l| l.tag.to_ascii_lowercase().starts_with("zh"))
            })
            .map(|l| l.tag.as_str());
        if let Some(target_lang) = chinese_tag {
            let already_target = language.is_some_and(|l| l.eq_ignore_ascii_case(target_lang))
                || result.language.eq_ignore_ascii_case(target_lang);
            if !already_target
                && let Ok(retry_result) = engine.recognize(image, Some(target_lang))
                && !retry_result.text.trim().is_empty()
            {
                result = retry_result;
            }
        }
    }
    Ok(result)
}

pub fn percent_encode(input: &str) -> String {
    let mut encoded = String::new();
    for byte in input.as_bytes() {
        match *byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(*byte as char);
            }
            b' ' => encoded.push('+'),
            other => {
                use std::fmt::Write;
                let _ = write!(encoded, "%{:02X}", other);
            }
        }
    }
    encoded
}

pub fn resolve_search_url(engine: Option<&str>, sys_lang: &str, query: &str) -> String {
    let encoded_query = percent_encode(query.trim());
    let engine = engine.unwrap_or("auto");

    match engine {
        "bing" => format!("https://www.bing.com/search?q={encoded_query}"),
        "google" => format!("https://www.google.com/search?q={encoded_query}"),
        custom if custom.contains("%s") => custom.replace("%s", &encoded_query),
        custom if custom.starts_with("http://") || custom.starts_with("https://") => {
            format!("{custom}{encoded_query}")
        }
        _ => {
            let is_zh = sys_lang.to_ascii_lowercase().starts_with("zh");
            if is_zh {
                format!("https://www.bing.com/search?q={encoded_query}")
            } else {
                format!("https://www.google.com/search?q={encoded_query}")
            }
        }
    }
}

pub fn build_search_url(app: &AppHandle, query: &str) -> String {
    use crate::platform::PlatformSystem;
    use crate::platform::system::SystemOps;
    use tauri_plugin_store::StoreExt;

    let engine = if let Ok(store) = app.store("settings.json") {
        store
            .get("searchEngine")
            .and_then(|v| v.as_str().map(String::from))
    } else {
        None
    };

    let sys_lang = PlatformSystem::system_language();
    resolve_search_url(engine.as_deref(), &sys_lang, query)
}

impl OcrService {
    fn recognize_image(
        &self,
        app: &AppHandle,
        event: OcrEvent,
        image: OcrImage<'_>,
        image_revision: u32,
        engine: Arc<dyn OcrEngine>,
        language: Option<String>,
    ) -> Result<(), String> {
        self.recognize_image_on(
            tauri_host(app),
            event,
            image,
            image_revision,
            engine,
            language,
        )
    }

    fn recognize_image_on(
        &self,
        host: Arc<dyn CaptureHost>,
        mut event: OcrEvent,
        image: OcrImage<'_>,
        image_revision: u32,
        engine: Arc<dyn OcrEngine>,
        language: Option<String>,
    ) -> Result<(), String> {
        // Inference is serialized even if an earlier session was cancelled.
        let _inference = self.inference.lock().unwrap();
        if !self.is_current(event.id) {
            return Ok(());
        }
        event.stage = OcrStage::Recognizing;
        self.publish_on(host.clone(), event.clone(), true);
        let start = Instant::now();
        let result = recognize_with_chinese_retry(engine.as_ref(), image, language.as_deref())?;
        event.elapsed_ms = Some(start.elapsed().as_millis() as u64);
        if result.text.trim().is_empty() {
            return Err("未识别到文字。请缩小选区、放大文字，或在设置中切换 OCR 识别语言。".into());
        }
        event.stage = OcrStage::Ready;
        event.text = result.text;
        event.language = Some(result.language);
        event.picture = Some(OcrPicture::new(image, result.blocks)?);

        let foreground = {
            let mut sessions = self.sessions.lock().unwrap();
            if !sessions.is_current(event.id) {
                return Ok(());
            }
            if event.mode == OcrMode::Text
                || event.mode == OcrMode::Silent
                || event.mode == OcrMode::Search
            {
                let app = host.native_app()?;
                if event.mode == OcrMode::Silent || event.mode == OcrMode::Search {
                    match self.clipboard.write_text(app, &event.text) {
                        Ok(()) => event.copied = true,
                        Err(error) => event.copy_error = Some(format!("复制失败：{error}")),
                    }
                } else if image_revision != 0 && self.clipboard.revision() == image_revision {
                    match self.clipboard.write_text(app, &event.text) {
                        Ok(()) => event.copied = true,
                        Err(error) => {
                            event.copy_error =
                                Some(format!("自动复制失败，可点击复制重试：{error}"))
                        }
                    }
                } else {
                    event.copy_error = Some(if image_revision == 0 {
                        "无法确认剪贴板是否变化，请点击复制文字。".into()
                    } else {
                        "剪贴板已有新内容，识别文字未自动复制。".into()
                    });
                }
            }
            if event.mode == OcrMode::Search {
                let app = host.native_app()?;
                let clean_query = event
                    .text
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                let url = build_search_url(app, &clean_query);
                use tauri_plugin_opener::OpenerExt;
                if let Err(error) = app.opener().open_url(&url, None::<&str>) {
                    eprintln!("[ocr_search] Failed to open search url: {error}");
                    let _ = app.emit_to(
                        "shell",
                        "transportal://notice",
                        format!("打开搜索失败：{error}"),
                    );
                }
            }
            sessions.update(event.clone());
            if event.mode == OcrMode::Silent || event.mode == OcrMode::Search {
                sessions.foreground.take()
            } else {
                None
            }
        };
        if let Some(hwnd) = foreground {
            host.restore_foreground(hwnd);
        }
        eprintln!(
            "[ocr] session={} engine={} language={} chars={} recognition_ms={}",
            event.id,
            event.engine,
            event.language.as_deref().unwrap_or(""),
            event.text.chars().count(),
            event.elapsed_ms.unwrap_or(0)
        );
        host.emit_ocr(&event);
        if event.mode != OcrMode::Silent && event.mode != OcrMode::Search {
            let ticket = host.region().control.lock().unwrap().current;
            Self::update_window_on(host, &event, ticket);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_error_does_not_take_the_new_sessions_foreground() {
        let mut sessions = SessionState::default();
        let mut old = sessions.begin(OcrMode::Search, "onnx").unwrap();
        old.stage = OcrStage::Cancelled;
        sessions.update(old.clone());
        let current = sessions.begin(OcrMode::Card, "onnx").unwrap();
        sessions.foreground = Some(42);
        old.stage = OcrStage::Error;
        assert_eq!(sessions.update_with_foreground(old), None);
        assert_eq!(sessions.foreground, Some(42));
        assert!(sessions.is_current(current.id));
        let mut failed = current;
        failed.stage = OcrStage::Error;
        assert_eq!(sessions.update_with_foreground(failed), Some(Some(42)));
        assert!(sessions.active.is_none());
    }

    #[test]
    fn repeated_trigger_cannot_change_an_active_translation_to_text_only() {
        let mut state = SessionState::default();
        let first = state.begin(OcrMode::Picture, "windows").unwrap();
        assert!(state.begin(OcrMode::Text, "windows").is_err());
        assert_eq!(state.active.unwrap().mode, first.mode);
    }

    #[test]
    fn cancel_invalidates_in_flight_results_even_after_a_new_request() {
        let mut state = SessionState::default();
        let mut first = state.begin(OcrMode::Text, "windows").unwrap();
        first.stage = OcrStage::Cancelled;
        assert!(state.update(first.clone()));
        let second = state.begin(OcrMode::Picture, "windows").unwrap();
        first.stage = OcrStage::Ready;
        first.text = "stale text".into();
        assert!(!state.update(first));
        assert!(state.is_current(second.id));
        assert_eq!(state.latest.unwrap().stage, OcrStage::Capturing);
    }

    #[test]
    fn ready_and_error_release_the_session_and_cannot_be_replayed() {
        let mut state = SessionState::default();
        for stage in [OcrStage::Ready, OcrStage::Error] {
            let mut event = state.begin(OcrMode::Text, "windows").unwrap();
            event.stage = stage;
            assert!(state.update(event.clone()));
            assert!(!state.update(event));
            assert!(state.active.is_none());
        }
    }

    #[test]
    fn session_state_tracks_and_clears_foreground_handle() {
        let mut state = SessionState::default();
        let _ = state.begin(OcrMode::Silent, "mock").unwrap();
        state.foreground = Some(12345);
        assert_eq!(state.foreground, Some(12345));
        let taken = state.foreground.take();
        assert_eq!(taken, Some(12345));
        assert_eq!(state.foreground, None);
    }

    struct MockBilingualRetryEngine;
    impl OcrEngine for MockBilingualRetryEngine {
        fn id(&self) -> &'static str {
            "mock"
        }
        fn info(&self) -> Result<OcrEngineInfo, String> {
            Ok(OcrEngineInfo {
                id: "mock".into(),
                label: "Mock Engine".into(),
                languages: vec![
                    crate::core::ocr::OcrLanguage {
                        tag: "en-US".into(),
                        label: "English".into(),
                    },
                    crate::core::ocr::OcrLanguage {
                        tag: "zh-Hans-CN".into(),
                        label: "Chinese".into(),
                    },
                ],
                available: true,
                error: None,
            })
        }
        fn recognize(
            &self,
            _: OcrImage<'_>,
            lang: Option<&str>,
        ) -> Result<crate::core::ocr::RecognizedText, String> {
            if lang == Some("zh-Hans-CN") {
                Ok(crate::core::ocr::RecognizedText {
                    text: "测试文字识别".into(),
                    language: "zh-Hans-CN".into(),
                    blocks: vec![],
                })
            } else {
                Ok(crate::core::ocr::RecognizedText {
                    text: "".into(),
                    language: "en-US".into(),
                    blocks: vec![],
                })
            }
        }
    }

    #[test]
    fn empty_recognition_retries_with_chinese_when_available() {
        let engine = MockBilingualRetryEngine;
        let dummy_pixels = vec![255u8; 16];
        let image = OcrImage {
            width: 2,
            height: 2,
            rgba: &dummy_pixels,
        };
        let result = recognize_with_chinese_retry(&engine, image, None).unwrap();
        assert_eq!(result.text, "测试文字识别");
        assert_eq!(result.language, "zh-Hans-CN");
    }

    #[test]
    fn recognition_does_not_retry_if_already_chinese() {
        struct MockAlwaysEmptyChineseEngine;
        impl OcrEngine for MockAlwaysEmptyChineseEngine {
            fn id(&self) -> &'static str {
                "mock_zh"
            }
            fn info(&self) -> Result<OcrEngineInfo, String> {
                Ok(OcrEngineInfo {
                    id: "mock_zh".into(),
                    label: "Mock Chinese".into(),
                    languages: vec![crate::core::ocr::OcrLanguage {
                        tag: "zh-Hans-CN".into(),
                        label: "Chinese".into(),
                    }],
                    available: true,
                    error: None,
                })
            }
            fn recognize(
                &self,
                _: OcrImage<'_>,
                _: Option<&str>,
            ) -> Result<crate::core::ocr::RecognizedText, String> {
                Ok(crate::core::ocr::RecognizedText {
                    text: "".into(),
                    language: "zh-Hans-CN".into(),
                    blocks: vec![],
                })
            }
        }
        let engine = MockAlwaysEmptyChineseEngine;
        let dummy_pixels = vec![255u8; 16];
        let image = OcrImage {
            width: 2,
            height: 2,
            rgba: &dummy_pixels,
        };
        let result = recognize_with_chinese_retry(&engine, image, Some("zh-Hans-CN")).unwrap();
        assert!(result.text.is_empty());
    }

    #[test]
    fn test_percent_encode() {
        assert_eq!(percent_encode("hello world"), "hello+world");
        assert_eq!(percent_encode("rust & c++"), "rust+%26+c%2B%2B");
        assert_eq!(
            percent_encode("中文 搜索"),
            "%E4%B8%AD%E6%96%87+%E6%90%9C%E7%B4%A2"
        );
    }

    #[test]
    fn search_mode_can_begin_and_update() {
        let mut state = SessionState::default();
        let event = state.begin(OcrMode::Search, "windows").unwrap();
        assert_eq!(event.mode, OcrMode::Search);
        assert_eq!(event.stage, OcrStage::Capturing);
    }

    #[test]
    fn test_resolve_search_url() {
        // Auto: English system resolves to Google
        assert_eq!(
            resolve_search_url(Some("auto"), "en-US", "rust"),
            "https://www.google.com/search?q=rust"
        );
        assert_eq!(
            resolve_search_url(None, "en-US", "rust"),
            "https://www.google.com/search?q=rust"
        );
        // Auto: Chinese system resolves to Bing
        assert_eq!(
            resolve_search_url(Some("auto"), "zh-CN", "rust"),
            "https://www.bing.com/search?q=rust"
        );
        assert_eq!(
            resolve_search_url(Some("auto"), "zh-Hans", "rust"),
            "https://www.bing.com/search?q=rust"
        );
        // Explicit selection overrides system language
        assert_eq!(
            resolve_search_url(Some("bing"), "en-US", "rust"),
            "https://www.bing.com/search?q=rust"
        );
        assert_eq!(
            resolve_search_url(Some("google"), "zh-CN", "rust"),
            "https://www.google.com/search?q=rust"
        );
    }
}
