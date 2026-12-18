#![cfg(feature = "whisper")]
//! Whisper engine contract coverage that needs no model weights.
//!
//! Real inference and reload checks live in the ignored model fixture tests.

use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use voxa_speech_engine::{
    EngineError, EngineLifecycle, EngineModel, LanguageHint, SpeechEngine, TranscriptionRequest,
    WHISPER_BASE_FILE, WhisperEngine,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "voxa-whisper-{label}-{}-{nanos}",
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
fn whisper_models_are_batch_only_and_multilingual() {
    let dir = TempDir::new("metadata");
    let engine = WhisperEngine::new(dir.path());
    for model in [
        EngineModel::WhisperBase,
        EngineModel::WhisperSmall,
        EngineModel::Custom,
    ] {
        let metadata = engine.metadata(model).unwrap();
        assert_eq!(metadata.sample_rate_hz, 16_000);
        assert_eq!(metadata.channels, 1);
        assert!(!metadata.capabilities.streaming);
        assert!(!metadata.capabilities.live_preview);
        assert!(metadata.capabilities.batch);
        assert!(metadata.capabilities.languages.accepts(&LanguageHint::Auto));
        assert!(
            metadata
                .capabilities
                .languages
                .accepts(&LanguageHint::code("es").unwrap())
        );
    }
    assert_eq!(
        engine.metadata(EngineModel::ParakeetUnifiedEnglish),
        Err(EngineError::UnsupportedModel)
    );
    assert_eq!(engine.lifecycle(), EngineLifecycle::Unloaded);
}

#[test]
fn missing_builtin_models_and_custom_paths_fail_without_network() {
    let dir = TempDir::new("missing");
    let mut engine = WhisperEngine::new(dir.path());
    assert_eq!(
        engine.load_model(EngineModel::WhisperBase),
        Err(EngineError::ModelUnavailable)
    );
    assert_eq!(engine.lifecycle(), EngineLifecycle::Failed);
    assert!(!dir.path().join(WHISPER_BASE_FILE).exists());

    // An explicit local path is required for Custom; the process never looks
    // for one over the network.
    engine.unload_model().unwrap();
    assert_eq!(
        engine.load_model(EngineModel::Custom),
        Err(EngineError::ModelUnavailable)
    );
    assert_eq!(engine.lifecycle(), EngineLifecycle::Failed);

    // An unsupported built-in model is rejected before touching the filesystem.
    assert_eq!(
        engine.load_model(EngineModel::ParakeetUnifiedEnglish),
        Err(EngineError::UnsupportedModel)
    );

    // No configured models directory is a typed failure, not a cwd lookup.
    let mut unconfigured = WhisperEngine::new("");
    assert_eq!(
        unconfigured.load_model(EngineModel::WhisperBase),
        Err(EngineError::ModelUnavailable)
    );
}

#[test]
fn invalid_local_model_file_is_rejected_without_modification() {
    let dir = TempDir::new("invalid");
    let model = dir.path().join("garbage.gguf");
    let original = b"not a speech model";
    fs::write(&model, original).unwrap();
    let mut engine = WhisperEngine::new(dir.path());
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
    let mut engine = WhisperEngine::new(dir.path());
    assert_eq!(
        engine.begin_transcription(TranscriptionRequest::new(EngineModel::WhisperBase, false)),
        Err(EngineError::NotReady)
    );
    assert_eq!(engine.push_audio(&[0; 16]), Err(EngineError::NotReady));
    assert_eq!(engine.finish_transcription(), Err(EngineError::NotReady));
    engine.cancel();
    assert_eq!(engine.lifecycle(), EngineLifecycle::Unloaded);
}
