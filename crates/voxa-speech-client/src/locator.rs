//! Trusted discovery and compatibility verification for the packaged speech
//! worker executable.
//!
//! The desktop application must never locate `voxa-speech` via the current
//! working directory or an untrusted `PATH` search. [`WorkerLocator`] anchors
//! all candidate paths to the host executable's canonical directory, enforces
//! OS-specific packaging layouts, rejects symlinks that escape the trusted
//! installation root and verifies both the binary version and the framed
//! speech protocol handshake before returning a [`LocatedWorker`].

use std::{
    ffi::{OsStr, OsString},
    fmt, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};
use voxa_speech_protocol::{ClientHello, Handshake, ProtocolError, WorkerHello};
use voxa_speech_transport as transport;

/// Default timeout applied to each worker probe (`--version` and handshake).
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

const PROBE_POLL: Duration = Duration::from_millis(5);
const PROBE_SHUTDOWN_GRACE: Duration = Duration::from_millis(200);
const MAX_VERSION_OUTPUT_BYTES: usize = 1024;
const MAX_VERSION_TOKEN_BYTES: usize = 64;

/// Desktop packaging layout used to resolve the bundled speech worker relative
/// to the host application executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallLayout {
    /// macOS `.app` bundle layout:
    /// `<App>.app/Contents/MacOS/<app>` ->
    /// `<App>.app/Contents/Helpers/voxa-speech` or
    /// `<App>.app/Contents/MacOS/voxa-speech`.
    MacOs,
    /// Windows installation layout:
    /// `<install_dir>\voxa.exe` ->
    /// `<install_dir>\voxa-speech.exe`,
    /// `<install_dir>\libexec\voxa-speech.exe` or
    /// `<install_dir>\helpers\voxa-speech.exe`.
    Windows,
    /// Linux installation layout:
    /// `<prefix>/bin/voxa` ->
    /// `<prefix>/libexec/voxa/voxa-speech`,
    /// `<prefix>/lib/voxa/voxa-speech` or
    /// `<prefix>/bin/voxa-speech`.
    Linux,
}

impl InstallLayout {
    /// The packaging layout for the current compile target.
    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            Self::Linux
        }
    }

    /// Expected filename of the packaged speech worker binary for this layout.
    pub const fn worker_binary_name(self) -> &'static str {
        match self {
            Self::Windows => "voxa-speech.exe",
            Self::MacOs | Self::Linux => "voxa-speech",
        }
    }
}

/// Typed failures when locating or verifying the packaged speech worker.
///
/// Display messages are intentionally redacted: they never include filesystem
/// paths, environment values or free-form peer output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerLocatorError {
    /// No packaged worker binary was found in any trusted installation path.
    MissingBinary,
    /// A candidate existed in a trusted location but is not a regular
    /// executable file.
    NotExecutable,
    /// The host executable or resolved worker path is relative, unresolvable
    /// or escapes the trusted installation root.
    UntrustedPath,
    /// The worker binary reported a different version than expected.
    VersionMismatch {
        expected: String,
        found: Option<String>,
    },
    /// The worker's protocol handshake failed or advertised an incompatible
    /// protocol version.
    IncompatibleProtocol(ProtocolError),
    /// Probing the worker binary failed to start or exited unexpectedly.
    ProbeFailed,
    /// Probing the worker binary exceeded its timeout.
    ProbeTimedOut,
}

impl fmt::Display for WorkerLocatorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingBinary => {
                f.write_str("packaged speech worker binary was not found in trusted paths")
            }
            Self::NotExecutable => {
                f.write_str("packaged speech worker is not a regular executable file")
            }
            Self::UntrustedPath => {
                f.write_str("speech worker path is outside the trusted installation root")
            }
            Self::VersionMismatch {
                expected,
                found: Some(found),
            } => write!(
                f,
                "speech worker version mismatch: expected {expected}, found {found}"
            ),
            Self::VersionMismatch {
                expected,
                found: None,
            } => write!(
                f,
                "speech worker version mismatch: expected {expected}, worker reported an invalid version"
            ),
            Self::IncompatibleProtocol(error) => fmt::Display::fmt(error, f),
            Self::ProbeFailed => f.write_str("failed to probe packaged speech worker"),
            Self::ProbeTimedOut => f.write_str("packaged speech worker probe timed out"),
        }
    }
}

impl std::error::Error for WorkerLocatorError {}

/// A packaged speech worker executable resolved from a trusted installation
/// path and optionally verified for version and protocol compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedWorker {
    path: PathBuf,
    layout: InstallLayout,
    worker_version: Option<String>,
    protocol_version: Option<u16>,
    extra_args: Vec<OsString>,
}

impl LocatedWorker {
    /// Canonical path to the packaged worker executable.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Packaging layout used to resolve this worker.
    pub const fn layout(&self) -> InstallLayout {
        self.layout
    }

    /// Worker binary version confirmed during verification, if probed.
    pub fn worker_version(&self) -> Option<&str> {
        self.worker_version.as_deref()
    }

    /// Speech protocol version confirmed during handshake verification, if
    /// probed.
    pub const fn protocol_version(&self) -> Option<u16> {
        self.protocol_version
    }

    /// Build a [`Command`] targeting the resolved absolute worker binary path
    /// directly without invoking a shell.
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.path);
        command.args(&self.extra_args);
        command
    }
}

/// Resolves and verifies the packaged `voxa-speech` binary from trusted
/// installation paths anchored to the host executable.
#[derive(Debug, Clone)]
pub struct WorkerLocator {
    layout: InstallLayout,
    expected_version: Option<String>,
    client_version: String,
    probe_timeout: Duration,
    check_version: bool,
    check_protocol: bool,
    extra_args: Vec<OsString>,
}

impl Default for WorkerLocator {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkerLocator {
    /// Create a locator for the current OS layout that checks both the crate's
    /// packaged version and protocol compatibility.
    pub fn new() -> Self {
        let version = env!("CARGO_PKG_VERSION").to_owned();
        Self {
            layout: InstallLayout::current(),
            expected_version: Some(version.clone()),
            client_version: version,
            probe_timeout: DEFAULT_PROBE_TIMEOUT,
            check_version: true,
            check_protocol: true,
            extra_args: Vec::new(),
        }
    }

    /// Override the packaging layout (useful for cross-platform layout tests).
    pub const fn with_layout(mut self, layout: InstallLayout) -> Self {
        self.layout = layout;
        self
    }

    /// Override the expected worker binary version, or pass `None` to accept
    /// any valid version string while still checking protocol compatibility.
    pub fn with_expected_version(mut self, version: Option<impl Into<String>>) -> Self {
        self.expected_version = version.map(Into::into);
        self
    }

    /// Version string sent in `client_hello` during the protocol probe.
    pub fn with_client_version(mut self, version: impl Into<String>) -> Self {
        self.client_version = version.into();
        self
    }

    /// Maximum duration allowed for each probe subprocess.
    pub const fn with_probe_timeout(mut self, timeout: Duration) -> Self {
        self.probe_timeout = timeout;
        self
    }

    /// Enable or disable the `--version` probe.
    pub const fn with_version_check(mut self, enabled: bool) -> Self {
        self.check_version = enabled;
        self
    }

    /// Enable or disable the framed protocol handshake probe.
    pub const fn with_protocol_check(mut self, enabled: bool) -> Self {
        self.check_protocol = enabled;
        self
    }

    /// Extra arguments passed to the worker when probing the protocol and when
    /// constructing [`LocatedWorker::command`].
    pub fn with_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.extra_args = args.into_iter().map(Into::into).collect();
        self
    }

    /// Locate and verify the packaged worker relative to the current process
    /// executable (`std::env::current_exe`).
    pub fn locate(&self) -> Result<LocatedWorker, WorkerLocatorError> {
        let current_exe = std::env::current_exe().map_err(|_| WorkerLocatorError::UntrustedPath)?;
        self.locate_from_host_exe(&current_exe)
    }

    /// Locate and verify the packaged worker relative to `host_exe`.
    ///
    /// `host_exe` must be an absolute path; relative paths are rejected rather
    /// than resolved against the current working directory.
    pub fn locate_from_host_exe(
        &self,
        host_exe: &Path,
    ) -> Result<LocatedWorker, WorkerLocatorError> {
        let resolved = self.resolve_from_host_exe(host_exe)?;
        self.verify(resolved)
    }

    /// Resolve the packaged worker path relative to `host_exe` without
    /// spawning it. Validates that the resolved binary exists inside the
    /// trusted installation root and is a regular executable file.
    pub fn resolve_from_host_exe(
        &self,
        host_exe: &Path,
    ) -> Result<LocatedWorker, WorkerLocatorError> {
        let plan = candidate_plan(self.layout, host_exe)?;
        for candidate in &plan.candidates {
            let meta = match fs::symlink_metadata(candidate) {
                Ok(meta) => meta,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err(WorkerLocatorError::NotExecutable),
            };
            let canonical = match fs::canonicalize(candidate) {
                Ok(path) => path,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return if meta.file_type().is_symlink() {
                        Err(WorkerLocatorError::UntrustedPath)
                    } else {
                        Err(WorkerLocatorError::MissingBinary)
                    };
                }
                Err(_) => return Err(WorkerLocatorError::UntrustedPath),
            };
            if !plan.is_trusted(&canonical) {
                return Err(WorkerLocatorError::UntrustedPath);
            }
            validate_executable(&canonical, self.layout)?;
            return Ok(LocatedWorker {
                path: canonical,
                layout: self.layout,
                worker_version: None,
                protocol_version: None,
                extra_args: self.extra_args.clone(),
            });
        }
        Err(WorkerLocatorError::MissingBinary)
    }

    /// Verify version and protocol compatibility for an already-resolved
    /// worker binary.
    pub fn verify(&self, mut worker: LocatedWorker) -> Result<LocatedWorker, WorkerLocatorError> {
        if self.check_version {
            let reported = probe_version(worker.path(), self.probe_timeout)?;
            if let Some(expected) = &self.expected_version
                && reported.as_deref() != Some(expected.as_str())
            {
                return Err(WorkerLocatorError::VersionMismatch {
                    expected: expected.clone(),
                    found: reported,
                });
            }
            if reported.is_none() {
                return Err(WorkerLocatorError::ProbeFailed);
            }
            worker.worker_version = reported;
        }

        if self.check_protocol {
            let (protocol_version, hello_version) = probe_protocol(
                worker.path(),
                &self.extra_args,
                &self.client_version,
                self.probe_timeout,
            )?;
            if let Some(expected) = &self.expected_version
                && hello_version != *expected
            {
                return Err(WorkerLocatorError::VersionMismatch {
                    expected: expected.clone(),
                    found: sanitize_version_token(&hello_version),
                });
            }
            if worker.worker_version.is_none() {
                worker.worker_version = sanitize_version_token(&hello_version);
            }
            worker.protocol_version = Some(protocol_version);
        }

        Ok(worker)
    }
}

/// Convenience helper that locates and verifies the packaged speech worker for
/// the current executable using default settings.
pub fn locate_worker() -> Result<LocatedWorker, WorkerLocatorError> {
    WorkerLocator::new().locate()
}

struct CandidatePlan {
    trusted_roots: Vec<PathBuf>,
    candidates: Vec<PathBuf>,
}

impl CandidatePlan {
    fn is_trusted(&self, canonical_candidate: &Path) -> bool {
        self.trusted_roots
            .iter()
            .any(|root| canonical_candidate.starts_with(root))
    }
}

fn candidate_plan(
    layout: InstallLayout,
    host_exe: &Path,
) -> Result<CandidatePlan, WorkerLocatorError> {
    if !host_exe.is_absolute() {
        return Err(WorkerLocatorError::UntrustedPath);
    }
    let canonical_exe =
        fs::canonicalize(host_exe).map_err(|_| WorkerLocatorError::UntrustedPath)?;
    let exe_dir = canonical_exe
        .parent()
        .ok_or(WorkerLocatorError::UntrustedPath)?
        .to_path_buf();
    let binary_name = layout.worker_binary_name();

    match layout {
        InstallLayout::MacOs => {
            if exe_dir.file_name() == Some(OsStr::new("MacOS"))
                && let Some(contents_dir) = exe_dir.parent()
                && contents_dir.file_name() == Some(OsStr::new("Contents"))
            {
                let contents_dir = contents_dir.to_path_buf();
                return Ok(CandidatePlan {
                    trusted_roots: vec![contents_dir.clone()],
                    candidates: vec![
                        contents_dir.join("Helpers").join(binary_name),
                        exe_dir.join(binary_name),
                    ],
                });
            }
            Ok(CandidatePlan {
                trusted_roots: vec![exe_dir.clone()],
                candidates: vec![exe_dir.join(binary_name)],
            })
        }
        InstallLayout::Windows => Ok(CandidatePlan {
            trusted_roots: vec![exe_dir.clone()],
            candidates: vec![
                exe_dir.join(binary_name),
                exe_dir.join("libexec").join(binary_name),
                exe_dir.join("helpers").join(binary_name),
            ],
        }),
        InstallLayout::Linux => {
            if exe_dir.file_name() == Some(OsStr::new("bin"))
                && let Some(prefix) = exe_dir.parent()
            {
                let libexec_dir = prefix.join("libexec").join("voxa");
                let lib_dir = prefix.join("lib").join("voxa");
                let trusted_roots = if prefix.parent().is_some() {
                    vec![prefix.to_path_buf()]
                } else {
                    vec![libexec_dir.clone(), lib_dir.clone(), exe_dir.clone()]
                };
                return Ok(CandidatePlan {
                    trusted_roots,
                    candidates: vec![
                        libexec_dir.join(binary_name),
                        lib_dir.join(binary_name),
                        exe_dir.join(binary_name),
                    ],
                });
            }
            Ok(CandidatePlan {
                trusted_roots: vec![exe_dir.clone()],
                candidates: vec![
                    exe_dir.join("libexec").join("voxa").join(binary_name),
                    exe_dir.join("lib").join("voxa").join(binary_name),
                    exe_dir.join(binary_name),
                ],
            })
        }
    }
}

fn validate_executable(path: &Path, layout: InstallLayout) -> Result<(), WorkerLocatorError> {
    let metadata = fs::metadata(path).map_err(|_| WorkerLocatorError::NotExecutable)?;
    if !metadata.is_file() {
        return Err(WorkerLocatorError::NotExecutable);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(WorkerLocatorError::NotExecutable);
        }
    }
    if layout == InstallLayout::Windows {
        let is_exe = path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
        if !is_exe {
            return Err(WorkerLocatorError::NotExecutable);
        }
    }
    Ok(())
}

fn sanitize_version_token(raw: &str) -> Option<String> {
    let token = raw.trim();
    if token.is_empty()
        || token.len() > MAX_VERSION_TOKEN_BYTES
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
    {
        return None;
    }
    Some(token.to_owned())
}

fn parse_version_output(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let line = text.trim();
    let version = line.strip_prefix("voxa-speech ")?;
    sanitize_version_token(version)
}

fn probe_version(path: &Path, timeout: Duration) -> Result<Option<String>, WorkerLocatorError> {
    let mut child = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| WorkerLocatorError::ProbeFailed)?;

    let Some(mut stdout) = child.stdout.take() else {
        kill_and_reap(&mut child);
        return Err(WorkerLocatorError::ProbeFailed);
    };

    let reader = thread::Builder::new()
        .name("voxa-worker-version-probe".into())
        .spawn(move || {
            let mut buffer = Vec::new();
            let _ = (&mut stdout)
                .take(MAX_VERSION_OUTPUT_BYTES as u64)
                .read_to_end(&mut buffer);
            buffer
        })
        .map_err(|_| {
            kill_and_reap(&mut child);
            WorkerLocatorError::ProbeFailed
        })?;

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                kill_and_reap(&mut child);
                let _ = reader.join();
                return Err(WorkerLocatorError::ProbeTimedOut);
            }
            Ok(None) => thread::sleep(PROBE_POLL),
            Err(_) => {
                kill_and_reap(&mut child);
                let _ = reader.join();
                return Err(WorkerLocatorError::ProbeFailed);
            }
        }
    };

    let output = reader.join().map_err(|_| WorkerLocatorError::ProbeFailed)?;
    if !status.success() {
        return Err(WorkerLocatorError::ProbeFailed);
    }
    Ok(parse_version_output(&output))
}

enum ProtocolProbeOutcome {
    Hello(WorkerHello),
    Eof,
    Io(io::Error),
}

fn probe_protocol(
    path: &Path,
    extra_args: &[OsString],
    client_version: &str,
    timeout: Duration,
) -> Result<(u16, String), WorkerLocatorError> {
    let client_hello =
        ClientHello::new(client_version).map_err(WorkerLocatorError::IncompatibleProtocol)?;
    let mut handshake = Handshake::new();
    handshake
        .offer_client_hello(client_hello.clone())
        .map_err(WorkerLocatorError::IncompatibleProtocol)?;

    let mut child = Command::new(path)
        .args(extra_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| WorkerLocatorError::ProbeFailed)?;

    let Some(mut stdin) = child.stdin.take() else {
        kill_and_reap(&mut child);
        return Err(WorkerLocatorError::ProbeFailed);
    };
    let Some(mut stdout) = child.stdout.take() else {
        kill_and_reap(&mut child);
        return Err(WorkerLocatorError::ProbeFailed);
    };

    let (sender, receiver) = mpsc::sync_channel(1);
    let probe_thread = thread::Builder::new()
        .name("voxa-worker-protocol-probe".into())
        .spawn(move || {
            let outcome = match transport::write_client_hello(&mut stdin, &client_hello) {
                Ok(()) => match transport::read_worker_hello(&mut stdout) {
                    Ok(Some(hello)) => ProtocolProbeOutcome::Hello(hello),
                    Ok(None) => ProtocolProbeOutcome::Eof,
                    Err(error) => ProtocolProbeOutcome::Io(error),
                },
                Err(error) => ProtocolProbeOutcome::Io(error),
            };
            drop(stdin);
            drop(stdout);
            let _ = sender.send(outcome);
        })
        .map_err(|_| {
            kill_and_reap(&mut child);
            WorkerLocatorError::ProbeFailed
        })?;

    let outcome = match receiver.recv_timeout(timeout) {
        Ok(outcome) => {
            reap(&mut child, PROBE_SHUTDOWN_GRACE);
            let _ = probe_thread.join();
            outcome
        }
        Err(RecvTimeoutError::Timeout) => {
            kill_and_reap(&mut child);
            let _ = probe_thread.join();
            return Err(WorkerLocatorError::ProbeTimedOut);
        }
        Err(RecvTimeoutError::Disconnected) => {
            kill_and_reap(&mut child);
            let _ = probe_thread.join();
            return Err(WorkerLocatorError::ProbeFailed);
        }
    };

    let worker_hello = match outcome {
        ProtocolProbeOutcome::Hello(hello) => hello,
        ProtocolProbeOutcome::Eof => {
            return Err(WorkerLocatorError::IncompatibleProtocol(
                ProtocolError::InvalidHandshake,
            ));
        }
        ProtocolProbeOutcome::Io(error) if error.kind() == io::ErrorKind::InvalidData => {
            return Err(WorkerLocatorError::IncompatibleProtocol(
                ProtocolError::MalformedMessage,
            ));
        }
        ProtocolProbeOutcome::Io(_) => {
            return Err(WorkerLocatorError::IncompatibleProtocol(
                ProtocolError::InvalidHandshake,
            ));
        }
    };

    let version_string = worker_hello.worker_version.clone();
    handshake
        .accept_worker_hello(worker_hello)
        .map_err(WorkerLocatorError::IncompatibleProtocol)?;
    let negotiated = handshake
        .verify()
        .map_err(WorkerLocatorError::IncompatibleProtocol)?;
    Ok((negotiated, version_string))
}

fn kill_and_reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn reap(child: &mut Child, grace: Duration) {
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            Ok(None) => thread::sleep(PROBE_POLL),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_version_output_accepts_expected_format_and_rejects_junk() {
        assert_eq!(
            parse_version_output(b"voxa-speech 0.1.0\n"),
            Some("0.1.0".to_owned())
        );
        assert_eq!(
            parse_version_output(b"voxa-speech 1.2.3-rc.1+build.4\r\n"),
            Some("1.2.3-rc.1+build.4".to_owned())
        );
        assert_eq!(parse_version_output(b"other-tool 0.1.0\n"), None);
        assert_eq!(parse_version_output(b"voxa-speech /secret/path\n"), None);
        assert_eq!(parse_version_output(b""), None);
    }

    #[test]
    fn error_display_never_leaks_paths() {
        let error = WorkerLocatorError::UntrustedPath;
        assert!(!error.to_string().contains('/'));
        let missing = WorkerLocatorError::MissingBinary;
        assert!(!missing.to_string().contains('/'));
        let mismatch = WorkerLocatorError::VersionMismatch {
            expected: "0.1.0".to_owned(),
            found: Some("0.2.0".to_owned()),
        };
        assert_eq!(
            mismatch.to_string(),
            "speech worker version mismatch: expected 0.1.0, found 0.2.0"
        );
    }
}
