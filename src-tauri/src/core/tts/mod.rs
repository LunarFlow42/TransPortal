//! Local neural Text-To-Speech (TTS) subsystem powered by Kokoro-82M ONNX via RTen.

pub mod assets;
pub mod cache;
pub mod chunker;
pub mod engine;
pub mod tokenizer;

use assets::{InstallProgress, TtsAssets, TtsInstallStatus, VoiceInfo};
use cache::{AudioCacheKey, AudioLruCache};
use chunker::{SentenceChunker, TtsError};
use engine::KokoroEngine;
use std::path::PathBuf;
use std::sync::Arc;

pub struct TtsService {
    pub assets: Arc<TtsAssets>,
    pub engine: Arc<KokoroEngine>,
    pub cache: Arc<AudioLruCache>,
    // Deletion must invalidate both caches and unlink files as one operation.
    assets_in_use: Arc<tokio::sync::RwLock<()>>,
}

impl TtsService {
    pub fn new(assets: Arc<TtsAssets>) -> Self {
        let engine = Arc::new(KokoroEngine::new(assets.clone()));
        let cache = Arc::new(AudioLruCache::default());
        Self {
            assets,
            engine,
            cache,
            assets_in_use: Default::default(),
        }
    }

    pub fn status(&self) -> TtsInstallStatus {
        self.assets.status()
    }

    pub fn voices(&self) -> Vec<VoiceInfo> {
        assets::manifest().voice_infos()
    }

    pub async fn install(
        &self,
        progress: &(dyn Fn(InstallProgress) + Send + Sync),
    ) -> Result<PathBuf, String> {
        let _in_use = self.assets_in_use.read().await;
        self.assets.install(progress).await
    }

    pub fn delete(&self) -> Result<(), String> {
        let _exclusive = self
            .assets_in_use
            .try_write()
            .map_err(|_| "正在安装或朗读，请稍后再卸载。")?;
        // Release loaded model and clear cache before removing files to ensure Windows handles are freed.
        self.engine.release();
        self.cache.clear();
        self.assets.delete()
    }

    pub async fn synthesize(
        &self,
        text: &str,
        voice: &str,
        speed: f32,
    ) -> Result<Vec<u8>, TtsError> {
        let cache_key = AudioCacheKey::new(text, voice, speed);
        let cache = self.cache.clone();
        let engine = self.engine.clone();
        let voice = voice.to_owned();
        let text = text.to_owned();

        // Run CPU-intensive inference on a blocking thread pool
        self.with_worker_lease(move || {
            if let Some(cached) = cache.get(&cache_key) {
                return Ok(cached);
            }
            let is_british = voice.starts_with("bf_") || voice.starts_with("bm_");
            let chunks = SentenceChunker::global().chunk_and_tokenize(&text, is_british)?;
            let wav = engine.synthesize_chunks(chunks, &voice, speed)?;
            cache.put(cache_key, wav.clone());
            Ok(wav)
        })
        .await
    }

    async fn with_worker_lease<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T, TtsError> + Send + 'static,
    ) -> Result<T, TtsError> {
        let lease = self.assets_in_use.clone().read_owned().await;
        // Cancelling the IPC waiter does not stop spawn_blocking. Its lease
        // must cover inference and cache publication on the worker itself.
        tokio::task::spawn_blocking(move || {
            let _lease = lease;
            work()
        })
        .await
        .map_err(|e| TtsError::Inference(format!("Tokio spawn_blocking 调度失败: {e}")))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelled_waiter_does_not_release_a_running_workers_asset_lease() {
        let service = Arc::new(TtsService::new(Arc::new(TtsAssets::new(
            PathBuf::from("unused-tts-assets"),
            PathBuf::from("unused-tts-cache"),
        ))));
        let worker_service = service.clone();
        let (started, running) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let task = tokio::spawn(async move {
            worker_service
                .with_worker_lease(move || {
                    started.send(()).unwrap();
                    wait.recv_timeout(std::time::Duration::from_secs(3))
                        .unwrap();
                    Ok(())
                })
                .await
        });
        running.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let blocked = service.assets_in_use.try_write().is_err();
        release.send(()).unwrap();
        assert!(
            blocked,
            "uninstall must wait for the actual worker after its caller cancels"
        );
        let _exclusive = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            service.assets_in_use.write(),
        )
        .await
        .unwrap();
    }
}
