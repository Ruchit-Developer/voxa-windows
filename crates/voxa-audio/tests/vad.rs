//! Deterministic voice activity boundary fixtures.
//!
//! All audio is synthesized in memory and no microphone, model or worker is
//! opened.

use std::time::Duration;
use voxa_audio::{
    CANONICAL_SAMPLE_RATE_HZ, CaptureFrame, DEFAULT_VAD_THRESHOLD, MAX_FRAME_SAMPLES,
    MAX_VAD_END_OF_SPEECH, MAX_VAD_PRE_ROLL, SpeechEndReason, VadConfig, VadError, VadEvent,
    VoiceActivityDetector,
};
use voxa_core::Frame;

const FRAME_MS: u64 = 40;

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

fn frame(sequence: u64, amplitude: i16) -> CaptureFrame {
    let mut data = [0; MAX_FRAME_SAMPLES];
    data.fill(amplitude);
    CaptureFrame {
        frame: Frame {
            data,
            len: MAX_FRAME_SAMPLES,
        },
        sequence,
        timestamp: Duration::from_millis(sequence * FRAME_MS),
    }
}

fn voice(sequence: u64) -> CaptureFrame {
    // 4000 / 32768 = 0.122 normalized RMS, comfortably above the threshold.
    frame(sequence, 4_000)
}

fn silence(sequence: u64) -> CaptureFrame {
    frame(sequence, 0)
}

fn detector(pre_roll_ms: u64, end_ms: u64) -> VoiceActivityDetector {
    VoiceActivityDetector::new(VadConfig {
        pre_roll: ms(pre_roll_ms),
        end_of_speech: ms(end_ms),
        ..VadConfig::default()
    })
    .expect("valid fixture configuration")
}

#[test]
fn configuration_rejects_unsafe_thresholds_rates_and_durations() {
    for config in [
        VadConfig {
            sample_rate_hz: 0,
            ..VadConfig::default()
        },
        VadConfig {
            sample_rate_hz: 7_999,
            ..VadConfig::default()
        },
        VadConfig {
            sample_rate_hz: 192_001,
            ..VadConfig::default()
        },
        VadConfig {
            speech_threshold: 0.0,
            ..VadConfig::default()
        },
        VadConfig {
            speech_threshold: -0.1,
            ..VadConfig::default()
        },
        VadConfig {
            speech_threshold: f32::NAN,
            ..VadConfig::default()
        },
        VadConfig {
            speech_threshold: 1.1,
            ..VadConfig::default()
        },
        VadConfig {
            pre_roll: MAX_VAD_PRE_ROLL + ms(1),
            ..VadConfig::default()
        },
        VadConfig {
            end_of_speech: Duration::ZERO,
            ..VadConfig::default()
        },
        VadConfig {
            end_of_speech: MAX_VAD_END_OF_SPEECH + ms(1),
            ..VadConfig::default()
        },
    ] {
        assert_eq!(config.validate(), Err(VadError::InvalidConfiguration));
        assert!(VoiceActivityDetector::new(config).is_err());
    }
    assert_eq!(VadConfig::canonical(), VadConfig::default());
    assert_eq!(
        VadConfig::default().sample_rate_hz,
        CANONICAL_SAMPLE_RATE_HZ
    );
    assert!(VoiceActivityDetector::new(VadConfig::default()).is_ok());
    assert_eq!(VadConfig::default().speech_threshold, DEFAULT_VAD_THRESHOLD);
}

#[test]
fn silence_and_subthreshold_noise_never_emit_boundaries() {
    let mut vad = detector(160, 200);
    for sequence in 0..50 {
        assert!(vad.push(silence(sequence)).is_empty());
        assert!(!vad.is_speaking());
    }
    // Low-level background noise below the configured threshold stays silent.
    for sequence in 50..100 {
        assert!(vad.push(frame(sequence, 100)).is_empty());
        assert!(!vad.is_speaking());
    }
    assert_eq!(vad.flush(), None);
}

#[test]
fn short_phrase_keeps_pre_roll_and_never_clips_onset_or_tail() {
    let pre_roll_frames = 4usize; // 160 ms / 40 ms.
    let mut vad = detector((pre_roll_frames as u64) * FRAME_MS, 200);

    for sequence in 0..10 {
        assert!(vad.push(silence(sequence)).is_empty());
    }

    let onset_sequence = 10;
    let started = vad.push(voice(onset_sequence));
    assert_eq!(started.len(), 1);
    let VadEvent::SpeechStarted(start) = &started[0] else {
        panic!("expected speech start");
    };
    assert_eq!(
        start.onset,
        Duration::from_millis(onset_sequence * FRAME_MS)
    );
    assert_eq!(
        start.boundary_start,
        Duration::from_millis((onset_sequence - pre_roll_frames as u64) * FRAME_MS)
    );
    assert_eq!(start.pre_roll.len(), pre_roll_frames);
    assert_eq!(
        start
            .pre_roll
            .iter()
            .map(|frame| frame.sequence)
            .collect::<Vec<_>>(),
        vec![6, 7, 8, 9]
    );
    assert!(
        start
            .pre_roll
            .iter()
            .all(|frame| frame.samples().iter().all(|&s| s == 0))
    );
    assert!(vad.is_speaking());

    // A two-frame (80 ms) phrase is still long enough to be preserved in full.
    let continuation_sequence = 11;
    assert!(vad.push(voice(continuation_sequence)).is_empty());

    // Four silent frames (160 ms) are not yet end-of-speech.
    for sequence in 12..16 {
        assert!(vad.push(silence(sequence)).is_empty());
        assert!(vad.is_speaking());
    }
    let ended = vad.push(silence(16));
    assert_eq!(ended.len(), 1);
    let VadEvent::SpeechEnded(end) = ended[0] else {
        panic!("expected speech end");
    };
    assert_eq!(end.start, start.boundary_start);
    assert_eq!(
        end.end,
        Duration::from_millis((continuation_sequence + 1) * FRAME_MS)
    );
    assert_eq!(end.trailing_silence, ms(200));
    assert_eq!(end.reason, SpeechEndReason::EndOfSpeech);
    assert!(!vad.is_speaking());

    // Pre-roll plus the triggering and continuation frames reconstruct the
    // complete phrase without a clipped first or last word.
    let mut reconstructed = Vec::new();
    for frame in start.pre_roll.iter() {
        reconstructed.extend_from_slice(frame.samples());
    }
    reconstructed.extend_from_slice(voice(onset_sequence).samples());
    reconstructed.extend_from_slice(voice(continuation_sequence).samples());
    assert_eq!(
        reconstructed.len(),
        (pre_roll_frames + 2) * MAX_FRAME_SAMPLES
    );
    let voiced_samples = (0..2 * MAX_FRAME_SAMPLES)
        .map(|index| reconstructed[pre_roll_frames * MAX_FRAME_SAMPLES + index]);
    assert!(voiced_samples.into_iter().all(|sample| sample == 4_000));

    // Further silence produces no duplicate boundary.
    for sequence in 17..30 {
        assert!(vad.push(silence(sequence)).is_empty());
    }
}

#[test]
fn pause_shorter_than_end_of_speech_does_not_false_stop() {
    let mut vad = detector(80, 200); // 200 ms = 5 silent frames.

    for sequence in 0..3 {
        assert!(vad.push(silence(sequence)).is_empty());
    }
    let started = vad.push(voice(3));
    assert_eq!(started.len(), 1);
    let VadEvent::SpeechStarted(start) = &started[0] else {
        panic!("expected speech start");
    };
    assert_eq!(start.pre_roll.len(), 2);
    assert_eq!(start.boundary_start, ms(40));
    assert!(vad.push(voice(4)).is_empty());

    // A 160 ms pause is shorter than the 200 ms end-of-speech timeout.
    for sequence in 5..9 {
        assert!(vad.push(silence(sequence)).is_empty());
        assert!(vad.is_speaking());
    }
    // Speech resumes; the silence counter resets and no false stop occurred.
    assert!(vad.push(voice(9)).is_empty());
    assert!(vad.push(voice(10)).is_empty());
    assert!(vad.is_speaking());

    for sequence in 11..15 {
        assert!(vad.push(silence(sequence)).is_empty());
        assert!(vad.is_speaking());
    }
    let ended = vad.push(silence(15));
    assert_eq!(ended.len(), 1);
    let VadEvent::SpeechEnded(end) = ended[0] else {
        panic!("expected speech end");
    };
    assert_eq!(end.start, start.boundary_start);
    assert_eq!(end.end, Duration::from_millis(11 * FRAME_MS));
    assert_eq!(end.trailing_silence, ms(200));
    assert_eq!(end.reason, SpeechEndReason::EndOfSpeech);
}

#[test]
fn end_of_speech_and_pre_roll_are_configurable() {
    let short = VadConfig {
        pre_roll: Duration::ZERO,
        end_of_speech: ms(80), // Two frames.
        ..VadConfig::default()
    };
    let mut vad = VoiceActivityDetector::new(short).unwrap();
    for sequence in 0..5 {
        assert!(vad.push(silence(sequence)).is_empty());
    }
    let started = vad.push(voice(5));
    let VadEvent::SpeechStarted(start) = &started[0] else {
        panic!("expected speech start");
    };
    assert!(start.pre_roll.is_empty());
    assert_eq!(start.boundary_start, ms(5 * FRAME_MS));
    assert_eq!(start.onset, ms(5 * FRAME_MS));

    // One silent frame is not enough; the second ends the phrase.
    assert!(vad.push(silence(6)).is_empty());
    let ended = vad.push(silence(7));
    let VadEvent::SpeechEnded(end) = ended[0] else {
        panic!("expected speech end");
    };
    assert_eq!(end.end, ms(6 * FRAME_MS));
    assert_eq!(end.trailing_silence, ms(80));
}

#[test]
fn empty_frames_are_ignored() {
    let mut vad = detector(80, 80);
    for sequence in 0..4 {
        assert!(vad.push(silence(sequence)).is_empty());
    }
    let empty = CaptureFrame {
        frame: Frame {
            data: [0; MAX_FRAME_SAMPLES],
            len: 0,
        },
        sequence: 99,
        timestamp: ms(10_000),
    };
    let started = vad.push(voice(4));
    let VadEvent::SpeechStarted(start) = &started[0] else {
        panic!("expected speech start");
    };
    assert_eq!(start.onset, ms(4 * FRAME_MS));
    assert!(vad.push(empty).is_empty());
    assert!(vad.is_speaking());
    assert!(vad.push(silence(5)).is_empty());
    let ended = vad.push(silence(6));
    assert_eq!(ended.len(), 1);
    let VadEvent::SpeechEnded(end) = ended[0] else {
        panic!("expected speech end");
    };
    assert_eq!(end.end, ms(5 * FRAME_MS));
}

#[test]
fn flush_reports_active_speech_once_and_the_next_phrase_starts_cleanly() {
    let mut vad = detector(0, 400);
    assert_eq!(vad.flush(), None);
    assert!(matches!(
        vad.push(voice(0)).as_slice(),
        [VadEvent::SpeechStarted(_)]
    ));
    assert!(vad.push(silence(1)).is_empty());
    assert!(vad.push(silence(2)).is_empty());

    let ended = vad.flush().expect("active speech flushes");
    let VadEvent::SpeechEnded(end) = ended else {
        panic!("expected speech end");
    };
    assert_eq!(end.start, Duration::ZERO);
    assert_eq!(end.end, ms(FRAME_MS));
    assert_eq!(end.trailing_silence, ms(80));
    assert_eq!(end.reason, SpeechEndReason::Flushed);
    assert!(!vad.is_speaking());
    assert_eq!(vad.flush(), None);

    // A later utterance produces a fresh start boundary.
    for sequence in 3..8 {
        assert!(vad.push(silence(sequence)).is_empty());
    }
    let started = vad.push(voice(8));
    assert!(matches!(started.as_slice(), [VadEvent::SpeechStarted(_)]));
}
