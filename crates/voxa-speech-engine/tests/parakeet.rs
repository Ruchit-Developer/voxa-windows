#![cfg(feature = "parakeet")]
//! Parakeet engine contract coverage that needs no model weights.
//!
//! Real inference, unload and incomplete-installation recovery live in the
//! ignored fixture tests in `voxa-speech`.

use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use voxa_speech_engine::{
    EngineError, EngineLifecycle, EngineModel, LanguageHint, PARAKEET_FILE, ParakeetEngine,
    SpeechEngine, TranscriptionRequest,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "voxa-parakeet-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn parakeet_is_english_streaming_and_whisper_is_unsupported() {
    let dir = TempDir::new("metadata");
    let engine = ParakeetEngine::new(dir.path());
    for model in [EngineModel::ParakeetUnifiedEnglish, EngineModel::Custom] {
        let metadata = engine.metadata(model).unwrap();
        assert_eq!(metadata.sample_rate_hz, 16_000);
        assert_eq!(metadata.channels, 1);
        assert!(metadata.capabilities.streaming);
        assert!(metadata.capabilities.live_preview);
        assert!(metadata.capabilities.batch);
        assert!(metadata.capabilities.languages.accepts(&LanguageHint::Auto));
        assert!(
            metadata
                .capabilities
                .languages
                .accepts(&LanguageHint::code("en").unwrap())
        );
        assert!(
            !metadata
                .capabilities
                .languages
                .accepts(&LanguageHint::code("es").unwrap())
        );
    }
    for model in [EngineModel::WhisperBase, EngineModel::WhisperSmall] {
        assert_eq!(engine.metadata(model), Err(EngineError::UnsupportedModel));
    }
    assert_eq!(engine.lifecycle(), EngineLifecycle::Unloaded);
}

#[test]
fn missing_incomplete_and_invalid_builtin_models_fail_without_network() {
    let dir = TempDir::new("missing");
    let mut engine = ParakeetEngine::new(dir.path());
    assert_eq!(
        engine.load_model(EngineModel::ParakeetUnifiedEnglish),
        Err(EngineError::ModelUnavailable)
    );
    assert_eq!(engine.lifecycle(), EngineLifecycle::Failed);
    assert!(!dir.path().join(PARAKEET_FILE).exists());

    // An incomplete installation (wrong size) is rejected before native load.
    let incomplete = dir.path().join(PARAKEET_FILE);
    fs::write(&incomplete, b"partial model").unwrap();
    assert_eq!(
        engine.load_model(EngineModel::ParakeetUnifiedEnglish),
        Err(EngineError::ModelUnavailable)
    );
    assert_eq!(engine.lifecycle(), EngineLifecycle::Failed);
    assert_eq!(fs::read(&incomplete).unwrap(), b"partial model");
    assert_eq!(engine.lifecycle().model(), None);

    // An explicit local path is required for Custom.
    engine.unload_model().unwrap();
    assert_eq!(
        engine.load_model(EngineModel::Custom),
        Err(EngineError::ModelUnavailable)
    );
    assert_eq!(engine.lifecycle(), EngineLifecycle::Failed);

    // Unsupported built-in models are rejected before touching the filesystem.
    assert_eq!(
        engine.load_model(EngineModel::WhisperBase),
        Err(EngineError::UnsupportedModel)
    );

    // No configured models directory is a typed failure, not a cwd lookup.
    let mut unconfigured = ParakeetEngine::new("");
    assert_eq!(
        unconfigured.load_model(EngineModel::ParakeetUnifiedEnglish),
        Err(EngineError::ModelUnavailable)
    );
}

#[test]
fn invalid_local_model_file_is_rejected_without_modification() {
    let dir = TempDir::new("invalid");
    let model = dir.path().join("garbage.gguf");
    let original = b"not a speech model";
    fs::write(&model, original).unwrap();
    let mut engine = ParakeetEngine::new(dir.path());
    assert_eq!(
        engine.load_model_with_path(EngineModel::Custom, Some(&model)),
        Err(EngineError::ModelUnavailable)
    );
    assert_eq!(engine.lifecycle(), EngineLifecycle::Failed);
    assert_eq!(fs::read(&model).unwrap(), original);
    assert_eq!(engine.lifecycle().model(), None);

    // A directory path is also rejected, and unload clears the failed state.
    assert_eq!(
        engine.load_model_with_path(EngineModel::Custom, Some(dir.path())),
        Err(EngineError::ModelUnavailable)
    );
    engine.unload_model().unwrap();
    assert_eq!(engine.lifecycle(), EngineLifecycle::Unloaded);
    assert_eq!(engine.unload_model(), Ok(()));
}

#[test]
fn unloaded_engine_rejects_transcription_without_touching_audio() {
    let dir = TempDir::new("unloaded");
    let mut engine = ParakeetEngine::new(dir.path());
    assert_eq!(
        engine.begin_transcription(TranscriptionRequest::new(
            EngineModel::ParakeetUnifiedEnglish,
            true
        )),
        Err(EngineError::NotReady)
    );
    assert_eq!(engine.push_audio(&[0; 16]), Err(EngineError::NotReady));
    assert_eq!(engine.finish_transcription(), Err(EngineError::NotReady));
    engine.cancel();
    assert_eq!(engine.lifecycle(), EngineLifecycle::Unloaded);
}
