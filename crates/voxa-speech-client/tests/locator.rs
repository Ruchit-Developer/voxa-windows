//! Integration tests for trusted speech worker discovery and compatibility
//! checks across desktop packaging layouts.

#[cfg(unix)]
use std::time::Duration;
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use voxa_speech_client::{InstallLayout, WorkerLocator, WorkerLocatorError};
#[cfg(unix)]
use voxa_speech_protocol::{PROTOCOL_VERSION, ProtocolError};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static CWD_LOCK: Mutex<()> = Mutex::new(());

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            env::temp_dir().join(format!("voxa-locator-{}-{id}-{label}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct CwdGuard {
    previous: PathBuf,
}

impl CwdGuard {
    fn switch_to(dir: &Path) -> Self {
        let previous = env::current_dir().unwrap();
        env::set_current_dir(dir).unwrap();
        Self { previous }
    }
}

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = env::set_current_dir(&self.previous);
    }
}

fn write_executable(path: &Path, contents: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn write_non_executable(path: &Path, contents: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    }
}

#[test]
fn macos_bundle_prefers_helpers_then_sibling_with_spaces_and_unicode() {
    let temp = TempDir::new("macos");
    let bundle = temp.path().join("Voxa App (Test) 1.0 — Café.app");
    let host_exe = bundle.join("Contents/MacOS/voxa");
    let sibling_worker = bundle.join("Contents/MacOS/voxa-speech");
    let helper_worker = bundle.join("Contents/Helpers/voxa-speech");

    write_executable(&host_exe, b"#!/bin/sh\nexit 0\n");
    write_executable(&sibling_worker, b"#!/bin/sh\nexit 0\n");

    let locator = WorkerLocator::new().with_layout(InstallLayout::MacOs);
    let resolved_sibling = locator.resolve_from_host_exe(&host_exe).unwrap();
    assert_eq!(
        resolved_sibling.path(),
        fs::canonicalize(&sibling_worker).unwrap()
    );
    assert_eq!(resolved_sibling.layout(), InstallLayout::MacOs);

    write_executable(&helper_worker, b"#!/bin/sh\nexit 0\n");
    let resolved_helper = locator.resolve_from_host_exe(&host_exe).unwrap();
    assert_eq!(
        resolved_helper.path(),
        fs::canonicalize(&helper_worker).unwrap()
    );
}

#[test]
fn windows_layout_resolves_sibling_libexec_and_helpers_with_spaces() {
    let temp = TempDir::new("windows");
    let install_dir = temp
        .path()
        .join("Program Files")
        .join("Voxa App (Test) 1.0");
    let host_exe = install_dir.join("voxa.exe");
    let helpers_worker = install_dir.join("helpers").join("voxa-speech.exe");
    let libexec_worker = install_dir.join("libexec").join("voxa-speech.exe");
    let sibling_worker = install_dir.join("voxa-speech.exe");

    write_executable(&host_exe, b"fake-host");
    let locator = WorkerLocator::new().with_layout(InstallLayout::Windows);

    assert_eq!(
        locator.resolve_from_host_exe(&host_exe),
        Err(WorkerLocatorError::MissingBinary)
    );

    write_executable(&helpers_worker, b"fake-worker");
    assert_eq!(
        locator.resolve_from_host_exe(&host_exe).unwrap().path(),
        fs::canonicalize(&helpers_worker).unwrap()
    );

    write_executable(&libexec_worker, b"fake-worker");
    assert_eq!(
        locator.resolve_from_host_exe(&host_exe).unwrap().path(),
        fs::canonicalize(&libexec_worker).unwrap()
    );

    write_executable(&sibling_worker, b"fake-worker");
    assert_eq!(
        locator.resolve_from_host_exe(&host_exe).unwrap().path(),
        fs::canonicalize(&sibling_worker).unwrap()
    );
}

#[test]
fn linux_layout_prefers_libexec_then_lib_then_bin_with_spaces() {
    let temp = TempDir::new("linux");
    let prefix = temp.path().join("Voxa Prefix (Test) 1.0");
    let host_exe = prefix.join("bin/voxa");
    let bin_worker = prefix.join("bin/voxa-speech");
    let lib_worker = prefix.join("lib/voxa/voxa-speech");
    let libexec_worker = prefix.join("libexec/voxa/voxa-speech");

    write_executable(&host_exe, b"#!/bin/sh\nexit 0\n");
    let locator = WorkerLocator::new().with_layout(InstallLayout::Linux);

    assert_eq!(
        locator.resolve_from_host_exe(&host_exe),
        Err(WorkerLocatorError::MissingBinary)
    );

    write_executable(&bin_worker, b"#!/bin/sh\nexit 0\n");
    assert_eq!(
        locator.resolve_from_host_exe(&host_exe).unwrap().path(),
        fs::canonicalize(&bin_worker).unwrap()
    );

    write_executable(&lib_worker, b"#!/bin/sh\nexit 0\n");
    assert_eq!(
        locator.resolve_from_host_exe(&host_exe).unwrap().path(),
        fs::canonicalize(&lib_worker).unwrap()
    );

    write_executable(&libexec_worker, b"#!/bin/sh\nexit 0\n");
    assert_eq!(
        locator.resolve_from_host_exe(&host_exe).unwrap().path(),
        fs::canonicalize(&libexec_worker).unwrap()
    );
}

#[test]
fn resolution_never_uses_current_working_directory_or_relative_host_paths() {
    let _cwd_lock = CWD_LOCK.lock().unwrap();
    let temp = TempDir::new("cwd");
    let decoy_dir = temp.path().join("decoy cwd");
    let install_dir = temp.path().join("Voxa App (Test) 1.0.app");
    let host_exe = install_dir.join("Contents/MacOS/voxa");

    write_executable(&decoy_dir.join("voxa"), b"#!/bin/sh\nexit 0\n");
    write_executable(&decoy_dir.join("voxa-speech"), b"#!/bin/sh\nexit 0\n");
    write_executable(&decoy_dir.join("voxa-speech.exe"), b"decoy");
    write_executable(&host_exe, b"#!/bin/sh\nexit 0\n");

    let _guard = CwdGuard::switch_to(&decoy_dir);

    let locator = WorkerLocator::new().with_layout(InstallLayout::MacOs);
    // Even though `voxa-speech` exists in CWD, missing binary in the trusted
    // install directory must fail with MissingBinary.
    assert_eq!(
        locator.resolve_from_host_exe(&host_exe),
        Err(WorkerLocatorError::MissingBinary)
    );
    // Relative host paths must be rejected rather than resolved against CWD.
    assert_eq!(
        locator.resolve_from_host_exe(Path::new("voxa")),
        Err(WorkerLocatorError::UntrustedPath)
    );
    assert_eq!(
        locator.resolve_from_host_exe(Path::new("./voxa")),
        Err(WorkerLocatorError::UntrustedPath)
    );
}

#[test]
fn directory_or_non_executable_candidate_is_rejected() {
    let temp = TempDir::new("non-exec");
    let bundle = temp.path().join("Voxa App (Test).app");
    let host_exe = bundle.join("Contents/MacOS/voxa");
    let helper_dir = bundle.join("Contents/Helpers/voxa-speech");

    write_executable(&host_exe, b"#!/bin/sh\nexit 0\n");
    fs::create_dir_all(&helper_dir).unwrap();

    let locator = WorkerLocator::new().with_layout(InstallLayout::MacOs);
    assert_eq!(
        locator.resolve_from_host_exe(&host_exe),
        Err(WorkerLocatorError::NotExecutable)
    );

    fs::remove_dir_all(&helper_dir).unwrap();
    write_non_executable(&helper_dir, b"#!/bin/sh\nexit 0\n");
    #[cfg(unix)]
    assert_eq!(
        locator.resolve_from_host_exe(&host_exe),
        Err(WorkerLocatorError::NotExecutable)
    );
}

#[cfg(unix)]
#[test]
fn symlinks_escaping_trusted_root_are_rejected_while_internal_symlinks_work() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new("symlink");
    let bundle = temp.path().join("Voxa App (Test).app");
    let host_exe = bundle.join("Contents/MacOS/voxa");
    let outside_worker = temp.path().join("outside/voxa-speech");
    let helper_link = bundle.join("Contents/Helpers/voxa-speech");

    write_executable(&host_exe, b"#!/bin/sh\nexit 0\n");
    write_executable(&outside_worker, b"#!/bin/sh\nexit 0\n");
    fs::create_dir_all(helper_link.parent().unwrap()).unwrap();
    symlink(&outside_worker, &helper_link).unwrap();

    let locator = WorkerLocator::new().with_layout(InstallLayout::MacOs);
    assert_eq!(
        locator.resolve_from_host_exe(&host_exe),
        Err(WorkerLocatorError::UntrustedPath)
    );

    // Replace with an internal symlink inside Contents/; this stays within the
    // trusted bundle root and is permitted.
    fs::remove_file(&helper_link).unwrap();
    let sibling_worker = bundle.join("Contents/MacOS/voxa-speech");
    write_executable(&sibling_worker, b"#!/bin/sh\nexit 0\n");
    symlink("../MacOS/voxa-speech", &helper_link).unwrap();

    let resolved = locator.resolve_from_host_exe(&host_exe).unwrap();
    assert_eq!(resolved.path(), fs::canonicalize(&sibling_worker).unwrap());
}

#[cfg(unix)]
fn framed_worker_hello_octal(
    protocol_version: u16,
    min_supported: u16,
    max_supported: u16,
    worker_version: &str,
) -> String {
    let payload = format!(
        "{{\"type\":\"worker_hello\",\"protocol_version\":{protocol_version},\"min_supported\":{min_supported},\"max_supported\":{max_supported},\"worker_version\":\"{worker_version}\"}}"
    );
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(1u8);
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload.as_bytes());
    frame.iter().map(|byte| format!("\\{byte:03o}")).collect()
}

#[cfg(unix)]
fn fake_worker_script(
    version_output: &str,
    protocol_version: u16,
    min_supported: u16,
    max_supported: u16,
    hello_version: &str,
) -> String {
    let frame = framed_worker_hello_octal(
        protocol_version,
        min_supported,
        max_supported,
        hello_version,
    );
    format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  printf '%s\\n' '{version_output}'\n  exit 0\nfi\nprintf '{frame}'\nexit 0\n"
    )
}

#[cfg(unix)]
#[test]
fn probe_detects_version_mismatch_incompatible_protocol_and_valid_worker() {
    let temp = TempDir::new("probes");
    let bundle = temp.path().join("Voxa App (Spaces) 1.0.app");
    let host_exe = bundle.join("Contents/MacOS/voxa");
    let helper_worker = bundle.join("Contents/Helpers/voxa-speech");
    write_executable(&host_exe, b"#!/bin/sh\nexit 0\n");

    let locator = WorkerLocator::new()
        .with_layout(InstallLayout::MacOs)
        .with_expected_version(Some("0.1.0"))
        .with_probe_timeout(Duration::from_secs(2));

    // 1. Version mismatch in --version output.
    write_executable(
        &helper_worker,
        fake_worker_script("voxa-speech 9.9.9", 1, 1, 1, "9.9.9").as_bytes(),
    );
    assert_eq!(
        locator.locate_from_host_exe(&host_exe),
        Err(WorkerLocatorError::VersionMismatch {
            expected: "0.1.0".to_owned(),
            found: Some("9.9.9".to_owned()),
        })
    );

    // 2. Untrusted/non-version output is redacted rather than echoed.
    write_executable(
        &helper_worker,
        fake_worker_script("voxa-speech /Users/secret/path", 1, 1, 1, "0.1.0").as_bytes(),
    );
    let err = locator.locate_from_host_exe(&host_exe).unwrap_err();
    assert_eq!(
        err,
        WorkerLocatorError::VersionMismatch {
            expected: "0.1.0".to_owned(),
            found: None,
        }
    );
    assert!(!err.to_string().contains("secret"));

    // 3. Matching binary version but incompatible protocol version in handshake.
    write_executable(
        &helper_worker,
        fake_worker_script("voxa-speech 0.1.0", 99, 99, 99, "0.1.0").as_bytes(),
    );
    assert_eq!(
        locator.locate_from_host_exe(&host_exe),
        Err(WorkerLocatorError::IncompatibleProtocol(
            ProtocolError::UnsupportedVersion {
                offered: 99,
                accepted_min: PROTOCOL_VERSION,
                accepted_max: PROTOCOL_VERSION,
            }
        ))
    );

    // 4. Compatible binary version and protocol version in a path with spaces.
    write_executable(
        &helper_worker,
        fake_worker_script("voxa-speech 0.1.0", 1, 1, 1, "0.1.0").as_bytes(),
    );
    let located = locator.locate_from_host_exe(&host_exe).unwrap();
    assert_eq!(located.path(), fs::canonicalize(&helper_worker).unwrap());
    assert_eq!(located.worker_version(), Some("0.1.0"));
    assert_eq!(located.protocol_version(), Some(PROTOCOL_VERSION));
}

#[cfg(unix)]
#[test]
fn hung_worker_probe_times_out_promptly() {
    let temp = TempDir::new("timeout");
    let bundle = temp.path().join("Voxa App (Timeout).app");
    let host_exe = bundle.join("Contents/MacOS/voxa");
    let helper_worker = bundle.join("Contents/Helpers/voxa-speech");

    write_executable(&host_exe, b"#!/bin/sh\nexit 0\n");
    write_executable(&helper_worker, b"#!/bin/sh\nexec /bin/sleep 30\n");

    let locator = WorkerLocator::new()
        .with_layout(InstallLayout::MacOs)
        .with_probe_timeout(Duration::from_millis(150));

    let started = std::time::Instant::now();
    assert_eq!(
        locator.locate_from_host_exe(&host_exe),
        Err(WorkerLocatorError::ProbeTimedOut)
    );
    assert!(started.elapsed() < Duration::from_secs(3));
}
