//! Opt-in real inference using existing assets; never downloads or modifies them.
//! Set TRANSPORTAL_ONNX_SMOKE_DATA_DIR to the app data directory containing ocr/
//! and tts/ (Kokoro FP16 and voices). Set TRANSPORTAL_ONNX_SMOKE_TTS_FIRST=1 for TTS-first startup.

use std::path::PathBuf;
use std::sync::Arc;
use transportal_lib::core::ocr::assets::OnnxAssets;
use transportal_lib::core::ocr::onnx::OnnxOcrEngine;
use transportal_lib::core::ocr::{OcrEngine, OcrImage};
use transportal_lib::core::tts::TtsService;
use transportal_lib::core::tts::assets::TtsAssets;
use transportal_lib::core::tts::engine::SAMPLE_RATE;

#[tokio::test]
async fn installed_engines_run_and_reload_sessions() {
    let Some(data_dir) = std::env::var_os("TRANSPORTAL_ONNX_SMOKE_DATA_DIR") else {
        eprintln!("Set TRANSPORTAL_ONNX_SMOKE_DATA_DIR to run real OCR/TTS inference.");
        return;
    };
    let data_dir = PathBuf::from(data_dir);
    let ocr_root = data_dir.join("ocr");
    let ocr = OnnxOcrEngine::new(Arc::new(OnnxAssets::new(
        None,
        ocr_root.clone(),
        ocr_root.join("downloads"),
    )));
    let tts = TtsService::new(Arc::new(TtsAssets::new(
        data_dir.join("tts"),
        data_dir.join("tts/downloads"),
    )));
    let image = image::load_from_memory(include_bytes!("fixtures/ocr/english-light.png"))
        .unwrap()
        .into_rgba8();

    let recognize = || {
        let result = ocr
            .recognize(
                OcrImage {
                    width: image.width(),
                    height: image.height(),
                    rgba: image.as_raw(),
                },
                None,
            )
            .expect("real OCR inference failed");
        let compact: String = result.text.chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(compact, "LocalOCRsmoketest.Translatethisscreenshot.");
        assert!(!result.blocks.is_empty());
    };
    let synthesize = async || {
        let wav = tts
            .synthesize(
                "Welcome to TransPortal, your local translation assistant.",
                "af_heart",
                1.0,
            )
            .await
            .expect("FP16 settings preview");
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[24..28], &SAMPLE_RATE.to_le_bytes());
        let pcm = &wav[44..];
        assert_eq!(&wav[40..44], &(pcm.len() as u32).to_le_bytes());
        let samples = pcm.len() / 2;
        assert!(
            samples >= 2 * SAMPLE_RATE as usize,
            "preview cut short: {samples} samples"
        );
        assert!(
            pcm.as_chunks::<2>()
                .0
                .iter()
                .any(|p| i16::from_le_bytes(*p).unsigned_abs() > 256),
            "preview is silent"
        );
        eprintln!("FP16 preview: {samples} samples at {SAMPLE_RATE} Hz");
    };

    for _ in 0..2 {
        if std::env::var_os("TRANSPORTAL_ONNX_SMOKE_TTS_FIRST").is_some() {
            synthesize().await;
            recognize();
        } else {
            recognize();
            synthesize().await;
        }
        // Release both models between cycles to verify clean reload without C runtime state.
        ocr.release();
        tts.engine.release();
        tts.cache.clear();
    }
}
