//! Portable policy and read-only measurement for WebView2 disk-cache maintenance.

use serde::Deserialize;
use std::fs;
use std::io;
use std::num::NonZeroU64;
use std::path::Path;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CachePolicy {
    pub enabled: bool,
    pub max_bytes: NonZeroU64,
    pub check_interval_secs: NonZeroU64,
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            max_bytes: NonZeroU64::new(32 * 1024 * 1024).unwrap(),
            check_interval_secs: NonZeroU64::new(30 * 60).unwrap(),
        }
    }
}

/// Measure only the caches covered by the disk-cache policy. Stop as soon as the
/// threshold is exceeded, tolerate files disappearing during a browser eviction,
/// and never follow symlinks or inspect unrelated profile data.
pub(crate) fn exceeds_limit(profile: &Path, max_bytes: u64) -> io::Result<bool> {
    let mut pending = vec![profile.join("Cache"), profile.join("Code Cache")];
    let mut bytes = 0_u64;
    while let Some(path) = pending.pop() {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if metadata.is_dir() {
            let entries = match fs::read_dir(path) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            for entry in entries {
                pending.push(entry?.path());
            }
        } else if metadata.is_file() {
            bytes = bytes.saturating_add(metadata.len());
            if bytes > max_bytes {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Profile(PathBuf);

    impl Profile {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "transportal-webview-cache-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn file(&self, name: &str, bytes: u64) {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::File::create(path).unwrap().set_len(bytes).unwrap();
        }
    }

    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn combined_nested_caches_trigger_only_above_threshold() {
        let profile = Profile::new();
        profile.file("Code Cache/js/compiled_0", 60);
        profile.file("Code Cache/js/index-dir/the-real-index", 10);
        profile.file("Cache/Cache_Data/resource_0", 30);
        assert!(!exceeds_limit(&profile.0, 100).unwrap());
        assert!(exceeds_limit(&profile.0, 99).unwrap());
    }

    #[test]
    fn unrelated_user_data_and_components_do_not_trigger_cleanup() {
        let profile = Profile::new();
        profile.file("Code Cache/js/compiled_0", 10);
        for name in [
            "Local Storage/leveldb/data",
            "IndexedDB/data",
            "Network/Cookies",
            "Service Worker/CacheStorage/data",
            "component_crx_cache/component",
            "GPUCache/data_1",
            "settings.json",
            "transportal.redb",
        ] {
            profile.file(name, 1024);
        }
        assert!(!exceeds_limit(&profile.0, 10).unwrap());
        assert_eq!(
            fs::metadata(profile.0.join("Local Storage/leveldb/data"))
                .unwrap()
                .len(),
            1024
        );
    }

    #[test]
    fn missing_or_empty_caches_need_no_cleanup() {
        let profile = Profile::new();
        assert!(!exceeds_limit(&profile.0, 1).unwrap());
        profile.file("Cache/Cache_Data/empty", 0);
        assert!(!exceeds_limit(&profile.0, 1).unwrap());
        assert!(!exceeds_limit(&profile.0.join("missing"), 1).unwrap());
    }

    #[test]
    fn zero_limits_and_intervals_are_rejected() {
        for json in [r#"{"maxBytes":0}"#, r#"{"checkIntervalSecs":0}"#] {
            assert!(serde_json::from_str::<CachePolicy>(json).is_err());
        }
        let policy: CachePolicy = serde_json::from_str(r#"{"enabled":false}"#).unwrap();
        assert!(!policy.enabled);
    }

    #[test]
    fn application_configuration_loads_as_a_cache_policy() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        let policy: CachePolicy =
            serde_json::from_value(config["plugins"]["webview-cache"].clone()).unwrap();
        assert!(policy.enabled);
        assert!(policy.max_bytes.get() > 0);
        assert!(policy.check_interval_secs.get() > 0);
    }
}
