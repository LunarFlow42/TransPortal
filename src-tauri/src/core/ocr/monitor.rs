//! Explicit, cancellable monitoring of one physical desktop region.

use super::capture_host::{
    CaptureControl, CaptureFeature, CaptureHost, CaptureTask, CaptureTicket, post_capture_ui,
    post_capture_ui_with_failure, tauri_host,
};
use super::picture::{
    Cancellation, OcrPicture, PictureTranslation, TranslationCache, translate_blocks,
};
use super::region::{RegionPurpose, RegionService};
use crate::core::translation::OpenAiConfig;
use crate::platform::desktop::{DesktopCapture, ScreenRect};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::AppHandle;

pub const MONITOR_EVENT: &str = "transportal://auto-ocr";

#[derive(Clone, Deserialize)]
pub struct MonitorOptions {
    pub provider: String,
    #[serde(alias = "openaiConfig")]
    pub openai_config: Option<OpenAiConfig>,
    #[serde(alias = "targetLang")]
    pub target_lang: String,
    #[serde(alias = "intervalMs")]
    pub interval_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct MonitorFrame {
    pub number: u64,
    pub picture: OcrPicture,
    pub translation: Option<PictureTranslation>,
    pub engine: String,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct MonitorUpdate {
    pub id: u64,
    pub revision: u64,
    pub active: bool,
    pub selecting: bool,
    pub paused: bool,
    pub stage: String,
    pub interval_ms: u64,
    pub checks: u64,
    pub target_lang: String,
    pub region: Option<ScreenRect>,
    pub frame: Option<MonitorFrame>,
    pub error: Option<String>,
}

#[derive(Default)]
struct MonitorState {
    generation: u64,
    update: MonitorUpdate,
    options: Option<MonitorOptions>,
    cancel: Cancellation,
}

impl MonitorState {
    fn accepts_work(&self, id: u64, generation: u64, cancel: &Cancellation) -> bool {
        self.update.id == id
            && self.generation == generation
            && self.update.active
            && !self.update.selecting
            && !self.update.paused
            && !cancel.is_cancelled()
    }
    fn accepts_selection(&self, id: u64, cancel: &Cancellation) -> bool {
        self.update.id == id
            && self.update.active
            && self.update.selecting
            && !cancel.is_cancelled()
    }
}
pub struct MonitorService {
    desktop: Arc<dyn DesktopCapture>,
    state: Mutex<MonitorState>,
}

impl Default for MonitorService {
    fn default() -> Self {
        Self {
            desktop: crate::platform::desktop(),
            state: Mutex::new(MonitorState::default()),
        }
    }
}

impl MonitorService {
    #[cfg(test)]
    pub(super) fn capture_locks_available(&self) -> bool {
        self.state.try_lock().is_ok()
    }
    #[cfg(test)]
    pub(super) fn with_desktop(desktop: Arc<dyn DesktopCapture>) -> Self {
        Self {
            desktop,
            state: Mutex::new(MonitorState::default()),
        }
    }

    #[cfg(test)]
    pub(super) fn capture_snapshot(&self) -> (u64, bool, bool) {
        let state = self.state.lock().unwrap();
        (
            state.update.id,
            state.update.active,
            state.cancel.is_cancelled(),
        )
    }
    pub fn latest(&self) -> MonitorUpdate {
        self.state.lock().unwrap().update.clone()
    }

    fn selection_failed_on(&self, host: Arc<dyn CaptureHost>, id: u64, error: String) {
        // Logical failure must settle even if the UI dispatcher is unavailable.
        let (ticket, update, generation) = {
            let control = host.region().control.lock().unwrap();
            let Some(ticket) = control
                .current
                .filter(|ticket| ticket.feature == CaptureFeature::Monitor && ticket.id == id)
            else {
                return;
            };
            let mut state = self.state.lock().unwrap();
            if state.update.id != id || !state.update.active || !state.update.selecting {
                return;
            }
            state.options = None;
            state.update.active = false;
            state.update.selecting = false;
            state.update.stage = "error".into();
            state.update.error = Some(error);
            state.update.revision += 1;
            (ticket, state.update.clone(), state.generation)
        };
        RegionService::release_owner_on(host.clone(), CaptureFeature::Monitor, id);
        Self::emit_update_on(host.clone(), generation, update.clone());
        Self::show_update_on(host, id, update.revision, None, Some(ticket));
    }

    fn show_update_on(
        host: Arc<dyn CaptureHost>,
        id: u64,
        revision: u64,
        cancel: Option<Cancellation>,
        ticket: Option<CaptureTicket>,
    ) {
        let _ = post_capture_ui(
            host,
            Box::new(move |host| {
                let control = host.region().control.lock().unwrap();
                if !ticket.is_some_and(|ticket| {
                    ticket.feature == CaptureFeature::Monitor
                        && ticket.id == id
                        && control.accepts(ticket)
                }) {
                    return;
                }
                let service = host.monitor();
                let state = service.state.lock().unwrap();
                let owns = state.update.id == id
                    && match cancel {
                        Some(cancel) => {
                            state.update.active && !state.update.selecting && !cancel.is_cancelled()
                        }
                        None => state.update.revision == revision && !state.update.active,
                    };
                drop(state);
                drop(control);
                if owns {
                    host.region()
                        .restore_owner_shell_on(host.as_ref(), RegionPurpose::Monitor, id);
                }
            }),
        );
    }

    fn emit_update_on(host: Arc<dyn CaptureHost>, generation: u64, update: MonitorUpdate) {
        let _ = post_capture_ui(
            host,
            Box::new(move |host| {
                let state = host.monitor().state.lock().unwrap();
                let accepts = state.generation == generation
                    && state.update.id == update.id
                    && state.update.revision == update.revision;
                drop(state);
                if accepts {
                    host.emit_monitor(&update);
                }
            }),
        );
    }

    fn work_current(&self, id: u64, generation: u64, cancel: &Cancellation) -> bool {
        self.state
            .lock()
            .unwrap()
            .accepts_work(id, generation, cancel)
    }

    fn update_on(
        &self,
        host: Arc<dyn CaptureHost>,
        id: u64,
        generation: u64,
        cancel: &Cancellation,
        change: impl FnOnce(&mut MonitorUpdate),
    ) -> bool {
        let update = {
            let mut state = self.state.lock().unwrap();
            if !state.accepts_work(id, generation, cancel) {
                return false;
            }
            change(&mut state.update);
            state.update.revision += 1;
            state.update.clone()
        };
        Self::emit_update_on(host, generation, update);
        self.work_current(id, generation, cancel)
    }

    pub async fn begin(&self, app: &AppHandle, options: MonitorOptions) -> Result<u64, String> {
        self.begin_on(tauri_host(app), options).await
    }

    pub(super) async fn begin_on(
        &self,
        host: Arc<dyn CaptureHost>,
        options: MonitorOptions,
    ) -> Result<u64, String> {
        if !self.desktop.supports_monitoring() {
            return Err(
                "当前桌面尚未实现 ScreenCast/PipeWire 持续捕获；请使用授权的一次性截图 OCR。"
                    .into(),
            );
        }
        if !(500..=30_000).contains(&options.interval_ms)
            || options.target_lang.trim().is_empty()
            || options.target_lang.len() > 32
        {
            return Err("请选择有效的刷新间隔和目标语言。".into());
        }
        #[cfg(test)]
        host.checkpoint("ValidatedMonitor");
        let (id, cancel, stopped, cancelled, update, generation) = {
            let mut control = host.region().control.lock().unwrap();
            let stopped = self.stop_state(&mut control, true);
            let cancelled = host.ocr().cancel_state(&mut control);
            let mut state = self.state.lock().unwrap();
            let id = state.update.id + 1;
            let revision = state.update.revision + 1;
            state.cancel = Cancellation::default();
            state.generation += 1;
            state.options = Some(options.clone());
            state.update = MonitorUpdate {
                id,
                revision,
                active: true,
                selecting: true,
                stage: "selecting".into(),
                interval_ms: options.interval_ms,
                target_lang: options.target_lang.clone(),
                ..Default::default()
            };
            control.begin(CaptureFeature::Monitor, id);
            (
                id,
                state.cancel.clone(),
                stopped,
                cancelled,
                state.update.clone(),
                state.generation,
            )
        };
        #[cfg(test)]
        host.checkpoint("BeginMonitor");
        Self::emit_update_on(host.clone(), generation, update);
        stopped(host.clone());
        cancelled(host.clone());
        let token = cancel.clone();
        let (complete, wait) = tokio::sync::oneshot::channel();
        host.spawn_capture(Box::new(move |host| {
            let result = host
                .region()
                .freeze_on(host.clone(), RegionPurpose::Monitor, id, token);
            let _ = complete.send(result);
        }));
        let result = wait
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result);
        let selection = match result {
            Ok(selection) => selection,
            Err(error) => {
                self.selection_failed_on(host.clone(), id, error.clone());
                return Err(error);
            }
        };
        if !self.state.lock().unwrap().accepts_selection(id, &cancel) {
            host.region()
                .dismiss_owner_on(host.clone(), |purpose, owner| {
                    purpose == RegionPurpose::Monitor && owner == id
                });
            return Err("已取消区域选择。".into());
        }
        #[cfg(test)]
        host.checkpoint("QueueMonitor");
        let queued = post_capture_ui_with_failure(
            host.clone(),
            Box::new(move |host| {
                let service = host.monitor();
                let region = host.region();
                if let Err(error) = region.present_on(host.clone(), selection) {
                    region.dismiss_owner_on(host.clone(), |purpose, owner| {
                        purpose == RegionPurpose::Monitor && owner == id
                    });
                    service.selection_failed_on(host.clone(), id, error);
                }
            }),
            Box::new(move |host, error| {
                host.region()
                    .dismiss_owner_on(host.clone(), |purpose, owner| {
                        purpose == RegionPurpose::Monitor && owner == id
                    });
                host.monitor().selection_failed_on(host.clone(), id, error);
            }),
        );
        if let Err(error) = queued {
            host.region()
                .dismiss_owner_on(host.clone(), |purpose, owner| {
                    purpose == RegionPurpose::Monitor && owner == id
                });
            self.selection_failed_on(host.clone(), id, error.clone());
            return Err(error);
        }
        Ok(id)
    }

    /// The shared selector confirmed a rectangle for monitor `id`.
    pub(super) fn confirm_on(
        &self,
        host: Arc<dyn CaptureHost>,
        id: u64,
        region: ScreenRect,
    ) -> Result<(), String> {
        region.validate()?;
        let (cancel, options, update, generation) = {
            let mut state = self.state.lock().unwrap();
            if state.update.id != id || !state.update.selecting || state.cancel.is_cancelled() {
                return Err("区域选择已过期。".into());
            }
            let options = state.options.clone().ok_or("自动翻译配置已过期。")?;
            state.update.selecting = false;
            state.update.region = Some(region);
            state.update.stage = "watching".into();
            state.update.revision += 1;
            state.generation += 1;
            (
                state.cancel.clone(),
                options,
                state.update.clone(),
                state.generation,
            )
        };
        let revision = update.revision;
        Self::emit_update_on(host.clone(), generation, update);
        let ticket = host.region().control.lock().unwrap().current;
        Self::show_update_on(host.clone(), id, revision, Some(cancel.clone()), ticket);
        if self.work_current(id, generation, &cancel) {
            Self::spawn_on(host, id, generation, region, options, cancel);
        }
        Ok(())
    }

    fn spawn_on(
        host: Arc<dyn CaptureHost>,
        id: u64,
        generation: u64,
        region: ScreenRect,
        options: MonitorOptions,
        cancel: Cancellation,
    ) {
        let work = host.clone();
        host.spawn_monitor(Box::pin(async move {
            work.monitor()
                .run_on(work.clone(), id, generation, region, options, cancel)
                .await;
        }));
    }

    pub fn stop(&self, app: &AppHandle, discard: bool) {
        self.stop_on(tauri_host(app), discard);
    }

    pub(super) fn stop_on(&self, host: Arc<dyn CaptureHost>, discard: bool) {
        let effect = {
            let mut control = host.region().control.lock().unwrap();
            self.stop_state(&mut control, discard)
        };
        effect(host);
    }

    pub(super) fn stop_owner_on(&self, host: Arc<dyn CaptureHost>, id: u64) {
        let effect = {
            let mut control = host.region().control.lock().unwrap();
            if self.state.lock().unwrap().update.id != id {
                return;
            }
            self.stop_state(&mut control, true)
        };
        effect(host);
    }

    pub(super) fn stop_state(&self, control: &mut CaptureControl, discard: bool) -> CaptureTask {
        let mut state = self.state.lock().unwrap();
        let selecting = state.update.selecting;
        let id = state.update.id;
        state.cancel.cancel();
        state.generation += 1;
        state.options = None;
        state.update.active = false;
        state.update.paused = false;
        state.update.selecting = false;
        state.update.stage = "stopped".into();
        state.update.error = None;
        if discard {
            state.update.frame = None;
        }
        state.update.revision += 1;
        let update = state.update.clone();
        let generation = state.generation;
        let revision = state.update.revision;
        let ticket = control.invalidate(CaptureFeature::Monitor, id);
        drop(state);
        Box::new(move |host| {
            Self::emit_update_on(host.clone(), generation, update);
            host.region()
                .dismiss_owner_on(host.clone(), |purpose, owner| {
                    purpose == RegionPurpose::Monitor && owner == id
                });
            RegionService::release_owner_on(host.clone(), CaptureFeature::Monitor, id);
            if selecting {
                Self::show_update_on(host, id, revision, None, ticket);
            }
        })
    }

    pub fn pause(&self, app: &AppHandle, paused: bool) -> Result<(), String> {
        self.pause_on(tauri_host(app), paused)
    }

    pub(super) fn pause_on(&self, host: Arc<dyn CaptureHost>, paused: bool) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        if !state.update.active || state.update.selecting {
            return Err("没有正在运行的区域翻译。".into());
        }
        if state.update.paused == paused {
            return Ok(());
        }
        let restart = if paused {
            None
        } else {
            Some((
                state.update.region.ok_or("区域丢失。")?,
                state.options.clone().ok_or("配置丢失。")?,
            ))
        };
        state.cancel.cancel();
        state.generation += 1;
        if !paused {
            state.cancel = Cancellation::default();
        }
        state.update.paused = paused;
        state.update.stage = if paused { "paused" } else { "watching" }.into();
        state.update.error = None;
        state.update.revision += 1;
        let update = state.update.clone();
        let (id, generation, cancel) = (state.update.id, state.generation, state.cancel.clone());
        drop(state);
        Self::emit_update_on(host.clone(), generation, update);
        if let Some((region, options)) = restart
            && self.work_current(id, generation, &cancel)
        {
            Self::spawn_on(host, id, generation, region, options, cancel);
        }
        Ok(())
    }

    async fn run_on(
        &self,
        host: Arc<dyn CaptureHost>,
        id: u64,
        generation: u64,
        region: ScreenRect,
        options: MonitorOptions,
        cancel: Cancellation,
    ) {
        if !self.work_current(id, generation, &cancel) {
            return;
        }
        let provider = host.monitor_provider(&options);
        let mut cache = TranslationCache::new();
        let mut previous = None;
        // Give the region selector's hide a chance to reach the compositor.
        host.monitor_delay(Duration::from_millis(120)).await;
        while self.work_current(id, generation, &cancel) {
            let result = self
                .tick(
                    host.clone(),
                    id,
                    generation,
                    region,
                    &options.target_lang,
                    provider.clone(),
                    &cancel,
                    &mut cache,
                    &mut previous,
                )
                .await;
            let failed = result.is_err();
            if let Err(error) = result {
                self.update_on(host.clone(), id, generation, &cancel, |state| {
                    state.stage = "error".into();
                    state.error = Some(error);
                });
            }
            let delay = if failed {
                options.interval_ms.max(5000)
            } else {
                options.interval_ms
            };
            tokio::select! { biased;
                _ = cancel.cancelled() => break,
                _ = host.monitor_delay(Duration::from_millis(delay)) => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn tick(
        &self,
        host: Arc<dyn CaptureHost>,
        id: u64,
        generation: u64,
        region: ScreenRect,
        target: &str,
        provider: Arc<dyn crate::core::translation::Translator>,
        cancel: &Cancellation,
        cache: &mut TranslationCache,
        previous: &mut Option<[u8; 32]>,
    ) -> Result<(), String> {
        if !self.work_current(id, generation, cancel) {
            return Ok(());
        }
        let image = host.monitor_capture(region).await?;
        if !self.work_current(id, generation, cancel) {
            return Ok(());
        }
        let fingerprint: [u8; 32] = Sha256::digest(image.as_raw()).into();
        let checked = {
            let mut state = self.state.lock().unwrap();
            if !state.accepts_work(id, generation, cancel) {
                return Ok(());
            }
            state.update.checks += 1;
            state.update.revision += 1;
            state.update.clone()
        };
        if previous.as_ref() == Some(&fingerprint) {
            #[cfg(test)]
            host.checkpoint("MonitorUnchanged");
            Self::emit_update_on(host, generation, checked);
            return Ok(());
        }
        if !self.update_on(host.clone(), id, generation, cancel, |state| {
            state.stage = "recognizing".into();
            state.error = None;
        }) {
            return Ok(());
        }
        let (picture, engine, elapsed_ms) = host.monitor_recognize(image, cancel.clone()).await?;
        if !self.work_current(id, generation, cancel) {
            return Ok(());
        }
        if !self.update_on(host.clone(), id, generation, cancel, |state| {
            state.stage = "translating".into();
            state.frame = Some(MonitorFrame {
                number: state.frame.as_ref().map_or(1, |frame| frame.number + 1),
                picture: picture.clone(),
                translation: None,
                engine,
                elapsed_ms,
            });
        }) {
            return Ok(());
        }
        let translation =
            translate_blocks(&picture.blocks, provider, target, cache, cancel).await?;
        let success = translation.succeeded();
        let error = translation
            .blocks
            .iter()
            .find_map(|block| block.error.clone());
        if !self.update_on(host.clone(), id, generation, cancel, |state| {
            state.stage = if success { "watching" } else { "error" }.into();
            state.error = error.clone();
            if let Some(frame) = &mut state.frame {
                frame.translation = Some(translation);
            }
        }) {
            return Ok(());
        }
        if success {
            *previous = Some(fingerprint);
            Ok(())
        } else {
            Err(error.unwrap_or_else(|| "翻译失败，将自动重试。".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_window_failure_must_still_own_the_selecting_monitor() {
        let mut state = MonitorState::default();
        state.update.id = 1;
        state.update.active = true;
        state.update.selecting = true;
        let old = state.cancel.clone();
        assert!(state.accepts_selection(1, &old));
        state.cancel.cancel();
        assert!(!state.accepts_selection(1, &old));
        state.cancel = Cancellation::default();
        state.update.id = 2;
        assert!(!state.accepts_selection(1, &old));
        assert!(state.accepts_selection(2, &state.cancel));
        state.update.selecting = false;
        assert!(!state.accepts_selection(2, &state.cancel));
    }
}
