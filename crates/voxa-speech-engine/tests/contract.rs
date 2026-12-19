use voxa_speech_engine::{
    EngineError, EngineLifecycle, EngineModel, LanguageHint, LanguageSupport, MOCK_PREVIEW_PREFIX,
    MOCK_TRANSCRIPT_PREFIX, MockEngine, ModelCapabilities, ModelMetadata, Preview, SAMPLE_RATE_HZ,
    SpeechEngine, TranscriptionRequest,
};

fn metadata(model: EngineModel, name: &str, capabilities: ModelCapabilities) -> ModelMetadata {
    ModelMetadata {
        model,
        name: name.into(),
        description: "test model".into(),
        sample_rate_hz: SAMPLE_RATE_HZ,
        channels: 1,
        capabilities,
    }
}

fn capabilities(
    streaming: bool,
    batch: bool,
    live_preview: bool,
    languages: LanguageSupport,
) -> ModelCapabilities {
    ModelCapabilities {
        streaming,
        batch,
        live_preview,
        languages,
    }
}

#[test]
fn metadata_and_capabilities_distinguish_streaming_and_language_support() {
    let engine = MockEngine::new();

    let parakeet = engine
        .metadata(EngineModel::ParakeetUnifiedEnglish)
        .expect("parakeet metadata");
    assert_eq!(parakeet.model, EngineModel::ParakeetUnifiedEnglish);
    assert!(!parakeet.name.is_empty());
    assert_eq!(parakeet.sample_rate_hz, 16_000);
    assert_eq!(parakeet.channels, 1);
    assert!(parakeet.capabilities.streaming);
    assert!(parakeet.capabilities.batch);
    assert!(parakeet.capabilities.live_preview);
    assert!(parakeet.capabilities.languages.accepts(&LanguageHint::Auto));
    assert!(
        parakeet
            .capabilities
            .languages
            .accepts(&LanguageHint::code("en").unwrap())
    );
    assert!(
        !parakeet
            .capabilities
            .languages
            .accepts(&LanguageHint::code("es").unwrap())
    );

    let whisper = engine
        .metadata(EngineModel::WhisperBase)
        .expect("whisper metadata");
    assert!(!whisper.capabilities.streaming);
    assert!(whisper.capabilities.batch);
    assert!(!whisper.capabilities.live_preview);
    assert!(whisper.capabilities.languages.accepts(&LanguageHint::Auto));
    assert!(
        whisper
            .capabilities
            .languages
            .accepts(&LanguageHint::code("es").unwrap())
    );
    assert!(
        !whisper
            .capabilities
            .languages
            .accepts(&LanguageHint::code("ja").unwrap())
    );

    let custom = engine
        .metadata(EngineModel::Custom)
        .expect("custom metadata");
    assert!(custom.capabilities.streaming);
    assert!(custom.capabilities.languages.accepts(&LanguageHint::Auto));
    assert!(
        custom
            .capabilities
            .languages
            .accepts(&LanguageHint::code("ja").unwrap())
    );
}

#[test]
fn lifecycle_transitions_reject_unload_and_reload_during_work() {
    let mut engine = MockEngine::new();
    assert_eq!(engine.lifecycle(), EngineLifecycle::Unloaded);

    engine
        .load_model(EngineModel::ParakeetUnifiedEnglish)
        .unwrap();
    assert_eq!(
        engine.lifecycle(),
        EngineLifecycle::Ready(EngineModel::ParakeetUnifiedEnglish)
    );

    // Reloading an idle model is allowed and replaces the resident model.
    engine.load_model(EngineModel::WhisperBase).unwrap();
    assert_eq!(
        engine.lifecycle(),
        EngineLifecycle::Ready(EngineModel::WhisperBase)
    );

    engine
        .begin_transcription(TranscriptionRequest::new(EngineModel::WhisperBase, false))
        .unwrap();
    assert_eq!(
        engine.lifecycle(),
        EngineLifecycle::Transcribing(EngineModel::WhisperBase)
    );
    assert_eq!(
        engine.load_model(EngineModel::ParakeetUnifiedEnglish),
        Err(EngineError::NotReady)
    );
    assert_eq!(engine.unload_model(), Err(EngineError::NotReady));

    engine.cancel();
    assert_eq!(
        engine.lifecycle(),
        EngineLifecycle::Ready(EngineModel::WhisperBase)
    );
    engine.unload_model().unwrap();
    assert_eq!(engine.lifecycle(), EngineLifecycle::Unloaded);
}

#[test]
fn mock_engine_does_not_claim_a_native_backend() {
    let mut engine = MockEngine::new();
    assert_eq!(engine.active_backend(), None);
    engine
        .load_model(EngineModel::ParakeetUnifiedEnglish)
        .unwrap();
    assert_eq!(engine.active_backend(), None);
}

#[test]
fn unknown_models_are_reported_as_unsupported() {
    let mut engine = MockEngine::new().with_models(vec![metadata(
        EngineModel::ParakeetUnifiedEnglish,
        "only parakeet",
        capabilities(true, true, true, LanguageSupport::list(&["en"], true)),
    )]);
    assert_eq!(
        engine.metadata(EngineModel::WhisperBase),
        Err(EngineError::UnsupportedModel)
    );
    assert_eq!(
        engine.load_model(EngineModel::WhisperBase),
        Err(EngineError::UnsupportedModel)
    );
    assert_eq!(engine.lifecycle(), EngineLifecycle::Unloaded);
}

#[test]
fn streaming_engine_emits_deterministic_previews_and_final() {
    let mut engine = MockEngine::new();
    engine
        .load_model(EngineModel::ParakeetUnifiedEnglish)
        .unwrap();
    engine
        .begin_transcription(TranscriptionRequest::new(
            EngineModel::ParakeetUnifiedEnglish,
            true,
        ))
        .unwrap();

    let first = engine.push_audio(&[1; 160]).unwrap();
    assert_eq!(
        first,
        vec![Preview {
            text: format!("{MOCK_PREVIEW_PREFIX}: 160 samples"),
        }]
    );
    let second = engine.push_audio(&[2; 160]).unwrap();
    assert_eq!(
        second,
        vec![Preview {
            text: format!("{MOCK_PREVIEW_PREFIX}: 320 samples"),
        }]
    );
    let final_transcription = engine.finish_transcription().unwrap();
    assert_eq!(
        final_transcription.text,
        format!("{MOCK_TRANSCRIPT_PREFIX}: 320 samples")
    );
    assert_eq!(final_transcription.duration_ms, 20);
}

#[test]
fn batch_only_engine_rejects_previews_and_unsupported_languages() {
    let mut engine = MockEngine::new();
    engine.load_model(EngineModel::WhisperBase).unwrap();

    assert_eq!(
        engine.begin_transcription(TranscriptionRequest::new(EngineModel::WhisperBase, true)),
        Err(EngineError::PreviewUnsupported)
    );
    assert_eq!(
        engine.begin_transcription(TranscriptionRequest::new(EngineModel::WhisperBase, false)),
        Ok(())
    );
    assert!(engine.push_audio(&[0; 16]).unwrap().is_empty());
    engine.cancel();

    engine
        .begin_transcription(
            TranscriptionRequest::new(EngineModel::WhisperBase, false)
                .with_language(LanguageHint::code("es").unwrap()),
        )
        .unwrap();
    engine.cancel();

    assert_eq!(
        engine.begin_transcription(
            TranscriptionRequest::new(EngineModel::WhisperBase, false)
                .with_language(LanguageHint::code("ja").unwrap())
        ),
        Err(EngineError::UnsupportedLanguage)
    );

    // English-only streaming model rejects other languages before work starts.
    engine.unload_model().unwrap();
    engine
        .load_model(EngineModel::ParakeetUnifiedEnglish)
        .unwrap();
    assert_eq!(
        engine.begin_transcription(
            TranscriptionRequest::new(EngineModel::ParakeetUnifiedEnglish, false)
                .with_language(LanguageHint::code("es").unwrap())
        ),
        Err(EngineError::UnsupportedLanguage)
    );
}

#[test]
fn mock_engines_can_be_configured_for_different_streaming_and_language_profiles() {
    let streaming = metadata(
        EngineModel::ParakeetUnifiedEnglish,
        "streaming multilingual",
        capabilities(true, true, true, LanguageSupport::any()),
    );
    let mut engine = MockEngine::new().with_models(vec![streaming]);
    engine
        .load_model(EngineModel::ParakeetUnifiedEnglish)
        .unwrap();
    engine
        .begin_transcription(
            TranscriptionRequest::new(EngineModel::ParakeetUnifiedEnglish, true)
                .with_language(LanguageHint::code("ja").unwrap()),
        )
        .unwrap();
    assert!(!engine.push_audio(&[1; 80]).unwrap().is_empty());
    engine.cancel();

    let batch = metadata(
        EngineModel::WhisperBase,
        "batch French only",
        capabilities(false, true, false, LanguageSupport::list(&["fr"], false)),
    );
    let mut engine = MockEngine::new().with_models(vec![batch]);
    engine.load_model(EngineModel::WhisperBase).unwrap();
    assert_eq!(
        engine.begin_transcription(TranscriptionRequest::new(EngineModel::WhisperBase, true)),
        Err(EngineError::PreviewUnsupported)
    );
    assert_eq!(
        engine.begin_transcription(TranscriptionRequest::new(EngineModel::WhisperBase, false)),
        Err(EngineError::UnsupportedLanguage)
    );
    assert_eq!(
        engine.begin_transcription(
            TranscriptionRequest::new(EngineModel::WhisperBase, false)
                .with_language(LanguageHint::code("fr").unwrap())
        ),
        Ok(())
    );
    assert!(engine.push_audio(&[0; 32]).unwrap().is_empty());
    assert_eq!(
        engine.finish_transcription().unwrap().text,
        format!("{MOCK_TRANSCRIPT_PREFIX}: 32 samples")
    );
}

#[test]
fn batch_convenience_path_and_failure_modes_keep_lifecycle_consistent() {
    let mut engine = MockEngine::new();
    engine.load_model(EngineModel::WhisperBase).unwrap();
    let result = engine
        .transcribe(
            TranscriptionRequest::new(EngineModel::WhisperBase, false),
            &[1; 320],
        )
        .unwrap();
    assert_eq!(
        result.text,
        format!("{MOCK_TRANSCRIPT_PREFIX}: 320 samples")
    );
    assert_eq!(
        engine.lifecycle(),
        EngineLifecycle::Ready(EngineModel::WhisperBase)
    );

    let mut load_failure = MockEngine::new().with_load_failure();
    assert_eq!(
        load_failure.load_model(EngineModel::ParakeetUnifiedEnglish),
        Err(EngineError::ModelUnavailable)
    );
    assert_eq!(load_failure.lifecycle(), EngineLifecycle::Failed);

    let mut transcription_failure = MockEngine::new().with_transcription_failure();
    transcription_failure
        .load_model(EngineModel::ParakeetUnifiedEnglish)
        .unwrap();
    assert_eq!(
        transcription_failure.transcribe(
            TranscriptionRequest::new(EngineModel::ParakeetUnifiedEnglish, false),
            &[0; 16],
        ),
        Err(EngineError::TranscriptionFailed)
    );
    assert_eq!(
        transcription_failure.lifecycle(),
        EngineLifecycle::Ready(EngineModel::ParakeetUnifiedEnglish)
    );
}
