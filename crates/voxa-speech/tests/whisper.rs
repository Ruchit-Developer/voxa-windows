#![cfg(feature = "whisper")]
//! Whisper inference coverage for the real worker engine.
//!
//! Missing and invalid model cases run without weights. The reference-clip and
//! offline-reload checks are ignored because they need verified local fixtures:
//! `target/ggml-base.bin` and a synthetic 16 kHz mono PCM clip produced by
//! `say`/`afconvert` (see `tests/dictation.sh`, which creates
//! `target/dictation.wav`). Run them with:
//!
//! `cargo test -p voxa-speech --features whisper --test whisper -- --ignored --nocapture`
//!
//! `VOXA_WHISPER_REFERENCE` may point at a different raw little-endian i16 PCM
//! clip at 16 kHz mono.

use std::{
    collections::VecDeque,
    fs,
    io::{self, BufReader, Cursor, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command as Process, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use voxa_speech::{USAGE, Worker, WorkerError, serve_whisper_with_preference_and_idle_minute};
use voxa_speech_engine::{
    BackendPreference, ComputeBackend, EngineModel, SpeechEngine, TranscriptionRequest,
    WHISPER_BASE_FILE, WhisperEngine,
};
use voxa_speech_protocol::{
    AudioFormat, ClientHello, Command, Event, LanguageHint, MAX_CHUNK_SAMPLES, ModelPath,
    ModelSpec, RecognitionOptions, RequestId, TerminalError,
};
use voxa_speech_transport::{
    read_event, read_worker_hello, write_audio, write_client_hello, write_command,
};

fn id(value: u64) -> RequestId {
    RequestId::new(value).unwrap()
}

fn whisper_base() -> ModelSpec {
    ModelSpec::WhisperBase
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "voxa-speech-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn worker_events(output: &[u8]) -> Vec<Event> {
    let mut cursor = output;
    let hello = read_worker_hello(&mut cursor).unwrap().unwrap();
    assert_eq!(hello.protocol_version, 1);
    let mut events = Vec::new();
    while let Some(event) = read_event(&mut cursor).unwrap() {
        events.push(event);
    }
    events
}

fn serve_worker(
    models_dir: &Path,
    build: impl FnOnce(&mut Vec<u8>),
) -> (Vec<Event>, Result<(), WorkerError>) {
    let mut input = Vec::new();
    write_client_hello(&mut input, &ClientHello::new("whisper-test").unwrap()).unwrap();
    build(&mut input);
    let mut output = Vec::new();
    let result =
        Worker::new(WhisperEngine::new(models_dir)).serve(&mut input.as_slice(), &mut output);
    (worker_events(&output), result)
}

fn write_load(input: &mut impl Write, request: RequestId, model: ModelSpec) {
    write_load_with_timeout(input, request, model, None);
}

fn write_load_with_timeout(
    input: &mut impl Write,
    request: RequestId,
    model: ModelSpec,
    unload_after_minutes: Option<u16>,
) {
    write_command(
        input,
        &Command::LoadModel {
            request_id: request,
            model,
            unload_after_minutes,
        },
    )
    .unwrap();
}

fn write_audio_transcription(
    input: &mut impl Write,
    request: RequestId,
    model: ModelSpec,
    samples: &[i16],
    language: &str,
) -> u32 {
    write_command(
        input,
        &Command::BeginAudio {
            request_id: request,
            model,
            session_id: 7,
            format: AudioFormat::CANONICAL,
            options: RecognitionOptions {
                live_preview: false,
                language: LanguageHint::new(language).unwrap(),
                vocabulary: Vec::new(),
            },
        },
    )
    .unwrap();
    let mut sequence = 0u32;
    for chunk in samples.chunks(MAX_CHUNK_SAMPLES as usize) {
        sequence += 1;
        write_audio(input, request, sequence, chunk).unwrap();
    }
    write_command(
        input,
        &Command::EndAudio {
            request_id: request,
            last_sequence: sequence,
        },
    )
    .unwrap();
    sequence
}

fn final_for(events: &[Event], request: RequestId) -> &Event {
    events
        .iter()
        .find(|event| matches!(event, Event::Final { request_id, .. } if *request_id == request))
        .unwrap_or_else(|| panic!("missing Final for {request:?}: {events:?}"))
}

fn fixture_target() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target")
}

fn fixture_model() -> PathBuf {
    fixture_target().join("ggml-base.bin")
}

fn fixture_clip() -> PathBuf {
    std::env::var_os("VOXA_WHISPER_REFERENCE")
        .map(PathBuf::from)
        .unwrap_or_else(|| fixture_target().join("dictation.pcm"))
}

fn read_pcm(path: &Path) -> Vec<i16> {
    let bytes = fs::read(path)
        .unwrap_or_else(|error| panic!("missing fixture {}: {error}", path.display()));
    let (pairs, remainder) = bytes.as_chunks::<2>();
    assert!(!pairs.is_empty() && remainder.is_empty());
    pairs.iter().copied().map(i16::from_le_bytes).collect()
}

fn direct_whisper_with_model(
    model: &transcribe_cpp::Model,
    samples: &[i16],
    language: &str,
) -> String {
    let mut session = model.session().expect("open baseline session");
    let options = transcribe_cpp::RunOptions {
        language: Some(language.to_owned()),
        ..Default::default()
    };
    let pcm: Vec<f32> = samples
        .iter()
        .map(|&sample| sample as f32 / 32768.0)
        .collect();
    let transcript = session.run(&pcm, &options).expect("baseline whisper run");
    transcript.text.trim().to_owned()
}

fn direct_whisper_baseline(model_path: &Path, samples: &[i16], language: &str) -> String {
    let model = transcribe_cpp::Model::load(model_path).expect("load baseline model");
    direct_whisper_with_model(&model, samples, language)
}

fn direct_whisper_baseline_with_backend(
    model_path: &Path,
    samples: &[i16],
    language: &str,
    backend: transcribe_cpp::Backend,
) -> String {
    let model = transcribe_cpp::Model::load_with(
        model_path,
        &transcribe_cpp::ModelOptions {
            backend,
            ..Default::default()
        },
    )
    .expect("load baseline model");
    direct_whisper_with_model(&model, samples, language)
}

fn link_or_copy(from: &Path, to: &Path) {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(from, to).unwrap();
    }
    #[cfg(not(unix))]
    {
        fs::copy(from, to).unwrap();
    }
}

struct InteractiveWorker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr: thread::JoinHandle<Vec<u8>>,
}

impl InteractiveWorker {
    fn spawn(models_dir: &Path) -> Self {
        Self::spawn_with_backend(models_dir, None)
    }

    fn spawn_with_backend(models_dir: &Path, backend: Option<&str>) -> Self {
        let mut command = Process::new(env!("CARGO_BIN_EXE_voxa-speech"));
        command.args([
            "--engine",
            "whisper",
            "--model-dir",
            models_dir.to_str().unwrap(),
        ]);
        if let Some(backend) = backend {
            command.args(["--backend", backend]);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let stderr_pipe = child.stderr.take().unwrap();
        let stderr = thread::spawn(move || {
            let mut reader = BufReader::new(stderr_pipe);
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut reader, &mut bytes).unwrap();
            bytes
        });
        write_client_hello(&mut stdin, &ClientHello::new("whisper-reload").unwrap()).unwrap();
        let reply = read_worker_hello(&mut stdout).unwrap().unwrap();
        assert_eq!(reply.protocol_version, 1);
        Self {
            child,
            stdin,
            stdout,
            stderr,
        }
    }

    fn send(&mut self, command: &Command) {
        write_command(&mut self.stdin, command).unwrap();
    }

    fn next_event(&mut self) -> Event {
        read_event(&mut self.stdout)
            .unwrap()
            .expect("worker closed before the next event")
    }

    fn expect(&mut self, expected: Event) {
        assert_eq!(self.next_event(), expected);
    }

    fn load_ready(&mut self, request: RequestId, model: ModelSpec) {
        self.send(&Command::LoadModel {
            request_id: request,
            model: model.clone(),
            unload_after_minutes: None,
        });
        self.expect(Event::ModelLoading {
            request_id: request,
            model: model.clone(),
        });
        self.expect(Event::ModelReady {
            request_id: request,
            model,
            audio: AudioFormat::CANONICAL,
        });
    }

    fn load_missing(&mut self, request: RequestId, model: ModelSpec) {
        self.send(&Command::LoadModel {
            request_id: request,
            model: model.clone(),
            unload_after_minutes: None,
        });
        self.expect(Event::ModelLoading {
            request_id: request,
            model,
        });
        self.expect(Event::Error {
            request_id: request,
            error: TerminalError::ModelUnavailable,
        });
    }

    fn unload(&mut self, request: RequestId) {
        self.send(&Command::UnloadModel {
            request_id: request,
        });
        self.expect(Event::ModelUnloaded {
            request_id: request,
        });
    }

    fn transcribe_and_measure(
        &mut self,
        request: RequestId,
        model: ModelSpec,
        samples: &[i16],
    ) -> (String, u64) {
        let chunks = samples.len().div_ceil(MAX_CHUNK_SAMPLES as usize) as u32;
        self.send(&Command::BeginAudio {
            request_id: request,
            model: model.clone(),
            session_id: 7,
            format: AudioFormat::CANONICAL,
            options: RecognitionOptions {
                live_preview: false,
                language: LanguageHint::new("en").unwrap(),
                vocabulary: Vec::new(),
            },
        });
        self.expect(Event::AudioAccepted {
            request_id: request,
            format: AudioFormat::CANONICAL,
        });
        for (index, chunk) in samples.chunks(MAX_CHUNK_SAMPLES as usize).enumerate() {
            let sequence = index as u32 + 1;
            write_audio(&mut self.stdin, request, sequence, chunk).unwrap();
            self.expect(Event::AudioAck {
                request_id: request,
                sequence,
                samples: chunk.len() as u32,
            });
        }
        self.send(&Command::EndAudio {
            request_id: request,
            last_sequence: chunks,
        });
        // Whisper is batch-only: no partials are emitted before the final.
        let Event::Final {
            request_id: final_request,
            text,
            model: final_model,
            language,
            duration_ms,
            finalization_ms,
        } = self.next_event()
        else {
            panic!("expected Final after EndAudio");
        };
        assert_eq!(final_request, request);
        assert_eq!(final_model, model);
        assert_eq!(language, LanguageHint::new("en").unwrap());
        assert_eq!(duration_ms, samples.len() as u64 * 1000 / 16_000);
        assert!(
            finalization_ms > 0,
            "finalization should be measured separately"
        );
        (text, finalization_ms)
    }

    fn transcribe_and_expect(
        &mut self,
        request: RequestId,
        model: ModelSpec,
        samples: &[i16],
        baseline: &str,
    ) {
        let (text, _) = self.transcribe_and_measure(request, model, samples);
        assert_eq!(text, baseline);
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn finish(mut self) -> Vec<u8> {
        drop(self.stdin);
        let status = self.child.wait().unwrap();
        assert!(status.success(), "worker failed: {status:?}");
        self.stderr.join().unwrap()
    }
}

#[cfg(unix)]
fn resident_kb(pid: u32) -> u64 {
    let output = Process::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap()
}

#[cfg(unix)]
struct RssMonitor {
    stop: Arc<AtomicBool>,
    handle: thread::JoinHandle<u64>,
}

#[cfg(unix)]
impl RssMonitor {
    fn start(pid: u32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let handle = thread::spawn(move || {
            let mut peak = resident_kb(pid);
            while !thread_stop.load(Ordering::Acquire) {
                peak = peak.max(resident_kb(pid));
                thread::sleep(Duration::from_millis(10));
            }
            peak
        });
        Self { stop, handle }
    }

    fn finish(self) -> u64 {
        self.stop.store(true, Ordering::Release);
        self.handle.join().unwrap()
    }
}

#[test]
fn missing_and_invalid_models_fail_with_typed_errors_and_no_paths() {
    let dir = TempDir::new("missing");
    let private = "/private/secret/model.gguf";
    let (events, result) = serve_worker(dir.path(), |input| {
        write_load(input, id(1), whisper_base());
        write_load(input, id(2), ModelSpec::WhisperSmall);
        write_load(
            input,
            id(3),
            ModelSpec::CustomGguf {
                path: ModelPath::new(private).unwrap(),
            },
        );
        write_command(input, &Command::UnloadModel { request_id: id(4) }).unwrap();
    });
    result.unwrap();
    assert!(events.contains(&Event::Error {
        request_id: id(1),
        error: TerminalError::ModelUnavailable,
    }));
    assert!(events.contains(&Event::Error {
        request_id: id(2),
        error: TerminalError::ModelUnavailable,
    }));
    assert!(events.contains(&Event::Error {
        request_id: id(3),
        error: TerminalError::ModelUnavailable,
    }));
    assert!(events.contains(&Event::ModelUnloaded { request_id: id(4) }));
    assert!(!events.iter().any(|event| matches!(
        event,
        Event::ModelReady { .. } | Event::AudioAccepted { .. } | Event::Final { .. }
    )));
    // Failed loads create and download nothing.
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    // Protocol debug output and errors never include the supplied model path.
    let debug = format!("{events:?}");
    assert!(!debug.contains("secret"), "{debug}");
    assert!(!debug.contains(private), "{debug}");
    assert!(!debug.contains(dir.path().to_str().unwrap()), "{debug}");

    // Invalid local model content is rejected and the file is left untouched.
    let invalid = dir.path().join("invalid.gguf");
    fs::write(&invalid, b"GGUF rubbish").unwrap();
    let (events, result) = serve_worker(dir.path(), |input| {
        write_load(
            input,
            id(1),
            ModelSpec::CustomGguf {
                path: ModelPath::new(invalid.to_str().unwrap()).unwrap(),
            },
        );
    });
    result.unwrap();
    assert!(events.contains(&Event::Error {
        request_id: id(1),
        error: TerminalError::ModelUnavailable,
    }));
    assert_eq!(fs::read(&invalid).unwrap(), b"GGUF rubbish");
}

#[test]
fn executable_selects_real_whisper_engine_from_cli() {
    let dir = TempDir::new("cli-missing");
    let mut input = Vec::new();
    write_client_hello(&mut input, &ClientHello::new("whisper-cli").unwrap()).unwrap();
    write_load(&mut input, id(1), whisper_base());
    let mut child = Process::new(env!("CARGO_BIN_EXE_voxa-speech"))
        .args([
            "--engine",
            "whisper",
            "--model-dir",
            dir.path().to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(&input).unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    // The mock engine would report ModelReady; the real engine has no local
    // file and reports a typed unavailable error instead.
    assert_eq!(
        worker_events(&output.stdout),
        [
            Event::ModelLoading {
                request_id: id(1),
                model: whisper_base(),
            },
            Event::Error {
                request_id: id(1),
                error: TerminalError::ModelUnavailable,
            },
        ]
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("cli-missing"), "{stderr}");
    assert!(USAGE.contains("whisper") && USAGE.contains("--backend"));

    let unsupported = Process::new(env!("CARGO_BIN_EXE_voxa-speech"))
        .args(["--engine", "other"])
        .output()
        .unwrap();
    assert_eq!(unsupported.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(unsupported.stderr).unwrap(),
        format!("voxa-speech: unsupported invocation\n{USAGE}\n")
    );
}

#[test]
#[ignore = "requires verified target/ggml-base.bin and target/dictation.pcm"]
fn reference_clip_matches_direct_whisper_baseline() {
    let model_path = fixture_model();
    let clip_path = fixture_clip();
    let samples = read_pcm(&clip_path);
    let baseline = direct_whisper_baseline(&model_path, &samples, "en");
    assert!(!baseline.is_empty());
    assert!(
        baseline.to_lowercase().contains("fox"),
        "unexpected baseline transcript: {baseline:?}"
    );

    let (events, result) = serve_worker(&fixture_target(), |input| {
        write_load(input, id(1), whisper_base());
        write_audio_transcription(input, id(2), whisper_base(), &samples, "en");
    });
    result.unwrap();
    assert!(events.contains(&Event::ModelReady {
        request_id: id(1),
        model: whisper_base(),
        audio: AudioFormat::CANONICAL,
    }));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Partial { .. } | Event::Error { .. }))
    );
    let Event::Final {
        text,
        model,
        language,
        duration_ms,
        finalization_ms,
        ..
    } = final_for(&events, id(2))
    else {
        unreachable!()
    };
    assert_eq!(model, &whisper_base());
    assert_eq!(language, &LanguageHint::new("en").unwrap());
    assert_eq!(*duration_ms, samples.len() as u64 * 1000 / 16_000);
    assert!(*finalization_ms > 0);
    assert_eq!(text, &baseline);
    eprintln!(
        "whisper baseline matches worker for {} samples in {} ms",
        samples.len(),
        finalization_ms
    );
}

#[test]
#[ignore = "requires verified target/ggml-base.bin and target/dictation.pcm"]
fn offline_reload_and_local_model_paths_work_with_verified_fixture() {
    let model_path = fixture_model();
    let clip_path = fixture_clip();
    let samples = read_pcm(&clip_path);
    let baseline = direct_whisper_baseline(&model_path, &samples, "en");
    assert!(!baseline.is_empty());

    let dir = TempDir::new("reload");
    let linked = dir.path().join(WHISPER_BASE_FILE);
    link_or_copy(&model_path, &linked);
    let custom_model = ModelSpec::CustomGguf {
        path: ModelPath::new(model_path.to_str().unwrap()).unwrap(),
    };

    let mut worker = InteractiveWorker::spawn(dir.path());
    // Load the built-in model from the configured directory.
    worker.load_ready(id(1), whisper_base());
    // Unloading releases it cleanly before the file disappears.
    worker.unload(id(2));
    fs::remove_file(&linked).unwrap();
    // Reloading reads local files again; a missing file fails instead of
    // reusing stale weights from the earlier session.
    worker.load_missing(id(3), whisper_base());
    // Restoring the local file allows an offline reload.
    link_or_copy(&model_path, &linked);
    worker.load_ready(id(4), whisper_base());
    worker.transcribe_and_expect(id(5), whisper_base(), &samples, &baseline);
    worker.unload(id(6));
    // An explicit local model path works with no built-in files present.
    fs::remove_file(&linked).unwrap();
    worker.load_ready(id(7), custom_model.clone());
    worker.transcribe_and_expect(id(8), custom_model.clone(), &samples, &baseline);
    worker.unload(id(9));

    let stderr = worker.finish();
    let stderr = String::from_utf8_lossy(&stderr);
    assert!(!stderr.contains("secret"), "{stderr}");
    assert!(!stderr.contains(dir.path().to_str().unwrap()), "{stderr}");

    // `VOXA_MODEL_DIR` supplies the models directory when `--model-dir` is
    // absent, for a worker launched by a supervisor with no extra arguments.
    link_or_copy(&model_path, &linked);
    let mut child = Process::new(env!("CARGO_BIN_EXE_voxa-speech"))
        .args(["--engine", "whisper"])
        .env("VOXA_MODEL_DIR", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    write_client_hello(&mut stdin, &ClientHello::new("whisper-env").unwrap()).unwrap();
    assert_eq!(
        read_worker_hello(&mut stdout)
            .unwrap()
            .unwrap()
            .protocol_version,
        1
    );
    write_load(&mut stdin, id(1), whisper_base());
    assert_eq!(
        read_event(&mut stdout).unwrap(),
        Some(Event::ModelLoading {
            request_id: id(1),
            model: whisper_base(),
        })
    );
    assert_eq!(
        read_event(&mut stdout).unwrap(),
        Some(Event::ModelReady {
            request_id: id(1),
            model: whisper_base(),
            audio: AudioFormat::CANONICAL,
        })
    );
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("secret"), "{stderr}");
    assert!(!stderr.contains(dir.path().to_str().unwrap()), "{stderr}");
}

const CPU_FALLBACK_CHILD: &str = "VOXA_WHISPER_GPU_UNAVAILABLE_CHILD";

fn run_whisper_cpu_fallback_fixture() {
    let model_path = fixture_model();
    let samples = read_pcm(&fixture_clip());
    if cfg!(feature = "whisper-metal") {
        assert!(
            !transcribe_cpp::backend_available(transcribe_cpp::Backend::Metal),
            "TRANSCRIBE_BACKENDS=cpu must hide Metal in the child"
        );
    }
    let baseline = direct_whisper_baseline_with_backend(
        &model_path,
        &samples,
        "en",
        transcribe_cpp::Backend::Cpu,
    );
    let dir = TempDir::new("gpu-unavailable");
    link_or_copy(&model_path, &dir.path().join(WHISPER_BASE_FILE));
    let mut engine =
        WhisperEngine::new(dir.path()).with_backend_preference(BackendPreference::Auto);
    engine
        .load_model(EngineModel::WhisperBase)
        .expect("load Whisper with Metal unavailable");
    assert_eq!(engine.active_backend(), Some(ComputeBackend::Cpu));
    let result = engine
        .transcribe(
            TranscriptionRequest::new(EngineModel::WhisperBase, false)
                .with_language(voxa_speech_engine::LanguageHint::code("en").unwrap()),
            &samples,
        )
        .expect("CPU fallback transcription");
    assert_eq!(result.text, baseline);
    eprintln!(
        "whisper CPU fallback active_backend={} finalization_ms={}",
        engine.active_backend().unwrap().as_str(),
        result.finalization_ms
    );
}

#[test]
#[ignore = "requires verified target/ggml-base.bin and target/dictation.pcm"]
fn verified_fixture_supports_cpu_preference_and_unavailable_gpu_fallback() {
    if std::env::var_os(CPU_FALLBACK_CHILD).is_some() {
        run_whisper_cpu_fallback_fixture();
        return;
    }
    let model_path = fixture_model();
    let samples = read_pcm(&fixture_clip());
    let mut native = WhisperEngine::new(fixture_target());
    native
        .load_model(EngineModel::WhisperBase)
        .expect("load fixture through default backend");
    let expected = if cfg!(feature = "whisper-metal")
        && transcribe_cpp::backend_available(transcribe_cpp::Backend::Metal)
    {
        ComputeBackend::Metal
    } else {
        ComputeBackend::Cpu
    };
    assert_eq!(native.active_backend(), Some(expected));
    let default_baseline = direct_whisper_baseline_with_backend(
        &model_path,
        &samples,
        "en",
        if expected == ComputeBackend::Metal {
            transcribe_cpp::Backend::Metal
        } else {
            transcribe_cpp::Backend::Cpu
        },
    );
    let result = native
        .transcribe(
            TranscriptionRequest::new(EngineModel::WhisperBase, false)
                .with_language(voxa_speech_engine::LanguageHint::code("en").unwrap()),
            &samples,
        )
        .expect("default backend transcription");
    assert_eq!(result.text, default_baseline);
    eprintln!(
        "whisper default active_backend={} finalization_ms={}",
        expected.as_str(),
        result.finalization_ms
    );

    let cpu_baseline = direct_whisper_baseline_with_backend(
        &model_path,
        &samples,
        "en",
        transcribe_cpp::Backend::Cpu,
    );
    let dir = TempDir::new("cpu-preference");
    link_or_copy(&model_path, &dir.path().join(WHISPER_BASE_FILE));
    let mut cpu = WhisperEngine::new(dir.path()).with_backend_preference(BackendPreference::Cpu);
    cpu.load_model(EngineModel::WhisperBase)
        .expect("load Whisper on CPU");
    assert_eq!(cpu.active_backend(), Some(ComputeBackend::Cpu));
    let result = cpu
        .transcribe(
            TranscriptionRequest::new(EngineModel::WhisperBase, false)
                .with_language(voxa_speech_engine::LanguageHint::code("en").unwrap()),
            &samples,
        )
        .expect("CPU transcription");
    assert_eq!(result.text, cpu_baseline);

    let status = Process::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "verified_fixture_supports_cpu_preference_and_unavailable_gpu_fallback",
            "--nocapture",
        ])
        .env("TRANSCRIBE_BACKENDS", "cpu")
        .env(CPU_FALLBACK_CHILD, "1")
        .status()
        .unwrap();
    assert!(status.success(), "CPU fallback child failed: {status:?}");
}

#[cfg(unix)]
fn measure_whisper_worker(
    dir: &Path,
    backend: Option<&str>,
    samples: &[i16],
    baseline: &str,
) -> (u64, u64, u64) {
    let mut worker = InteractiveWorker::spawn_with_backend(dir, backend);
    let monitor = RssMonitor::start(worker.pid());
    let started = Instant::now();
    worker.load_ready(id(1), whisper_base());
    let load_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    // Warm up lazily compiled Metal pipelines before timing the finalization.
    let (text, _) = worker.transcribe_and_measure(id(2), whisper_base(), samples);
    assert_eq!(text, baseline);
    let (text, finalization_ms) = worker.transcribe_and_measure(id(3), whisper_base(), samples);
    assert_eq!(text, baseline);
    let peak_rss_kb = monitor.finish();
    worker.unload(id(4));
    let stderr = worker.finish();
    assert!(
        !stderr
            .windows(dir.to_str().unwrap().len())
            .any(|window| window == dir.to_str().unwrap().as_bytes()),
        "worker diagnostics must not contain the models path"
    );
    (load_ms, finalization_ms, peak_rss_kb)
}

#[cfg(unix)]
#[test]
#[ignore = "requires verified target/ggml-base.bin and target/dictation.pcm"]
fn metal_fixture_records_latency_memory_and_cpu_fallback() {
    let model_path = fixture_model();
    let samples = read_pcm(&fixture_clip());
    let dir = TempDir::new("metal-validation");
    link_or_copy(&model_path, &dir.path().join(WHISPER_BASE_FILE));
    let metal_expected = cfg!(feature = "whisper-metal")
        && transcribe_cpp::backend_available(transcribe_cpp::Backend::Metal);
    let default_baseline = direct_whisper_baseline_with_backend(
        &model_path,
        &samples,
        "en",
        if metal_expected {
            transcribe_cpp::Backend::Metal
        } else {
            transcribe_cpp::Backend::Cpu
        },
    );
    let (load_ms, finalization_ms, rss_kb) =
        measure_whisper_worker(dir.path(), None, &samples, &default_baseline);
    let cpu_baseline = direct_whisper_baseline_with_backend(
        &model_path,
        &samples,
        "en",
        transcribe_cpp::Backend::Cpu,
    );
    let (cpu_load_ms, cpu_finalization_ms, cpu_rss_kb) =
        measure_whisper_worker(dir.path(), Some("cpu"), &samples, &cpu_baseline);
    eprintln!(
        "whisper validation backend={} load_ms={} finalization_ms={} peak_rss_mb={:.1} \
         cpu_load_ms={} cpu_finalization_ms={} cpu_peak_rss_mb={:.1}",
        if metal_expected { "metal" } else { "cpu" },
        load_ms,
        finalization_ms,
        rss_kb as f64 / 1024.0,
        cpu_load_ms,
        cpu_finalization_ms,
        cpu_rss_kb as f64 / 1024.0,
    );
    assert!(rss_kb > 0 && cpu_rss_kb > 0);
}

#[test]
#[ignore = "requires verified target/ggml-base.bin and target/dictation.pcm"]
fn repeated_model_switching_measures_loads_and_preserves_active_session() {
    let model_path = fixture_model();
    let samples = read_pcm(&fixture_clip());
    let baseline = direct_whisper_baseline(&model_path, &samples, "en");
    let dir = TempDir::new("switching");
    link_or_copy(&model_path, &dir.path().join(WHISPER_BASE_FILE));
    let custom_model = ModelSpec::CustomGguf {
        path: ModelPath::new(model_path.to_str().unwrap()).unwrap(),
    };
    let mut worker = InteractiveWorker::spawn(dir.path());
    let mut total = Duration::ZERO;
    let mut slowest = Duration::ZERO;
    const CYCLES: u64 = 8;
    for cycle in 0..CYCLES {
        let model = if cycle % 2 == 0 {
            whisper_base()
        } else {
            custom_model.clone()
        };
        let load_id = id(10 + cycle * 2);
        let transcribe_id = id(11 + cycle * 2);
        let started = Instant::now();
        worker.load_ready(load_id, model.clone());
        let elapsed = started.elapsed();
        total += elapsed;
        slowest = slowest.max(elapsed);
        worker.transcribe_and_expect(transcribe_id, model, &samples, &baseline);
    }

    worker.load_ready(id(100), whisper_base());
    worker.send(&Command::BeginAudio {
        request_id: id(101),
        model: whisper_base(),
        session_id: 9,
        format: AudioFormat::CANONICAL,
        options: RecognitionOptions {
            live_preview: false,
            language: LanguageHint::new("en").unwrap(),
            vocabulary: Vec::new(),
        },
    });
    worker.expect(Event::AudioAccepted {
        request_id: id(101),
        format: AudioFormat::CANONICAL,
    });
    worker.send(&Command::LoadModel {
        request_id: id(102),
        model: custom_model.clone(),
        unload_after_minutes: None,
    });
    worker.expect(Event::Error {
        request_id: id(102),
        error: TerminalError::NotReady,
    });
    worker.send(&Command::UnloadModel {
        request_id: id(103),
    });
    worker.expect(Event::Error {
        request_id: id(103),
        error: TerminalError::NotReady,
    });
    let chunks = samples.len().div_ceil(MAX_CHUNK_SAMPLES as usize) as u32;
    for (index, chunk) in samples.chunks(MAX_CHUNK_SAMPLES as usize).enumerate() {
        let sequence = index as u32 + 1;
        write_audio(&mut worker.stdin, id(101), sequence, chunk).unwrap();
        worker.expect(Event::AudioAck {
            request_id: id(101),
            sequence,
            samples: chunk.len() as u32,
        });
    }
    worker.send(&Command::EndAudio {
        request_id: id(101),
        last_sequence: chunks,
    });
    let Event::Final { text, model, .. } = worker.next_event() else {
        panic!("expected Final after EndAudio");
    };
    assert_eq!(text, baseline);
    assert_eq!(model, whisper_base());
    worker.load_ready(id(104), custom_model.clone());
    worker.unload(id(105));
    let stderr = worker.finish();
    let stderr = String::from_utf8_lossy(&stderr);
    assert!(!stderr.contains(dir.path().to_str().unwrap()), "{stderr}");
    eprintln!(
        "whisper repeated switching cycles={CYCLES} total_load_ms={} average_load_ms={:.1} slowest_load_ms={}",
        total.as_millis(),
        total.as_millis() as f64 / CYCLES as f64,
        slowest.as_millis(),
    );
}

struct TimedReader {
    segments: VecDeque<(Duration, Vec<u8>)>,
    current: Cursor<Vec<u8>>,
}

impl TimedReader {
    fn new(segments: Vec<(Duration, Vec<u8>)>) -> Self {
        Self {
            segments: segments.into(),
            current: Cursor::new(Vec::new()),
        }
    }
}

impl Read for TimedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let read = self.current.read(buf)?;
            if read > 0 {
                return Ok(read);
            }
            let Some((delay, bytes)) = self.segments.pop_front() else {
                return Ok(0);
            };
            thread::sleep(delay);
            self.current = Cursor::new(bytes);
        }
    }
}

#[test]
#[ignore = "requires verified target/ggml-base.bin and target/dictation.pcm"]
fn whisper_loop_idle_timer_waits_for_active_decode() {
    let model_path = fixture_model();
    let samples = read_pcm(&fixture_clip());
    let baseline = direct_whisper_baseline(&model_path, &samples, "en");
    let dir = TempDir::new("whisper-idle");
    link_or_copy(&model_path, &dir.path().join(WHISPER_BASE_FILE));

    let mut first = Vec::new();
    write_client_hello(&mut first, &ClientHello::new("whisper-idle").unwrap()).unwrap();
    write_load_with_timeout(&mut first, id(1), whisper_base(), Some(1));
    write_command(
        &mut first,
        &Command::BeginAudio {
            request_id: id(2),
            model: whisper_base(),
            session_id: 7,
            format: AudioFormat::CANONICAL,
            options: RecognitionOptions {
                live_preview: false,
                language: LanguageHint::new("en").unwrap(),
                vocabulary: Vec::new(),
            },
        },
    )
    .unwrap();
    write_audio(&mut first, id(2), 1, &samples).unwrap();
    let mut end = Vec::new();
    write_command(
        &mut end,
        &Command::EndAudio {
            request_id: id(2),
            last_sequence: 1,
        },
    )
    .unwrap();
    let reader = TimedReader::new(vec![
        (Duration::ZERO, first),
        (Duration::from_millis(140), end),
        (Duration::from_millis(900), Vec::new()),
    ]);
    let mut output = Vec::new();
    serve_whisper_with_preference_and_idle_minute(
        reader,
        &mut output,
        Some(dir.path()),
        BackendPreference::Auto,
        Duration::from_millis(60),
    )
    .unwrap();
    let events = worker_events(&output);
    let final_index = events
        .iter()
        .position(|event| {
            matches!(event, Event::Final { request_id, text, .. }
                if *request_id == id(2) && text == &baseline)
        })
        .unwrap_or_else(|| panic!("whisper final missing: {events:?} baseline={baseline:?}"));
    let unload_index = events
        .iter()
        .position(|event| {
            *event
                == Event::ModelUnloaded {
                    request_id: RequestId::IDLE_UNLOAD,
                }
        })
        .expect("whisper idle unload missing");
    assert!(
        unload_index > final_index,
        "active decode unloaded early: {events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::ModelUnloaded { .. }))
            .count(),
        1
    );
}

#[test]
#[ignore = "requires verified target/ggml-base.bin"]
fn wrong_builtin_and_unsupported_language_are_rejected_before_audio() {
    let dir = TempDir::new("identity");
    link_or_copy(&fixture_model(), &dir.path().join("ggml-small.bin"));
    link_or_copy(&fixture_model(), &dir.path().join(WHISPER_BASE_FILE));
    let mut worker = InteractiveWorker::spawn(dir.path());
    worker.load_missing(id(1), ModelSpec::WhisperSmall);
    worker.load_ready(id(2), whisper_base());
    worker.send(&Command::BeginAudio {
        request_id: id(3),
        model: whisper_base(),
        session_id: 7,
        format: AudioFormat::CANONICAL,
        options: RecognitionOptions {
            live_preview: false,
            language: LanguageHint::new("zz").unwrap(),
            vocabulary: Vec::new(),
        },
    });
    worker.expect(Event::Error {
        request_id: id(3),
        error: TerminalError::TranscriptionFailed,
    });
    worker.unload(id(4));
    worker.finish();
}

#[test]
#[ignore = "requires verified target/ggml-base.bin and synthetic reference PCM"]
fn cancel_during_decode_suppresses_final_and_keeps_model_ready() {
    let samples = read_pcm(&fixture_clip());
    let baseline = direct_whisper_baseline(&fixture_model(), &samples, "en");
    let mut worker = InteractiveWorker::spawn(&fixture_target());
    worker.load_ready(id(1), whisper_base());
    let audio = samples.repeat(12);
    let count = write_audio_transcription(&mut worker.stdin, id(2), whisper_base(), &audio, "en");
    worker.expect(Event::AudioAccepted {
        request_id: id(2),
        format: AudioFormat::CANONICAL,
    });
    for (i, chunk) in audio.chunks(MAX_CHUNK_SAMPLES as usize).enumerate() {
        worker.expect(Event::AudioAck {
            request_id: id(2),
            sequence: i as u32 + 1,
            samples: chunk.len() as u32,
        });
    }
    assert!(count > 0);
    // Pong after EndAudio proves the command loop is responsive mid-decode.
    worker.send(&Command::Ping { request_id: id(3) });
    worker.expect(Event::Pong { request_id: id(3) });
    worker.send(&Command::Cancel { request_id: id(2) });
    worker.expect(Event::Cancelled { request_id: id(2) });
    worker.transcribe_and_expect(id(4), whisper_base(), &samples, &baseline);
    worker.finish();
}
