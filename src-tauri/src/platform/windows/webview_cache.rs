//! Maintain WebView2's resource/bytecode caches through its supported profile API.

use crate::platform::webview_cache::{CachePolicy, exceeds_limit};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tauri::plugin::{Builder, TauriPlugin};
use tauri::{AppHandle, Manager, RunEvent, Runtime, Webview};
use tokio::sync::{Notify, oneshot};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE, ICoreWebView2_13, ICoreWebView2Profile2,
};
use webview2_com::{ClearBrowsingDataCompletedHandler, take_pwstr};
use windows::core::{Interface, PWSTR};

pub(in crate::platform) fn init<R: Runtime>() -> TauriPlugin<R, CachePolicy> {
    let policy = Arc::new(OnceLock::new());
    let setup_policy = policy.clone();
    let shutdown = Arc::new(Notify::new());
    let mut started = false;
    Builder::<R, CachePolicy>::new("webview-cache")
        .setup(move |_, api| {
            let _ = setup_policy.set(*api.config());
            Ok(())
        })
        .on_event(move |app, event| match event {
            RunEvent::Ready if !started => {
                started = true;
                let policy = policy.get().copied().unwrap_or_default();
                if policy.enabled {
                    tauri::async_runtime::spawn(maintain(app.clone(), policy, shutdown.clone()));
                }
            }
            RunEvent::Exit => shutdown.notify_one(),
            _ => {}
        })
        .build()
}

async fn maintain<R: Runtime>(app: AppHandle<R>, policy: CachePolicy, shutdown: Arc<Notify>) {
    // The first tick is immediate, including for an existing, oversized profile.
    let mut interval = tokio::time::interval(Duration::from_secs(policy.check_interval_secs.get()));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = shutdown.notified() => break,
            _ = interval.tick() => {},
        }
        tokio::select! {
            _ = shutdown.notified() => break,
            _ = check_profiles(&app, policy) => {},
        }
    }
}

async fn check_profiles<R: Runtime>(app: &AppHandle<R>, policy: CachePolicy) {
    // All three core windows normally share one profile. Re-enumerating also
    // handles recreated windows and explicit per-window data directories.
    let mut visited = HashSet::new();
    for window in app.webview_windows().into_values() {
        let webview = window.as_ref();
        let profile = match profile_path(webview).await {
            Ok(profile) => profile,
            Err(error) => {
                eprintln!("[webview-cache] Cannot resolve profile: {error}");
                continue;
            }
        };
        if !visited.insert(profile.clone()) {
            continue;
        }
        let measurement = tauri::async_runtime::spawn_blocking(move || {
            exceeds_limit(&profile, policy.max_bytes.get())
        })
        .await;
        match measurement {
            Ok(Ok(true)) => {
                if let Err(error) = clear_disk_cache(webview).await {
                    eprintln!("[webview-cache] Cannot clear disk cache: {error}");
                }
            }
            Ok(Ok(false)) => {}
            Ok(Err(error)) => eprintln!("[webview-cache] Cannot measure disk cache: {error}"),
            Err(error) => eprintln!("[webview-cache] Cache measurement task failed: {error}"),
        }
    }
}

async fn profile_path<R: Runtime>(webview: &Webview<R>) -> Result<PathBuf, String> {
    let (tx, rx) = oneshot::channel();
    webview
        .with_webview(move |native| {
            // SAFETY: with_webview runs on WebView2's owning UI/apartment thread.
            // ProfilePath allocates a null-terminated string with CoTaskMemAlloc;
            // take_pwstr copies it and releases that allocation on this thread.
            let result = unsafe {
                (|| {
                    let core = native.controller().CoreWebView2()?;
                    let profile = core.cast::<ICoreWebView2_13>()?.Profile()?;
                    let mut path = PWSTR::null();
                    profile.ProfilePath(&mut path)?;
                    Ok::<_, windows::core::Error>(PathBuf::from(take_pwstr(path)))
                })()
            };
            let _ = tx.send(result.map_err(|error| error.to_string()));
        })
        .map_err(|error| error.to_string())?;
    let path = callback_result(rx).await?;
    if !path.is_absolute() {
        return Err("WebView2 returned an invalid profile path".into());
    }
    Ok(path)
}

async fn clear_disk_cache<R: Runtime>(webview: &Webview<R>) -> Result<(), String> {
    let (started_tx, started_rx) = oneshot::channel();
    let (completed_tx, completed_rx) = oneshot::channel();
    webview
        .with_webview(move |native| {
            // SAFETY: all COM access and callback creation stay on the owning UI
            // thread. DISK_CACHE excludes cookies, DOM storage and user settings.
            let result = unsafe {
                (|| {
                    let core = native.controller().CoreWebView2()?;
                    let profile = core.cast::<ICoreWebView2_13>()?.Profile()?;
                    let profile = profile.cast::<ICoreWebView2Profile2>()?;
                    let completed =
                        ClearBrowsingDataCompletedHandler::create(Box::new(move |result| {
                            let _ = completed_tx.send(result.map_err(|error| error.to_string()));
                            Ok(())
                        }));
                    profile
                        .ClearBrowsingData(COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE, &completed)
                })()
            };
            let _ = started_tx.send(result.map_err(|error| error.to_string()));
        })
        .map_err(|error| error.to_string())?;
    callback_result(started_rx).await?;
    callback_result(completed_rx).await
}

async fn callback_result<T>(rx: oneshot::Receiver<Result<T, String>>) -> Result<T, String> {
    tokio::time::timeout(Duration::from_secs(30), rx)
        .await
        .map_err(|_| "WebView2 cache operation timed out".to_string())?
        .map_err(|_| "WebView2 closed before the cache operation completed".to_string())?
}
