//! Kokoro FP16 inference with RTen and 24 kHz WAV encoding.

use super::assets::TtsAssets;
use super::chunker::TtsError;
use rten::Model;
use rten_tensor::{AsView, NdTensor, Tensor};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::sync::{Arc, Mutex};

pub const SAMPLE_RATE: u32 = 24000;
const PAUSE_SAMPLES_COUNT: usize = 3600; // 150ms pause at 24kHz

pub struct KokoroEngine {
    assets: Arc<TtsAssets>,
    loaded: Mutex<Option<Model>>,
    voices: Mutex<HashMap<String, Arc<[f32]>>>,
}

impl KokoroEngine {
    pub fn new(assets: Arc<TtsAssets>) -> Self {
        Self {
            assets,
            loaded: Mutex::new(None),
            voices: Mutex::new(HashMap::new()),
        }
    }

    /// Releases loaded model and voice caches to free memory and file locks.
    pub fn release(&self) {
        if let Ok(mut loaded) = self.loaded.lock() {
            *loaded = None;
        }
        if let Ok(mut voices) = self.voices.lock() {
            voices.clear();
        }
    }

    fn get_or_load_voice(&self, voice_id: &str) -> Result<Arc<[f32]>, TtsError> {
        let mut voices = self
            .voices
            .lock()
            .map_err(|_| TtsError::Inference("音色缓存锁不可用".into()))?;

        if let Some(voice_floats) = voices.get(voice_id) {
            return Ok(voice_floats.clone());
        }

        let voice_path = self
            .assets
            .resolve_voice(voice_id)
            .map_err(TtsError::UnknownVoice)?;

        let mut file = File::open(&voice_path)
            .map_err(|e| TtsError::Inference(format!("无法读取音色文件: {e}")))?;
        let mut buffer = Vec::new();
        file.read_to_end(&mut buffer)
            .map_err(|e| TtsError::Inference(format!("无法加载音色文件: {e}")))?;

        if buffer.len() != 522240 {
            return Err(TtsError::Inference(format!(
                "音色文件大小异常：期望 522240 字节，实际 {} 字节",
                buffer.len()
            )));
        }

        let floats: Arc<[f32]> = buffer
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect();

        voices.insert(voice_id.to_string(), floats.clone());
        Ok(floats)
    }

    /// Performs inference across one or more chunks and stitches them into a 24kHz WAV.
    pub fn synthesize_chunks(
        &self,
        chunks: Vec<(Vec<i64>, usize)>,
        voice_id: &str,
        speed: f32,
    ) -> Result<Vec<u8>, TtsError> {
        let mut guard = self
            .loaded
            .lock()
            .map_err(|_| TtsError::Inference("TTS 会话锁不可用".into()))?;
        let model = match &mut *guard {
            Some(model) => model,
            slot => {
                let path = self
                    .assets
                    .resolve_model()
                    .map_err(TtsError::AssetNotReady)?;
                slot.insert(
                    Model::load_file(path)
                        .map_err(|e| TtsError::Inference(format!("FP16 模型加载失败: {e}")))?,
                )
            }
        };
        let voice_floats = self.get_or_load_voice(voice_id)?;

        let input_id_node = model
            .node_id("input_ids")
            .map_err(|e| TtsError::Inference(format!("模型缺少输入节点 input_ids: {e}")))?;
        let style_node = model
            .node_id("style")
            .map_err(|e| TtsError::Inference(format!("模型缺少输入节点 style: {e}")))?;
        let speed_node = model
            .node_id("speed")
            .map_err(|e| TtsError::Inference(format!("模型缺少输入节点 speed: {e}")))?;
        let output_node = model
            .node_id("waveform")
            .map_err(|e| TtsError::Inference(format!("模型缺少音频输出节点 waveform: {e}")))?;

        let mut total_samples: Vec<f32> = Vec::new();

        for (chunk_idx, (token_ids, raw_phoneme_count)) in chunks.into_iter().enumerate() {
            // Style slice formula: raw phoneme length clamped to 1..=510, minus 1
            let style_idx = raw_phoneme_count.clamp(1, 510) - 1;
            let style_slice = &voice_floats[style_idx * 256..(style_idx + 1) * 256];

            // RTen represents ONNX int64 tensors as i32 internally.
            let ids_i32: Vec<i32> = token_ids
                .into_iter()
                .map(|id| {
                    i32::try_from(id).map_err(|_| TtsError::Inference("音素 ID 超出范围".into()))
                })
                .collect::<Result<_, _>>()?;

            let tensor_ids = NdTensor::from_data([1, ids_i32.len()], ids_i32);
            let tensor_style = NdTensor::from_data([1, 256], style_slice.to_vec());
            let tensor_speed = NdTensor::from([speed]);

            let [output] = model
                .run_n(
                    [
                        (input_id_node, tensor_ids.into()),
                        (style_node, tensor_style.into()),
                        (speed_node, tensor_speed.into()),
                    ]
                    .into(),
                    [output_node],
                    None,
                )
                .map_err(|e| TtsError::Inference(format!("ONNX 推理失败: {e}")))?;

            let audio: Tensor<f32> = output
                .try_into()
                .map_err(|e| TtsError::Inference(format!("提取音频数据失败: {e}")))?;
            let contiguous = audio.to_contiguous();
            let pred_slice = contiguous.data();
            if pred_slice.is_empty() || pred_slice.iter().any(|s| !s.is_finite()) {
                return Err(TtsError::AudioFormat(
                    "模型返回了空音频或非有限采样值".into(),
                ));
            }

            if chunk_idx > 0 && !total_samples.is_empty() {
                // Insert 150ms natural pause (3600 zero samples) between sentences
                total_samples.resize(total_samples.len() + PAUSE_SAMPLES_COUNT, 0.0);
            }
            total_samples.extend_from_slice(pred_slice);
        }

        if !total_samples.iter().any(|s| s.abs() >= 1.0 / 32767.0) {
            return Err(TtsError::AudioFormat("模型未生成可播放的声音".into()));
        }

        Ok(pack_wav(&total_samples, SAMPLE_RATE))
    }
}

/// Encodes raw PCM float samples into standard 16-bit mono PCM WAV bytes (44-byte header).
pub fn pack_wav(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let num_samples = samples.len() as u32;
    let data_len = num_samples * 2; // 16-bit = 2 bytes per sample
    let file_len = 36 + data_len;
    let mut wav = Vec::with_capacity(44 + data_len as usize);

    // 1. RIFF header
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&file_len.to_le_bytes());
    wav.extend_from_slice(b"WAVE");

    // 2. fmt subchunk
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // subchunk1 size (16 for PCM)
    wav.extend_from_slice(&1u16.to_le_bytes()); // audio format (1 = PCM)
    wav.extend_from_slice(&1u16.to_le_bytes()); // num channels (1 = mono)
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    let byte_rate = sample_rate * 2;
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align (channels * bits / 8)
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample (16)

    // 3. data subchunk
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());

    for &sample in samples {
        let clamped = sample.clamp(-1.0, 1.0);
        let pcm = (clamped * 32767.0) as i16;
        wav.extend_from_slice(&pcm.to_le_bytes());
    }

    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wav_packing_header() {
        let samples = vec![0.0f32, 0.5, -0.5, 1.0, -1.0];
        let wav = pack_wav(&samples, 24000);
        assert_eq!(wav.len(), 44 + 10);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
    }
}
