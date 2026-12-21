//! One shared, temporary native region selector for snips and auto-translation.
//!
//! The desktop is frozen into a full-screen webview (`#/ocr-region`) so the
//! user drags a rectangle over a still image. Snips crop that frozen image,
//! which needs no clipboard, no system screenshot tool and no compositor delay.

use super::OcrMode;
use super::capture_host::{
    CaptureControl, CaptureFeature, CaptureHost, CaptureUi, post_capture_ui,
    post_capture_ui_with_failure, tauri_host,
};
use super::picture::Cancellation;
use crate::platform::PlatformWindow;
use crate::platform::desktop::{DesktopCapture, ScreenRect};
use crate::platform::window::WindowOps;
use base64::{Engine, engine::general_purpose::STANDARD};
use image::ImageEncoder;
use image::codecs::jpeg::JpegEncoder;
use serde::Serialize;
use std::sync::{Arc, Mutex};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder,
};

pub const SELECTION_EVENT: &str = "transportal://region-selection";
pub const WINDOW_LABEL: &str = "ocr-region";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RegionPurpose {
    Text,
    Translate,
    Picture,
    Card,
    Silent,
    Search,
    Monitor,
}

impl RegionPurpose {
    pub fn is_snip(self) -> bool {
        matches!(
            self,
            Self::Text | Self::Translate | Self::Picture | Self::Card | Self::Silent | Self::Search
        )
    }
}

impl From<OcrMode> for RegionPurpose {
    fn from(mode: OcrMode) -> Self {
        match mode {
            OcrMode::Text => Self::Text,
            OcrMode::Picture => Self::Picture,
            OcrMode::Card => Self::Card,
            OcrMode::Silent => Self::Silent,
            OcrMode::Search => Self::Search,
        }
    }
}

#[derive(Clone, Serialize)]
pub struct RegionSelection {
    pub id: u64,
    pub purpose: RegionPurpose,
    pub bounds: ScreenRect,
    pub image_data_url: Option<String>,
}

/// Encode the captured desktop snapshot as a lightweight JPEG Data URL for the UI freeze background.
pub fn encode_frozen_jpeg(image: &image::RgbaImage) -> Option<String> {
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 {
        return None;
    }
    let raw = image.as_raw();
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    let (chunks, _) = raw.as_chunks::<4>();
    for chunk in chunks {
        rgb.extend_from_slice(&chunk[..3]);
    }
    let mut bytes = Vec::new();
    let encoder = JpegEncoder::new_with_quality(&mut bytes, 85);
    encoder
        .write_image(&rgb, width, height, image::ExtendedColorType::Rgb8)
        .ok()?;
    Some(format!("data:image/jpeg;base64,{}", STANDARD.encode(bytes)))
}

/// A confirmed rectangle together with the frozen pixels it was drawn on.
pub struct ConfirmedRegion {
    pub purpose: RegionPurpose,
    pub owner: u64,
    pub region: ScreenRect,
    pub bounds: ScreenRect,
    pub frozen: Arc<image::RgbaImage>,
    pub foreground: Option<usize>,
}

impl ConfirmedRegion {
    /// Crop the frozen desktop instead of re-capturing the live screen.
    pub fn crop(&self) -> Result<image::RgbaImage, String> {
        crop(&self.frozen, self.bounds, self.region)
    }
}

pub fn crop(
    frozen: &image::RgbaImage,
    bounds: ScreenRect,
    region: ScreenRect,
) -> Result<image::RgbaImage, String> {
    region.validate()?;
    if !bounds.contains(&region)
        || frozen.width() != bounds.width
        || frozen.height() != bounds.height
    {
        return Err("选区超出屏幕范围。".into());
    }
    let x = (i64::from(region.x) - i64::from(bounds.x)) as u32;
    let y = (i64::from(region.y) - i64::from(bounds.y)) as u32;
    Ok(image::imageops::crop_imm(frozen, x, y, region.width, region.height).to_image())
}

struct Pending {
    selection: RegionSelection,
    owner: u64,
    frozen: Arc<image::RgbaImage>,
    cancel: Cancellation,
    foreground: Option<usize>,
}

#[derive(Default)]
struct State {
    next_id: u64,
    pending: Option<Pending>,
    // Independent of `pending`: a monitor retains exclusion after confirming
    // its rectangle; an OCR worker may release it after `take` has returned.
    exclusion: Option<(RegionPurpose, u64)>,
}

impl State {
    fn reserve(&mut self) -> u64 {
        if let Some(previous) = self.pending.take() {
            previous.cancel.cancel();
        }
        self.next_id += 1;
        self.next_id
    }
    fn accepts(&self, id: u64, cancel: &Cancellation) -> bool {
        self.next_id == id && !cancel.is_cancelled()
    }

    fn claim_exclusion(&mut self, purpose: RegionPurpose, owner: u64) -> u64 {
        let id = self.reserve();
        self.exclusion = Some((purpose, owner));
        id
    }

    fn release_exclusion(&mut self, matches: impl Fn(RegionPurpose, u64) -> bool) -> bool {
        if self
            .exclusion
            .is_some_and(|(purpose, owner)| matches(purpose, owner))
        {
            self.exclusion = None;
            true
        } else {
            false
        }
    }
}
/// Reserve under State, then release it before any UI dispatch/wait. Keeping
/// this boundary in one helper lets a real-thread test exercise the protocol.
fn prepare_capture(
    state: &Mutex<State>,
    purpose: RegionPurpose,
    owner: u64,
    cancel: &Cancellation,
    prepare_ui: impl FnOnce(u64) -> Result<bool, String>,
) -> Result<u64, String> {
    let id = {
        let mut state = state.lock().unwrap();
        if cancel.is_cancelled() {
            return Err("已取消区域选择。".into());
        }
        state.claim_exclusion(purpose, owner)
    };
    if prepare_ui(id)? {
        Ok(id)
    } else {
        Err("已取消区域选择。".into())
    }
}

pub struct RegionService {
    desktop: Arc<dyn DesktopCapture>,
    state: Mutex<State>,
    pub(super) control: Mutex<CaptureControl>,
    pub(super) ui: CaptureUi,
}

impl Default for RegionService {
    fn default() -> Self {
        Self {
            desktop: crate::platform::desktop(),
            state: Mutex::new(State::default()),
            control: Mutex::new(CaptureControl::default()),
            ui: CaptureUi::default(),
        }
    }
}

impl RegionService {
    #[cfg(test)]
    pub(super) fn capture_locks_available(&self) -> bool {
        self.control.try_lock().is_ok() && self.state.try_lock().is_ok()
    }
    #[cfg(test)]
    pub(super) fn with_desktop(desktop: Arc<dyn DesktopCapture>) -> Self {
        Self {
            desktop,
            state: Mutex::new(State::default()),
            control: Mutex::new(CaptureControl::default()),
            ui: CaptureUi::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn capture_snapshot(&self) -> (u64, u64, u64, u64, u64) {
        let state = self.state.lock().unwrap();
        let encode = |p: RegionPurpose| if p == RegionPurpose::Monitor { 2 } else { 1 };
        let (kind, owner) = state.exclusion.map_or((0, 0), |(p, id)| (encode(p), id));
        let (pending_kind, pending_owner) = state
            .pending
            .as_ref()
            .map_or((0, 0), |p| (encode(p.selection.purpose), p.owner));
        (state.next_id, kind, owner, pending_kind, pending_owner)
    }
    pub(super) fn desktop(&self) -> Arc<dyn DesktopCapture> {
        self.desktop.clone()
    }
    pub fn selection(&self) -> Option<RegionSelection> {
        let state = self.state.lock().unwrap();
        state
            .pending
            .as_ref()
            .filter(|pending| !pending.cancel.is_cancelled())
            .map(|pending| pending.selection.clone())
    }

    pub fn get_frozen_pixels(&self, id: u64) -> Result<Vec<u8>, String> {
        let state = self.state.lock().unwrap();
        let pending = state
            .pending
            .as_ref()
            .filter(|p| p.selection.id == id)
            .ok_or("区域选择已过期。")?;
        if pending.cancel.is_cancelled() {
            return Err("区域选择已取消。".into());
        }
        let frozen = Arc::clone(&pending.frozen);
        drop(state); // A 4K IPC copy must not block cancel or the next capture.
        Ok(frozen.as_raw().clone())
    }

    /// Keep our own overlay windows out of desktop captures.
    pub(super) fn exclude_windows(&self, app: &AppHandle, enabled: bool) -> Result<(), String> {
        let mut result = Ok(());
        for label in ["shell", "settings", WINDOW_LABEL] {
            if let Some(window) = app.get_webview_window(label)
                && let Err(error) = self.desktop.exclude(&window, enabled)
                && enabled
            {
                result = Err(error);
            }
        }
        result
    }

    /// Release only the caller's capture exclusion, atomically with a new
    /// freeze's claim and native exclusion calls.
    pub(super) fn release_on(
        host: Arc<dyn CaptureHost>,
        matches: impl Fn(RegionPurpose, u64) -> bool + Send + Sync + 'static,
    ) {
        let matches = Arc::new(matches);
        let failed_matches = matches.clone();
        let _ = post_capture_ui_with_failure(
            host,
            Box::new(move |host| {
                let service = host.region();
                let released = service
                    .state
                    .lock()
                    .unwrap()
                    .release_exclusion(matches.as_ref());
                if released {
                    let _ = host.exclude_windows(false);
                }
            }),
            Box::new(move |host, error| {
                host.region()
                    .state
                    .lock()
                    .unwrap()
                    .release_exclusion(failed_matches.as_ref());
                eprintln!("[capture-ui] exclusion cleanup could not reach native UI: {error}");
            }),
        );
    }

    pub(super) fn release_owner_on(
        host: Arc<dyn CaptureHost>,
        feature: CaptureFeature,
        owner: u64,
    ) {
        Self::release_on(host, move |purpose, id| {
            id == owner
                && match feature {
                    CaptureFeature::Ocr => purpose.is_snip(),
                    CaptureFeature::Monitor => purpose == RegionPurpose::Monitor,
                }
        });
    }

    /// Main thread only: queued monitor stop/error callbacks cannot show the
    /// shell after a different feature has claimed a new capture.
    pub(super) fn restore_owner_shell_on(
        &self,
        host: &dyn CaptureHost,
        purpose: RegionPurpose,
        owner: u64,
    ) {
        let owns = self
            .state
            .lock()
            .unwrap()
            .exclusion
            .is_none_or(|capture| capture == (purpose, owner));
        if owns {
            host.show_shell();
        }
    }

    fn hide_consumed_on(host: Arc<dyn CaptureHost>, id: u64, foreground: Option<usize>) {
        let _ = post_capture_ui(
            host,
            Box::new(move |host| {
                let service = host.region();
                let owns = {
                    let state = service.state.lock().unwrap();
                    state.next_id == id && state.pending.is_none()
                };
                if owns {
                    host.hide_selector();
                    if let Some(hwnd) = foreground {
                        host.restore_foreground(hwnd);
                    }
                }
            }),
        );
    }

    pub fn get_saved_foreground(&self, id: u64) -> Option<usize> {
        let state = self.state.lock().unwrap();
        state
            .pending
            .as_ref()
            .filter(|p| p.selection.id == id)
            .and_then(|p| p.foreground)
    }

    /// Blocking: grab the desktop in memory and stage it for selection.
    /// Any earlier pending selection is replaced.
    pub(super) fn freeze_on(
        &self,
        host: Arc<dyn CaptureHost>,
        purpose: RegionPurpose,
        owner: u64,
        cancel: Cancellation,
    ) -> Result<u64, String> {
        if self.ui.running_here() {
            return Err("不能在同步窗口回调中等待截图；请使用后台捕获任务。".into());
        }
        let foreground = host.foreground();
        // Native handle getters can synchronously wait for the UI thread.
        // Post without State locked: the UI may already need this same mutex.
        let prepared = prepare_capture(&self.state, purpose, owner, &cancel, |id| {
            #[cfg(test)]
            host.checkpoint("Reserve");
            let (ready, wait) = std::sync::mpsc::sync_channel(1);
            let token = cancel.clone();
            let receipt = post_capture_ui(
                host.clone(),
                Box::new(move |host| {
                    let service = host.region();
                    let mut accepted = service.state.lock().unwrap().accepts(id, &token);
                    if accepted {
                        host.hide_shell();
                        accepted = service.state.lock().unwrap().accepts(id, &token);
                        if accepted {
                            let _ = host.exclude_windows(true);
                        }
                    }
                    accepted &= service.state.lock().unwrap().accepts(id, &token);
                    let _ = ready.send(accepted);
                }),
            )
            .map_err(|error| error.to_string())?;
            #[cfg(test)]
            host.checkpoint("WaitForUi");
            receipt.wait()?;
            let accepted = wait.recv().map_err(|error| error.to_string())?;
            Ok(accepted)
        });
        let id = match prepared {
            Ok(id) => id,
            Err(error) => {
                Self::release_owner_on(
                    host.clone(),
                    if purpose.is_snip() {
                        CaptureFeature::Ocr
                    } else {
                        CaptureFeature::Monitor
                    },
                    owner,
                );
                return Err(error);
            }
        };
        #[cfg(test)]
        host.checkpoint("Capture");
        let captured = (|| {
            let bounds = self.desktop.bounds()?;
            let image = self.desktop.capture(bounds)?;
            if cancel.is_cancelled() {
                return Err("已取消区域选择。".into());
            }
            Ok::<_, String>((bounds, image))
        })();
        let (bounds, image) = match captured {
            Ok(captured) => captured,
            Err(e) => {
                Self::hide_consumed_on(host.clone(), id, foreground);
                Self::release_owner_on(
                    host.clone(),
                    if purpose.is_snip() {
                        CaptureFeature::Ocr
                    } else {
                        CaptureFeature::Monitor
                    },
                    owner,
                );
                return Err(e);
            }
        };
        let installed = {
            let mut state = self.state.lock().unwrap();
            if !state.accepts(id, &cancel) {
                false
            } else {
                state.pending = Some(Pending {
                    selection: RegionSelection {
                        id,
                        purpose,
                        bounds,
                        image_data_url: None,
                    },
                    owner,
                    frozen: Arc::new(image),
                    cancel,
                    foreground,
                });
                true
            }
        };
        if !installed {
            return Err("已取消区域选择。".into());
        }
        Ok(id)
    }

    pub fn ensure_window(app: &AppHandle) -> Result<tauri::WebviewWindow, String> {
        if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
            let _ = app.state::<RegionService>().desktop.exclude(&window, true);
            PlatformWindow::configure_transparent_window(&window);
            let _ = PlatformWindow::set_ignore_cursor_events(&window, true);
            Ok(window)
        } else {
            let bounds = app
                .state::<RegionService>()
                .desktop
                .bounds()
                .unwrap_or(ScreenRect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                });
            let window = WebviewWindowBuilder::new(
                app,
                WINDOW_LABEL,
                WebviewUrl::App(format!("index.html#/{WINDOW_LABEL}").into()),
            )
            .title("TransPortal Region")
            .decorations(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .visible(false)
            .shadow(false)
            .transparent(true)
            .no_redirection_bitmap(true)
            .position(bounds.x as f64, bounds.y as f64)
            .inner_size(bounds.width as f64, bounds.height as f64)
            .build()
            .map_err(|e| e.to_string())?;
            PlatformWindow::configure_transparent_window(&window);
            let _ = PlatformWindow::set_ignore_cursor_events(&window, true);
            let _ = app.state::<RegionService>().desktop.exclude(&window, true);
            Ok(window)
        }
    }

    pub fn prewarm(app: &AppHandle) {
        // A portal owns its selection UI. Never map/position a full-screen
        // coordinate overlay on a compositor that does not expose coordinates.
        if !app.state::<RegionService>().desktop.supports_monitoring() {
            return;
        }
        if let Ok(window) = Self::ensure_window(app) {
            let service = app.state::<RegionService>();
            if let Ok(bounds) = service.desktop.bounds() {
                let _ = window.set_position(PhysicalPosition::new(bounds.x, bounds.y));
                let _ = window.set_size(PhysicalSize::new(bounds.width, bounds.height));
            }
        }
    }

    /// Main thread only: size the selector over the desktop and stage the transparent overlay.
    pub(super) fn present_on(&self, host: Arc<dyn CaptureHost>, id: u64) -> Result<(), String> {
        let selection = {
            let state = self.state.lock().unwrap();
            let pending = state
                .pending
                .as_ref()
                .filter(|pending| pending.selection.id == id)
                .ok_or("区域选择已取消。")?;
            if pending.cancel.is_cancelled() {
                return Err("区域选择已取消。".into());
            }
            pending.selection.clone()
        };
        host.stage_selector(&selection)?;
        if !self
            .state
            .lock()
            .unwrap()
            .pending
            .as_ref()
            .is_some_and(|pending| pending.selection.id == id && !pending.cancel.is_cancelled())
        {
            return Err("区域选择已取消。".into());
        }
        host.post_delayed_ui(Box::new(move |host| {
            let _ = post_capture_ui(
                host,
                Box::new(move |host| {
                    let _ = Self::show_on(host, id);
                }),
            );
        }));
        Ok(())
    }

    pub(super) fn stage_selector(
        app: &AppHandle,
        selection: &RegionSelection,
    ) -> Result<(), String> {
        let bounds = selection.bounds;
        let window = Self::ensure_window(app)?;
        window
            .set_position(PhysicalPosition::new(bounds.x, bounds.y))
            .map_err(|e| e.to_string())?;
        window
            .set_size(PhysicalSize::new(bounds.width, bounds.height))
            .map_err(|e| e.to_string())?;
        let _ = window.emit(SELECTION_EVENT, &selection);
        Ok(())
    }

    pub fn show_window(app: &AppHandle, id: u64) -> Result<(), String> {
        post_capture_ui(
            tauri_host(app),
            Box::new(move |host| {
                if let Err(error) = Self::show_on(host, id) {
                    eprintln!("[ocr-region] {error}");
                }
            }),
        )
        .map(|_| ())
    }

    pub(super) fn show_on(host: Arc<dyn CaptureHost>, id: u64) -> Result<(), String> {
        let service = host.region();
        {
            let state = service.state.lock().unwrap();
            let Some(pending) = state.pending.as_ref() else {
                return Ok(());
            };
            if pending.selection.id != id || pending.cancel.is_cancelled() {
                return Ok(());
            }
        }
        host.show_selector()?;
        Ok(())
    }

    pub(super) fn show_selector(app: &AppHandle) -> Result<(), String> {
        if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
            let _ = PlatformWindow::set_ignore_cursor_events(&window, false);
            if !PlatformWindow::is_window_visible(&window) {
                window.show().map_err(|e| e.to_string())?;
                PlatformWindow::force_show_window(&window);
            }
        }
        Ok(())
    }

    /// Consume the pending selection `id` with the user's rectangle.
    pub(super) fn take_on(
        &self,
        host: Arc<dyn CaptureHost>,
        id: u64,
        region: ScreenRect,
    ) -> Result<ConfirmedRegion, String> {
        region.validate()?;
        let pending = {
            let mut state = self.state.lock().unwrap();
            let current = state
                .pending
                .as_ref()
                .filter(|pending| pending.selection.id == id)
                .ok_or("区域选择已过期。")?;
            if current.cancel.is_cancelled() {
                let foreground = current.foreground;
                state.pending = None;
                drop(state);
                Self::hide_consumed_on(host.clone(), id, foreground);
                return Err("区域选择已取消。".into());
            }
            if !current.selection.bounds.contains(&region) {
                return Err("选区超出屏幕范围。".into());
            }
            state.pending.take().ok_or("区域选择已过期。")?
        };
        Self::hide_consumed_on(host.clone(), id, None);
        Ok(ConfirmedRegion {
            purpose: pending.selection.purpose,
            owner: pending.owner,
            region,
            bounds: pending.selection.bounds,
            frozen: pending.frozen,
            foreground: pending.foreground,
        })
    }

    pub(super) fn dismiss_owner_on(
        &self,
        host: Arc<dyn CaptureHost>,
        matches: impl Fn(RegionPurpose, u64) -> bool,
    ) -> Option<(RegionPurpose, u64)> {
        self.dismiss_matching_on(host, |pending| {
            matches(pending.selection.purpose, pending.owner)
        })
    }

    fn dismiss_matching_on(
        &self,
        host: Arc<dyn CaptureHost>,
        matches: impl Fn(&Pending) -> bool,
    ) -> Option<(RegionPurpose, u64)> {
        let dropped = {
            let mut state = self.state.lock().unwrap();
            let accept = state.pending.as_ref().is_some_and(matches);
            if accept {
                state.pending.take().map(|pending| {
                    pending.cancel.cancel();
                    (
                        pending.selection.purpose,
                        pending.owner,
                        pending.foreground,
                        pending.selection.id,
                    )
                })
            } else {
                None
            }
        };
        if let Some((purpose, owner, foreground, id)) = dropped {
            Self::hide_consumed_on(host.clone(), id, foreground);
            Some((purpose, owner))
        } else {
            None
        }
    }

    pub fn hide_window(app: &AppHandle) {
        if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
            let _ = window.emit("transportal://region-reset", ());
            let _ = PlatformWindow::set_ignore_cursor_events(&window, true);
            let _ = window.hide();
            PlatformWindow::force_hide_window(&window);
        }
    }
}

/// Route a confirmed rectangle to whichever feature asked for it.
pub fn confirm(app: &AppHandle, id: u64, region: ScreenRect) -> Result<(), String> {
    confirm_on(tauri_host(app), id, region)
}

pub(super) fn confirm_on(
    host: Arc<dyn CaptureHost>,
    id: u64,
    region: ScreenRect,
) -> Result<(), String> {
    let confirmed = host.region().take_on(host.clone(), id, region)?;
    match confirmed.purpose {
        RegionPurpose::Monitor => host
            .monitor()
            .confirm_on(host.clone(), confirmed.owner, region),
        RegionPurpose::Text
        | RegionPurpose::Translate
        | RegionPurpose::Picture
        | RegionPurpose::Card
        | RegionPurpose::Silent
        | RegionPurpose::Search => {
            host.ocr().finish_capture_on(host.clone(), confirmed);
            Ok(())
        }
    }
}

/// Cancel the pending selection (`id`, or whatever is pending) and notify its owner.
pub fn cancel(app: &AppHandle, id: Option<u64>) {
    let host = tauri_host(app);
    let dropped = host.region().dismiss_matching_on(host.clone(), |pending| {
        id.is_none_or(|id| id == pending.selection.id)
    });
    match dropped {
        Some((RegionPurpose::Monitor, owner)) => host.monitor().stop_owner_on(host.clone(), owner),
        Some((_, owner)) => host.ocr().cancel_owner_on(host.clone(), owner),
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_waits_for_ui_without_holding_the_state_needed_by_ui_callbacks() {
        let state = Arc::new(Mutex::new(State::default()));
        let worker_state = state.clone();
        let (posted, ui_work) = std::sync::mpsc::sync_channel(1);
        let (reply, wait) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            prepare_capture(
                &worker_state,
                RegionPurpose::Picture,
                1,
                &Cancellation::default(),
                |id| {
                    posted.send(id).unwrap();
                    wait.recv_timeout(std::time::Duration::from_secs(2))
                        .map_err(|e| e.to_string())
                },
            )
        });
        let id = ui_work
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        let ui_guard = state
            .try_lock()
            .expect("UI must acquire State while the capture waits for its UI reply");
        assert_eq!(ui_guard.next_id, id);
        drop(ui_guard);
        reply.send(true).unwrap();
        assert_eq!(worker.join().unwrap().unwrap(), id);
    }

    #[test]
    fn an_old_ocr_completion_cannot_release_a_new_monitors_capture_exclusion() {
        let mut state = State::default();
        state.claim_exclusion(RegionPurpose::Picture, 1);
        // `take` has consumed the old rectangle, but the worker has not run.
        state.claim_exclusion(RegionPurpose::Monitor, 1);
        assert!(!state.release_exclusion(|purpose, owner| purpose.is_snip() && owner == 1));
        assert_eq!(state.exclusion, Some((RegionPurpose::Monitor, 1)));
        assert!(state.release_exclusion(|purpose, owner| purpose == RegionPurpose::Monitor && owner == 1));
        assert!(state.exclusion.is_none());
    }

    #[test]
    fn an_old_monitor_stop_cannot_release_a_new_monitor_or_snip() {
        let mut state = State::default();
        state.claim_exclusion(RegionPurpose::Monitor, 1);
        state.claim_exclusion(RegionPurpose::Monitor, 2);
        assert!(!state.release_exclusion(|purpose, owner| purpose == RegionPurpose::Monitor && owner == 1));
        state.claim_exclusion(RegionPurpose::Card, 1);
        assert!(!state.release_exclusion(|purpose, owner| purpose == RegionPurpose::Monitor && owner == 2));
        assert_eq!(state.exclusion, Some((RegionPurpose::Card, 1)));
    }

    #[test]
    fn a_new_freeze_reservation_rejects_late_pixels_from_an_older_capture() {
        let mut state = State::default();
        let old = state.reserve();
        let old_cancel = Cancellation::default();
        assert!(state.accepts(old, &old_cancel));
        let current = state.reserve();
        let current_cancel = Cancellation::default();
        assert!(!state.accepts(old, &old_cancel));
        assert!(state.accepts(current, &current_cancel));
        current_cancel.cancel();
        assert!(!state.accepts(current, &current_cancel));
    }

    #[test]
    fn crop_uses_offsets_relative_to_a_negative_desktop_origin() {
        let bounds = ScreenRect {
            x: -100,
            y: -50,
            width: 300,
            height: 200,
        };
        let mut frozen = image::RgbaImage::new(300, 200);
        frozen.put_pixel(120, 60, image::Rgba([1, 2, 3, 255]));
        let region = ScreenRect {
            x: 20,
            y: 10,
            width: 4,
            height: 4,
        };
        let cropped = crop(&frozen, bounds, region).unwrap();
        assert_eq!((cropped.width(), cropped.height()), (4, 4));
        assert_eq!(cropped.get_pixel(0, 0), &image::Rgba([1, 2, 3, 255]));
    }

    #[test]
    fn crop_rejects_regions_outside_or_mismatched_with_the_frozen_image() {
        let bounds = ScreenRect {
            x: 0,
            y: 0,
            width: 100,
            height: 100,
        };
        let frozen = image::RgbaImage::new(100, 100);
        assert!(
            crop(
                &frozen,
                bounds,
                ScreenRect {
                    x: 90,
                    y: 0,
                    width: 20,
                    height: 20
                }
            )
            .is_err()
        );
        assert!(
            crop(
                &frozen,
                bounds,
                ScreenRect {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1
                }
            )
            .is_err()
        );
        let stale = ScreenRect {
            x: 0,
            y: 0,
            width: 200,
            height: 100,
        };
        assert!(
            crop(
                &frozen,
                stale,
                ScreenRect {
                    x: 0,
                    y: 0,
                    width: 20,
                    height: 20
                }
            )
            .is_err()
        );
    }

    #[test]
    fn snip_purposes_follow_the_ocr_mode() {
        assert_eq!(RegionPurpose::from(OcrMode::Text), RegionPurpose::Text);
        assert_eq!(
            RegionPurpose::from(OcrMode::Picture),
            RegionPurpose::Picture
        );
        assert_eq!(RegionPurpose::from(OcrMode::Card), RegionPurpose::Card);
        assert_eq!(RegionPurpose::from(OcrMode::Silent), RegionPurpose::Silent);
        assert!(RegionPurpose::Picture.is_snip());
        assert!(RegionPurpose::Card.is_snip());
        assert!(RegionPurpose::Silent.is_snip());
        assert!(!RegionPurpose::Monitor.is_snip());
    }

    #[test]
    fn test_encode_frozen_jpeg() {
        let mut image = image::RgbaImage::new(10, 10);
        image.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        let url = encode_frozen_jpeg(&image).expect("encode succeeds");
        assert!(url.starts_with("data:image/jpeg;base64,"));
    }

    #[test]
    fn test_get_frozen_pixels() {
        let service = RegionService::default();
        let cancel = Cancellation::default();
        let mut state = service.state.lock().unwrap();
        let mut image = image::RgbaImage::new(10, 10);
        image.put_pixel(0, 0, image::Rgba([12, 34, 56, 255]));
        let bounds = ScreenRect {
            x: 0,
            y: 0,
            width: 10,
            height: 10,
        };
        state.pending = Some(Pending {
            selection: RegionSelection {
                id: 42,
                purpose: RegionPurpose::Text,
                bounds,
                image_data_url: None,
            },
            owner: 1,
            frozen: Arc::new(image),
            cancel,
            foreground: None,
        });
        drop(state);

        let pixels = service.get_frozen_pixels(42).expect("get pixels");
        assert_eq!(pixels.len(), 10 * 10 * 4);
        assert_eq!(&pixels[0..4], &[12, 34, 56, 255]);
    }
}
