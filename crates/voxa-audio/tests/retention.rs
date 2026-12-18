//! Deterministic coverage for temporary recording retention and recovery.
//!
//! These tests use explicit private temporary roots and synthetic PCM only, so
//! they open no microphone, load no model, write no personal audio and never
//! read retained content through diagnostics.

use std::{
    env, fs,
    path::PathBuf,
    process,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use voxa_audio::{
    MAX_FRAME_SAMPLES, RecordingRetention, RetentionError, RetentionLimit, RetentionLimits,
    RetentionPolicy, RetentionReplay,
};
use voxa_core::Frame;

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = env::temp_dir().join(format!("voxa-audio-retention-{}-{id}", process::id()));
        fs::create_dir(&root).unwrap();
        Self { root }
    }

    fn entries(&self) -> Vec<PathBuf> {
        let mut entries = fs::read_dir(&self.root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        entries.sort();
        entries
    }

    fn assert_empty(&self) {
        assert_eq!(
            self.entries(),
            Vec::<PathBuf>::new(),
            "temporary retention storage must be removed"
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn policy_with_samples(max_samples: u64, max_age: Duration) -> RetentionPolicy {
    RetentionPolicy::new(RetentionLimits::from_samples(max_samples), max_age)
}

fn synthetic_frame(first: i16, len: usize) -> voxa_audio::CaptureFrame {
    assert!(len <= MAX_FRAME_SAMPLES);
    let mut frame = Frame {
        data: [0; MAX_FRAME_SAMPLES],
        len,
    };
    for (index, sample) in frame.data[..len].iter_mut().enumerate() {
        *sample = first.wrapping_add(index as i16);
    }
    voxa_audio::CaptureFrame {
        frame,
        sequence: 0,
        timestamp: Duration::ZERO,
    }
}

fn replay_chunks(retention: &RecordingRetention) -> Vec<Frame> {
    retention
        .replay()
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

fn replay_samples(retention: &RecordingRetention) -> Vec<i16> {
    let mut samples = Vec::new();
    for frame in replay_chunks(retention) {
        samples.extend_from_slice(&frame.data[..frame.len]);
    }
    samples
}

#[test]
fn replay_after_worker_death_returns_exact_pcm_and_success_cleans_up() {
    let fixture = Fixture::new();
    let mut retention = RecordingRetention::start(
        &fixture.root,
        policy_with_samples(2_000, Duration::from_secs(60)),
    )
    .unwrap();
    let frames = [
        synthetic_frame(1, 640),
        synthetic_frame(1_000, 640),
        synthetic_frame(-50, 123),
    ];
    let mut expected = Vec::new();
    for frame in &frames {
        retention.append_frame(frame).unwrap();
        expected.extend_from_slice(frame.samples());
    }
    assert_eq!(retention.retained_samples(), 1_403);
    assert_eq!(retention.retained_bytes(), 2_806);
    assert_eq!(retention.remaining_capacity_bytes(), 4_000 - 2_806);
    assert_eq!(
        retention.retained_duration(),
        Duration::from_nanos(1_403 * 62_500)
    );
    assert_eq!(fixture.entries().len(), 1);
    retention.seal().unwrap();
    assert!(retention.is_sealed());

    // The worker reads one chunk and dies. Dropping its replay cursor must not
    // alter the retained file or its statistics.
    let first_chunk = {
        let mut replay: RetentionReplay<'_> = retention.replay().unwrap();
        assert_eq!(replay.total_bytes(), 2_806);
        assert_eq!(replay.consumed_bytes(), 0);
        assert_eq!(replay.remaining_bytes(), 2_806);
        let chunk = replay.next_chunk().unwrap().unwrap();
        assert_eq!(chunk.len, 640);
        assert_eq!(replay.consumed_bytes(), 1_280);
        assert_eq!(replay.remaining_bytes(), 1_526);
        assert_eq!(replay.remaining_samples(), 763);
        chunk
    };
    assert_eq!(&first_chunk.data[..first_chunk.len], &expected[..640]);
    assert_eq!(retention.retained_bytes(), 2_806);
    assert_eq!(fixture.entries().len(), 1);

    // A fresh worker replays the complete recording as canonical 640-sample
    // chunks and receives the exact original PCM sequence.
    let chunks = replay_chunks(&retention);
    assert_eq!(
        chunks.iter().map(|chunk| chunk.len).collect::<Vec<_>>(),
        vec![640, 640, 123]
    );
    let replayed = chunks
        .iter()
        .flat_map(|frame| frame.data[..frame.len].iter().copied())
        .collect::<Vec<_>>();
    assert_eq!(replayed, expected);

    // Repeated replay remains exact until success cleans it up.
    assert_eq!(replay_samples(&retention), expected);
    retention.cleanup().unwrap();
    assert!(retention.is_cleaned());
    fixture.assert_empty();
    assert_eq!(retention.cleanup(), Ok(()));
    assert_eq!(retention.replay().unwrap_err(), RetentionError::Cleaned);
    assert_eq!(retention.append_samples(&[1]), Err(RetentionError::Cleaned));
    assert_eq!(retention.seal(), Err(RetentionError::Cleaned));
}

#[test]
fn cancellation_and_drop_remove_temporary_audio() {
    let fixture = Fixture::new();

    // Cancellation before sealing removes both the file and its directory.
    let mut cancelled =
        RecordingRetention::start(&fixture.root, RetentionPolicy::default()).unwrap();
    cancelled.append_samples(&[1, 2, 3, 4]).unwrap();
    assert_eq!(fixture.entries().len(), 1);
    cancelled.cleanup().unwrap();
    fixture.assert_empty();

    // Dropping an active unsealed recording also cleans up.
    {
        let mut active =
            RecordingRetention::start(&fixture.root, RetentionPolicy::default()).unwrap();
        active.append_samples(&[5, 6, 7, 8]).unwrap();
        assert_eq!(fixture.entries().len(), 1);
    }
    fixture.assert_empty();

    // Dropping a sealed recording also cleans up.
    {
        let mut sealed =
            RecordingRetention::start(&fixture.root, RetentionPolicy::default()).unwrap();
        sealed.append_samples(&[9, 10]).unwrap();
        sealed.seal().unwrap();
        assert_eq!(fixture.entries().len(), 1);
    }
    fixture.assert_empty();
}

#[test]
fn expired_recovery_blocks_replay_and_cleans_up_temporary_audio() {
    let fixture = Fixture::new();
    let max_age = Duration::from_secs(30);
    let mut retention =
        RecordingRetention::start(&fixture.root, policy_with_samples(1_280, max_age)).unwrap();
    retention.append_samples(&[1, 2, 3, 4]).unwrap();
    retention.seal().unwrap();
    let started = retention.started_at();

    let before = started + max_age - Duration::from_millis(1);
    assert_eq!(retention.age_at(before), max_age - Duration::from_millis(1));
    assert!(!retention.is_expired_at(before));
    assert_eq!(retention.cleanup_if_expired_at(before), Ok(false));
    assert_eq!(fixture.entries().len(), 1);
    assert!(retention.replay_at(before).is_ok());

    let at_expiry = started + max_age;
    assert!(retention.is_expired_at(at_expiry));
    assert_eq!(
        retention.replay_at(at_expiry).unwrap_err(),
        RetentionError::Expired {
            age: max_age,
            max_age,
        }
    );
    assert_eq!(retention.cleanup_if_expired_at(at_expiry), Ok(true));
    assert!(retention.is_cleaned());
    fixture.assert_empty();
    assert_eq!(retention.cleanup_if_expired_at(at_expiry), Ok(false));
    assert_eq!(retention.append_samples(&[1]), Err(RetentionError::Cleaned));
}

#[test]
fn limits_reject_overflow_without_truncating_retained_audio() {
    let fixture = Fixture::new();

    // A byte limit smaller than the other bounds stops mid-frame without
    // writing part of the rejected append.
    let byte_limits = RetentionLimits::new(1_000, u64::MAX, Duration::from_secs(3_600));
    let mut retention = RecordingRetention::start(
        &fixture.root,
        RetentionPolicy::new(byte_limits, Duration::from_secs(60)),
    )
    .unwrap();
    let first = [7i16; 400];
    let overflow = [9i16; 200];
    retention.append_samples(&first).unwrap();
    assert_eq!(retention.retained_bytes(), 800);
    assert_eq!(retention.remaining_capacity_bytes(), 200);
    assert_eq!(
        retention.append_samples(&overflow),
        Err(RetentionError::LimitExceeded(RetentionLimit::Bytes))
    );
    assert_eq!(retention.retained_samples(), 400);
    assert_eq!(retention.retained_bytes(), 800);
    assert_eq!(retention.remaining_capacity_bytes(), 200);
    retention.seal().unwrap();
    assert_eq!(replay_samples(&retention), first.to_vec());
    retention.cleanup().unwrap();
    fixture.assert_empty();

    // A sample limit keeps the earlier samples intact and reportable.
    let sample_limits = RetentionLimits::new(u64::MAX, 600, Duration::from_secs(3_600));
    let mut retention = RecordingRetention::start(
        &fixture.root,
        RetentionPolicy::new(sample_limits, Duration::from_secs(60)),
    )
    .unwrap();
    retention.append_samples(&[3i16; 600]).unwrap();
    assert_eq!(
        retention.append_samples(&[4]),
        Err(RetentionError::LimitExceeded(RetentionLimit::Samples))
    );
    assert_eq!(retention.retained_samples(), 600);
    retention.cleanup().unwrap();
    fixture.assert_empty();

    // A duration limit uses the canonical 16 kHz clock (80 ms = 1,280 samples).
    let duration_limits = RetentionLimits::new(u64::MAX, u64::MAX, Duration::from_millis(80));
    let mut retention = RecordingRetention::start(
        &fixture.root,
        RetentionPolicy::new(duration_limits, Duration::from_secs(60)),
    )
    .unwrap();
    retention.append_samples(&[5i16; 1_280]).unwrap();
    assert_eq!(retention.retained_duration(), Duration::from_millis(80));
    assert_eq!(
        retention.append_samples(&[6]),
        Err(RetentionError::LimitExceeded(RetentionLimit::Duration))
    );
    assert_eq!(retention.retained_samples(), 1_280);
    retention.cleanup().unwrap();
    fixture.assert_empty();

    // Invalid bounds fail before creating any temporary storage.
    let invalid_limits = [
        RetentionLimits::new(0, 1, Duration::from_secs(1)),
        RetentionLimits::new(1, 1, Duration::from_secs(1)),
        RetentionLimits::new(u64::MAX, 0, Duration::from_secs(1)),
        RetentionLimits::new(u64::MAX, u64::MAX, Duration::from_nanos(1)),
    ];
    for limits in invalid_limits {
        assert_eq!(
            RecordingRetention::start(
                &fixture.root,
                RetentionPolicy::new(limits, Duration::from_secs(1))
            )
            .unwrap_err(),
            RetentionError::InvalidPolicy
        );
        fixture.assert_empty();
    }
    assert_eq!(
        RecordingRetention::start(
            &fixture.root,
            RetentionPolicy::new(RetentionLimits::default(), Duration::ZERO)
        )
        .unwrap_err(),
        RetentionError::InvalidPolicy
    );
    fixture.assert_empty();
}

#[test]
fn empty_audio_seals_replays_no_chunks_and_cleans_up() {
    let fixture = Fixture::new();
    let mut retention =
        RecordingRetention::start(&fixture.root, RetentionPolicy::default()).unwrap();
    assert_eq!(retention.replay().unwrap_err(), RetentionError::NotSealed);
    retention.append_samples(&[]).unwrap();
    retention.append_frame(&synthetic_frame(0, 0)).unwrap();
    assert_eq!(retention.retained_samples(), 0);
    assert_eq!(retention.retained_bytes(), 0);
    assert_eq!(retention.retained_duration(), Duration::ZERO);
    retention.seal().unwrap();
    assert_eq!(retention.seal(), Ok(()));
    let mut replay = retention.replay().unwrap();
    assert_eq!(replay.total_bytes(), 0);
    assert_eq!(replay.remaining_bytes(), 0);
    assert!(replay.next_chunk().unwrap().is_none());
    assert_eq!(replay.consumed_bytes(), 0);
    assert!(replay_chunks(&retention).is_empty());
    assert_eq!(retention.append_samples(&[1]), Err(RetentionError::Sealed));
    retention.cleanup().unwrap();
    fixture.assert_empty();
}

#[cfg(unix)]
#[test]
fn temporary_directory_and_file_are_owner_only_on_unix() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let mut retention =
        RecordingRetention::start(&fixture.root, RetentionPolicy::default()).unwrap();
    retention.append_samples(&[1, 2, 3]).unwrap();

    let roots = fixture.entries();
    assert_eq!(roots.len(), 1);
    let dir = &roots[0];
    let dir_metadata = fs::symlink_metadata(dir).unwrap();
    assert!(dir_metadata.is_dir());
    assert_eq!(dir_metadata.permissions().mode() & 0o777, 0o700);

    let files = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 1);
    let file = &files[0];
    let file_metadata = fs::symlink_metadata(file).unwrap();
    assert!(file_metadata.is_file());
    assert_eq!(file_metadata.permissions().mode() & 0o777, 0o600);

    retention.seal().unwrap();
    assert_eq!(fs::read(file).unwrap().len(), 6);
    assert_eq!(
        fs::symlink_metadata(file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    retention.cleanup().unwrap();
    fixture.assert_empty();
}

#[test]
fn debug_redacts_temporary_paths_and_audio_samples() {
    let fixture = Fixture::new();
    let root_text = fixture.root.to_string_lossy().into_owned();
    let mut retention =
        RecordingRetention::start(&fixture.root, RetentionPolicy::default()).unwrap();
    retention
        .append_samples(&[0x1234, -0x1234, 0x5a5a])
        .unwrap();
    retention.seal().unwrap();

    let retention_debug = format!("{retention:?}");
    let replay_debug = format!("{:?}", retention.replay().unwrap());
    for text in [&retention_debug, &replay_debug] {
        assert!(!text.contains(&root_text));
        assert!(!text.contains("audio.pcm"));
        assert!(!text.contains("voxa-retention"));
        for forbidden in ["4660", "1234", "23130", "5a5a", "5A5A"] {
            assert!(!text.contains(forbidden), "{text}");
        }
    }
    assert!(retention_debug.contains("retained_bytes"));
    assert!(retention_debug.contains("recording") || retention_debug.contains("sealed"));
    assert!(replay_debug.contains("consumed_bytes"));

    let error = RetentionError::Io(std::io::ErrorKind::PermissionDenied);
    assert!(!format!("{error:?}").contains(&root_text));
    assert!(!format!("{error}").contains(&root_text));
    retention.cleanup().unwrap();
    fixture.assert_empty();
}

#[test]
fn retention_uses_app_paths_private_temporary_root() {
    use voxa_platform::paths::{AppPaths, Directory, PlatformOs};

    let fixture = Fixture::new();
    let paths = AppPaths::resolve(PlatformOs::Linux, |key| match key {
        "HOME" => Some(fixture.root.join("home")),
        "XDG_RUNTIME_DIR" => Some(fixture.root.join("runtime")),
        _ => None,
    })
    .unwrap();
    let temporary = paths.ensure(Directory::Temporary).unwrap();
    let mut retention = RecordingRetention::start(temporary, RetentionPolicy::default()).unwrap();
    retention.append_samples(&[11, 12, 13]).unwrap();
    retention.seal().unwrap();
    assert_eq!(replay_samples(&retention), vec![11, 12, 13]);
    retention.cleanup().unwrap();
    assert_eq!(fs::read_dir(temporary).unwrap().count(), 0);
}

#[test]
fn time_bounds_are_deterministic_and_replay_is_streaming() {
    let fixture = Fixture::new();
    let mut retention = RecordingRetention::start(
        &fixture.root,
        policy_with_samples(10_000, Duration::from_secs(10)),
    )
    .unwrap();
    for sequence in 0..10u16 {
        let mut frame = synthetic_frame(sequence as i16 * 1_000, 640);
        frame.sequence = sequence as u64;
        frame.timestamp = Duration::from_millis(sequence as u64 * 40);
        retention.append_frame(&frame).unwrap();
    }
    retention.seal().unwrap();
    let mut replay = retention.replay().unwrap();
    let mut seen = 0u64;
    while let Some(frame) = replay.next_chunk().unwrap() {
        seen += 1;
        assert_eq!(frame.len, 640);
        assert_eq!(replay.consumed_bytes(), seen * 1_280);
        assert_eq!(replay.remaining_bytes(), (10 - seen) * 1_280);
    }
    assert_eq!(seen, 10);
    assert_eq!(replay.remaining_samples(), 0);
    let now = Instant::now();
    assert!(!retention.is_expired_at(now));
    retention.cleanup().unwrap();
    fixture.assert_empty();
}

#[test]
fn recovery_store_replays_live_audio_and_cleans_up_per_session() {
    use voxa_audio::RecoveryAudioStore;
    use voxa_core::{AppState, recovery::RetainedAudio};

    let fixture = Fixture::new();
    let mut app = AppState::default();
    let session = app.begin_recording().unwrap();
    let mut store = RecoveryAudioStore::new(
        &fixture.root,
        policy_with_samples(1_000, Duration::from_secs(60)),
    );
    store.append(session, &[1, 2, 3]).unwrap();
    let mut replayed = Vec::new();
    store
        .replay(session, &mut |chunk| replayed.extend_from_slice(chunk))
        .unwrap();
    assert_eq!(replayed, vec![1, 2, 3]);
    assert_eq!(store.retained_samples(session), 3);

    // Live replay flushes but does not seal, so capture can keep appending.
    store.append(session, &[4, 5]).unwrap();
    let mut replayed = Vec::new();
    store
        .replay(session, &mut |chunk| replayed.extend_from_slice(chunk))
        .unwrap();
    assert_eq!(replayed, vec![1, 2, 3, 4, 5]);
    assert_eq!(store.retained_samples(session), 5);
    assert!(store.contains(session));
    assert_eq!(store.active_sessions(), 1);

    store.clear(session);
    assert!(!store.contains(session));
    assert_eq!(store.retained_samples(session), 0);
    fixture.assert_empty();
}

#[test]
fn recovery_store_enforces_limits_and_cleans_expired_storage() {
    use voxa_audio::RecoveryAudioStore;
    use voxa_core::{AppState, recovery::RetainError, recovery::RetainedAudio};

    let fixture = Fixture::new();
    let mut app = AppState::default();
    let session = app.begin_recording().unwrap();
    let mut store = RecoveryAudioStore::new(
        &fixture.root,
        policy_with_samples(4, Duration::from_millis(1)),
    );
    assert_eq!(
        store.append(session, &[1, 2, 3, 4, 5]),
        Err(RetainError::Full)
    );
    assert!(fixture.entries().is_empty());

    store.append(session, &[1, 2, 3, 4]).unwrap();
    assert_eq!(store.append(session, &[5]), Err(RetainError::Full));
    let mut replayed = Vec::new();
    store
        .replay(session, &mut |chunk| replayed.extend_from_slice(chunk))
        .unwrap();
    assert_eq!(replayed, vec![1, 2, 3, 4]);

    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(
        store.cleanup_expired_at(Instant::now() + Duration::from_secs(1)),
        1
    );
    assert!(!store.contains(session));
    fixture.assert_empty();

    // Replay fails closed once the retention window has expired.
    let mut store = RecoveryAudioStore::new(
        &fixture.root,
        policy_with_samples(4, Duration::from_millis(1)),
    );
    store.append(session, &[7, 8]).unwrap();
    std::thread::sleep(Duration::from_millis(5));
    let mut consumed = false;
    assert_eq!(
        store.replay(session, &mut |_| consumed = true),
        Err(RetainError::Missing)
    );
    assert!(!consumed);
    assert!(!store.contains(session));
    fixture.assert_empty();
}
