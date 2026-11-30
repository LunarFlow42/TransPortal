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
    assets_in_use: tokio::sync::RwLock<()>,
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
        let _in_use = self.assets_in_use.read().await;
        let cache_key = AudioCacheKey::new(text, voice, speed);
        if let Some(cached) = self.cache.get(&cache_key) {
            return Ok(cached);
        }

        let engine = self.engine.clone();
        let voice = voice.to_owned();
        let text = text.to_owned();

        // Run CPU-intensive inference on a blocking thread pool
        let wav_bytes = tokio::task::spawn_blocking(move || {
            let is_british = voice.starts_with("bf_") || voice.starts_with("bm_");
            let chunks = SentenceChunker::global().chunk_and_tokenize(&text, is_british)?;
            engine.synthesize_chunks(chunks, &voice, speed)
        })
        .await
        .map_err(|e| TtsError::Inference(format!("Tokio spawn_blocking 调度失败: {e}")))??;

        self.cache.put(cache_key, wav_bytes.clone());
        Ok(wav_bytes)
    }
}
