use std::fs;
use std::path::PathBuf;
use voxa_speech_protocol::{
    AudioFormat, AudioFormatProblem, ClientHello, Command, Event, Handshake, LanguageHint,
    ModelSpec, ProtocolError, RecognitionOptions, RequestId, RequestIdAllocator, SampleEncoding,
    TerminalError, WorkerHello, decode_client_hello, decode_command, decode_event,
    decode_worker_hello, encode_client_hello, encode_command, encode_event, encode_worker_hello,
};

fn fixture(name: &str) -> Vec<u8> {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.push("tests/fixtures");
    path.push(name);
    fs::read(path).expect("fixture exists")
}

fn parakeet() -> ModelSpec {
    ModelSpec::ParakeetUnifiedEnglish
}

fn unknown_error(payload: &[u8]) -> ProtocolError {
    match decode_event(payload) {
        Err(error) => error,
        Ok(event) => panic!("expected rejection, decoded {event:?}"),
    }
}

#[test]
fn handshake_round_trip_fixture_and_both_directions() {
    let client_bytes = fixture("client_hello.json");
    let worker_bytes = fixture("worker_hello.json");

    let client = decode_client_hello(&client_bytes).expect("client hello");
    let worker = decode_worker_hello(&worker_bytes).expect("worker hello");
    assert_eq!(
        client,
        ClientHello {
            protocol_version: 1,
            max_supported: 1,
            client_version: "0.1.0".into(),
        }
    );
    assert_eq!(
        worker,
        WorkerHello {
            protocol_version: 1,
            min_supported: 1,
            max_supported: 1,
            worker_version: "0.1.0".into(),
        }
    );
    assert_eq!(encode_client_hello(&client).unwrap(), client_bytes);
    assert_eq!(encode_worker_hello(&worker).unwrap(), worker_bytes);

    let mut worker_side = Handshake::new();
    let reply = worker_side.accept_client_hello(client.clone()).unwrap();
    assert_eq!(reply.protocol_version, 1);
    assert_eq!(worker_side.verify(), Ok(1));

    let mut client_side = Handshake::new();
    assert_eq!(client_side.verify(), Err(ProtocolError::InvalidHandshake));
    client_side.offer_client_hello(client).unwrap();
    assert_eq!(client_side.accept_worker_hello(reply), Ok(1));
    assert_eq!(client_side.verify(), Ok(1));
}

#[test]
fn incompatible_versions_are_rejected_with_readable_diagnostic() {
    let old = ClientHello {
        protocol_version: 0,
        max_supported: 1,
        client_version: "0.1.0".into(),
    };
    let mut handshake = Handshake::new();
    let error = handshake.accept_client_hello(old).unwrap_err();
    assert_eq!(error, ProtocolError::InvalidHandshake);
    assert!(matches!(handshake, Handshake::Failed(_)));

    let future = ClientHello {
        protocol_version: 2,
        max_supported: 2,
        client_version: "0.2.0".into(),
    };
    let mut worker = Handshake::new();
    let error = worker.accept_client_hello(future).unwrap_err();
    assert_eq!(
        error,
        ProtocolError::UnsupportedVersion {
            offered: 2,
            accepted_min: 1,
            accepted_max: 1,
        }
    );
    assert!(error.to_string().contains("offered 2"));
    assert!(error.to_string().contains("1..=1"));
    assert_eq!(
        worker.accept_client_hello(ClientHello::new("0.1.0").unwrap()),
        Err(error)
    );
}

#[test]
fn client_rejects_worker_with_mismatched_range_and_stays_failed() {
    let mut client = Handshake::new();
    client
        .offer_client_hello(ClientHello::new("0.1.0").unwrap())
        .unwrap();
    let future_worker = WorkerHello {
        protocol_version: 2,
        min_supported: 2,
        max_supported: 3,
        worker_version: "0.2.0".into(),
    };
    let error = client.accept_worker_hello(future_worker).unwrap_err();
    assert_eq!(
        error,
        ProtocolError::UnsupportedVersion {
            offered: 2,
            accepted_min: 1,
            accepted_max: 1,
        }
    );
    assert!(error.to_string().contains("1..=1"));
    assert!(client.verify().is_err());

    let wrong_range = WorkerHello {
        protocol_version: 1,
        min_supported: 1,
        max_supported: 2,
        worker_version: "0.2.0".into(),
    };
    let mut client = Handshake::new();
    client
        .offer_client_hello(ClientHello::new("0.1.0").unwrap())
        .unwrap();
    assert_eq!(client.accept_worker_hello(wrong_range), Ok(1));

    let none = WorkerHello {
        protocol_version: 2,
        min_supported: 2,
        max_supported: 2,
        worker_version: "0.2.0".into(),
    };
    let mut client = Handshake::new();
    client
        .offer_client_hello(ClientHello::new("0.1.0").unwrap())
        .unwrap();
    let error = client.accept_worker_hello(none).unwrap_err();
    assert!(matches!(error, ProtocolError::UnsupportedVersion { .. }));
}

#[test]
fn command_fixtures_round_trip_as_exact_canonical_json() {
    let cases: Vec<(&str, Command)> = vec![
        (
            "command_load_model.json",
            Command::LoadModel {
                request_id: RequestId::new(1).unwrap(),
                model: parakeet(),
                unload_after_minutes: None,
            },
        ),
        (
            "command_load_custom_model.json",
            Command::LoadModel {
                request_id: RequestId::new(2).unwrap(),
                model: ModelSpec::CustomGguf {
                    path: voxa_speech_protocol::ModelPath::new("/synthetic/custom.gguf").unwrap(),
                },
                unload_after_minutes: Some(5),
            },
        ),
        (
            "command_unload_model.json",
            Command::UnloadModel {
                request_id: RequestId::new(3).unwrap(),
            },
        ),
        (
            "command_begin_audio.json",
            Command::BeginAudio {
                request_id: RequestId::new(4).unwrap(),
                model: parakeet(),
                session_id: 7,
                format: AudioFormat::CANONICAL,
                options: RecognitionOptions {
                    live_preview: true,
                    language: LanguageHint::new("en").unwrap(),
                    vocabulary: vec!["Voxa".into()],
                },
            },
        ),
        (
            "command_end_audio.json",
            Command::EndAudio {
                request_id: RequestId::new(4).unwrap(),
                last_sequence: 2,
            },
        ),
        (
            "command_cancel.json",
            Command::Cancel {
                request_id: RequestId::new(4).unwrap(),
            },
        ),
        (
            "command_ping.json",
            Command::Ping {
                request_id: RequestId::new(5).unwrap(),
            },
        ),
    ];
    for (name, command) in cases {
        let bytes = fixture(name);
        let decoded = decode_command(&bytes).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(decoded, command, "{name}");
        assert_eq!(encode_command(&command).unwrap(), bytes, "{name}");
    }
}

#[test]
fn event_fixtures_round_trip_as_exact_canonical_json() {
    let cases: Vec<(&str, Event)> = vec![
        (
            "event_pong.json",
            Event::Pong {
                request_id: RequestId::new(5).unwrap(),
            },
        ),
        (
            "event_model_loading.json",
            Event::ModelLoading {
                request_id: RequestId::new(1).unwrap(),
                model: parakeet(),
            },
        ),
        (
            "event_model_ready.json",
            Event::ModelReady {
                request_id: RequestId::new(1).unwrap(),
                model: parakeet(),
                audio: AudioFormat::CANONICAL,
            },
        ),
        (
            "event_model_unloaded.json",
            Event::ModelUnloaded {
                request_id: RequestId::new(3).unwrap(),
            },
        ),
        (
            "event_audio_accepted.json",
            Event::AudioAccepted {
                request_id: RequestId::new(4).unwrap(),
                format: AudioFormat::CANONICAL,
            },
        ),
        (
            "event_audio_ack.json",
            Event::AudioAck {
                request_id: RequestId::new(4).unwrap(),
                sequence: 1,
                samples: 640,
            },
        ),
        (
            "event_partial.json",
            Event::Partial {
                request_id: RequestId::new(4).unwrap(),
                sequence: 1,
                text: "synthetic preview".into(),
            },
        ),
        (
            "event_final.json",
            Event::Final {
                request_id: RequestId::new(4).unwrap(),
                text: "synthetic transcript".into(),
                model: parakeet(),
                language: LanguageHint::new("en").unwrap(),
                duration_ms: 1500,
                finalization_ms: 42,
            },
        ),
        (
            "event_cancelled.json",
            Event::Cancelled {
                request_id: RequestId::new(4).unwrap(),
            },
        ),
        (
            "event_error_audio_overflow.json",
            Event::Error {
                request_id: RequestId::new(4).unwrap(),
                error: TerminalError::AudioOverflow { capacity: 65_536 },
            },
        ),
        (
            "event_error_unsupported_format.json",
            Event::Error {
                request_id: RequestId::new(4).unwrap(),
                error: TerminalError::UnsupportedAudioFormat {
                    problem: AudioFormatProblem::SampleRate,
                },
            },
        ),
        (
            "event_error_model_unavailable.json",
            Event::Error {
                request_id: RequestId::new(1).unwrap(),
                error: TerminalError::ModelUnavailable,
            },
        ),
        (
            "event_worker_shutdown.json",
            Event::WorkerShutdown {
                reason: voxa_speech_protocol::ShutdownReason::Requested,
            },
        ),
    ];
    for (name, event) in cases {
        let bytes = fixture(name);
        let decoded = decode_event(&bytes).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(decoded, event, "{name}");
        let terminal = matches!(
            event.kind(),
            "model_ready" | "model_unloaded" | "pong" | "final" | "cancelled" | "error"
        );
        assert_eq!(event.is_terminal(), terminal, "{name}");
        assert_eq!(encode_event(&event).unwrap(), bytes, "{name}");
    }
}

#[test]
fn audio_format_and_model_commands_are_strictly_validated() {
    assert_eq!(AudioFormat::CANONICAL.validate(), Ok(()));
    assert_eq!(AudioFormat::pcm_byte_len(640), Some(1280));
    for (format, expected) in [
        (
            AudioFormat {
                sample_rate_hz: 48_000,
                ..AudioFormat::CANONICAL
            },
            AudioFormatProblem::SampleRate,
        ),
        (
            AudioFormat {
                channels: 2,
                ..AudioFormat::CANONICAL
            },
            AudioFormatProblem::Channels,
        ),
        (
            AudioFormat {
                bits_per_sample: 8,
                ..AudioFormat::CANONICAL
            },
            AudioFormatProblem::BitsPerSample,
        ),
    ] {
        assert_eq!(
            format.validate(),
            Err(ProtocolError::UnsupportedAudioFormat(expected))
        );
    }
    assert_eq!(
        SampleEncoding::PcmI16LittleEndian,
        serde_json::from_slice(br#""pcm_s16le""#).unwrap()
    );
    let encode = |command: Command| encode_command(&command).unwrap_err();
    assert_eq!(
        encode(Command::LoadModel {
            request_id: RequestId::new(1).unwrap(),
            model: parakeet(),
            unload_after_minutes: Some(3),
        }),
        ProtocolError::InvalidIdleTimeout
    );
    assert_eq!(
        encode(Command::BeginAudio {
            request_id: RequestId::new(1).unwrap(),
            model: ModelSpec::WhisperBase,
            session_id: 1,
            format: AudioFormat::CANONICAL,
            options: RecognitionOptions {
                live_preview: true,
                ..RecognitionOptions::default()
            },
        }),
        ProtocolError::PreviewUnsupported
    );
    assert_eq!(
        encode(Command::BeginAudio {
            request_id: RequestId::new(1).unwrap(),
            model: parakeet(),
            session_id: 0,
            format: AudioFormat::CANONICAL,
            options: RecognitionOptions::default(),
        }),
        ProtocolError::InvalidSessionId
    );
}

#[test]
fn request_ids_are_nonzero_monotonic_and_never_reused() {
    assert_eq!(RequestId::new(0), Err(ProtocolError::InvalidRequestId));
    assert_eq!(RequestId::new(1).unwrap(), RequestId::FIRST);
    assert_eq!(
        RequestId::new(u64::MAX).unwrap().next(),
        Err(ProtocolError::RequestIdsExhausted)
    );
    assert_eq!(
        RequestId::new(RequestId::IDLE_UNLOAD.get()),
        Ok(RequestId::IDLE_UNLOAD)
    );
    let mut ids = RequestIdAllocator::default();
    let first = ids.allocate().unwrap();
    let second = ids.allocate().unwrap();
    assert_eq!((first.get(), second.get()), (1, 2));
    assert!(second > first);
    assert_eq!(RequestId::IDLE_UNLOAD.get(), u64::MAX);

    let command = Command::Cancel { request_id: first };
    assert_eq!(
        decode_command(&encode_command(&command).unwrap()),
        Ok(command)
    );
    let raw_zero = br#"{"type":"cancel","request_id":0}"#;
    assert_eq!(
        decode_command(raw_zero),
        Err(ProtocolError::InvalidRequestId)
    );
    let raw_event_zero = br#"{"type":"partial","request_id":0,"sequence":1,"text":"x"}"#;
    assert_eq!(
        decode_event(raw_event_zero),
        Err(ProtocolError::InvalidRequestId)
    );
}

#[test]
fn terminal_event_classification_is_explicit_and_redacted() {
    let id = RequestId::new(9).unwrap();
    let final_event = Event::Final {
        request_id: id,
        text: "private transcript\nsecret".into(),
        model: parakeet(),
        language: LanguageHint::auto(),
        duration_ms: 10,
        finalization_ms: 2,
    };
    assert!(final_event.is_terminal());

    assert_eq!(final_event.kind(), "final");
    assert_eq!(final_event.request_id(), Some(id));
    let debug = format!("{final_event:?}");
    assert!(!debug.contains("private transcript"));
    assert!(!debug.contains("secret"));

    let partial_debug = format!(
        "{:?}",
        Event::Partial {
            request_id: id,
            sequence: 2,
            text: "private preview".into(),
        }
    );
    assert!(!partial_debug.contains("private preview"));

    let cancelled = Event::Cancelled { request_id: id };
    assert!(cancelled.is_terminal());

    for error in [
        TerminalError::ModelUnavailable,
        TerminalError::NotReady,
        TerminalError::InvalidAudioChunk,
        TerminalError::SequenceOutOfOrder {
            expected: 2,
            received: 3,
        },
        TerminalError::AudioOverflow { capacity: 1024 },
        TerminalError::TranscriptionFailed,
        TerminalError::Internal,
        TerminalError::UnsupportedModel { model: parakeet() },
        TerminalError::UnsupportedAudioFormat {
            problem: AudioFormatProblem::Channels,
        },
        TerminalError::RequestAlreadyFinished,
        TerminalError::RequestOutOfOrder,
        TerminalError::PreviewUnsupported,
        TerminalError::InvalidPreviewSequence,
        TerminalError::RequestCancelled,
        TerminalError::InvalidRequest,
        TerminalError::UnknownRequest,
    ] {
        assert!(!error.code().is_empty());
        let message = error.message();
        let event = Event::Error {
            request_id: id,
            error: error.clone(),
        };
        assert!(event.is_terminal());

        assert!(!message.is_empty());
        let bytes = encode_event(&event).unwrap();
        assert_eq!(decode_event(&bytes), Ok(event));
    }
}

#[test]
fn cancellation_and_error_are_terminal_without_free_form_peer_text() {
    let id = RequestId::new(11).unwrap();
    let cancelled = Event::Cancelled { request_id: id };
    let cancelled_bytes = encode_event(&cancelled).unwrap();
    assert_eq!(decode_event(&cancelled_bytes), Ok(cancelled));
    assert_eq!(
        encode_command(&Command::Cancel { request_id: id }).unwrap(),
        br#"{"type":"cancel","request_id":11}"#
    );

    let error_bytes =
        br#"{"type":"error","request_id":11,"error":{"code":"audio_overflow","capacity":8}}"#;
    let error = decode_event(error_bytes).unwrap();
    assert_eq!(
        error,
        Event::Error {
            request_id: id,
            error: TerminalError::AudioOverflow { capacity: 8 },
        }
    );
    let unsupported = decode_event(
        br#"{"type":"error","request_id":11,"error":{"code":"unsupported_model","model":{"kind":"whisper_base"}}}"#,
    )
    .unwrap();
    assert_eq!(
        unsupported,
        Event::Error {
            request_id: id,
            error: TerminalError::UnsupportedModel {
                model: ModelSpec::WhisperBase,
            },
        }
    );
    let unknown =
        unknown_error(br#"{"type":"error","request_id":11,"error":{"code":"future_code"}}"#);
    assert!(matches!(unknown, ProtocolError::MalformedMessage));
    assert!(!unknown.to_string().contains("future_code"));

    let extra = unknown_error(br#"{"type":"cancelled","request_id":11,"reason":"private text"}"#);
    assert!(matches!(extra, ProtocolError::MalformedMessage));
    assert!(!extra.to_string().contains("private text"));
}

#[test]
fn unknown_tags_trailing_bytes_and_missing_fields_have_readable_errors() {
    for bytes in [
        r#"{"type":"future_event"}"#,
        r#"{"request_id":1}"#,
        r#"{"type":"partial","request_id":1,"sequence":1}"#,
        "[]",
    ] {
        assert_eq!(
            decode_event(bytes.as_bytes()),
            Err(ProtocolError::MalformedMessage)
        );
    }
    assert_eq!(
        decode_event(br#"{"type":"cancelled","request_id":1} trailing"#),
        Err(ProtocolError::TrailingBytes)
    );
}

#[test]
fn handshake_rejects_out_of_order_messages_and_records_failure() {
    let valid = ClientHello::new("0.1.0").unwrap();
    let mut worker = Handshake::new();
    assert_eq!(
        worker.accept_client_hello(valid.clone()).map(|_| ()),
        Ok(())
    );
    assert_eq!(worker.verify(), Ok(1));
    let duplicate = worker.accept_client_hello(valid.clone()).unwrap_err();
    assert_eq!(
        duplicate,
        ProtocolError::UnexpectedMessage {
            expected: "command",
            received: "client_hello",
        }
    );

    let mut client = Handshake::new();
    assert_eq!(
        client.accept_worker_hello(WorkerHello::current("0.1.0").unwrap()),
        Err(ProtocolError::UnexpectedMessage {
            expected: "client_hello",
            received: "worker_hello",
        })
    );
    client.offer_client_hello(valid.clone()).unwrap();
    assert!(matches!(
        client.offer_client_hello(valid),
        Err(ProtocolError::UnexpectedMessage {
            expected: "worker_hello",
            received: "client_hello",
        })
    ));
    assert_eq!(
        client.accept_worker_hello(WorkerHello::current("0.1.0").unwrap()),
        Ok(1)
    );
    assert_eq!(
        client.accept_worker_hello(WorkerHello::current("0.1.0").unwrap()),
        Err(ProtocolError::UnexpectedMessage {
            expected: "client_hello",
            received: "worker_hello",
        })
    );
}

#[test]
fn invalid_event_payloads_are_rejected_before_use() {
    let cases: &[&[u8]] = &[
        br#"{"type":"model_ready","request_id":1,"model":{"kind":"parakeet_unified_english"},"audio":{"sample_rate_hz":8000,"channels":1,"bits_per_sample":16,"encoding":"pcm_s16le"}}"#,
        br#"{"type":"audio_accepted","request_id":1,"format":{"sample_rate_hz":16000,"channels":2,"bits_per_sample":16,"encoding":"pcm_s16le"}}"#,
        br#"{"type":"audio_ack","request_id":1,"sequence":0,"samples":640}"#,
        br#"{"type":"audio_ack","request_id":1,"sequence":1,"samples":0}"#,
        br#"{"type":"audio_ack","request_id":1,"sequence":1,"samples":65537}"#,
        br#"{"type":"partial","request_id":1,"sequence":0,"text":"x"}"#,
        br#"{"type":"final","request_id":1,"text":"x","model":{"kind":"whisper_base"},"language":"toolong","duration_ms":0,"finalization_ms":0}"#,
        br#"{"type":"error","request_id":1,"error":{"code":"audio_overflow","capacity":0}}"#,
        br#"{"type":"error","request_id":1,"error":{"code":"sequence_out_of_order","expected":0,"received":1}}"#,
    ];
    for payload in cases {
        assert!(
            decode_event(payload).is_err(),
            "{}",
            String::from_utf8_lossy(payload)
        );
    }
    let long_text = "a".repeat(16_385);
    let payload =
        format!(r#"{{"type":"partial","request_id":1,"sequence":1,"text":"{long_text}"}}"#);
    assert_eq!(
        decode_event(payload.as_bytes()),
        Err(ProtocolError::TextTooLong)
    );
}

#[test]
fn body_is_absent_from_diagnostics_for_private_values() {
    let secret = "do-not-log-this-transcript";
    let path = voxa_speech_protocol::ModelPath::new("private/path/model.gguf").unwrap();
    let event = Event::Final {
        request_id: RequestId::new(1).unwrap(),
        text: secret.into(),
        model: ModelSpec::CustomGguf { path },
        language: LanguageHint::new("en").unwrap(),
        duration_ms: 1,
        finalization_ms: 1,
    };
    let bytes = encode_event(&event).unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains(secret));
    let debug = format!("{event:?}");
    assert!(!debug.contains(secret));
    assert!(!debug.contains("private/path/model.gguf"));
}
