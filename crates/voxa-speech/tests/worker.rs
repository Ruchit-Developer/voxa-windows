//! Exercise the real worker executable over OS pipes with the deterministic
//! mock engine. No microphone, model files or network are involved.

use std::{
    io::{BufReader, Write},
    process::{Command as Process, Stdio},
    thread,
    time::Duration,
};
use voxa_speech_protocol::{
    AudioFormat, ClientHello, Command, Event, Handshake, LanguageHint, ModelSpec,
    RecognitionOptions, RequestId,
};
use voxa_speech_transport::{
    read_event, read_worker_hello, write_audio, write_client_hello, write_command,
};

fn worker() -> Process {
    Process::new(env!("CARGO_BIN_EXE_voxa-speech"))
}

fn timeout() -> ! {
    eprintln!("worker integration test timed out");
    std::process::exit(2);
}

fn id(value: u64) -> RequestId {
    RequestId::new(value).unwrap()
}

fn parakeet() -> ModelSpec {
    ModelSpec::ParakeetUnifiedEnglish
}

#[test]
fn executable_handshakes_transcribes_with_mock_engine_and_exits_on_disconnect() {
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(15));
        timeout();
    });
    let mut child = worker()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let hello = ClientHello::new("integration").unwrap();
    write_client_hello(&mut stdin, &hello).unwrap();
    let reply = read_worker_hello(&mut stdout).unwrap().unwrap();
    let mut handshake = Handshake::new();
    handshake.offer_client_hello(hello).unwrap();
    assert_eq!(handshake.accept_worker_hello(reply), Ok(1));

    write_command(
        &mut stdin,
        &Command::LoadModel {
            request_id: id(1),
            model: parakeet(),
            unload_after_minutes: None,
        },
    )
    .unwrap();
    assert_eq!(
        read_event(&mut stdout).unwrap(),
        Some(Event::ModelLoading {
            request_id: id(1),
            model: parakeet(),
        })
    );
    assert_eq!(
        read_event(&mut stdout).unwrap(),
        Some(Event::ModelReady {
            request_id: id(1),
            model: parakeet(),
            audio: AudioFormat::CANONICAL,
        })
    );

    write_command(
        &mut stdin,
        &Command::BeginAudio {
            request_id: id(2),
            model: parakeet(),
            session_id: 7,
            format: AudioFormat::CANONICAL,
            options: RecognitionOptions {
                live_preview: true,
                language: LanguageHint::new("en").unwrap(),
                vocabulary: vec!["Voxa".into()],
            },
        },
    )
    .unwrap();
    assert_eq!(
        read_event(&mut stdout).unwrap(),
        Some(Event::AudioAccepted {
            request_id: id(2),
            format: AudioFormat::CANONICAL,
        })
    );
    write_audio(&mut stdin, id(2), 1, &[0; 640]).unwrap();
    assert_eq!(
        read_event(&mut stdout).unwrap(),
        Some(Event::AudioAck {
            request_id: id(2),
            sequence: 1,
            samples: 640,
        })
    );
    assert_eq!(
        read_event(&mut stdout).unwrap(),
        Some(Event::Partial {
            request_id: id(2),
            sequence: 1,
            text: "mock preview: 640 samples".into(),
        })
    );
    write_command(
        &mut stdin,
        &Command::EndAudio {
            request_id: id(2),
            last_sequence: 1,
        },
    )
    .unwrap();
    assert_eq!(
        read_event(&mut stdout).unwrap(),
        Some(Event::Final {
            request_id: id(2),
            text: "mock transcript: 640 samples".into(),
            model: parakeet(),
            language: LanguageHint::new("en").unwrap(),
            duration_ms: 40,
            finalization_ms: 0,
        })
    );
    write_command(&mut stdin, &Command::Ping { request_id: id(3) }).unwrap();
    assert_eq!(
        read_event(&mut stdout).unwrap(),
        Some(Event::Pong { request_id: id(3) })
    );

    // Dropping the parent end of stdin is the normal parent-disconnect path.
    drop(stdin);
    assert!(read_event(&mut stdout).unwrap().is_none());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
}

#[test]
fn executable_exits_cleanly_on_empty_parent_disconnect() {
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(15));
        timeout();
    });
    let child = worker()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}

#[test]
fn executable_reports_malformed_frames_without_leaking_payload() {
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(15));
        timeout();
    });
    let mut child = worker()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    write_client_hello(&mut stdin, &ClientHello::new("integration").unwrap()).unwrap();
    let _ = read_worker_hello(&mut stdout).unwrap().unwrap();
    // A control frame with a private marker but invalid JSON.
    stdin.write_all(&[1, 6, 0, 0, 0]).unwrap();
    stdin.write_all(b"secret").unwrap();
    stdin.flush().unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stderr, "voxa-speech: malformed speech protocol message\n");
    assert!(!stderr.contains("secret"), "{stderr:?}");
}

#[test]
fn executable_version_and_unsupported_arguments_do_not_open_protocol() {
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(15));
        timeout();
    });
    let version = worker().arg("--version").output().unwrap();
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap(),
        format!("voxa-speech {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert!(version.stderr.is_empty());

    for args in [vec!["--protocol"], vec!["--version", "extra"]] {
        let output = worker().args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty());
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            "voxa-speech: unsupported invocation\nusage: voxa-speech [--version]\n"
        );
    }
}
