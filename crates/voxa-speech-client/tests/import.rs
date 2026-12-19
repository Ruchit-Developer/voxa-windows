//! End-to-end import workflow through the speech client adapter and an
//! in-memory worker transport that records every framed protocol message.
//! No microphone, worker process, model files or network are used.

use std::{
    cell::Cell,
    fs,
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use voxa_audio::NormalizedAudioFile;
use voxa_core::{
    ModelSelection,
    import::{ImportError, ImportEvent, ImportRequest, ImportWorkflow},
};
use voxa_speech_client::{
    CommandWriter, EventReader, RequestIdSource, SpeechClient, SpeechImportBackend, TransportError,
};
use voxa_speech_protocol::{
    AudioFormat, Command, Event, LanguageHint, ModelSpec, RecognitionOptions, RequestId,
    TerminalError, WorkerHello,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Wire {
    Hello,
    Command(Command),
    Audio {
        request_id: RequestId,
        sequence: u32,
        samples: Vec<i16>,
    },
}

struct MockWriter {
    wire: mpsc::Sender<Wire>,
}

impl CommandWriter for MockWriter {
    fn write_client_hello(
        &mut self,
        _: &voxa_speech_protocol::ClientHello,
    ) -> Result<(), TransportError> {
        self.wire
            .send(Wire::Hello)
            .map_err(|_| TransportError::Disconnected)
    }

    fn write_command(&mut self, command: &Command) -> Result<(), TransportError> {
        self.wire
            .send(Wire::Command(command.clone()))
            .map_err(|_| TransportError::Disconnected)
    }

    fn write_audio(
        &mut self,
        request_id: RequestId,
        sequence: u32,
        samples: &[i16],
    ) -> Result<(), TransportError> {
        self.wire
            .send(Wire::Audio {
                request_id,
                sequence,
                samples: samples.to_vec(),
            })
            .map_err(|_| TransportError::Disconnected)
    }
}

enum ReadStep {
    Event(Event),
    End,
}

struct MockReader {
    hello: Option<Result<WorkerHello, TransportError>>,
    events: mpsc::Receiver<ReadStep>,
}

impl EventReader for MockReader {
    fn read_worker_hello(&mut self) -> Result<Option<WorkerHello>, TransportError> {
        match self.hello.take() {
            Some(Ok(hello)) => Ok(Some(hello)),
            Some(Err(error)) => Err(error),
            None => Ok(None),
        }
    }

    fn read_event(&mut self) -> Result<Option<Event>, TransportError> {
        match self.events.recv() {
            Ok(ReadStep::Event(event)) => Ok(Some(event)),
            Ok(ReadStep::End) | Err(_) => Ok(None),
        }
    }
}

struct Mock {
    client: SpeechClient,
    wire: mpsc::Receiver<Wire>,
    events: mpsc::Sender<ReadStep>,
}

fn mock() -> Mock {
    let (wire_tx, wire_rx) = mpsc::channel();
    let (events_tx, events_rx) = mpsc::channel();
    let client = SpeechClient::connect_with_ids(
        MockWriter { wire: wire_tx },
        MockReader {
            hello: Some(Ok(WorkerHello::current("test").unwrap())),
            events: events_rx,
        },
        "test",
        RequestIdSource::new(),
    )
    .unwrap();
    Mock {
        client,
        wire: wire_rx,
        events: events_tx,
    }
}

fn next_wire(wire: &mpsc::Receiver<Wire>) -> Wire {
    wire.recv_timeout(Duration::from_secs(2)).unwrap()
}

fn temp_wav(data: &[u8], rate: u32, channels: u16, bits: u16) -> PathBuf {
    let block_align = channels * (bits / 8);
    let mut format = Vec::new();
    format.extend_from_slice(&1u16.to_le_bytes());
    format.extend_from_slice(&channels.to_le_bytes());
    format.extend_from_slice(&rate.to_le_bytes());
    format.extend_from_slice(&(rate * u32::from(block_align)).to_le_bytes());
    format.extend_from_slice(&block_align.to_le_bytes());
    format.extend_from_slice(&bits.to_le_bytes());
    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    body.extend_from_slice(b"fmt ");
    body.extend_from_slice(&(format.len() as u32).to_le_bytes());
    body.extend_from_slice(&format);
    body.extend_from_slice(b"data");
    body.extend_from_slice(&(data.len() as u32).to_le_bytes());
    body.extend_from_slice(data);
    if data.len() % 2 == 1 {
        body.push(0);
    }
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(body.len() as u32).to_le_bytes());
    wav.extend_from_slice(&body);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "voxa-client-import-{}-{nanos}.wav",
        std::process::id()
    ));
    fs::write(&path, wav).unwrap();
    path
}

fn stereo_48k_fixture() -> PathBuf {
    let mut data = Vec::new();
    for _ in 0..4_800 {
        data.extend_from_slice(&16_384i16.to_le_bytes());
        data.extend_from_slice(&16_384i16.to_le_bytes());
    }
    temp_wav(&data, 48_000, 2, 16)
}

#[test]
fn normalizes_local_file_and_streams_canonical_pcm_to_the_worker() {
    let path = stereo_48k_fixture();
    let mut source = NormalizedAudioFile::open(&path).unwrap();
    let mock = self::mock();
    let wire = mock.wire;
    let events = mock.events;
    let worker = thread::spawn(move || {
        assert_eq!(next_wire(&wire), Wire::Hello);
        let (request_id, session_id, options) = match next_wire(&wire) {
            Wire::Command(Command::BeginAudio {
                request_id,
                model,
                session_id,
                format,
                options,
            }) => {
                assert_eq!(model, ModelSpec::ParakeetUnifiedEnglish);
                assert_eq!(format, AudioFormat::CANONICAL);
                assert_eq!(session_id, 1);
                (request_id, session_id, options)
            }
            other => panic!("expected BeginAudio, got {other:?}"),
        };
        assert_eq!(
            options,
            RecognitionOptions {
                live_preview: true,
                language: LanguageHint::new("es").unwrap(),
                vocabulary: Vec::new(),
            }
        );
        events
            .send(ReadStep::Event(Event::AudioAccepted {
                request_id,
                format: AudioFormat::CANONICAL,
            }))
            .unwrap();
        events
            .send(ReadStep::Event(Event::Partial {
                request_id,
                sequence: 1,
                text: "synthetic partial".into(),
            }))
            .unwrap();
        let mut samples = Vec::new();
        let mut expected_sequence = 1u32;
        loop {
            match next_wire(&wire) {
                Wire::Audio {
                    request_id: id,
                    sequence,
                    samples: chunk,
                } => {
                    assert_eq!(id, request_id);
                    assert_eq!(sequence, expected_sequence);
                    expected_sequence += 1;
                    assert!(!chunk.is_empty());
                    assert!(chunk.len() <= 65_536);
                    samples.extend_from_slice(&chunk);
                }
                Wire::Command(Command::EndAudio {
                    request_id: id,
                    last_sequence,
                }) => {
                    assert_eq!(id, request_id);
                    assert_eq!(last_sequence, expected_sequence - 1);
                    events
                        .send(ReadStep::Event(Event::Final {
                            request_id,
                            text: "Hola, mundo.".into(),
                            model: ModelSpec::ParakeetUnifiedEnglish,
                            language: LanguageHint::new("es").unwrap(),
                            duration_ms: 100,
                            finalization_ms: 7,
                        }))
                        .unwrap();
                    break;
                }
                other => panic!("unexpected wire frame: {other:?}"),
            }
        }
        (session_id, samples)
    });

    let mut backend = SpeechImportBackend::new(mock.client);
    let mut events_seen: Vec<ImportEvent> = Vec::new();
    let result = ImportWorkflow::new()
        .import(
            &mut source,
            &mut backend,
            ImportRequest {
                model: ModelSelection::ParakeetUnifiedEnglish,
                language: Some("es".into()),
                live_preview: true,
            },
            &|| false,
            &mut |event| events_seen.push(event),
        )
        .unwrap_or_else(|error| panic!("import failed: {error:?}"));
    let (session_id, samples) = worker.join().unwrap();
    assert_eq!(session_id, result.import.get());
    assert_eq!(result.text, "Hola, mundo.");
    assert_eq!(result.language.as_deref(), Some("es"));
    assert_eq!(result.finalization, Duration::from_millis(7));
    assert_eq!(result.audio_info.total_input_frames, 4_800);
    assert_eq!(result.audio_info.duration, Duration::from_millis(100));
    assert!(samples.len() >= 1_599 && samples.len() <= 1_601);
    assert!(samples.iter().all(|sample| *sample == 16_384));
    assert!(events_seen.iter().any(|event| matches!(
        event,
        ImportEvent::Progress { progress, .. } if progress.fraction() > 0.0
    )));
    assert!(events_seen.iter().any(|event| matches!(
        event,
        ImportEvent::Preview { sequence: 1, text, .. } if text == "synthetic partial"
    )));
    let _ = fs::remove_file(path);
}

#[test]
fn cancellation_mid_import_sends_worker_cancel_and_discards_late_final() {
    let mut data = Vec::new();
    for _ in 0..4_800 {
        data.extend_from_slice(&1_000i16.to_le_bytes());
        data.extend_from_slice(&1_000i16.to_le_bytes());
    }
    let path = temp_wav(&data, 48_000, 2, 16);
    let mut source = NormalizedAudioFile::open(&path).unwrap();
    let mock = self::mock();
    let wire = mock.wire;
    let events = mock.events;
    let worker = thread::spawn(move || {
        assert_eq!(next_wire(&wire), Wire::Hello);
        let request_id = match next_wire(&wire) {
            Wire::Command(Command::BeginAudio { request_id, .. }) => request_id,
            other => panic!("expected BeginAudio, got {other:?}"),
        };
        events
            .send(ReadStep::Event(Event::AudioAccepted {
                request_id,
                format: AudioFormat::CANONICAL,
            }))
            .unwrap();
        let cancelled_id = loop {
            match next_wire(&wire) {
                Wire::Audio { .. } => {}
                Wire::Command(Command::Cancel { request_id }) => break request_id,
                other => panic!("expected audio or cancel, got {other:?}"),
            }
        };
        assert_eq!(cancelled_id, request_id);
        events
            .send(ReadStep::Event(Event::Cancelled { request_id }))
            .unwrap();
        // A late final for the cancelled request must not revive the import.
        events
            .send(ReadStep::Event(Event::Final {
                request_id,
                text: "late transcript".into(),
                model: ModelSpec::WhisperBase,
                language: LanguageHint::auto(),
                duration_ms: 100,
                finalization_ms: 1,
            }))
            .unwrap();
        request_id
    });

    let mut backend = SpeechImportBackend::new(mock.client);
    let cancelled = Cell::new(false);
    let result = ImportWorkflow::new().import(
        &mut source,
        &mut backend,
        ImportRequest::default(),
        &|| cancelled.get(),
        &mut |event| {
            if matches!(event, ImportEvent::Progress { .. }) {
                cancelled.set(true);
            }
        },
    );
    assert_eq!(result, Err(ImportError::Cancelled));
    let cancelled_id = worker.join().unwrap();
    assert!(cancelled_id.get() > 0);
    let _ = fs::remove_file(path);
}

#[test]
fn cancellation_while_waiting_for_final_event_expires_the_request_cooperatively() {
    let path = temp_wav(
        &[1i16.to_le_bytes(), 2i16.to_le_bytes()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>(),
        16_000,
        1,
        16,
    );
    let mut source = NormalizedAudioFile::open(&path).unwrap();
    let mock = self::mock();
    let wire = mock.wire;
    let events = mock.events;
    let worker = thread::spawn(move || {
        assert_eq!(next_wire(&wire), Wire::Hello);
        let request_id = match next_wire(&wire) {
            Wire::Command(Command::BeginAudio { request_id, .. }) => request_id,
            other => panic!("expected BeginAudio, got {other:?}"),
        };
        events
            .send(ReadStep::Event(Event::AudioAccepted {
                request_id,
                format: AudioFormat::CANONICAL,
            }))
            .unwrap();
        loop {
            match next_wire(&wire) {
                Wire::Audio { .. } => {}
                Wire::Command(Command::EndAudio { .. }) => break,
                other => panic!("expected audio or end, got {other:?}"),
            }
        }
        // The worker never answers with a final; cancellation must abandon it.
        let cancelled_id = match next_wire(&wire) {
            Wire::Command(Command::Cancel { request_id }) => request_id,
            other => panic!("expected Cancel, got {other:?}"),
        };
        assert_eq!(cancelled_id, request_id);
        // Intentionally never send a terminal event; the client must not wait.
        request_id
    });

    let mut backend = SpeechImportBackend::new(mock.client);
    let deadline = Instant::now() + Duration::from_millis(60);
    let result = ImportWorkflow::new().import(
        &mut source,
        &mut backend,
        ImportRequest::default(),
        &|| Instant::now() >= deadline,
        &mut |_| {},
    );
    assert_eq!(result, Err(ImportError::Cancelled));
    let cancelled_id = worker.join().unwrap();
    assert!(cancelled_id.get() > 0);
    let _ = fs::remove_file(path);
}

#[test]
fn malformed_file_never_starts_a_worker_request() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "voxa-client-import-invalid-{}-{nanos}.wav",
        std::process::id()
    ));
    fs::write(&path, b"invalid audio").unwrap();
    assert_eq!(
        NormalizedAudioFile::open(&path).err(),
        Some(ImportError::MalformedInput)
    );
    let _ = fs::remove_file(path);

    // A backend-level malformed source after BeginAudio still cancels the
    // attempt instead of sending EndAudio or a transcript.
    let mock = self::mock();
    let wire = mock.wire;
    let events = mock.events;
    let worker = thread::spawn(move || {
        assert_eq!(next_wire(&wire), Wire::Hello);
        let request_id = match next_wire(&wire) {
            Wire::Command(Command::BeginAudio { request_id, .. }) => request_id,
            other => panic!("expected BeginAudio, got {other:?}"),
        };
        events
            .send(ReadStep::Event(Event::AudioAccepted {
                request_id,
                format: AudioFormat::CANONICAL,
            }))
            .unwrap();
        loop {
            match next_wire(&wire) {
                Wire::Audio { .. } => {}
                Wire::Command(Command::Cancel { request_id: id }) => {
                    assert_eq!(id, request_id);
                    break;
                }
                other => panic!("expected audio or cancel, got {other:?}"),
            }
        }
        events
            .send(ReadStep::Event(Event::Cancelled { request_id }))
            .unwrap();
    });

    struct BrokenSource {
        chunks: usize,
    }
    impl voxa_core::ImportAudioSource for BrokenSource {
        fn info(&self) -> voxa_core::ImportAudioInfo {
            voxa_core::ImportAudioInfo {
                total_input_frames: 10,
                total_input_bytes: 20,
                duration: Duration::from_micros(625),
            }
        }
        fn next_chunk(
            &mut self,
            _: &dyn Fn() -> bool,
        ) -> Result<Option<voxa_core::ImportAudioChunk>, ImportError> {
            self.chunks += 1;
            if self.chunks == 1 {
                let mut data = [0i16; 640];
                data[0] = 1;
                Ok(Some(voxa_core::ImportAudioChunk {
                    frames: vec![voxa_core::Frame { data, len: 1 }],
                    input_bytes_read: 2,
                    input_frames_processed: 1,
                    output_samples: 1,
                    processed_duration: Duration::from_micros(62),
                    clipped_samples: 0,
                    audio_complete: false,
                }))
            } else {
                Err(ImportError::MalformedInput)
            }
        }
    }

    let mut backend = SpeechImportBackend::new(mock.client);
    let result = ImportWorkflow::new().import(
        &mut BrokenSource { chunks: 0 },
        &mut backend,
        ImportRequest::default(),
        &|| false,
        &mut |_| {},
    );
    assert_eq!(result, Err(ImportError::MalformedInput));
    worker.join().unwrap();
}

#[test]
fn worker_terminal_errors_map_to_safe_import_errors() {
    let path = temp_wav(
        &[1i16.to_le_bytes(), 2i16.to_le_bytes()].concat(),
        16_000,
        1,
        16,
    );
    let mut source = NormalizedAudioFile::open(&path).unwrap();
    let mock = self::mock();
    let wire = mock.wire;
    let events = mock.events;
    let worker = thread::spawn(move || {
        assert_eq!(next_wire(&wire), Wire::Hello);
        let request_id = match next_wire(&wire) {
            Wire::Command(Command::BeginAudio { request_id, .. }) => request_id,
            other => panic!("expected BeginAudio, got {other:?}"),
        };
        events
            .send(ReadStep::Event(Event::AudioAccepted {
                request_id,
                format: AudioFormat::CANONICAL,
            }))
            .unwrap();
        loop {
            match next_wire(&wire) {
                Wire::Audio { .. } => {}
                Wire::Command(Command::EndAudio { .. }) => break,
                other => panic!("unexpected wire frame: {other:?}"),
            }
        }
        events
            .send(ReadStep::Event(Event::Error {
                request_id,
                error: TerminalError::TranscriptionFailed,
            }))
            .unwrap();
    });
    let mut backend = SpeechImportBackend::new(mock.client);
    let result = ImportWorkflow::new().import(
        &mut source,
        &mut backend,
        ImportRequest::default(),
        &|| false,
        &mut |_| {},
    );
    assert_eq!(
        result,
        Err(ImportError::Backend(
            voxa_core::ImportBackendError::Rejected
        ))
    );
    worker.join().unwrap();

    // Disconnected transport is reported as a distinct failure.
    let path = temp_wav(
        &[1i16.to_le_bytes(), 2i16.to_le_bytes()].concat(),
        16_000,
        1,
        16,
    );
    let mut source = NormalizedAudioFile::open(&path).unwrap();
    let mock = self::mock();
    let wire = mock.wire;
    let events = mock.events;
    let worker = thread::spawn(move || {
        assert_eq!(next_wire(&wire), Wire::Hello);
        let request_id = match next_wire(&wire) {
            Wire::Command(Command::BeginAudio { request_id, .. }) => request_id,
            other => panic!("expected BeginAudio, got {other:?}"),
        };
        events
            .send(ReadStep::Event(Event::AudioAccepted {
                request_id,
                format: AudioFormat::CANONICAL,
            }))
            .unwrap();
        loop {
            match next_wire(&wire) {
                Wire::Audio { .. } => {}
                Wire::Command(Command::EndAudio { .. }) => break,
                other => panic!("unexpected wire frame: {other:?}"),
            }
        }
        events.send(ReadStep::End).unwrap();
    });
    let mut backend = SpeechImportBackend::new(mock.client);
    let result = ImportWorkflow::new().import(
        &mut source,
        &mut backend,
        ImportRequest::default(),
        &|| false,
        &mut |_| {},
    );
    assert_eq!(
        result,
        Err(ImportError::Backend(
            voxa_core::ImportBackendError::Disconnected
        ))
    );
    worker.join().unwrap();
}
