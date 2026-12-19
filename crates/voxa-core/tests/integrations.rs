use std::{
    fs,
    io::Cursor,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc, Barrier,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use voxa_core::{
    Frame, ImportAudioChunk, ImportAudioInfo, ImportAudioSource, ImportBackend, ImportBackendError,
    ImportBackendEvent, ImportBackendRequest, ImportError, ImportId, ModelSelection,
    integrations::{
        AccessPolicy, CLI_HELP, CleanupOutput, CliOutcome, HttpRequest, IntegrationBackend,
        IntegrationError, IntegrationService, IntegrationWorkflowConfig, JsonValue, MeetingOutput,
        MeetingTurn, ServiceLimits, TranscribeOptions, parse_json_str, validate_loopback_addr,
    },
    workflow::{OutputMode, Workflow, parse_rules},
};

struct TempFixtureDir {
    root: PathBuf,
    outside: PathBuf,
}

impl TempFixtureDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "voxa-integrations-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let root = base.join("shared");
        let outside = base.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("sample.wav"), b"RIFFfakewav").unwrap();
        fs::write(root.join("spanish.m4a"), b"fakem4a").unwrap();
        fs::write(root.join("meeting.wav"), b"RIFFmeeting").unwrap();
        fs::write(root.join("notes.txt"), b"not audio").unwrap();
        fs::write(outside.join("secret.wav"), b"RIFFoutside").unwrap();
        Self { root, outside }
    }
}

impl Drop for TempFixtureDir {
    fn drop(&mut self) {
        if let Some(base) = self.root.parent() {
            let _ = fs::remove_dir_all(base);
        }
    }
}

struct FakeAudioSource {
    info: ImportAudioInfo,
    emitted: bool,
}

impl FakeAudioSource {
    fn one_second() -> Self {
        Self {
            info: ImportAudioInfo {
                total_input_frames: 16_000,
                total_input_bytes: 32_000,
                duration: Duration::from_secs(1),
            },
            emitted: false,
        }
    }
}

impl ImportAudioSource for FakeAudioSource {
    fn info(&self) -> ImportAudioInfo {
        self.info
    }

    fn next_chunk(
        &mut self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<ImportAudioChunk>, ImportError> {
        if cancelled() {
            return Err(ImportError::Cancelled);
        }
        if self.emitted {
            return Ok(None);
        }
        self.emitted = true;
        Ok(Some(ImportAudioChunk {
            frames: vec![Frame {
                data: [120; 640],
                len: 640,
            }],
            input_bytes_read: self.info.total_input_bytes,
            input_frames_processed: self.info.total_input_frames,
            output_samples: 640,
            processed_duration: self.info.duration,
            clipped_samples: 0,
            audio_complete: true,
        }))
    }
}

#[derive(Clone, Copy)]
enum WorkerMode {
    Healthy,
    Unavailable,
    DisconnectedMidStream,
    Timeout,
    ModelRejected,
}

struct FakeImportBackend {
    mode: WorkerMode,
    delay: Duration,
    transcript: String,
    language: Option<String>,
    active_counter: Arc<AtomicUsize>,
    peak_counter: Arc<AtomicUsize>,
    request_started: bool,
    chunks_received: usize,
}

impl ImportBackend for FakeImportBackend {
    fn begin_audio(&mut self, request: ImportBackendRequest) -> Result<(), ImportBackendError> {
        let current = self.active_counter.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak_counter.fetch_max(current, Ordering::SeqCst);
        self.request_started = true;
        if !self.delay.is_zero() {
            thread::sleep(self.delay);
        }
        if let Some(lang) = request.language {
            self.language = Some(lang);
        }
        match self.mode {
            WorkerMode::Unavailable => Err(ImportBackendError::Unavailable),
            WorkerMode::ModelRejected => Err(ImportBackendError::Rejected),
            _ => Ok(()),
        }
    }

    fn send_audio(&mut self, _import: ImportId, samples: &[i16]) -> Result<(), ImportBackendError> {
        self.chunks_received += samples.len();
        if matches!(self.mode, WorkerMode::DisconnectedMidStream) {
            return Err(ImportBackendError::Disconnected);
        }
        Ok(())
    }

    fn end_audio(&mut self, _import: ImportId) -> Result<(), ImportBackendError> {
        Ok(())
    }

    fn next_event(
        &mut self,
        _import: ImportId,
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<ImportBackendEvent, ImportBackendError> {
        if matches!(self.mode, WorkerMode::Timeout) {
            return Err(ImportBackendError::Timeout);
        }
        Ok(ImportBackendEvent::Final {
            text: self.transcript.clone(),
            language: self.language.clone(),
            finalization: Duration::from_millis(12),
        })
    }

    fn cancel_audio(&mut self, _import: ImportId) {}
}

impl Drop for FakeImportBackend {
    fn drop(&mut self) {
        if self.request_started {
            self.active_counter.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

struct TestBackend {
    mode: WorkerMode,
    ready: AtomicBool,
    delay: Duration,
    open_calls: AtomicUsize,
    cleanup_calls: AtomicUsize,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl TestBackend {
    fn healthy() -> Self {
        Self {
            mode: WorkerMode::Healthy,
            ready: AtomicBool::new(true),
            delay: Duration::ZERO,
            open_calls: AtomicUsize::new(0),
            cleanup_calls: AtomicUsize::new(0),
            active: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn with_mode(mode: WorkerMode) -> Self {
        let ready = matches!(mode, WorkerMode::Healthy);
        Self {
            mode,
            ready: AtomicBool::new(ready),
            delay: Duration::ZERO,
            open_calls: AtomicUsize::new(0),
            cleanup_calls: AtomicUsize::new(0),
            active: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

impl IntegrationBackend for TestBackend {
    fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    fn cleanup(&self, text: &str) -> Result<CleanupOutput, IntegrationError> {
        self.cleanup_calls.fetch_add(1, Ordering::SeqCst);
        if matches!(self.mode, WorkerMode::Unavailable) {
            return Err(IntegrationError::WorkerUnavailable);
        }
        let cleaned = text.replace(" question mark", "?").replace("voxa", "Voxa");
        Ok(CleanupOutput {
            text: cleaned,
            model_used: true,
        })
    }

    fn open_audio_source(
        &self,
        _path: &Path,
    ) -> Result<Box<dyn ImportAudioSource>, IntegrationError> {
        self.open_calls.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeAudioSource::one_second()))
    }

    fn create_import_backend(&self) -> Result<Box<dyn ImportBackend>, IntegrationError> {
        Ok(Box::new(FakeImportBackend {
            mode: self.mode,
            delay: self.delay,
            transcript: "we ship voxa monday question mark".to_owned(),
            language: Some("en".to_owned()),
            active_counter: self.active.clone(),
            peak_counter: self.peak.clone(),
            request_started: false,
            chunks_received: 0,
        }))
    }

    fn transcribe_meeting(
        &self,
        _path: &Path,
        options: &TranscribeOptions,
        speakers: bool,
    ) -> Result<MeetingOutput, IntegrationError> {
        self.open_calls.fetch_add(1, Ordering::SeqCst);
        match self.mode {
            WorkerMode::Unavailable => return Err(IntegrationError::WorkerUnavailable),
            WorkerMode::DisconnectedMidStream => return Err(IntegrationError::WorkerDisconnected),
            WorkerMode::Timeout => return Err(IntegrationError::WorkerTimeout),
            WorkerMode::ModelRejected => return Err(IntegrationError::ModelUnavailable),
            WorkerMode::Healthy => {}
        }
        assert!(matches!(
            options.model,
            ModelSelection::ParakeetUnifiedEnglish
                | ModelSelection::WhisperBase
                | ModelSelection::WhisperSmall
        ));
        Ok(MeetingOutput {
            turns: vec![
                MeetingTurn {
                    start_ms: 0,
                    speaker: speakers.then_some(1),
                    text: "We decided to launch Monday.".to_owned(),
                },
                MeetingTurn {
                    start_ms: 1500,
                    speaker: speakers.then_some(2),
                    text: "I will email the team.".to_owned(),
                },
            ],
            summary: String::new(),
            seconds: 2.5,
        })
    }
}

fn http_raw(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Vec<u8> {
    let mut raw = format!("{method} {path} HTTP/1.1\r\n");
    let mut has_length = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("Content-Length") {
            has_length = true;
        }
        raw.push_str(&format!("{k}: {v}\r\n"));
    }
    if method == "POST" && !has_length {
        raw.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    raw.push_str("\r\n");
    raw.push_str(body);
    raw.into_bytes()
}

struct SplitStream {
    input: Cursor<Vec<u8>>,
    output: Vec<u8>,
}

impl SplitStream {
    fn new(input: Vec<u8>) -> Self {
        Self {
            input: Cursor::new(input),
            output: Vec::new(),
        }
    }
}

impl std::io::Read for SplitStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.input.read(buf)
    }
}

impl std::io::Write for SplitStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.output.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn successful_transcription_and_workflows_across_cli_http_and_mcp() {
    let fixture = TempFixtureDir::new("success");
    let workflow = IntegrationWorkflowConfig {
        mode: OutputMode::Clean,
        workflow: Workflow {
            rules: "monday => Monday".to_owned(),
            format: "[Voxa] {text}".to_owned(),
            ..Workflow::default()
        },
        dictionary: parse_rules("Voxa", true).unwrap(),
    };
    let service = IntegrationService::new(TestBackend::healthy(), Some(fixture.root.clone()))
        .unwrap()
        .with_workflow(workflow);

    // 1. CLI: help, summarize (arg & stdin), cleanup, transcribe, meeting
    let mut empty = Cursor::new(Vec::<u8>::new());
    assert_eq!(
        service.execute_cli(&["--help".into()], &mut empty).unwrap(),
        CliOutcome::Help(CLI_HELP)
    );
    let CliOutcome::Json(sum_json) = service
        .execute_cli(
            &["summarize".into(), "We agreed to wait.".into()],
            &mut empty,
        )
        .unwrap()
    else {
        panic!("expected JSON");
    };
    let sum = parse_json_str(&sum_json).unwrap();
    assert!(
        sum.get("summary")
            .and_then(JsonValue::as_str)
            .unwrap()
            .contains("Decisions")
    );

    let mut stdin_text = Cursor::new(b"We decided to ship. I will call Chris.".to_vec());
    let CliOutcome::Json(stdin_sum_json) = service
        .execute_cli(&["summarize".into(), "-".into()], &mut stdin_text)
        .unwrap()
    else {
        panic!("expected JSON");
    };
    let stdin_sum = parse_json_str(&stdin_sum_json).unwrap();
    let summary_text = stdin_sum
        .get("summary")
        .and_then(JsonValue::as_str)
        .unwrap();
    assert!(summary_text.contains("Decisions") && summary_text.contains("Follow-ups"));

    let CliOutcome::Json(tr_json) = service
        .execute_cli(
            &[
                "transcribe".into(),
                fixture
                    .root
                    .join("sample.wav")
                    .to_string_lossy()
                    .into_owned(),
                "parakeet".into(),
                "en".into(),
            ],
            &mut empty,
        )
        .unwrap()
    else {
        panic!("expected JSON");
    };
    let tr = parse_json_str(&tr_json).unwrap();
    assert_eq!(
        tr.get("text").and_then(JsonValue::as_str),
        Some("[Voxa] we ship Voxa Monday?")
    );
    assert_eq!(
        tr.get("raw").and_then(JsonValue::as_str),
        Some("we ship voxa monday question mark")
    );
    assert_eq!(tr.get("language").and_then(JsonValue::as_str), Some("en"));
    assert_eq!(tr.get("seconds").and_then(JsonValue::as_f64), Some(1.0));

    // 2. HTTP: health, transcribe, cleanup, summarize, meeting
    let mut stream = SplitStream::new(http_raw("GET", "/v1/health", &[("Host", "localhost")], ""));
    let health = service.handle_http_stream(&mut stream).unwrap();
    assert_eq!(health.status_code, 200);
    let health_json = parse_json_str(&health.body).unwrap();
    assert_eq!(
        health_json.get("ready").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        health_json.get("audio").and_then(JsonValue::as_bool),
        Some(true)
    );

    let mut stream = SplitStream::new(http_raw(
        "POST",
        "/v1/transcribe",
        &[("Host", "localhost")],
        r#"{"file":"sample.wav","model":"base","language":"auto"}"#,
    ));
    let http_tr = service.handle_http_stream(&mut stream).unwrap();
    assert_eq!(http_tr.status_code, 200);
    let http_tr_json = parse_json_str(&http_tr.body).unwrap();
    assert_eq!(
        http_tr_json.get("text").and_then(JsonValue::as_str),
        Some("[Voxa] we ship Voxa Monday?")
    );

    let mut stream = SplitStream::new(http_raw(
        "POST",
        "/v1/meeting",
        &[("Host", "localhost")],
        r#"{"file":"meeting.wav","speakers":true}"#,
    ));
    let http_meeting = service.handle_http_stream(&mut stream).unwrap();
    assert_eq!(http_meeting.status_code, 200);
    let meeting_json = parse_json_str(&http_meeting.body).unwrap();
    assert_eq!(
        meeting_json
            .get("turns")
            .and_then(JsonValue::as_array)
            .unwrap()
            .len(),
        2
    );
    let meeting_summary = meeting_json
        .get("summary")
        .and_then(JsonValue::as_str)
        .unwrap();
    assert!(meeting_summary.contains("Decisions") && meeting_summary.contains("Follow-ups"));

    // 3. MCP: full JSON-RPC session
    let mcp_input = concat!(
        r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"cleanup","arguments":{"text":"ready question mark"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"transcribe","arguments":{"file":"sample.wav"}}}"#,
        "\n",
    );
    let mut mcp_output = Vec::new();
    service
        .serve_mcp(Cursor::new(mcp_input.as_bytes()), &mut mcp_output)
        .unwrap();
    let lines: Vec<&str> = std::str::from_utf8(&mcp_output).unwrap().lines().collect();
    // Notification produces no reply, so 5 replies for 6 messages.
    assert_eq!(lines.len(), 5);
    let init = parse_json_str(lines[0]).unwrap();
    assert_eq!(
        init.get("result")
            .and_then(|r| r.get("protocolVersion"))
            .and_then(JsonValue::as_str),
        Some("2025-06-18")
    );
    let tools = parse_json_str(lines[2]).unwrap();
    assert_eq!(
        tools
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(JsonValue::as_array)
            .unwrap()
            .len(),
        4
    );
    let mcp_tr = parse_json_str(lines[4]).unwrap();
    assert_eq!(
        mcp_tr
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    let inner_text = mcp_tr
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(JsonValue::as_array)
        .unwrap()[0]
        .get("text")
        .and_then(JsonValue::as_str)
        .unwrap();
    assert!(inner_text.contains("[Voxa] we ship Voxa Monday?"));
}

#[test]
fn invalid_inputs_and_local_access_controls_are_rejected() {
    let fixture = TempFixtureDir::new("invalid");
    let token = "secret-local-token-xyz";
    let service = IntegrationService::new(TestBackend::healthy(), Some(fixture.root.clone()))
        .unwrap()
        .with_access_policy(AccessPolicy::loopback_with_token(token))
        .with_limits(ServiceLimits {
            max_body_bytes: 256,
            ..ServiceLimits::default()
        });

    // Loopback bind validation
    assert!(validate_loopback_addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).is_ok());
    assert!(validate_loopback_addr(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0)).is_ok());
    assert_eq!(
        validate_loopback_addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8080)),
        Err(IntegrationError::NonLoopbackAddress)
    );
    assert_eq!(
        validate_loopback_addr(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
            8080
        )),
        Err(IntegrationError::NonLoopbackAddress)
    );

    // Unauthorized (missing / wrong bearer token)
    let mut s = SplitStream::new(http_raw("GET", "/v1/health", &[("Host", "localhost")], ""));
    assert_eq!(service.handle_http_stream(&mut s).unwrap().status_code, 401);

    let mut s = SplitStream::new(http_raw(
        "GET",
        "/v1/health",
        &[
            ("Host", "localhost"),
            ("Authorization", "Bearer wrong-token"),
        ],
        "",
    ));
    assert_eq!(service.handle_http_stream(&mut s).unwrap().status_code, 401);

    // Non-local Host header rejected
    let mut s = SplitStream::new(http_raw(
        "GET",
        "/v1/health",
        &[
            ("Host", "evil.example.com"),
            ("Authorization", "Bearer secret-local-token-xyz"),
        ],
        "",
    ));
    assert_eq!(service.handle_http_stream(&mut s).unwrap().status_code, 403);

    // Bad JSON, unknown route (history), wrong method, Transfer-Encoding, oversized payload
    let auth = ("Authorization", "Bearer secret-local-token-xyz");
    let host = ("Host", "localhost");

    let mut s = SplitStream::new(http_raw(
        "POST",
        "/v1/summarize",
        &[host, auth],
        "{bad json",
    ));
    assert_eq!(service.handle_http_stream(&mut s).unwrap().status_code, 400);

    let mut s = SplitStream::new(http_raw("POST", "/v1/history", &[host, auth], "{}"));
    assert_eq!(service.handle_http_stream(&mut s).unwrap().status_code, 400);

    let mut s = SplitStream::new(http_raw("GET", "/v1/summarize", &[host, auth], ""));
    assert_eq!(service.handle_http_stream(&mut s).unwrap().status_code, 400);

    let mut s = SplitStream::new(http_raw(
        "POST",
        "/v1/summarize",
        &[host, auth, ("Transfer-Encoding", "chunked")],
        r#"{"text":"hi"}"#,
    ));
    assert_eq!(service.handle_http_stream(&mut s).unwrap().status_code, 400);

    let oversized = format!(r#"{{"text":"{}"}}"#, "a".repeat(300));
    let mut s = SplitStream::new(http_raw("POST", "/v1/summarize", &[host, auth], &oversized));
    assert_eq!(service.handle_http_stream(&mut s).unwrap().status_code, 413);

    // Path traversal, symlink escape, non-audio extension, and invalid options fail before opening audio
    #[cfg(unix)]
    {
        let link = fixture.root.join("escape.wav");
        std::os::unix::fs::symlink(fixture.outside.join("secret.wav"), &link).unwrap();
        let mut s = SplitStream::new(http_raw(
            "POST",
            "/v1/transcribe",
            &[host, auth],
            r#"{"file":"escape.wav"}"#,
        ));
        assert_eq!(service.handle_http_stream(&mut s).unwrap().status_code, 400);
    }
    #[cfg(not(unix))]
    let _ = &fixture.outside;

    let mut s = SplitStream::new(http_raw(
        "POST",
        "/v1/transcribe",
        &[host, auth],
        r#"{"file":"../outside/secret.wav"}"#,
    ));
    assert_eq!(service.handle_http_stream(&mut s).unwrap().status_code, 400);

    let mut s = SplitStream::new(http_raw(
        "POST",
        "/v1/transcribe",
        &[host, auth],
        r#"{"file":"notes.txt"}"#,
    ));
    assert_eq!(service.handle_http_stream(&mut s).unwrap().status_code, 400);

    for bad_args in [
        r#"{"file":"sample.wav","speakers":false}"#,
        r#"{"file":"sample.wav","model":"unknown"}"#,
        r#"{"file":"sample.wav","model":123}"#,
        r#"{"file":"sample.wav","language":"english"}"#,
        r#"{"file":"sample.wav","model":"parakeet","language":"es"}"#,
    ] {
        let mut s = SplitStream::new(http_raw("POST", "/v1/transcribe", &[host, auth], bad_args));
        assert_eq!(service.handle_http_stream(&mut s).unwrap().status_code, 400);
    }
    assert_eq!(service.backend().open_calls.load(Ordering::SeqCst), 0);

    // Restricted MCP (no audio_dir) hides audio tools and rejects transcribe
    let text_only = IntegrationService::new(TestBackend::healthy(), None).unwrap();
    let list_reply = parse_json_str(
        &text_only
            .handle_mcp_line(br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        list_reply
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(JsonValue::as_array)
            .unwrap()
            .len(),
        2
    );
    let bad_parse =
        parse_json_str(&text_only.handle_mcp_line(b"{not-json").unwrap().unwrap()).unwrap();
    assert_eq!(
        bad_parse
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32700)
    );
    let unknown_method = parse_json_str(
        &text_only
            .handle_mcp_line(br#"{"jsonrpc":"2.0","id":2,"method":"history/list"}"#)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        unknown_method
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32601)
    );
    let audio_disabled = parse_json_str(
        &text_only
            .handle_mcp_line(
                br#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"transcribe","arguments":{"file":"sample.wav"}}}"#,
            )
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        audio_disabled
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
}

#[test]
fn concurrent_calls_complete_cleanly_within_concurrency_bound() {
    let fixture = TempFixtureDir::new("concurrent");
    let backend = TestBackend::healthy().with_delay(Duration::from_millis(25));
    let peak_ref = backend.peak.clone();
    let service = Arc::new(
        IntegrationService::new(backend, Some(fixture.root.clone()))
            .unwrap()
            .with_limits(ServiceLimits {
                max_concurrent: 3,
                max_queued: 32,
                max_body_bytes: 1024 * 1024,
                queue_timeout: Duration::from_secs(5),
            }),
    );

    let total_threads = 9;
    let barrier = Arc::new(Barrier::new(total_threads));
    let mut handles = Vec::with_capacity(total_threads);

    for idx in 0..total_threads {
        let svc = service.clone();
        let bar = barrier.clone();
        handles.push(thread::spawn(move || {
            bar.wait();
            match idx % 3 {
                0 => {
                    let mut stream = SplitStream::new(http_raw(
                        "POST",
                        "/v1/transcribe",
                        &[("Host", "localhost")],
                        r#"{"file":"sample.wav"}"#,
                    ));
                    let resp = svc.handle_http_stream(&mut stream).unwrap();
                    assert_eq!(resp.status_code, 200);
                    let parsed = parse_json_str(&resp.body).unwrap();
                    assert_eq!(
                        parsed.get("text").and_then(JsonValue::as_str),
                        Some("we ship Voxa monday?")
                    );
                }
                1 => {
                    let reply = svc
                        .handle_mcp_line(
                            br#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"transcribe","arguments":{"file":"sample.wav"}}}"#,
                        )
                        .unwrap()
                        .unwrap();
                    let parsed = parse_json_str(&reply).unwrap();
                    assert_eq!(
                        parsed
                            .get("result")
                            .and_then(|r| r.get("isError"))
                            .and_then(JsonValue::as_bool),
                        Some(false)
                    );
                }
                _ => {
                    let mut stream = SplitStream::new(http_raw(
                        "GET",
                        "/v1/health",
                        &[("Host", "localhost")],
                        "",
                    ));
                    let resp = svc.handle_http_stream(&mut stream).unwrap();
                    assert_eq!(resp.status_code, 200);
                }
            }
        }));
    }

    for handle in handles {
        handle.join().unwrap();
    }
    let observed_peak = peak_ref.load(Ordering::SeqCst);
    assert!(
        (1..=3).contains(&observed_peak),
        "expected peak concurrency in 1..=3, got {observed_peak}"
    );
}

#[test]
fn unavailable_disconnected_and_timed_out_worker_return_safe_errors() {
    let fixture = TempFixtureDir::new("unavailable");

    for (mode, expected_msg) in [
        (WorkerMode::Unavailable, "Speech worker unavailable"),
        (
            WorkerMode::DisconnectedMidStream,
            "Speech worker disconnected",
        ),
        (WorkerMode::Timeout, "Speech worker timed out"),
        (WorkerMode::ModelRejected, "Speech model unavailable"),
    ] {
        let service =
            IntegrationService::new(TestBackend::with_mode(mode), Some(fixture.root.clone()))
                .unwrap();

        // Health reflects worker readiness
        let mut h = SplitStream::new(http_raw("GET", "/v1/health", &[("Host", "localhost")], ""));
        let health = service.handle_http_stream(&mut h).unwrap();
        assert_eq!(health.status_code, 200);
        let health_json = parse_json_str(&health.body).unwrap();
        assert_eq!(
            health_json.get("ready").and_then(JsonValue::as_bool),
            Some(false)
        );

        // HTTP returns 503 with safe error
        let mut s = SplitStream::new(http_raw(
            "POST",
            "/v1/transcribe",
            &[("Host", "localhost")],
            r#"{"file":"sample.wav"}"#,
        ));
        let resp = service.handle_http_stream(&mut s).unwrap();
        assert_eq!(resp.status_code, 503);
        let parsed = parse_json_str(&resp.body).unwrap();
        assert_eq!(
            parsed.get("error").and_then(JsonValue::as_str),
            Some(expected_msg)
        );

        // MCP returns isError: true with safe message
        let mcp = parse_json_str(
            &service
                .handle_mcp_line(
                    br#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"transcribe","arguments":{"file":"sample.wav"}}}"#,
                )
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            mcp.get("result")
                .and_then(|r| r.get("isError"))
                .and_then(JsonValue::as_bool),
            Some(true)
        );
        let err_text = mcp
            .get("result")
            .and_then(|r| r.get("content"))
            .and_then(JsonValue::as_array)
            .unwrap()[0]
            .get("text")
            .and_then(JsonValue::as_str)
            .unwrap();
        assert_eq!(err_text, expected_msg);
        assert!(!err_text.contains("sample.wav"));
    }
}

#[test]
fn debug_output_redacts_tokens_transcripts_and_bodies() {
    let fixture = TempFixtureDir::new("redaction");
    let secret_token = "super-secret-bearer-token-999";
    let secret_text = "private medical note 12345";
    let policy = AccessPolicy::loopback_with_token(secret_token);
    let service = IntegrationService::new(TestBackend::healthy(), Some(fixture.root.clone()))
        .unwrap()
        .with_access_policy(policy.clone());

    assert!(!format!("{policy:?}").contains(secret_token));
    assert!(!format!("{service:?}").contains(secret_token));

    let req = HttpRequest {
        method: "POST".to_owned(),
        path: "/v1/cleanup".to_owned(),
        headers: vec![("Authorization".to_owned(), format!("Bearer {secret_token}"))],
        body: secret_text.as_bytes().to_vec(),
    };
    let req_dbg = format!("{req:?}");
    assert!(!req_dbg.contains(secret_token));
    assert!(!req_dbg.contains(secret_text));

    let resp = service.handle_http(&req);
    assert!(!format!("{resp:?}").contains(secret_text));

    let cleanup = CleanupOutput {
        text: secret_text.to_owned(),
        model_used: true,
    };
    assert!(!format!("{cleanup:?}").contains(secret_text));

    let outcome = CliOutcome::Json(secret_text.to_owned());
    assert!(!format!("{outcome:?}").contains(secret_text));
}

#[cfg(unix)]
#[test]
fn unix_socket_enforces_private_permissions_and_serves_http() {
    use std::io::{Read, Write};
    use std::os::unix::{fs::PermissionsExt, net::UnixStream};
    use voxa_core::integrations::bind_private_unix_socket;

    let fixture = TempFixtureDir::new("unix-sock");
    let sock_dir = PathBuf::from(format!("/tmp/voxa-sock-{}", std::process::id()));
    let _ = fs::remove_dir_all(&sock_dir);
    struct RemoveDir(PathBuf);
    impl Drop for RemoveDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RemoveDir(sock_dir.clone());
    let (_listener, sock_path) = bind_private_unix_socket(&sock_dir, "api.sock").unwrap();

    assert_eq!(
        fs::metadata(&sock_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // Reject a non-private directory (0755)
    let insecure_dir = PathBuf::from(format!("/tmp/voxa-insecure-{}", std::process::id()));
    let _ = fs::remove_dir_all(&insecure_dir);
    fs::create_dir_all(&insecure_dir).unwrap();
    fs::set_permissions(&insecure_dir, fs::Permissions::from_mode(0o755)).unwrap();
    let _cleanup_insecure = RemoveDir(insecure_dir.clone());
    let err = bind_private_unix_socket(&insecure_dir, "api.sock").unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

    // Serve a live HTTP/1.1 request over an OS Unix domain socket pair
    let service = Arc::new(
        IntegrationService::new(TestBackend::healthy(), Some(fixture.root.clone())).unwrap(),
    );
    let (mut client, mut server_stream) = UnixStream::pair().unwrap();
    let server_svc = service.clone();
    let server = thread::spawn(move || {
        server_svc.handle_http_stream(&mut server_stream).unwrap();
    });

    let req = http_raw(
        "POST",
        "/v1/summarize",
        &[("Host", "localhost")],
        r#"{"text":"We agreed to ship Monday. I will notify everyone."}"#,
    );
    client.write_all(&req).unwrap();
    client.shutdown(std::net::Shutdown::Write).unwrap();
    let mut raw_reply = String::new();
    client.read_to_string(&mut raw_reply).unwrap();
    server.join().unwrap();

    assert!(raw_reply.starts_with("HTTP/1.1 200 OK\r\n"));
    let (_, body) = raw_reply.split_once("\r\n\r\n").unwrap();
    let json = parse_json_str(body).unwrap();
    let summary = json.get("summary").and_then(JsonValue::as_str).unwrap();
    assert!(summary.contains("Decisions") && summary.contains("Follow-ups"));
}
