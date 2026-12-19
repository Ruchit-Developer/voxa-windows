#![cfg(unix)]
//! Exercise local audio file import through the real mock worker executable
//! over OS pipes. No microphone, model files or network access are involved.

use std::{
    fs,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use voxa_audio::NormalizedAudioFile;
use voxa_core::{
    ModelSelection,
    import::{ImportError, ImportEvent, ImportRequest, ImportWorkflow},
};
use voxa_speech_client::{
    PipeReader, PipeWriter, RequestDeadlines, SpeechClient, SpeechImportBackend,
};
use voxa_speech_protocol::{Event, ModelSpec};

const LIMIT: Duration = Duration::from_secs(5);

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
        "voxa-worker-import-{}-{nanos}.wav",
        std::process::id()
    ));
    fs::write(&path, wav).unwrap();
    path
}

fn connect() -> (std::process::Child, SpeechClient) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_voxa-speech"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let client = SpeechClient::connect_with_deadlines(
        PipeWriter::new(stdin),
        PipeReader::new(stdout),
        "import-integration",
        RequestDeadlines::uniform(LIMIT),
    )
    .unwrap();
    (child, client)
}

fn load_parakeet(client: &SpeechClient) {
    let ready = client
        .load_model(ModelSpec::ParakeetUnifiedEnglish, None)
        .unwrap()
        .wait_timeout(LIMIT)
        .unwrap();
    assert!(matches!(ready, Event::ModelReady { .. }));
}

fn wait_child(mut child: std::process::Child) {
    let deadline = std::time::Instant::now() + LIMIT;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "worker exited with {status:?}");
            return;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            panic!("worker did not exit after import test");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn normalized_stereo_wav_is_transcribed_by_the_real_worker_without_microphone() {
    let mut data = Vec::new();
    for index in 0..4_800 {
        let value = ((index % 200) as i16) * 100 - 10_000;
        data.extend_from_slice(&value.to_le_bytes());
        data.extend_from_slice(&value.to_le_bytes());
    }
    let path = temp_wav(&data, 48_000, 2, 16);
    let mut source = NormalizedAudioFile::open(&path).unwrap();
    let (child, client) = connect();
    load_parakeet(&client);
    let mut backend = SpeechImportBackend::new(client.clone());
    let mut events = Vec::new();
    let result = ImportWorkflow::new()
        .import(
            &mut source,
            &mut backend,
            ImportRequest {
                model: ModelSelection::ParakeetUnifiedEnglish,
                language: None,
                live_preview: true,
            },
            &|| false,
            &mut |event| events.push(event),
        )
        .unwrap();
    assert_eq!(
        result.text,
        format!(
            "mock transcript: {} samples",
            result.progress.output_samples
        )
    );
    assert!(result.progress.output_samples >= 1_599 && result.progress.output_samples <= 1_601);
    assert_eq!(result.audio_info.total_input_frames, 4_800);
    assert_eq!(result.audio_info.duration, Duration::from_millis(100));
    assert!(result.progress.audio_complete);
    assert!(result.progress.fraction() == 1.0);
    assert!(events.iter().any(|event| matches!(
        event,
        ImportEvent::Progress { progress, .. } if progress.fraction() > 0.0
    )));
    assert!(
        !result
            .export(voxa_core::TranscriptExportFormat::PlainText)
            .is_empty()
    );
    drop(backend);
    drop(client);
    drop(source);
    let _ = fs::remove_file(&path);
    wait_child(child);
}

#[test]
fn cancellation_stops_real_worker_import_without_a_final_transcript() {
    let mut data = Vec::new();
    for _ in 0..48_000 {
        data.extend_from_slice(&1_000i16.to_le_bytes());
    }
    let path = temp_wav(&data, 16_000, 1, 16);
    let mut source = NormalizedAudioFile::open(&path).unwrap();
    let (child, client) = connect();
    load_parakeet(&client);
    let mut backend = SpeechImportBackend::new(client.clone());
    let cancelled = std::cell::Cell::new(false);
    let result = ImportWorkflow::new().import(
        &mut source,
        &mut backend,
        ImportRequest {
            model: ModelSelection::ParakeetUnifiedEnglish,
            language: None,
            live_preview: false,
        },
        &|| cancelled.get(),
        &mut |event| {
            if matches!(event, ImportEvent::Progress { .. }) {
                cancelled.set(true);
            }
        },
    );
    assert_eq!(result, Err(ImportError::Cancelled));
    // The connection remains responsive after cancellation.
    let pong = client.ping().unwrap().wait_timeout(LIMIT).unwrap();
    assert!(matches!(pong, Event::Pong { .. }));
    drop(backend);
    drop(client);
    drop(source);
    let _ = fs::remove_file(&path);
    wait_child(child);
}
