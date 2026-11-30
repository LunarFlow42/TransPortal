//! Pinned, verified Kokoro FP16 model and voice files.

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
    "/resources/tts/manifest.json"
));

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Artifact {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
    #[serde(default)]
    pub urls: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct VoiceArtifact {
    pub id: String,
    pub label: String,
    pub language: String,
    pub gender: String,
    #[serde(flatten)]
    pub file: Artifact,
}

#[derive(Debug, Deserialize)]
pub struct TtsManifest {
    pub id: String,
    pub model_family: String,
    pub engine: String,
    pub model: Artifact,
    pub voices: Vec<VoiceArtifact>,
}

impl TtsManifest {
    fn total_bytes(&self) -> u64 {
        self.model.bytes + self.voices.iter().map(|v| v.file.bytes).sum::<u64>()
    }

    pub fn voice_infos(&self) -> Vec<VoiceInfo> {
        self.voices
            .iter()
            .map(|v| VoiceInfo {
                id: v.id.clone(),
                name: v.file.name.clone(),
                label: v.label.clone(),
                language: v.language.clone(),
                gender: v.gender.clone(),
            })
            .collect()
    }
}

pub fn manifest() -> &'static TtsManifest {
    static MANIFEST: OnceLock<TtsManifest> = OnceLock::new();
    MANIFEST.get_or_init(|| {
        serde_json::from_str(MANIFEST_JSON).expect("built-in TTS manifest is valid JSON")
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VoiceInfo {
    pub id: String,
    pub name: String,
    pub label: String,
    pub language: String,
    pub gender: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct TtsInstallStatus {
    pub installed: bool,
    pub installing: bool,
    pub path: Option<String>,
    pub download_bytes: u64,
    pub installed_bytes: u64,
    pub error: Option<String>,
    pub voices: Vec<VoiceInfo>,
}

#[derive(Clone, Debug, Serialize)]
pub struct InstallProgress {
    pub stage: &'static str,
    pub file: String,
    pub downloaded: u64,
    pub total: u64,
}

pub struct TtsAssets {
    install_root: PathBuf,
    cache_root: PathBuf,
    installing: AtomicBool,
}

impl TtsAssets {
    pub fn new(install_root: PathBuf, cache_root: PathBuf) -> Self {
        Self {
            install_root,
            cache_root,
            installing: AtomicBool::new(false),
        }
    }

    pub fn install_dir(&self) -> PathBuf {
        self.install_root.join(&manifest().id)
    }

    fn files(&self) -> impl Iterator<Item = (&'static Artifact, PathBuf)> {
        let m = manifest();
        let dir = self.install_dir();
        let voices_dir = dir.join("voices");
        std::iter::once((&m.model, dir.join(&m.model.name))).chain(
            m.voices
                .iter()
                .map(move |v| (&v.file, voices_dir.join(&v.file.name))),
        )
    }

    pub fn resolve_model(&self) -> Result<PathBuf, String> {
        let model = &manifest().model;
        let path = self.install_dir().join(&model.name);
        verify_file(&path, model)?;
        Ok(path)
    }

    pub fn resolve_voice(&self, voice_id: &str) -> Result<PathBuf, String> {
        let manifest = manifest();
        let voice = manifest
            .voices
            .iter()
            .find(|v| v.id == voice_id)
            .or_else(|| manifest.voices.first())
            .ok_or_else(|| format!("未找到可用音色：{voice_id}"))?;

        let path = self.install_dir().join("voices").join(&voice.file.name);
        verify_file(&path, &voice.file)?;
        Ok(path)
    }

    pub fn status(&self) -> TtsInstallStatus {
        let m = manifest();
        let mut error = None;
        let mut download_bytes = 0;
        for (file, path) in self.files() {
            if let Err(reason) = verify_file(&path, file) {
                error.get_or_insert(reason);
                download_bytes += file.bytes;
            }
        }
        let installed = error.is_none();

        TtsInstallStatus {
            installed,
            installing: self.installing.load(Ordering::Acquire),
            path: installed.then(|| self.install_dir().display().to_string()),
            download_bytes,
            installed_bytes: if installed { m.total_bytes() } else { 0 },
            error,
            voices: m.voice_infos(),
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
            return Err("TTS 资源正在安装中，请等待完成。".into());
        }

        struct Installing<'a>(&'a AtomicBool);
        impl Drop for Installing<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _installing = Installing(&self.installing);

        let total = manifest().total_bytes();

        let install_dir = self.install_dir();
        let voices_dir = install_dir.join("voices");
        fs::create_dir_all(&voices_dir).map_err(|e| e.to_string())?;
        fs::create_dir_all(&self.cache_root).map_err(|e| e.to_string())?;
        clean_stale_partial_files(&self.cache_root);

        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(600))
            .user_agent("TransPortal/0.1 TTS asset installer")
            .build()
            .map_err(|e| e.to_string())?;

        let mut completed = 0;

        for (artifact, path) in self.files() {
            if verify_file(&path, artifact).is_err() {
                let downloaded = download(
                    &client,
                    &self.cache_root,
                    artifact,
                    completed,
                    total,
                    progress,
                )
                .await?;
                copy_verified(&downloaded, &path, artifact)?;
            }
            completed += artifact.bytes;
        }

        self.clean_cache();

        progress(InstallProgress {
            stage: "ready",
            file: String::new(),
            downloaded: total,
            total,
        });

        Ok(install_dir)
    }

    pub fn delete(&self) -> Result<(), String> {
        use std::io::ErrorKind::{DirectoryNotEmpty, NotFound};
        // Uninstall only files owned by this pack. Other weights may share its directory.
        for (_, path) in self.files() {
            if let Err(e) = fs::remove_file(&path)
                && e.kind() != NotFound
            {
                return Err(format!("无法删除 {}：{e}", path.display()));
            }
        }
        let dir = self.install_dir();
        for path in [dir.join("voices"), dir] {
            if let Err(e) = fs::remove_dir(&path)
                && !matches!(e.kind(), NotFound | DirectoryNotEmpty)
            {
                return Err(format!("无法删除 {}：{e}", path.display()));
            }
        }
        self.clean_cache();
        Ok(())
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
    fs::rename(temporary, destination).map_err(|e| format!("无法安装 TTS 资源：{e}"))
}

fn copy_verified(source: &Path, destination: &Path, artifact: &Artifact) -> Result<(), String> {
    let temporary = PartialFile(partial_path(destination));
    fs::copy(source, &temporary.0).map_err(|e| e.to_string())?;
    verify_file(&temporary.0, artifact)?;
    publish_file(&temporary.0, destination)
}

fn download_error(error: reqwest::Error) -> String {
    let host = error
        .url()
        .and_then(|url| url.host_str())
        .unwrap_or("资源服务器");
    let mut cause: &dyn std::error::Error = &error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    format!("{host}：{cause}")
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
        return Err("TTS 清单包含无效文件名".into());
    }
    let destination = cache.join(&artifact.name);
    if verify_file(&destination, artifact).is_ok() {
        return Ok(destination);
    }
    let mut last_error = String::from("没有可用的下载地址");
    // Give each mirror a chance before retrying an unreachable host.
    for _attempt in 0..2 {
        for url in &artifact.urls {
            let temporary = PartialFile(partial_path(&destination));
            let result = async {
                progress(InstallProgress {
                    stage: "downloading",
                    file: artifact.name.clone(),
                    downloaded: completed,
                    total,
                });
                let response = client.get(url).send().await.map_err(download_error)?;
                if !response.status().is_success() {
                    return Err(format!("HTTP 状态码 {}", response.status()));
                }
                let mut stream = response.bytes_stream();
                let mut file = tokio::fs::File::create(&temporary.0)
                    .await
                    .map_err(|e| e.to_string())?;
                let mut downloaded = completed;
                let mut last_emit = Instant::now();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(download_error)?;
                    file.write_all(&chunk).await.map_err(|e| e.to_string())?;
                    downloaded += chunk.len() as u64;
                    if last_emit.elapsed() >= Duration::from_millis(150) {
                        last_emit = Instant::now();
                        progress(InstallProgress {
                            stage: "downloading",
                            file: artifact.name.clone(),
                            downloaded,
                            total,
                        });
                    }
                }
                file.flush().await.map_err(|e| e.to_string())?;
                drop(file);
                verify_file(&temporary.0, artifact)?;
                publish_file(&temporary.0, &destination)?;
                Ok::<PathBuf, String>(destination.clone())
            }
            .await;
            match result {
                Ok(path) => return Ok(path),
                Err(error) => last_error = error,
            }
        }
    }
    Err(format!("下载 {} 失败：{last_error}", artifact.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_pins_fp16_and_all_voice_files() {
        let m = manifest();
        assert_eq!(m.engine, "rten");
        assert_eq!(m.model.name, "model_fp16.onnx");
        assert_eq!(m.voices.len(), 5);
        for file in std::iter::once(&m.model).chain(m.voices.iter().map(|v| &v.file)) {
            assert!(safe_name(&file.name));
            assert!(file.bytes > 0);
            assert_eq!(file.sha256.len(), 64);
            assert!(file.sha256.bytes().all(|c| c.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn other_weights_do_not_mark_fp16_installed_or_get_removed_on_uninstall() {
        let root =
            std::env::temp_dir().join(format!("transportal-tts-uninstall-{}", std::process::id()));
        let assets = TtsAssets::new(root.join("tts"), root.join("downloads"));
        let dir = assets.install_dir();
        fs::create_dir_all(dir.join("voices")).unwrap();
        let other = dir.join("other-model.onnx");
        fs::write(&other, b"existing model").unwrap();

        let status = assets.status();
        assert!(!status.installed);
        assert_eq!(status.download_bytes, manifest().total_bytes());
        for (_, path) in assets.files() {
            fs::write(path, b"partial install").unwrap();
        }
        assets.delete().unwrap();
        assets.delete().unwrap();
        assert!(!dir.join("voices").exists());
        assert!(!dir.join(&manifest().model.name).exists());
        assert_eq!(fs::read(other).unwrap(), b"existing model");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn clean_cache_and_stale_partial_files_removes_downloads() {
        let temp_dir =
            std::env::temp_dir().join(format!("transportal-tts-cache-test-{}", std::process::id()));
        let cache_root = temp_dir.join("downloads");
        let install_root = temp_dir.join("install");
        fs::create_dir_all(&cache_root).unwrap();

        let stale_part = cache_root.join("model.part-8888");
        let complete_file = cache_root.join("model_fp16.onnx");
        fs::write(&stale_part, b"partial data").unwrap();
        fs::write(&complete_file, b"complete data").unwrap();

        clean_stale_partial_files(&cache_root);
        assert!(!stale_part.exists());
        assert!(complete_file.exists());

        let assets = TtsAssets::new(install_root, cache_root.clone());
        assets.clean_cache();
        assert!(!cache_root.exists());

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
