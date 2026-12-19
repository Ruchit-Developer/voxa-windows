//! Portable import workflow coverage with deterministic sources and backends:
//! progress, chunking, cancellation, malformed input, backend failures and
//! transcript export. No filesystem audio or worker process is involved.

use std::{
    cell::Cell,
    collections::VecDeque,
    fs,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use voxa_core::{
    Frame, IMPORT_AUDIO_CHUNK_SAMPLES, ImportAudioChunk, ImportAudioInfo, ImportAudioSource,
    ImportBackend, ImportBackendError, ImportBackendEvent, ImportBackendRequest, ImportError,
    ImportEvent, ImportId, ImportProgress, ImportRequest, ImportWorkflow, ImportedTranscript,
    ModelSelection, TranscriptExportFormat,
};

struct FakeSource {
    info: ImportAudioInfo,
    chunks: VecDeque<Result<ImportAudioChunk, ImportError>>,
    reads: usize,
    cancelled_seen: bool,
}

impl FakeSource {
    fn new(chunks: Vec<Result<ImportAudioChunk, ImportError>>) -> Self {
        let last = chunks
            .iter()
            .filter_map(|chunk| chunk.as_ref().ok())
            .next_back()
            .expect("at least one chunk");
        Self {
            info: ImportAudioInfo {
                total_input_frames: last.input_frames_processed,
                total_input_bytes: last.input_bytes_read,
                duration: last.processed_duration,
            },
            chunks: chunks.into(),
            reads: 0,
            cancelled_seen: false,
        }
    }
}

impl ImportAudioSource for FakeSource {
    fn info(&self) -> ImportAudioInfo {
        self.info
    }

    fn next_chunk(
        &mut self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<ImportAudioChunk>, ImportError> {
        if cancelled() {
            self.cancelled_seen = true;
            return Err(ImportError::Cancelled);
        }
        self.reads += 1;
        match self.chunks.pop_front() {
            Some(chunk) => chunk.map(Some),
            None => Ok(None),
        }
    }
}

fn chunk(
    samples: &[i16],
    input_frames: u64,
    input_bytes: u64,
    clipped: u64,
    complete: bool,
) -> ImportAudioChunk {
    let mut frames = Vec::new();
    for part in samples.chunks(640) {
        let mut data = [0i16; 640];
        data[..part.len()].copy_from_slice(part);
        frames.push(Frame {
            data,
            len: part.len(),
        });
    }
    ImportAudioChunk {
        frames,
        input_bytes_read: input_bytes,
        input_frames_processed: input_frames,
        output_samples: input_bytes / 2,
        processed_duration: Duration::from_micros(input_frames * 62),
        clipped_samples: clipped,
        audio_complete: complete,
    }
}

#[derive(Default)]
struct FakeBackend {
    begins: Vec<ImportBackendRequest>,
    sent: Vec<(ImportId, Vec<i16>)>,
    ends: Vec<ImportId>,
    cancelled: Vec<ImportId>,
    events: VecDeque<Result<ImportBackendEvent, ImportBackendError>>,
    fail_begin: Option<ImportBackendError>,
    fail_send: Option<ImportBackendError>,
    fail_end: Option<ImportBackendError>,
    cancel_checks: usize,
}

impl FakeBackend {
    fn with_events(events: Vec<ImportBackendEvent>) -> Self {
        Self {
            events: events.into_iter().map(Ok).collect(),
            ..Self::default()
        }
    }
}

impl ImportBackend for FakeBackend {
    fn begin_audio(&mut self, request: ImportBackendRequest) -> Result<(), ImportBackendError> {
        if let Some(error) = self.fail_begin {
            return Err(error);
        }
        self.begins.push(request);
        Ok(())
    }

    fn send_audio(&mut self, import: ImportId, samples: &[i16]) -> Result<(), ImportBackendError> {
        if let Some(error) = self.fail_send {
            return Err(error);
        }
        self.sent.push((import, samples.to_vec()));
        Ok(())
    }

    fn end_audio(&mut self, import: ImportId) -> Result<(), ImportBackendError> {
        if let Some(error) = self.fail_end {
            return Err(error);
        }
        self.ends.push(import);
        Ok(())
    }

    fn next_event(
        &mut self,
        _: ImportId,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<ImportBackendEvent, ImportBackendError> {
        self.cancel_checks += 1;
        if cancelled() {
            return Err(ImportBackendError::Cancelled);
        }
        self.events
            .pop_front()
            .unwrap_or(Err(ImportBackendError::Rejected))
    }

    fn cancel_audio(&mut self, import: ImportId) {
        self.cancelled.push(import);
    }
}

fn sent_samples(backend: &FakeBackend) -> Vec<i16> {
    backend
        .sent
        .iter()
        .flat_map(|(_, samples)| samples.iter().copied())
        .collect()
}

fn final_event() -> ImportBackendEvent {
    ImportBackendEvent::Final {
        text: "Hola, mundo — ¡bien!".into(),
        language: Some("es".into()),
        finalization: Duration::from_millis(12),
    }
}

#[test]
fn import_reports_progress_chunks_and_final_preview_and_export() {
    let first: Vec<i16> = (0..640).map(|value| value as i16).collect();
    let second: Vec<i16> = (0..320).map(|value| (value + 640) as i16).collect();
    let mut source = FakeSource::new(vec![
        Ok(chunk(&first, 600, 2_400, 1, false)),
        Ok(chunk(&second, 1_000, 4_000, 2, true)),
    ]);
    let mut backend = FakeBackend::with_events(vec![
        ImportBackendEvent::Partial {
            sequence: 1,
            text: "Hola".into(),
        },
        ImportBackendEvent::Partial {
            sequence: 2,
            text: "Hola, mundo".into(),
        },
        final_event(),
    ]);
    let mut workflow = ImportWorkflow::new();
    let mut events = Vec::new();
    let request = ImportRequest {
        model: ModelSelection::WhisperBase,
        language: Some("es".into()),
        live_preview: true,
    };
    let result = workflow
        .import(
            &mut source,
            &mut backend,
            request,
            &|| false,
            &mut |event| {
                events.push(event);
            },
        )
        .unwrap();

    assert_eq!(result.import.get(), 1);
    assert_eq!(result.text, "Hola, mundo — ¡bien!");
    assert_eq!(result.language.as_deref(), Some("es"));
    assert_eq!(result.finalization, Duration::from_millis(12));
    assert_eq!(result.audio_info.total_input_frames, 1_000);
    assert_eq!(result.progress.input_frames_processed, 1_000);
    assert_eq!(result.progress.clipped_samples, 2);
    assert!(result.progress.audio_complete);
    assert_eq!(result.progress.fraction(), 1.0);

    assert_eq!(backend.begins.len(), 1);
    assert_eq!(
        backend.begins[0],
        ImportBackendRequest {
            import: result.import,
            model: ModelSelection::WhisperBase,
            language: Some("es".into()),
            live_preview: true,
        }
    );
    assert_eq!(sent_samples(&backend), [first, second].concat());
    assert!(backend.sent.iter().all(|(import, samples)| {
        *import == result.import && samples.len() <= IMPORT_AUDIO_CHUNK_SAMPLES
    }));
    assert_eq!(backend.ends, [result.import]);
    assert!(backend.cancelled.is_empty());

    assert!(matches!(events[0], ImportEvent::Started { import, .. } if import == result.import));
    let progress_events: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            ImportEvent::Progress { progress, .. } => Some(*progress),
            _ => None,
        })
        .collect();
    assert_eq!(progress_events.len(), 2);
    assert_eq!(progress_events[0].fraction(), 0.6);
    assert!(!progress_events[0].audio_complete);
    assert_eq!(progress_events[1].fraction(), 1.0);
    assert!(progress_events[1].audio_complete);
    assert!(events.iter().any(|event| matches!(
        event,
        ImportEvent::Finalizing { progress, .. } if progress.audio_complete
    )));
    let previews: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            ImportEvent::Preview { sequence, text, .. } => Some((*sequence, text.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(previews, [(1, "Hola"), (2, "Hola, mundo")]);

    assert_eq!(
        result.export(TranscriptExportFormat::PlainText),
        "Hola, mundo — ¡bien!"
    );
    let json = result.export(TranscriptExportFormat::Json);
    assert!(json.contains("\"text\":\"Hola, mundo — ¡bien!\""));
    assert!(json.contains("\"language\":\"es\""));
    assert!(json.contains("\"audio_duration_ms\":62"));
    assert!(json.contains("\"finalization_ms\":12"));
    assert!(json.contains("\"input_frames\":1000"));
    assert!(json.contains("\"output_samples\":2000"));
    assert!(json.contains("\"clipped_samples\":2"));

    // The next import uses a fresh identifier.
    let mut next_source = FakeSource::new(vec![Ok(chunk(&[1, 2], 2, 4, 0, true))]);
    let mut next_backend = FakeBackend::with_events(vec![ImportBackendEvent::Final {
        text: "ok".into(),
        language: None,
        finalization: Duration::ZERO,
    }]);
    let second_result = workflow
        .import(
            &mut next_source,
            &mut next_backend,
            ImportRequest::default(),
            &|| false,
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(second_result.import.get(), 2);
    assert_ne!(second_result.import, result.import);
}

#[test]
fn large_source_chunks_are_split_into_bounded_backend_writes() {
    let count = IMPORT_AUDIO_CHUNK_SAMPLES * 2 + 17;
    let samples: Vec<i16> = (0..count).map(|value| (value % 1024) as i16).collect();
    let mut source = FakeSource::new(vec![Ok(chunk(
        &samples,
        count as u64,
        (count * 2) as u64,
        0,
        true,
    ))]);
    let mut backend = FakeBackend::with_events(vec![ImportBackendEvent::Final {
        text: "large".into(),
        language: None,
        finalization: Duration::ZERO,
    }]);
    let result = ImportWorkflow::new()
        .import(
            &mut source,
            &mut backend,
            ImportRequest::default(),
            &|| false,
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(result.text, "large");
    assert_eq!(backend.sent.len(), 3);
    assert_eq!(backend.sent[0].1.len(), IMPORT_AUDIO_CHUNK_SAMPLES);
    assert_eq!(backend.sent[1].1.len(), IMPORT_AUDIO_CHUNK_SAMPLES);
    assert_eq!(backend.sent[2].1.len(), 17);
    assert_eq!(sent_samples(&backend), samples);
}

#[test]
fn cancellation_before_start_never_touches_backend() {
    let mut source = FakeSource::new(vec![Ok(chunk(&[1], 1, 2, 0, true))]);
    let mut backend = FakeBackend::with_events(vec![final_event()]);
    let mut workflow = ImportWorkflow::new();
    let mut events = Vec::new();
    let result = workflow.import(
        &mut source,
        &mut backend,
        ImportRequest::default(),
        &|| true,
        &mut |event| events.push(event),
    );
    assert_eq!(result, Err(ImportError::Cancelled));
    assert!(backend.begins.is_empty());
    assert!(backend.cancelled.is_empty());
    assert!(events.is_empty());
    assert_eq!(source.reads, 0);
}

#[test]
fn cancellation_during_decode_or_backend_cancels_the_attempt() {
    // Cancellation after the first chunk is sent.
    let flag = Cell::new(false);
    let mut source = FakeSource::new(vec![
        Ok(chunk(&[1, 2, 3], 2, 4, 0, false)),
        Ok(chunk(&[4, 5, 6], 4, 8, 0, true)),
    ]);
    let mut backend = FakeBackend::with_events(vec![final_event()]);
    let mut workflow = ImportWorkflow::new();
    let result = workflow.import(
        &mut source,
        &mut backend,
        ImportRequest::default(),
        &|| flag.get(),
        &mut |event| {
            if matches!(event, ImportEvent::Progress { .. }) {
                flag.set(true);
            }
        },
    );
    assert_eq!(result, Err(ImportError::Cancelled));
    assert_eq!(backend.begins.len(), 1);
    assert_eq!(backend.sent.len(), 1);
    assert!(backend.ends.is_empty());
    assert_eq!(backend.cancelled, [backend.begins[0].import]);

    // Backend reports cancellation while waiting for terminal events.
    let mut source = FakeSource::new(vec![Ok(chunk(&[7, 8], 1, 2, 0, true))]);
    let mut backend = FakeBackend::default();
    backend.events.push_back(Err(ImportBackendError::Cancelled));
    let mut workflow = ImportWorkflow::new();
    let result = workflow.import(
        &mut source,
        &mut backend,
        ImportRequest::default(),
        &|| false,
        &mut |_| {},
    );
    assert_eq!(result, Err(ImportError::Cancelled));
    assert_eq!(backend.cancelled.len(), 1);
}

#[test]
fn zero_size_and_midstream_malformed_sources_never_deliver() {
    let mut source = FakeSource {
        info: ImportAudioInfo::default(),
        chunks: VecDeque::new(),
        reads: 0,
        cancelled_seen: false,
    };
    let mut backend = FakeBackend::with_events(vec![final_event()]);
    let mut events = Vec::new();
    let result = ImportWorkflow::new().import(
        &mut source,
        &mut backend,
        ImportRequest::default(),
        &|| false,
        &mut |event| events.push(event),
    );
    assert_eq!(result, Err(ImportError::MalformedInput));
    assert!(backend.begins.is_empty());
    assert!(events.is_empty());

    let mut source = FakeSource::new(vec![
        Ok(chunk(&[1, 2, 3], 2, 4, 0, false)),
        Err(ImportError::MalformedInput),
    ]);
    let mut backend = FakeBackend::with_events(vec![final_event()]);
    let result = ImportWorkflow::new().import(
        &mut source,
        &mut backend,
        ImportRequest::default(),
        &|| false,
        &mut |_| {},
    );
    assert_eq!(result, Err(ImportError::MalformedInput));
    assert_eq!(backend.begins.len(), 1);
    assert_eq!(backend.sent.len(), 1);
    assert!(backend.ends.is_empty());
    assert_eq!(backend.cancelled, [backend.begins[0].import]);
}

#[test]
fn backend_failures_map_to_typed_errors_and_cancel_started_attempts() {
    let make_source = || FakeSource::new(vec![Ok(chunk(&[1, 2], 2, 4, 0, true))]);

    let mut backend = FakeBackend {
        fail_begin: Some(ImportBackendError::Unavailable),
        ..FakeBackend::default()
    };
    let result = ImportWorkflow::new().import(
        &mut make_source(),
        &mut backend,
        ImportRequest::default(),
        &|| false,
        &mut |_| {},
    );
    assert_eq!(
        result,
        Err(ImportError::Backend(ImportBackendError::Unavailable))
    );
    assert!(backend.cancelled.is_empty());

    let mut backend = FakeBackend {
        fail_send: Some(ImportBackendError::Disconnected),
        ..FakeBackend::default()
    };
    let result = ImportWorkflow::new().import(
        &mut make_source(),
        &mut backend,
        ImportRequest::default(),
        &|| false,
        &mut |_| {},
    );
    assert_eq!(
        result,
        Err(ImportError::Backend(ImportBackendError::Disconnected))
    );
    assert_eq!(backend.cancelled.len(), 1);

    let mut backend = FakeBackend {
        fail_end: Some(ImportBackendError::Timeout),
        ..FakeBackend::default()
    };
    let result = ImportWorkflow::new().import(
        &mut make_source(),
        &mut backend,
        ImportRequest::default(),
        &|| false,
        &mut |_| {},
    );
    assert_eq!(
        result,
        Err(ImportError::Backend(ImportBackendError::Timeout))
    );
    assert_eq!(backend.cancelled.len(), 1);

    let mut backend = FakeBackend::default();
    backend.events.push_back(Err(ImportBackendError::Rejected));
    let result = ImportWorkflow::new().import(
        &mut make_source(),
        &mut backend,
        ImportRequest::default(),
        &|| false,
        &mut |_| {},
    );
    assert_eq!(
        result,
        Err(ImportError::Backend(ImportBackendError::Rejected))
    );
    assert_eq!(backend.cancelled.len(), 1);
}

#[test]
fn export_escapes_text_and_saves_only_on_explicit_request() {
    let transcript = ImportedTranscript {
        import: sample_import_id(),
        text: "Line \"one\"\nline\\two\t\u{0001}".into(),
        language: Some("en\"x".into()),
        audio_info: ImportAudioInfo {
            total_input_frames: 320,
            total_input_bytes: 640,
            duration: Duration::from_millis(20),
        },
        progress: ImportProgress {
            input_bytes_read: 640,
            total_input_bytes: 640,
            input_frames_processed: 320,
            total_input_frames: 320,
            output_samples: 320,
            processed_duration: Duration::from_millis(20),
            total_duration: Duration::from_millis(20),
            clipped_samples: 0,
            audio_complete: true,
        },
        finalization: Duration::from_millis(3),
    };
    let json = transcript.export(TranscriptExportFormat::Json);
    assert!(json.contains("\"text\":\"Line \\\"one\\\"\\nline\\\\two\\t\\u0001\""));
    assert!(json.contains("\"language\":\"en\\\"x\""));
    assert_eq!(
        transcript.export(TranscriptExportFormat::PlainText),
        transcript.text
    );

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "voxa-import-export-{}-{nanos}.json",
        std::process::id()
    ));
    transcript
        .save(&path, TranscriptExportFormat::Json)
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), json);
    fs::remove_file(&path).unwrap();
    let missing_parent = path
        .parent()
        .unwrap()
        .join(format!("voxa-import-missing-{nanos}"))
        .join("export.json");
    assert_eq!(
        transcript.save(&missing_parent, TranscriptExportFormat::PlainText),
        Err(ImportError::Io)
    );
    assert!(!missing_parent.exists());
}

#[test]
fn debug_output_redacts_transcript_and_preview_text() {
    let transcript = ImportedTranscript {
        import: sample_import_id(),
        text: "secret transcript".into(),
        language: Some("en".into()),
        audio_info: ImportAudioInfo::default(),
        progress: ImportProgress::default(),
        finalization: Duration::ZERO,
    };
    let debug = format!("{transcript:?}");
    assert!(!debug.contains("secret transcript"));
    assert!(debug.contains("redacted"));

    let preview = ImportEvent::Preview {
        import: sample_import_id(),
        sequence: 1,
        text: "private preview".into(),
    };
    let debug = format!("{preview:?}");
    assert!(!debug.contains("private preview"));
    assert!(debug.contains("redacted"));

    let backend_event = ImportBackendEvent::Final {
        text: "private final".into(),
        language: Some("en".into()),
        finalization: Duration::from_millis(4),
    };
    let debug = format!("{backend_event:?}");
    assert!(!debug.contains("private final"));
    assert!(debug.contains("redacted"));
}

#[test]
fn progress_fraction_handles_byte_fallback_and_bounds() {
    let progress = ImportProgress {
        input_bytes_read: 50,
        total_input_bytes: 100,
        ..ImportProgress::default()
    };
    assert_eq!(progress.fraction(), 0.5);
    assert_eq!(ImportProgress::default().fraction(), 0.0);
    let complete = ImportProgress {
        audio_complete: true,
        total_input_frames: 100,
        input_frames_processed: 10,
        ..ImportProgress::default()
    };
    assert_eq!(complete.fraction(), 1.0);
}

fn sample_import_id() -> ImportId {
    let mut source = FakeSource::new(vec![Ok(chunk(&[1], 1, 2, 0, true))]);
    let mut backend = FakeBackend::with_events(vec![ImportBackendEvent::Final {
        text: "id".into(),
        language: None,
        finalization: Duration::ZERO,
    }]);
    ImportWorkflow::new()
        .import(
            &mut source,
            &mut backend,
            ImportRequest::default(),
            &|| false,
            &mut |_| {},
        )
        .unwrap()
        .import
}
