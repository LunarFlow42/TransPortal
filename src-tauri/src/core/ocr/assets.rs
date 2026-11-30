//! Pinned, verified OCR artifacts. Network access occurs only during installation.

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

const MANIFEST_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/resources/ocr/manifest.json"
));
const NOTICE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/resources/ocr/NOTICE.md"
));
const LICENSES: &[(&str, &str)] = &[
    (
        "LICENSE-rten-MIT.txt",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/ocr/licenses/LICENSE-rten-MIT.txt"
        )),
    ),
    (
        "LICENSE-PaddleOCR.txt",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/ocr/licenses/LICENSE-PaddleOCR.txt"
        )),
    ),
    (
        "LICENSE-RapidOCR.txt",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/ocr/licenses/LICENSE-RapidOCR.txt"
        )),
    ),
    (
        "LICENSE-paddle-ocr-rs.txt",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/ocr/licenses/LICENSE-paddle-ocr-rs.txt"
        )),
    ),
];

#[derive(Clone, Debug, Deserialize)]
pub struct Artifact {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
    #[serde(default)]
    pub urls: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct ModelManifest {
    pub id: String,
    pub model_family: String,
    pub precision: String,
    pub engine: String,
    pub models: Vec<Artifact>,
    pub character_dict: Artifact,
}

impl ModelManifest {
    /// The recognizer's external dictionary is just as essential as its weights.
    pub fn model_artifacts(&self) -> impl Iterator<Item = &Artifact> {
        self.models
            .iter()
            .chain(std::iter::once(&self.character_dict))
    }
}

pub fn manifest() -> &'static ModelManifest {
    static MANIFEST: OnceLock<ModelManifest> = OnceLock::new();
    MANIFEST.get_or_init(|| {
        serde_json::from_str(MANIFEST_JSON).expect("built-in OCR manifest is valid JSON")
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct OnnxInstallStatus {
    pub installed: bool,
    pub installing: bool,
    pub path: Option<String>,
    pub download_bytes: u64,
    pub installed_bytes: u64,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct InstallProgress {
    pub stage: &'static str,
    pub file: String,
    pub downloaded: u64,
    pub total: u64,
}

/// Both roots contain `<pack id>/` (platform-independent pure ONNX weights + dictionary).
/// Installed app resources are read-only; repairs/downloads go into the app data directory.
pub struct OnnxAssets {
    bundled_root: Option<PathBuf>,
    install_root: PathBuf,
    cache_root: PathBuf,
    installing: AtomicBool,
}

impl OnnxAssets {
    pub fn new(bundled_root: Option<PathBuf>, install_root: PathBuf, cache_root: PathBuf) -> Self {
        Self {
            bundled_root,
            install_root,
            cache_root,
            installing: AtomicBool::new(false),
        }
    }

    pub fn install_dir(&self) -> PathBuf {
        self.install_root.join(&manifest().id)
    }

    fn pack_directories(&self, id: &str) -> impl Iterator<Item = PathBuf> {
        self.bundled_root
            .as_ref()
            .map(|root| root.join(id))
            .into_iter()
            .chain(std::iter::once(self.install_root.join(id)))
    }

    pub fn resolve(&self) -> Result<PathBuf, String> {
        let mut last_error = None;
        for directory in self.pack_directories(&manifest().id) {
            match verify_pack(&directory) {
                Ok(()) => return Ok(directory),
                Err(error) => last_error = Some(error),
            }
        }
        Err(format!(
            "ONNX 资源尚未安装或校验失败，请在 OCR 设置中安装/修复。{}",
            last_error
                .map(|error| format!(" ({error})"))
                .unwrap_or_default()
        ))
    }

    pub fn status(&self) -> OnnxInstallStatus {
        let result = self.resolve();
        let total_bytes = manifest()
            .model_artifacts()
            .map(|model| model.bytes)
            .sum::<u64>();
        OnnxInstallStatus {
            installed: result.is_ok(),
            installing: self.installing.load(Ordering::Acquire),
            path: result.as_ref().ok().map(|path| path.display().to_string()),
            error: result.err(),
            download_bytes: total_bytes,
            installed_bytes: total_bytes,
        }
    }

    pub fn clean_cache(&self) {
        if self.cache_root.exists() {
            let _ = fs::remove_dir_all(&self.cache_root);
        }
    }

    pub async fn install(
        &self,
        progress: &(dyn Fn(InstallProgress) + Send + Sync),
    ) -> Result<PathBuf, String> {
        if self
            .installing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err("ONNX 资源正在安装，请等待当前安装完成。".into());
        }
        struct Installing<'a>(&'a AtomicBool);
        impl Drop for Installing<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _installing = Installing(&self.installing);
        let total = manifest()
            .model_artifacts()
            .map(|model| model.bytes)
            .sum::<u64>();
        if let Ok(directory) = self.resolve() {
            self.clean_cache();
            progress(InstallProgress {
                stage: "ready",
                file: String::new(),
                downloaded: total,
                total,
            });
            return Ok(directory);
        }
        let directory = self.install_dir();
        fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        fs::create_dir_all(&self.cache_root).map_err(|e| e.to_string())?;
        clean_stale_partial_files(&self.cache_root);
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(600))
            .user_agent("TransPortal/0.1 OCR asset installer")
            .build()
            .map_err(|e| e.to_string())?;
        let mut completed = 0;
        for model in manifest().model_artifacts() {
            let destination = directory.join(&model.name);
            if verify_file(&destination, model).is_err() {
                let downloaded =
                    download(&client, &self.cache_root, model, completed, total, progress).await?;
                copy_verified(&downloaded, &destination, model)?;
            }
            completed += model.bytes;
        }
        fs::write(directory.join("manifest.json"), MANIFEST_JSON).map_err(|e| e.to_string())?;
        fs::write(directory.join("NOTICE.md"), NOTICE).map_err(|e| e.to_string())?;
        let licenses = directory.join("licenses");
        fs::create_dir_all(&licenses).map_err(|e| e.to_string())?;
        for (name, content) in LICENSES {
            fs::write(licenses.join(name), content).map_err(|e| e.to_string())?;
        }
        verify_pack(&directory)?;
        self.clean_cache();
        progress(InstallProgress {
            stage: "ready",
            file: String::new(),
            downloaded: total,
            total,
        });
        Ok(directory)
    }
}

fn clean_stale_partial_files(dir: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && let Some(name) = path.file_name().and_then(|s| s.to_str())
                && name.contains(".part-")
            {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && Path::new(name).components().count() == 1
        && matches!(
            Path::new(name).components().next(),
            Some(Component::Normal(_))
        )
        && !name.contains(['/', '\\', ':'])
}

pub fn verify_file(path: &Path, artifact: &Artifact) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|_| format!("缺少 {}", artifact.name))?;
    if !metadata.is_file() || metadata.len() != artifact.bytes {
        return Err(format!("{} 大小不符", artifact.name));
    }
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    if crate::core::integrity::hex_lower(&hasher.finalize()) != artifact.sha256 {
        return Err(format!("{} SHA-256 校验失败", artifact.name));
    }
    Ok(())
}

fn verify_pack(directory: &Path) -> Result<(), String> {
    for artifact in manifest().model_artifacts() {
        if !safe_name(&artifact.name) {
            return Err("OCR 清单包含无效文件名".into());
        }
        verify_file(&directory.join(&artifact.name), artifact)?;
    }
    for (name, content) in LICENSES {
        if fs::read(directory.join("licenses").join(name))
            .ok()
            .as_deref()
            != Some(content.as_bytes())
        {
            return Err(format!("缺少或需要更新 {name}"));
        }
    }
    if fs::read(directory.join("NOTICE.md")).ok().as_deref() != Some(NOTICE.as_bytes()) {
        return Err("缺少或需要更新 OCR 许可说明".into());
    }
    Ok(())
}

struct PartialFile(PathBuf);
impl Drop for PartialFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn partial_path(destination: &Path) -> PathBuf {
    destination.with_extension(format!("part-{}", std::process::id()))
}

fn publish_file(temporary: &Path, destination: &Path) -> Result<(), String> {
    if destination.exists() {
        fs::remove_file(destination).map_err(|e| format!("无法修复资源，请重启后再试：{e}"))?;
    }
    fs::rename(temporary, destination).map_err(|e| format!("无法安装 OCR 资源：{e}"))
}

fn copy_verified(source: &Path, destination: &Path, artifact: &Artifact) -> Result<(), String> {
    let temporary = PartialFile(partial_path(destination));
    fs::copy(source, &temporary.0).map_err(|e| e.to_string())?;
    verify_file(&temporary.0, artifact)?;
    publish_file(&temporary.0, destination)
}

async fn download(
    client: &reqwest::Client,
    cache: &Path,
    artifact: &Artifact,
    completed: u64,
    total: u64,
    progress: &(dyn Fn(InstallProgress) + Send + Sync),
) -> Result<PathBuf, String> {
    if !safe_name(&artifact.name) {
        return Err("OCR 清单包含无效文件名".into());
    }
    let destination = cache.join(&artifact.name);
    if verify_file(&destination, artifact).is_ok() {
        return Ok(destination);
    }
    let mut last_error = String::from("没有可用的下载地址");
    for url in &artifact.urls {
        for _attempt in 0..2 {
            let temporary = PartialFile(partial_path(&destination));
            let result = async {
                progress(InstallProgress {
                    stage: "downloading",
                    file: artifact.name.clone(),
                    downloaded: completed,
                    total,
                });
                let response = client
                    .get(url)
                    .header("Accept", "application/octet-stream")
                    .send()
                    .await
                    .map_err(|e| format!("连接失败：{e}"))?
                    .error_for_status()
                    .map_err(|e| e.to_string())?;
                let mut file = tokio::fs::File::create(&temporary.0)
                    .await
                    .map_err(|e| e.to_string())?;
                let mut stream = response.bytes_stream();
                let mut received = 0u64;
                let mut hasher = Sha256::new();
                let mut last_report = Instant::now();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|e| e.to_string())?;
                    received += chunk.len() as u64;
                    if received > artifact.bytes {
                        return Err("下载内容超出已知大小".into());
                    }
                    hasher.update(&chunk);
                    file.write_all(&chunk).await.map_err(|e| e.to_string())?;
                    if last_report.elapsed() >= Duration::from_millis(150)
                        || received == artifact.bytes
                    {
                        progress(InstallProgress {
                            stage: "downloading",
                            file: artifact.name.clone(),
                            downloaded: completed + received,
                            total,
                        });
                        last_report = Instant::now();
                    }
                }
                file.flush().await.map_err(|e| e.to_string())?;
                drop(file);
                if received != artifact.bytes
                    || crate::core::integrity::hex_lower(&hasher.finalize()) != artifact.sha256
                {
                    return Err("下载文件大小或 SHA-256 校验失败".into());
                }
                publish_file(&temporary.0, &destination)
            }
            .await;
            match result {
                Ok(()) => return Ok(destination),
                Err(error) => last_error = error,
            }
        }
    }
    Err(format!(
        "{} 下载失败：{last_error}。可稍后重试，已验证的文件会被复用。",
        artifact.name
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_pack_has_models_checksums_and_only_safe_file_targets() {
        let manifest = manifest();
        assert_eq!(manifest.precision, "FP32");
        assert_eq!(manifest.model_family, "PP-OCRv6 small");
        assert_eq!(manifest.engine, "rten");
        assert_eq!(manifest.character_dict.name, "ppocrv6_dict.txt");
        assert_eq!(manifest.models.len(), 3);
        for file in manifest.model_artifacts() {
            assert!(safe_name(&file.name));
            assert!(file.bytes > 0);
            assert_eq!(file.sha256.len(), 64);
            assert!(file.sha256.bytes().all(|c| c.is_ascii_hexdigit()));
        }
        for unsafe_name in [
            "../model.onnx",
            "C:\\model.onnx",
            "/model.onnx",
            "a/b",
            "a\\b",
            ".",
            "",
        ] {
            assert!(!safe_name(unsafe_name));
        }
    }

    #[test]
    fn current_pack_paths_and_download_sizes_include_the_v6_dictionary() {
        let assets = OnnxAssets::new(
            Some(PathBuf::from("bundle")),
            PathBuf::from("data"),
            PathBuf::from("cache"),
        );
        assert_eq!(
            assets.pack_directories(&manifest().id).collect::<Vec<_>>(),
            [
                PathBuf::from("bundle").join(&manifest().id),
                assets.install_dir()
            ]
        );
        let model_bytes: u64 = manifest().model_artifacts().map(|file| file.bytes).sum();
        assert_eq!(manifest().model_artifacts().count(), 4);
        let status = assets.status();
        assert_eq!(status.download_bytes, model_bytes);
        assert_eq!(status.installed_bytes, model_bytes);
    }

    #[test]
    fn asset_verification_rejects_same_length_corruption_and_partial_downloads() {
        let path = std::env::temp_dir().join(format!("transportal-ocr-sha-{}", std::process::id()));
        let artifact = Artifact {
            name: "fixture".into(),
            bytes: 3,
            sha256: crate::core::integrity::hex_lower(&Sha256::digest(b"abc")),
            urls: vec![],
        };
        fs::write(&path, b"abc").unwrap();
        assert!(verify_file(&path, &artifact).is_ok());
        fs::write(&path, b"abd").unwrap();
        assert!(
            verify_file(&path, &artifact)
                .unwrap_err()
                .contains("SHA-256")
        );
        fs::write(&path, b"ab").unwrap();
        assert!(verify_file(&path, &artifact).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn clean_cache_and_stale_partial_files_removes_downloads() {
        let temp_dir =
            std::env::temp_dir().join(format!("transportal-ocr-cache-test-{}", std::process::id()));
        let cache_root = temp_dir.join("downloads");
        fs::create_dir_all(&cache_root).unwrap();

        let stale_part = cache_root.join("runtime.part-9999");
        let complete_file = cache_root.join("model.onnx");
        fs::write(&stale_part, b"partial data").unwrap();
        fs::write(&complete_file, b"complete data").unwrap();

        clean_stale_partial_files(&cache_root);
        assert!(!stale_part.exists());
        assert!(complete_file.exists());

        let assets = OnnxAssets::new(None, temp_dir.join("install"), cache_root.clone());
        assets.clean_cache();
        assert!(!cache_root.exists());

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
