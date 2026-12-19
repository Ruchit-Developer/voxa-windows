use voxa_core::{
    AppError,
    cleanup::{
        CleanupAvailability, CleanupBackend, CleanupConfig, CleanupError, CleanupMode,
        CleanupRequest, CleanupStatus, CleanupTask, MissingModelBackend, ModelBackendAdapter,
        ModelCleanupBackend, ModelDescriptor, RejectionReason, RuleBasedCleanup, TranscriptCleaner,
    },
    workflow::{
        OutputMode, StepStatus, StyleFormatter, TransformBackend, TransformError, Workflow,
        apply_workflow,
    },
};

struct FakeModelBackend {
    descriptor: ModelDescriptor,
    installed: bool,
    calls: usize,
    response: Result<String, CleanupError>,
}

impl FakeModelBackend {
    fn ready(response: Result<String, CleanupError>) -> Self {
        Self {
            descriptor: ModelDescriptor {
                id: "qwen2.5-0.5b-instruct-q4_k_m".into(),
                family: "qwen2.5".into(),
                quantization: Some("Q4_K_M".into()),
                approx_size_mb: 390,
                local_only: true,
            },
            installed: true,
            calls: 0,
            response,
        }
    }
}

impl ModelCleanupBackend for FakeModelBackend {
    fn backend_name(&self) -> &'static str {
        "fake-local-llm"
    }

    fn descriptor(&self) -> &ModelDescriptor {
        &self.descriptor
    }

    fn is_model_installed(&self) -> bool {
        self.installed
    }

    fn infer(&mut self, _request: &CleanupRequest<'_>) -> Result<String, CleanupError> {
        self.calls += 1;
        self.response.clone()
    }
}

#[test]
fn safe_opt_out_passes_original_input_through_untouched() {
    let raw = "  um,  i i think   we should , uh , ship  now  ";
    let mut cleaner = TranscriptCleaner::new(CleanupConfig::disabled());
    assert_eq!(cleaner.availability(), CleanupAvailability::Ready);

    let outcome = cleaner.polish(raw, false);
    assert_eq!(outcome.text(), raw);
    assert_eq!(outcome.status(), CleanupStatus::Disabled);
    assert_eq!(outcome.backend(), "disabled");
    assert!(outcome.preserved_original());
    assert!(outcome.diagnostic().is_none());

    // Even when a model backend is attached, Off must never invoke it.
    let fake = ModelBackendAdapter::new(FakeModelBackend::ready(Ok("Changed.".into())));
    let mut model_cleaner = TranscriptCleaner::with_model_backend(CleanupConfig::disabled(), fake);
    let outcome = model_cleaner.polish(raw, false);
    assert_eq!(outcome.text(), raw);
    assert_eq!(outcome.status(), CleanupStatus::Disabled);
}

#[test]
fn rule_based_cleanup_normalizes_fillers_stutters_spacing_and_capitalization() {
    let mut cleaner = TranscriptCleaner::default();
    assert_eq!(cleaner.availability(), CleanupAvailability::Ready);

    let outcome = cleaner.polish(
        "um,  i i think we should, uh, ship the the release today , please",
        false,
    );
    assert_eq!(outcome.status(), CleanupStatus::Applied);
    assert_eq!(outcome.backend(), "rule-based");
    assert!(!outcome.preserved_original());
    assert!(outcome.diagnostic().is_none());
    assert_eq!(
        outcome.text(),
        "I think we should ship the release today, please."
    );

    // Multi-sentence capitalization and standalone "I" contractions.
    let outcome = cleaner.polish("i'm ready.  next,i'll check if i've got time!", false);
    assert_eq!(
        outcome.text(),
        "I'm ready. Next, I'll check if I've got time!"
    );

    // Valid English doubled words ("had had", "that that") are preserved.
    let outcome = cleaner.polish("i knew that that plan had had issues", false);
    assert_eq!(outcome.text(), "I knew that that plan had had issues.");

    // Trailing filler is stripped without leaving dangling punctuation.
    let outcome = cleaner.polish("we can deploy tomorrow, um", false);
    assert_eq!(outcome.text(), "We can deploy tomorrow.");

    // A filler-only utterance never collapses to an empty string.
    let outcome = cleaner.polish("um", false);
    assert_eq!(outcome.text(), "Um");
}

#[test]
fn rule_based_cleanup_preserves_numbers_urls_code_paths_and_protected_terms() {
    let config = CleanupConfig {
        protected_terms: vec!["iOS".into(), "GraphQL".into(), "voxa".into()],
        ..CleanupConfig::default()
    };
    let mut cleaner = TranscriptCleaner::new(config);

    let input = "um, check `foo_bar` at https://example.com/api_v2 , pay $1,234.50 by 09:30 for iOS and GraphQL in crates/voxa-core/src/cleanup.rs or email dev@example.com";
    let outcome = cleaner.polish(input, false);
    assert_eq!(outcome.status(), CleanupStatus::Applied);
    assert_eq!(
        outcome.text(),
        "Check `foo_bar` at https://example.com/api_v2, pay $1,234.50 by 09:30 for iOS and GraphQL in crates/voxa-core/src/cleanup.rs or email dev@example.com."
    );

    // Leading URL must not be capitalized.
    let outcome = cleaner.polish("https://voxa.local/status is healthy", false);
    assert_eq!(outcome.text(), "https://voxa.local/status is healthy.");

    // Signed Unicode numbers and percentages remain verbatim.
    let outcome = cleaner.polish("rate changed from −5.25% to +7.5% at 14:05", false);
    assert_eq!(
        outcome.text(),
        "Rate changed from −5.25% to +7.5% at 14:05."
    );
}

#[test]
fn rule_based_respects_toggles_technical_flag_and_length_limits() {
    let config = CleanupConfig {
        remove_fillers: false,
        collapse_stutters: false,
        ..CleanupConfig::default()
    };
    let mut cleaner = TranscriptCleaner::new(config);
    let outcome = cleaner.polish("um, the the test", false);
    assert_eq!(outcome.text(), "Um, the the test.");

    // Technical input is skipped verbatim.
    let tech = "cargo test --locked -p voxa-core";
    let outcome = cleaner.polish(tech, true);
    assert_eq!(outcome.text(), tech);
    assert_eq!(outcome.status(), CleanupStatus::Skipped);
    assert!(outcome.preserved_original());

    // Over-length polish input is skipped verbatim.
    let long_input = "word ".repeat(150);
    let outcome = cleaner.polish(&long_input, false);
    assert_eq!(outcome.text(), long_input);
    assert_eq!(outcome.status(), CleanupStatus::Skipped);
    assert!(outcome.preserved_original());
}

#[test]
fn missing_model_always_preserves_original_input_verbatim() {
    let original = "um, send $42.50 to Alex tomorrow";

    // Case 1: LocalModel mode with no backend attached.
    let mut no_backend = TranscriptCleaner::new(CleanupConfig::local_model());
    assert_eq!(no_backend.availability(), CleanupAvailability::ModelMissing);
    let outcome = no_backend.polish(original, false);
    assert_eq!(outcome.text(), original);
    assert_eq!(outcome.status(), CleanupStatus::FallbackModelMissing);
    assert!(outcome.preserved_original());
    assert_eq!(
        outcome.diagnostic().unwrap().code(),
        "cleanup_model_missing"
    );

    // Case 2: MissingModelBackend stub.
    let missing = ModelBackendAdapter::new(MissingModelBackend::new(ModelDescriptor {
        id: "smollm2-360m-q4_k_m".into(),
        family: "smollm2".into(),
        quantization: Some("Q4_K_M".into()),
        approx_size_mb: 258,
        local_only: true,
    }));
    assert_eq!(missing.availability(), CleanupAvailability::ModelMissing);
    let mut cleaner = TranscriptCleaner::with_model_backend(CleanupConfig::local_model(), missing);
    assert_eq!(cleaner.availability(), CleanupAvailability::ModelMissing);
    let outcome = cleaner.polish(original, false);
    assert_eq!(outcome.text(), original);
    assert_eq!(outcome.status(), CleanupStatus::FallbackModelMissing);
    assert!(outcome.preserved_original());

    // Case 3: Installed=false on a custom ModelCleanupBackend never calls infer().
    let mut fake = FakeModelBackend::ready(Ok("Should not run.".into()));
    fake.installed = false;
    let adapter = ModelBackendAdapter::new(fake);
    let mut cleaner = TranscriptCleaner::with_model_backend(CleanupConfig::local_model(), adapter);
    let outcome = cleaner.polish(original, false);
    assert_eq!(outcome.text(), original);
    assert_eq!(outcome.status(), CleanupStatus::FallbackModelMissing);
}

#[test]
fn model_errors_timeouts_cancellations_and_remote_models_preserve_original() {
    let original = "we need to review the quarterly budget";

    for (err, expected_status, expected_code) in [
        (
            CleanupError::Unavailable,
            CleanupStatus::FallbackUnavailable,
            "cleanup_unavailable",
        ),
        (
            CleanupError::TimedOut,
            CleanupStatus::FallbackTimedOut,
            "cleanup_timed_out",
        ),
        (
            CleanupError::Cancelled,
            CleanupStatus::FallbackCancelled,
            "cleanup_cancelled",
        ),
        (
            CleanupError::Failed,
            CleanupStatus::FallbackFailed,
            "cleanup_failed",
        ),
    ] {
        let adapter = ModelBackendAdapter::new(FakeModelBackend::ready(Err(err)));
        let mut cleaner =
            TranscriptCleaner::with_model_backend(CleanupConfig::local_model(), adapter);
        let outcome = cleaner.polish(original, false);
        assert_eq!(outcome.text(), original);
        assert_eq!(outcome.status(), expected_status);
        assert!(outcome.status().is_fallback());
        assert!(outcome.preserved_original());
        assert_eq!(outcome.diagnostic().unwrap().code(), expected_code);
    }

    // Non-local model descriptors are refused offline.
    let mut remote = FakeModelBackend::ready(Ok("Remote output.".into()));
    remote.descriptor.local_only = false;
    let adapter = ModelBackendAdapter::new(remote);
    assert_eq!(adapter.availability(), CleanupAvailability::Unavailable);
    let mut cleaner = TranscriptCleaner::with_model_backend(CleanupConfig::local_model(), adapter);
    let outcome = cleaner.polish(original, false);
    assert_eq!(outcome.text(), original);
    assert_eq!(outcome.status(), CleanupStatus::FallbackUnavailable);
}

#[test]
fn guardrails_reject_empty_control_chars_hallucinations_preambles_and_number_changes() {
    let original = "The total is $13.50 for 2 items";

    let cases = [
        (
            "   \t  ",
            RejectionReason::EmptyOutput,
            "cleanup_rejected_empty",
        ),
        (
            "The total is $13.50\x07 for 2 items.",
            RejectionReason::ControlCharacters,
            "cleanup_rejected_control",
        ),
        (
            "The total is $13.50 for 2 items and here is a huge hallucinated paragraph that goes far beyond the allowed expansion ratio for a short dictation.",
            RejectionReason::LengthExceeded,
            "cleanup_rejected_length",
        ),
        (
            "I'm sorry, I cannot process $13.50 for 2 items.",
            RejectionReason::RefusalOrPreamble,
            "cleanup_rejected_preamble",
        ),
        (
            "Here is the cleaned transcript: $13.50 for 2 items.",
            RejectionReason::RefusalOrPreamble,
            "cleanup_rejected_preamble",
        ),
        (
            "The total is $12.50 for 2 items.",
            RejectionReason::NumbersChanged,
            "cleanup_rejected_numbers",
        ),
    ];

    for (candidate, reason, code) in cases {
        let adapter = ModelBackendAdapter::new(FakeModelBackend::ready(Ok(candidate.into())));
        let mut cleaner =
            TranscriptCleaner::with_model_backend(CleanupConfig::local_model(), adapter);
        let outcome = cleaner.polish(original, false);
        assert_eq!(outcome.text(), original, "candidate={candidate}");
        assert_eq!(outcome.status(), CleanupStatus::FallbackRejected(reason));
        assert!(outcome.preserved_original());
        assert_eq!(outcome.diagnostic().unwrap().code(), code);
    }

    // Valid polished output is accepted.
    let adapter = ModelBackendAdapter::new(FakeModelBackend::ready(Ok(
        "The total is $13.50 for 2 items.".into(),
    )));
    let mut cleaner = TranscriptCleaner::with_model_backend(CleanupConfig::local_model(), adapter);
    let outcome = cleaner.polish(original, false);
    assert_eq!(outcome.text(), "The total is $13.50 for 2 items.");
    assert_eq!(outcome.status(), CleanupStatus::Applied);
    assert!(!outcome.preserved_original());
    assert!(outcome.diagnostic().is_none());
}

#[test]
fn cleaner_integrates_with_workflow_transform_backend() {
    struct WorkflowAdapter<B: CleanupBackend> {
        cleaner: TranscriptCleaner<B>,
    }

    impl<B: CleanupBackend> StyleFormatter for WorkflowAdapter<B> {
        fn style(&mut self, text: &str, _mode: OutputMode) -> Result<String, AppError> {
            Ok(text.to_owned())
        }
    }

    impl<B: CleanupBackend> TransformBackend for WorkflowAdapter<B> {
        fn rewrite(&mut self, text: &str, instructions: &str) -> Result<String, TransformError> {
            self.cleaner.rewrite_for_workflow(text, instructions)
        }

        fn script(&mut self, _source: &str, _text: &str) -> Result<String, TransformError> {
            Err(TransformError::Unavailable)
        }
    }

    let flow = Workflow {
        steps: vec!["apple".into()],
        disabled: vec![
            "dictionary".into(),
            "rules".into(),
            "style".into(),
            "template".into(),
            "typescript".into(),
        ],
        instructions: "Make concise".into(),
        ..Workflow::default()
    };

    // With a working local model backend, workflow applies the rewrite.
    let ok_adapter = ModelBackendAdapter::new(FakeModelBackend::ready(Ok(
        "Budget approved for $500.".into(),
    )));
    let mut backend = WorkflowAdapter {
        cleaner: TranscriptCleaner::with_model_backend(CleanupConfig::local_model(), ok_adapter),
    };
    let (out, report) = apply_workflow(
        "the budget was approved for $500",
        OutputMode::Clean,
        &flow,
        &[],
        false,
        &mut backend,
    );
    assert_eq!(out, "Budget approved for $500.");
    assert_eq!(report.rewrite, Some(StepStatus::Applied));

    // With rule-based only (no generative rewrite model), workflow preserves input cleanly.
    let mut rule_backend = WorkflowAdapter {
        cleaner: TranscriptCleaner::default(),
    };
    let (out, report) = apply_workflow(
        "the budget was approved for $500",
        OutputMode::Clean,
        &flow,
        &[],
        false,
        &mut rule_backend,
    );
    assert_eq!(out, "the budget was approved for $500");
    assert_eq!(report.rewrite, Some(StepStatus::Unavailable));
}

#[test]
fn debug_and_diagnostics_never_leak_transcript_instructions_or_terms() {
    let secret_transcript = "SECRET TRANSCRIPT TOKEN 98765";
    let secret_instructions = "SECRET INSTRUCTION XYZ";
    let secret_term = "SECRET PROTECTED TERM";

    let config = CleanupConfig {
        mode: CleanupMode::LocalModel,
        protected_terms: vec![secret_term.into()],
        ..CleanupConfig::default()
    };
    let config_debug = format!("{config:?}");
    assert!(!config_debug.contains(secret_term));

    let request = CleanupRequest {
        input: secret_transcript,
        task: CleanupTask::Rewrite {
            instructions: secret_instructions.into(),
        },
        technical: false,
        remove_fillers: true,
        collapse_stutters: true,
        protected_terms: &config.protected_terms,
    };
    let request_debug = format!("{request:?}");
    assert!(!request_debug.contains(secret_transcript));
    assert!(!request_debug.contains(secret_instructions));
    assert!(!request_debug.contains(secret_term));

    let adapter = ModelBackendAdapter::new(FakeModelBackend::ready(Err(CleanupError::TimedOut)));
    let mut cleaner = TranscriptCleaner::with_model_backend(config, adapter);
    let outcome = cleaner.rewrite(secret_transcript, secret_instructions, false);
    assert_eq!(outcome.text(), secret_transcript);

    let outcome_debug = format!("{outcome:?}");
    assert!(!outcome_debug.contains(secret_transcript));
    assert!(outcome_debug.contains("<redacted>"));

    let diag = outcome.diagnostic().expect("fallback diagnostic");
    let diag_display = format!("{diag}");
    let diag_debug = format!("{diag:?}");
    assert!(!diag_display.contains(secret_transcript));
    assert!(!diag_debug.contains(secret_transcript));
    assert!(!diag.user_message().contains(secret_transcript));

    // RuleBasedCleanup itself also has no sensitive state in Debug.
    let rb_debug = format!("{:?}", RuleBasedCleanup);
    assert!(!rb_debug.contains(secret_transcript));
}
