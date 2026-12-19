//! Portable meeting recording, permission handling, long-meeting chunking,
//! interrupted-capture recovery, atomic persistence and re-transcription tests.

use std::{
    cell::Cell,
    collections::VecDeque,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use voxa_core::{
    InterruptionReason, MEETING_AUDIO_WRITE_SAMPLES, MEETING_SAMPLE_RATE_HZ, MeetingAudioMixer,
    MeetingAudioPacket, MeetingAudioSource, MeetingBackendError, MeetingBackendRequest,
    MeetingChunkConfig, MeetingError, MeetingEvent, MeetingExportFormat, MeetingId,
    MeetingPermissionKind, MeetingPermissionStatus, MeetingPermissions, MeetingRequest,
    MeetingRetentionPolicy, MeetingSource, MeetingStatus, MeetingStore,
    MeetingTranscriptionBackend, MeetingWorkflow, ModelSelection, SpeakerSpan,
    SystemAudioFallbackPolicy, SystemAudioUnavailableReason, check_meeting_permissions,
};
use voxa_platform::{Authorization, Unavailable, permissions::Desktop};

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempStoreDir {
    path: PathBuf,
}

impl TempStoreDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let counter = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "voxa-meeting-test-{label}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        Self { path }
    }

    fn store(&self) -> MeetingStore {
        MeetingStore::new(self.path.clone())
    }
}

impl Drop for TempStoreDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct FakePermissions {
    desktop: Desktop,
    mic: Result<Authorization, Unavailable>,
    system_audio: Result<Authorization, Unavailable>,
}

impl FakePermissions {
    fn all_granted(desktop: Desktop) -> Self {
        Self {
            desktop,
            mic: Ok(Authorization::Granted),
            system_audio: Ok(Authorization::Granted),
        }
    }
}

impl MeetingPermissions for FakePermissions {
    fn desktop(&self) -> Desktop {
        self.desktop
    }

    fn microphone_authorization(&self) -> Result<Authorization, Unavailable> {
        self.mic
    }

    fn system_audio_authorization(&self) -> Result<Authorization, Unavailable> {
        self.system_audio
    }
}

struct FakeAudioSource {
    packets: VecDeque<Result<MeetingAudioPacket, MeetingError>>,
    reads: usize,
}

impl FakeAudioSource {
    fn new(packets: Vec<MeetingAudioPacket>) -> Self {
        Self {
            packets: packets.into_iter().map(Ok).collect(),
            reads: 0,
        }
    }
}

impl MeetingAudioSource for FakeAudioSource {
    fn next_packet(
        &mut self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<MeetingAudioPacket>, MeetingError> {
        if cancelled() {
            return Err(MeetingError::Cancelled);
        }
        self.reads += 1;
        match self.packets.pop_front() {
            Some(packet) => packet.map(Some),
            None => Ok(None),
        }
    }
}

#[derive(Default)]
struct FakeBackend {
    requests: Vec<MeetingBackendRequest>,
    writes: Vec<(MeetingId, usize)>,
    responses: VecDeque<Result<String, MeetingBackendError>>,
    cancelled: Vec<MeetingId>,
}

impl FakeBackend {
    fn with_texts(texts: impl IntoIterator<Item = &'static str>) -> Self {
        Self {
            responses: texts.into_iter().map(|s| Ok(s.to_owned())).collect(),
            ..Self::default()
        }
    }

    fn with_results(results: Vec<Result<String, MeetingBackendError>>) -> Self {
        Self {
            responses: results.into(),
            ..Self::default()
        }
    }
}

impl MeetingTranscriptionBackend for FakeBackend {
    fn begin_chunk(&mut self, request: MeetingBackendRequest) -> Result<(), MeetingBackendError> {
        self.requests.push(request);
        Ok(())
    }

    fn send_audio(
        &mut self,
        meeting: MeetingId,
        samples: &[i16],
    ) -> Result<(), MeetingBackendError> {
        self.writes.push((meeting, samples.len()));
        Ok(())
    }

    fn finish_chunk(
        &mut self,
        _meeting: MeetingId,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String, MeetingBackendError> {
        if cancelled() {
            return Err(MeetingBackendError::Cancelled);
        }
        self.responses
            .pop_front()
            .unwrap_or_else(|| Ok("Continued discussion.".to_owned()))
    }

    fn cancel_meeting(&mut self, meeting: MeetingId) {
        self.cancelled.push(meeting);
    }
}

fn speech_samples(count: usize, amplitude: i16) -> Vec<i16> {
    (0..count)
        .map(|i| if i % 2 == 0 { amplitude } else { -amplitude })
        .collect()
}

fn small_chunk_config() -> MeetingChunkConfig {
    MeetingChunkConfig {
        max_chunk_samples: 8_000,
        quiet_search_start_samples: 6_000,
        quiet_window_samples: 400,
        min_turn_samples: 800,
        silence_threshold: 20,
        max_buffered_samples: 32_000,
    }
}

#[test]
fn supported_sources_and_explicit_permission_handling() {
    let granted = FakePermissions::all_granted(Desktop::MacOS);
    for source in [
        MeetingSource::MicrophoneOnly,
        MeetingSource::SystemAudioOnly,
        MeetingSource::MicrophoneAndSystemAudio,
    ] {
        let plan = check_meeting_permissions(
            source,
            SystemAudioFallbackPolicy::RequireSystemAudio,
            &granted,
        )
        .unwrap();
        assert_eq!(plan.requested, source);
        assert_eq!(plan.effective, source);
        assert!(plan.degraded.is_none());
    }

    // Microphone denied blocks MicrophoneOnly and MicrophoneAndSystemAudio.
    let mic_denied = FakePermissions {
        desktop: Desktop::MacOS,
        mic: Ok(Authorization::Denied),
        system_audio: Ok(Authorization::Granted),
    };
    let err = check_meeting_permissions(
        MeetingSource::MicrophoneAndSystemAudio,
        SystemAudioFallbackPolicy::FallbackToMicrophone,
        &mic_denied,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        MeetingError::PermissionRequired {
            kind: MeetingPermissionKind::Microphone,
            status: MeetingPermissionStatus::Denied,
            remediation,
        } if remediation.contains("Microphone")
    ));

    // Restricted microphone produces restricted status and admin remediation.
    let mic_restricted = FakePermissions {
        desktop: Desktop::Windows,
        mic: Ok(Authorization::Restricted),
        system_audio: Ok(Authorization::Granted),
    };
    let err = check_meeting_permissions(
        MeetingSource::MicrophoneOnly,
        SystemAudioFallbackPolicy::FallbackToMicrophone,
        &mic_restricted,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        MeetingError::PermissionRequired {
            kind: MeetingPermissionKind::Microphone,
            status: MeetingPermissionStatus::Restricted,
            remediation,
        } if remediation.contains("administrator")
    ));

    // System audio denied with RequireSystemAudio fails explicitly.
    let sys_denied = FakePermissions {
        desktop: Desktop::MacOS,
        mic: Ok(Authorization::Granted),
        system_audio: Ok(Authorization::Denied),
    };
    let err = check_meeting_permissions(
        MeetingSource::SystemAudioOnly,
        SystemAudioFallbackPolicy::RequireSystemAudio,
        &sys_denied,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        MeetingError::PermissionRequired {
            kind: MeetingPermissionKind::SystemAudio,
            status: MeetingPermissionStatus::Denied,
            remediation,
        } if remediation.contains("Screen & System Audio")
    ));

    // System audio unsupported on Linux Wayland with SystemAudioOnly fails with SystemAudioUnavailable.
    let sys_unsupported = FakePermissions {
        desktop: Desktop::Wayland,
        mic: Ok(Authorization::Granted),
        system_audio: Err(Unavailable::Unsupported),
    };
    let err = check_meeting_permissions(
        MeetingSource::SystemAudioOnly,
        SystemAudioFallbackPolicy::RequireSystemAudio,
        &sys_unsupported,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        MeetingError::SystemAudioUnavailable {
            reason: SystemAudioUnavailableReason::Unsupported,
            remediation,
        } if remediation.contains("unsupported")
    ));

    // Denied microphone never touches the audio source or backend in workflow.
    let temp = TempStoreDir::new("perm-denied");
    let store = temp.store();
    let mut workflow = MeetingWorkflow::new();
    let mut source = FakeAudioSource::new(vec![MeetingAudioPacket::Audio {
        samples: speech_samples(4_000, 1_500),
        dropped_frames: 0,
        speaker_spans: Vec::new(),
    }]);
    let mut backend = FakeBackend::with_texts(["Should never run"]);
    let mut events = Vec::new();
    let err = workflow
        .record_and_transcribe(
            &store,
            &mic_denied,
            &mut source,
            &mut backend,
            MeetingRequest::default(),
            &|| false,
            &mut |event| events.push(event),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        MeetingError::PermissionRequired {
            kind: MeetingPermissionKind::Microphone,
            ..
        }
    ));
    assert_eq!(source.reads, 0);
    assert!(backend.requests.is_empty());
    assert!(events.is_empty());
    assert!(store.list().unwrap().is_empty());
}

#[test]
fn unavailable_system_audio_falls_back_safely_at_start_and_mid_meeting() {
    let temp = TempStoreDir::new("sys-audio-fallback");
    let store = temp.store();
    let mut workflow = MeetingWorkflow::new();

    // Case 1: System audio denied at startup -> falls back to microphone only.
    let perms = FakePermissions {
        desktop: Desktop::MacOS,
        mic: Ok(Authorization::Granted),
        system_audio: Ok(Authorization::Denied),
    };
    let mut source = FakeAudioSource::new(vec![MeetingAudioPacket::Audio {
        samples: speech_samples(4_000, 1_000),
        dropped_frames: 0,
        speaker_spans: Vec::new(),
    }]);
    let mut backend = FakeBackend::with_texts(["We decided to ship the fallback path."]);
    let mut events = Vec::new();
    let saved = workflow
        .record_and_transcribe(
            &store,
            &perms,
            &mut source,
            &mut backend,
            MeetingRequest {
                title: "Fallback at start".into(),
                source: MeetingSource::MicrophoneAndSystemAudio,
                system_audio_fallback: SystemAudioFallbackPolicy::FallbackToMicrophone,
                chunk_config: small_chunk_config(),
                created_at_unix_ms: 1_700_000_000_000,
                ..MeetingRequest::default()
            },
            &|| false,
            &mut |event| events.push(event),
        )
        .unwrap();

    assert_eq!(
        saved.metadata.requested_source,
        MeetingSource::MicrophoneAndSystemAudio
    );
    assert_eq!(
        saved.metadata.effective_source,
        MeetingSource::MicrophoneOnly
    );
    assert_eq!(
        saved.metadata.degraded_system_audio,
        Some(SystemAudioUnavailableReason::PermissionDenied)
    );
    assert_eq!(saved.metadata.status, MeetingStatus::Completed);
    assert!(events.iter().any(|event| matches!(
        event,
        MeetingEvent::SystemAudioDegraded {
            reason: SystemAudioUnavailableReason::PermissionDenied,
            ..
        }
    )));

    // Case 2: System audio starts healthy, then drops mid-meeting -> degrades to mic only and finishes.
    let granted = FakePermissions::all_granted(Desktop::MacOS);
    let mut source = FakeAudioSource::new(vec![
        MeetingAudioPacket::Audio {
            samples: speech_samples(4_000, 1_200),
            dropped_frames: 0,
            speaker_spans: Vec::new(),
        },
        MeetingAudioPacket::SystemAudioLost(SystemAudioUnavailableReason::StreamStopped),
        MeetingAudioPacket::Audio {
            samples: speech_samples(4_000, 1_200),
            dropped_frames: 0,
            speaker_spans: Vec::new(),
        },
    ]);
    let mut backend =
        FakeBackend::with_texts(["First half with system audio. Second half mic only."]);
    let mut events = Vec::new();
    let saved_mid = workflow
        .record_and_transcribe(
            &store,
            &granted,
            &mut source,
            &mut backend,
            MeetingRequest {
                title: "Mid-meeting drop".into(),
                source: MeetingSource::MicrophoneAndSystemAudio,
                system_audio_fallback: SystemAudioFallbackPolicy::FallbackToMicrophone,
                chunk_config: small_chunk_config(),
                created_at_unix_ms: 1_700_000_005_000,
                ..MeetingRequest::default()
            },
            &|| false,
            &mut |event| events.push(event),
        )
        .unwrap();

    assert_eq!(saved_mid.metadata.status, MeetingStatus::Completed);
    assert_eq!(
        saved_mid.metadata.effective_source,
        MeetingSource::MicrophoneOnly
    );
    assert_eq!(
        saved_mid.metadata.degraded_system_audio,
        Some(SystemAudioUnavailableReason::StreamStopped)
    );
    assert_eq!(saved_mid.metadata.audio_samples, 8_000);
    assert!(events.iter().any(|event| matches!(
        event,
        MeetingEvent::SystemAudioDegraded {
            reason: SystemAudioUnavailableReason::StreamStopped,
            ..
        }
    )));

    // Case 3: System audio drops mid-meeting with RequireSystemAudio -> interrupts & saves partial.
    let mut source = FakeAudioSource::new(vec![
        MeetingAudioPacket::Audio {
            samples: speech_samples(4_000, 1_200),
            dropped_frames: 0,
            speaker_spans: Vec::new(),
        },
        MeetingAudioPacket::SystemAudioLost(SystemAudioUnavailableReason::FormatUnavailable),
        MeetingAudioPacket::Audio {
            samples: speech_samples(4_000, 1_200),
            dropped_frames: 0,
            speaker_spans: Vec::new(),
        },
    ]);
    let mut backend = FakeBackend::with_texts(["Partial before system audio stopped."]);
    let saved_req = workflow
        .record_and_transcribe(
            &store,
            &granted,
            &mut source,
            &mut backend,
            MeetingRequest {
                title: "Strict system audio".into(),
                source: MeetingSource::MicrophoneAndSystemAudio,
                system_audio_fallback: SystemAudioFallbackPolicy::RequireSystemAudio,
                chunk_config: small_chunk_config(),
                created_at_unix_ms: 1_700_000_010_000,
                ..MeetingRequest::default()
            },
            &|| false,
            &mut |_| {},
        )
        .unwrap();

    assert_eq!(saved_req.metadata.status, MeetingStatus::Interrupted);
    assert_eq!(
        saved_req.metadata.interruption,
        Some(InterruptionReason::SystemAudioDisconnected)
    );
    assert_eq!(saved_req.turns.len(), 1);
    assert_eq!(
        saved_req.turns[0].text,
        "Partial before system audio stopped."
    );
}

#[test]
fn long_meeting_processes_multiple_chunks_with_bounded_buffer_and_writes() {
    let temp = TempStoreDir::new("long-meeting");
    let store = temp.store();
    let mut workflow = MeetingWorkflow::new();
    let permissions = FakePermissions::all_granted(Desktop::MacOS);

    // Simulate a 100-second meeting (1,600,000 samples at 16 kHz) delivered in
    // 2-second packets (32,000 samples each), using the real default 20-second
    // chunk cap (320,000 samples).
    let packet_samples = 32_000;
    let total_packets = 50;
    let packets: Vec<_> = (0..total_packets)
        .map(|index| {
            // Insert a quiet dip near the 17-second mark of every 20-second cycle
            // so quiet-point splitting exercises the search window.
            let amplitude = if index % 10 == 8 { 5 } else { 2_000 };
            MeetingAudioPacket::Audio {
                samples: speech_samples(packet_samples, amplitude),
                dropped_frames: u64::from(index == 12),
                speaker_spans: Vec::new(),
            }
        })
        .collect();
    let mut source = FakeAudioSource::new(packets);
    let mut backend = FakeBackend::with_texts([
        "We opened the quarterly review.",
        "We decided to prioritize stability over new features.",
        "I will follow up with the platform team by Friday.",
        "Performance metrics look healthy across all targets.",
        "We approved the final rollout schedule.",
        "Please share the updated checklist with everyone.",
    ]);
    let mut events = Vec::new();
    let saved = workflow
        .record_and_transcribe(
            &store,
            &permissions,
            &mut source,
            &mut backend,
            MeetingRequest {
                title: "Quarterly Architecture Review".into(),
                source: MeetingSource::MicrophoneAndSystemAudio,
                model: ModelSelection::ParakeetUnifiedEnglish,
                language: Some("en".into()),
                retention_policy: MeetingRetentionPolicy::DiscardAfterTranscription,
                chunk_config: MeetingChunkConfig::default(),
                created_at_unix_ms: 1_700_000_100_000,
                ..MeetingRequest::default()
            },
            &|| false,
            &mut |event| events.push(event),
        )
        .unwrap();

    let expected_samples = (packet_samples * total_packets) as u64;
    assert_eq!(saved.metadata.status, MeetingStatus::Completed);
    assert_eq!(saved.metadata.audio_samples, expected_samples);
    assert_eq!(saved.metadata.duration, Duration::from_secs(100));
    assert_eq!(saved.metadata.dropped_frames, 1);
    assert!(!saved.metadata.retained_audio_available);
    assert_eq!(saved.metadata.retained_audio_bytes, 0);

    // Multiple chunks were transcribed and rolling memory stayed strictly bounded
    // well below the full 100-second audio length.
    assert!(saved.metadata.chunks_processed >= 5);
    assert_eq!(saved.turns.len() as u64, saved.metadata.chunks_processed);
    assert!(
        saved.metadata.peak_buffer_samples
            <= MeetingChunkConfig::default().max_chunk_samples + packet_samples
    );
    assert!(saved.metadata.peak_buffer_samples < expected_samples as usize / 2);

    // Every backend write respected MEETING_AUDIO_WRITE_SAMPLES.
    assert!(!backend.writes.is_empty());
    assert!(
        backend
            .writes
            .iter()
            .all(|(_, count)| *count > 0 && *count <= MEETING_AUDIO_WRITE_SAMPLES)
    );

    // Timestamps increase monotonically and summary classifies sections.
    for pair in saved.turns.windows(2) {
        assert!(pair[1].start_ms > pair[0].start_ms);
    }
    assert!(saved.summary.contains("Decisions"));
    assert!(saved.summary.contains("Follow-ups"));
}

#[test]
fn interrupted_capture_saves_partial_transcript_and_retained_audio_for_recovery() {
    let temp = TempStoreDir::new("interrupted");
    let store = temp.store();
    let mut workflow = MeetingWorkflow::new();
    let permissions = FakePermissions::all_granted(Desktop::MacOS);
    let config = small_chunk_config();

    // Case 1: Microphone disconnects mid-meeting after two chunks.
    let mut source = FakeAudioSource::new(vec![
        MeetingAudioPacket::Audio {
            samples: speech_samples(9_000, 2_000),
            dropped_frames: 0,
            speaker_spans: vec![SpeakerSpan {
                speaker_id: 0,
                start_ms: 0,
                end_ms: Some(500),
            }],
        },
        MeetingAudioPacket::Audio {
            samples: speech_samples(4_000, 2_000),
            dropped_frames: 2,
            speaker_spans: Vec::new(),
        },
        MeetingAudioPacket::Interrupted(InterruptionReason::MicrophoneDisconnected),
        // Trailing packet after interruption must never be read.
        MeetingAudioPacket::Audio {
            samples: speech_samples(4_000, 2_000),
            dropped_frames: 0,
            speaker_spans: Vec::new(),
        },
    ]);
    let mut backend = FakeBackend::with_texts([
        "We decided to keep partial transcripts on disconnect.",
        "I will check the USB microphone cable.",
    ]);
    let mut events = Vec::new();
    let saved = workflow
        .record_and_transcribe(
            &store,
            &permissions,
            &mut source,
            &mut backend,
            MeetingRequest {
                title: "Interrupted Standup".into(),
                source: MeetingSource::MicrophoneOnly,
                model: ModelSelection::WhisperBase,
                retention_policy: MeetingRetentionPolicy::RetainAudio {
                    max_bytes: 1_024 * 1_024,
                },
                chunk_config: config,
                created_at_unix_ms: 1_700_000_200_000,
                ..MeetingRequest::default()
            },
            &|| false,
            &mut |event| events.push(event),
        )
        .unwrap();

    assert_eq!(saved.metadata.status, MeetingStatus::Interrupted);
    assert_eq!(
        saved.metadata.interruption,
        Some(InterruptionReason::MicrophoneDisconnected)
    );
    assert_eq!(saved.metadata.audio_samples, 13_000);
    assert_eq!(saved.metadata.dropped_frames, 2);
    assert_eq!(saved.turns.len(), 2);
    assert!(saved.metadata.retained_audio_available);
    assert_eq!(saved.metadata.retained_audio_bytes, 13_000 * 2);
    assert!(events.iter().any(|event| matches!(
        event,
        MeetingEvent::Interrupted {
            reason: InterruptionReason::MicrophoneDisconnected,
            saved: true,
            ..
        }
    )));

    // Case 2: Backend fails on chunk 2 after chunk 1 succeeded; earlier turn and
    // retained audio are preserved, and reopening + re-transcribing recovers it!
    let mut source2 = FakeAudioSource::new(vec![
        MeetingAudioPacket::Audio {
            samples: speech_samples(9_000, 1_800),
            dropped_frames: 0,
            speaker_spans: Vec::new(),
        },
        MeetingAudioPacket::Audio {
            samples: speech_samples(9_000, 1_800),
            dropped_frames: 0,
            speaker_spans: Vec::new(),
        },
    ]);
    let mut failing_backend = FakeBackend::with_results(vec![
        Ok("First chunk succeeded.".into()),
        Err(MeetingBackendError::Disconnected),
    ]);
    let failed_saved = workflow
        .record_and_transcribe(
            &store,
            &permissions,
            &mut source2,
            &mut failing_backend,
            MeetingRequest {
                title: "Worker crash mid-meeting".into(),
                source: MeetingSource::MicrophoneOnly,
                model: ModelSelection::WhisperBase,
                retention_policy: MeetingRetentionPolicy::RetainAudio {
                    max_bytes: 1_024 * 1_024,
                },
                chunk_config: config,
                created_at_unix_ms: 1_700_000_250_000,
                ..MeetingRequest::default()
            },
            &|| false,
            &mut |_| {},
        )
        .unwrap();

    assert_eq!(failed_saved.metadata.status, MeetingStatus::Interrupted);
    assert_eq!(
        failed_saved.metadata.interruption,
        Some(InterruptionReason::BackendFailed)
    );
    assert_eq!(failed_saved.turns.len(), 1);
    assert_eq!(failed_saved.turns[0].text, "First chunk succeeded.");
    assert!(failed_saved.metadata.retained_audio_available);

    // Reopen and re-transcribe with a healthy backend and larger model.
    let mut healthy_backend = FakeBackend::with_texts([
        "First chunk recovered cleanly.",
        "Second chunk recovered after worker restart.",
        "Final tail recovered.",
    ]);
    let mut retranscribe_events = Vec::new();
    let recovered = workflow
        .retranscribe(
            &store,
            failed_saved.metadata.id,
            ModelSelection::WhisperSmall,
            Some("en".into()),
            1_700_000_300_000,
            config,
            &mut healthy_backend,
            &|| false,
            &mut |event| retranscribe_events.push(event),
        )
        .unwrap();

    assert_eq!(recovered.metadata.status, MeetingStatus::Completed);
    assert_eq!(recovered.metadata.interruption, None);
    assert_eq!(recovered.metadata.model, ModelSelection::WhisperSmall);
    assert_eq!(recovered.metadata.language.as_deref(), Some("en"));
    assert_eq!(recovered.metadata.updated_at_unix_ms, 1_700_000_300_000);
    assert!(recovered.turns.len() >= 2);
    assert!(retranscribe_events.iter().any(|event| matches!(
        event,
        MeetingEvent::Retranscribed {
            model: ModelSelection::WhisperSmall,
            ..
        }
    )));

    // Reload from disk to verify atomic update persisted.
    let reloaded = store.load(failed_saved.metadata.id).unwrap();
    assert_eq!(reloaded, recovered);
}

#[test]
fn reopen_saved_meetings_round_trip_listing_redaction_and_corrupt_handling() {
    let temp = TempStoreDir::new("reopen");
    let store = temp.store();
    let mut workflow = MeetingWorkflow::new();
    let permissions = FakePermissions::all_granted(Desktop::MacOS);
    let config = small_chunk_config();

    let secret_title = "CONFIDENTIAL_M_AND_A_TITLE";
    let secret_line = "We decided on \"Project Aurora\" \\ budget $4.50 — café 🚀\nNext line.";

    let mut source = FakeAudioSource::new(vec![MeetingAudioPacket::Audio {
        samples: speech_samples(4_000, 1_500),
        dropped_frames: 0,
        speaker_spans: vec![SpeakerSpan {
            speaker_id: 2,
            start_ms: 0,
            end_ms: Some(250),
        }],
    }]);
    let mut backend = FakeBackend::with_texts([secret_line]);
    let saved1 = workflow
        .record_and_transcribe(
            &store,
            &permissions,
            &mut source,
            &mut backend,
            MeetingRequest {
                title: secret_title.into(),
                source: MeetingSource::MicrophoneOnly,
                model: ModelSelection::ParakeetUnifiedEnglish,
                language: Some("en".into()),
                retention_policy: MeetingRetentionPolicy::DiscardAfterTranscription,
                chunk_config: config,
                created_at_unix_ms: 1_700_000_400_000,
                ..MeetingRequest::default()
            },
            &|| false,
            &mut |_| {},
        )
        .unwrap();

    // Verify Debug redaction on all types: no title, no transcript text, no paths.
    let debug_saved = format!("{saved1:?}");
    let debug_meta = format!("{:?}", saved1.metadata);
    let debug_turn = format!("{:?}", saved1.turns[0]);
    let debug_store = format!("{store:?}");
    for rendered in [&debug_saved, &debug_meta, &debug_turn, &debug_store] {
        assert!(!rendered.contains(secret_title), "leaked title: {rendered}");
        assert!(
            !rendered.contains("Project Aurora"),
            "leaked transcript: {rendered}"
        );
        assert!(
            !rendered.contains(&temp.path.to_string_lossy().to_string()),
            "leaked path: {rendered}"
        );
    }

    // Reopen from disk and check exact round-trip.
    let reopened = store.load(saved1.metadata.id).unwrap();
    assert_eq!(reopened, saved1);
    assert_eq!(reopened.metadata.title, secret_title);
    assert_eq!(reopened.turns[0].text, secret_line);
    assert_eq!(reopened.turns[0].speaker, Some(1));

    // Re-transcribing a meeting without retained audio fails cleanly.
    let mut backend_unused = FakeBackend::default();
    let err = workflow
        .retranscribe(
            &store,
            saved1.metadata.id,
            ModelSelection::WhisperSmall,
            None,
            1_700_000_500_000,
            config,
            &mut backend_unused,
            &|| false,
            &mut |_| {},
        )
        .unwrap_err();
    assert_eq!(
        err,
        MeetingError::RetainedAudioUnavailable(saved1.metadata.id)
    );

    // Create a second newer meeting using a fresh workflow initialized from_store.
    let mut workflow2 = MeetingWorkflow::from_store(&store).unwrap();
    let mut source2 = FakeAudioSource::new(vec![MeetingAudioPacket::Audio {
        samples: speech_samples(4_000, 1_500),
        dropped_frames: 0,
        speaker_spans: Vec::new(),
    }]);
    let mut backend2 = FakeBackend::with_texts(["Second meeting notes."]);
    let saved2 = workflow2
        .record_and_transcribe(
            &store,
            &permissions,
            &mut source2,
            &mut backend2,
            MeetingRequest {
                title: "Second Meeting".into(),
                source: MeetingSource::MicrophoneOnly,
                chunk_config: config,
                created_at_unix_ms: 1_700_000_600_000,
                ..MeetingRequest::default()
            },
            &|| false,
            &mut |_| {},
        )
        .unwrap();
    assert!(saved2.metadata.id > saved1.metadata.id);

    // Listing returns newest first.
    let listed = store.list().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, saved2.metadata.id);
    assert_eq!(listed[1].id, saved1.metadata.id);

    // Exports work in PlainText, Markdown and Json.
    assert!(
        saved1
            .export(MeetingExportFormat::PlainText)
            .contains("Speaker 1")
    );
    assert!(
        saved1
            .export(MeetingExportFormat::Markdown)
            .contains("## Summary")
    );
    assert!(
        saved1
            .export(MeetingExportFormat::Json)
            .contains("\"schema_version\":1")
    );

    // Deleting removes the meeting.
    store.delete(saved1.metadata.id).unwrap();
    assert_eq!(
        store.load(saved1.metadata.id).unwrap_err(),
        MeetingError::NotFound(saved1.metadata.id)
    );

    // Corrupt JSON file is rejected with CorruptData.
    let corrupt_id = MeetingId::new(999).unwrap();
    fs::write(temp.path.join("meeting-999.json"), "{ not valid json").unwrap();
    assert_eq!(
        store.load(corrupt_id).unwrap_err(),
        MeetingError::CorruptData
    );
}

#[test]
fn cancellation_aborts_backend_and_cleans_up_temporary_audio() {
    let temp = TempStoreDir::new("cancel");
    let store = temp.store();
    let mut workflow = MeetingWorkflow::new();
    let permissions = FakePermissions::all_granted(Desktop::MacOS);
    let cancel_flag = Cell::new(false);

    let mut source = FakeAudioSource::new(vec![
        MeetingAudioPacket::Audio {
            samples: speech_samples(9_000, 1_500),
            dropped_frames: 0,
            speaker_spans: Vec::new(),
        },
        MeetingAudioPacket::Audio {
            samples: speech_samples(9_000, 1_500),
            dropped_frames: 0,
            speaker_spans: Vec::new(),
        },
    ]);
    let mut backend = FakeBackend::with_texts(["First turn before cancel.", "Should not run."]);
    let err = workflow
        .record_and_transcribe(
            &store,
            &permissions,
            &mut source,
            &mut backend,
            MeetingRequest {
                title: "Cancelled Meeting".into(),
                source: MeetingSource::MicrophoneOnly,
                retention_policy: MeetingRetentionPolicy::RetainAudio {
                    max_bytes: 1_024 * 1_024,
                },
                chunk_config: small_chunk_config(),
                ..MeetingRequest::default()
            },
            &|| cancel_flag.get(),
            &mut |event| {
                if matches!(event, MeetingEvent::Turn { .. }) {
                    cancel_flag.set(true);
                }
            },
        )
        .unwrap_err();

    assert_eq!(err, MeetingError::Cancelled);
    assert_eq!(backend.cancelled.len(), 1);
    assert!(store.list().unwrap().is_empty());
    assert!(!store.retained_audio_exists(backend.cancelled[0]));
}

#[test]
fn audio_mixer_sanitizes_non_finite_remote_samples_and_resets_cleanly() {
    let mut mixer = MeetingAudioMixer::new(4);
    mixer.push_remote_f32(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5]);
    assert_eq!(mixer.remote_buffered(), 4);
    let mut out = Vec::new();
    mixer.mix_into(&[100, 200, 300, 400], &mut out);
    assert_eq!(out[0], 100);
    assert_eq!(out[1], 200);
    assert_eq!(out[2], 300);
    assert!(out[3] > 16_000);

    // Reset ensures remote audio never leaks into a subsequent recording.
    mixer.push_remote_i16(&[5_000, 5_000]);
    mixer.reset_remote();
    assert_eq!(mixer.remote_buffered(), 0);
    out.clear();
    mixer.mix_into(&[123, -456], &mut out);
    assert_eq!(out, vec![123, -456]);
    assert_eq!(MEETING_SAMPLE_RATE_HZ, 16_000);
}
