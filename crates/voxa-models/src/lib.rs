//! Verified local speech model installation and removal.
//!
//! The model store owns only the application's model directory. Downloads and
//! local copies are staged to a unique sibling temporary file inside that
//! directory, bounded to the pinned byte count, hashed with SHA-256 and only
//! then atomically renamed over the destination. An already verified local copy
//! is reused without touching the network, and any failed, interrupted,
//! oversized or tampered installation leaves an existing working copy intact.
//! The worker itself still reads local files only; this crate prepares those
//! files for the main application.

#![forbid(unsafe_code)]

use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

use sha2::{Digest, Sha256};
use voxa_platform::paths::{AppPaths, Directory};

/// Catalog models with their pinned size, SHA-256 digest and source URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CatalogModel {
    ParakeetUnifiedEnglish,
    WhisperBase,
    WhisperSmall,
    SortformerV21,
}

impl CatalogModel {
    pub const ALL: [Self; 4] = [
        Self::ParakeetUnifiedEnglish,
        Self::WhisperBase,
        Self::WhisperSmall,
        Self::SortformerV21,
    ];

    /// Pinned artifact metadata for this model.
    pub const fn artifact(self) -> ModelArtifact {
        match self {
            Self::ParakeetUnifiedEnglish => ModelArtifact {
                file_name: "parakeet-unified-en-0.6b-Q8_0.gguf",
                bytes: 731_357_568,
                sha256: "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795",
                url: "https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf/resolve/7e948f21b7bdbac698d3318db9d350f1096f3b6c/parakeet-unified-en-0.6b-Q8_0.gguf",
            },
            Self::WhisperBase => ModelArtifact {
                file_name: "ggml-base.bin",
                bytes: 147_951_465,
                sha256: "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
                url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-base.bin",
            },
            Self::WhisperSmall => ModelArtifact {
                file_name: "ggml-small.bin",
                bytes: 487_601_967,
                sha256: "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b",
                url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-small.bin",
            },
            Self::SortformerV21 => ModelArtifact {
                file_name: "diar_streaming_sortformer_4spk-v2.1-Q8_0.gguf",
                bytes: 139_310_336,
                sha256: "a5dacdc650790266c7a362e54e6bf51952015487edaa606c4e11632bc32442a9",
                url: "https://huggingface.co/handy-computer/diar_streaming_sortformer_4spk-v2.1-gguf/resolve/60ebab3ef7cae9869be0abcde13360347e96ba03/diar_streaming_sortformer_4spk-v2.1-Q8_0.gguf",
            },
        }
    }
}

/// One pinned model file. File names are single path components and digests
/// are lower-case hex SHA-256 values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelArtifact {
    pub file_name: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
    pub url: &'static str,
}

impl ModelArtifact {
    fn validate(&self) -> Result<(), ModelError> {
        if self.file_name.is_empty()
            || self.file_name == "."
            || self.file_name == ".."
            || self.file_name.contains(['/', '\\', '\0'])
            || self.bytes == 0
            || self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(ModelError::InvalidArtifact);
        }
        Ok(())
    }
}

/// Typed, path-free installation failures. Diagnostics never include user
/// directory paths or model file contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelError {
    InvalidArtifact,
    Missing,
    Unavailable,
    Download(SourceError),
    WriteFailed,
    SizeMismatch { expected: u64, actual: u64 },
    Oversized,
    ChecksumMismatch,
    InstallFailed,
}

/// Failure reported by a model source. The store still verifies the pinned size
/// and checksum before committing anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceError {
    Interrupted,
    Unavailable,
    Failed,
}

/// A streaming source of pinned model bytes. Implementations write only into
/// the supplied writer and must not fetch or install files themselves.
pub trait ModelSource {
    fn fetch(
        &mut self,
        artifact: &ModelArtifact,
        output: &mut dyn Write,
    ) -> Result<(), SourceError>;
}

/// Copy a local model from an existing verified copy (for example Hex's model
/// directory). The original file is only read and never modified or removed.
#[derive(Debug, Clone)]
pub struct FileSource {
    path: PathBuf,
}

impl FileSource {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl ModelSource for FileSource {
    fn fetch(
        &mut self,
        _artifact: &ModelArtifact,
        output: &mut dyn Write,
    ) -> Result<(), SourceError> {
        let mut file = fs::File::open(&self.path).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => SourceError::Unavailable,
            _ => SourceError::Failed,
        })?;
        io::copy(&mut file, output).map_err(|_| SourceError::Interrupted)?;
        Ok(())
    }
}

/// HTTPS downloader backed by the system or supplied `curl` executable. Model
/// URLs are restricted to HTTPS, redirects are followed, and the pinned size is
/// enforced both by the downloader and the store's bounded writer.
#[derive(Debug, Clone)]
pub struct CurlSource {
    command: PathBuf,
}

impl CurlSource {
    pub fn new(command: impl Into<PathBuf>) -> Self {
        Self {
            command: command.into(),
        }
    }

    pub fn system() -> Self {
        let system = Path::new("/usr/bin/curl");
        if system.is_file() {
            Self::new(system)
        } else {
            Self::new("curl")
        }
    }
}

impl ModelSource for CurlSource {
    fn fetch(
        &mut self,
        artifact: &ModelArtifact,
        output: &mut dyn Write,
    ) -> Result<(), SourceError> {
        artifact.validate().map_err(|_| SourceError::Failed)?;
        let max_size = artifact.bytes.to_string();
        let mut child = Command::new(&self.command)
            .args([
                "-q",
                "-fsSL",
                "--proto",
                "=https",
                "--retry",
                "2",
                "--max-time",
                "1800",
                "--max-filesize",
                &max_size,
                "--",
                artifact.url,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| SourceError::Unavailable)?;
        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(SourceError::Failed);
        };
        let copied = io::copy(&mut stdout, output);
        drop(stdout);
        if copied.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(SourceError::Interrupted);
        }
        let status = child.wait().map_err(|_| SourceError::Failed)?;
        if status.success() {
            Ok(())
        } else {
            Err(SourceError::Failed)
        }
    }
}

/// Result of an idempotent installation request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallOutcome {
    /// The destination already matched the pinned size and checksum; no
    /// download was requested and the working local copy was left untouched.
    AlreadyVerified,
    /// Verified bytes were atomically installed at the destination.
    Installed,
}

/// Result of removing the application's copy of a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveOutcome {
    Removed,
    NotInstalled,
}

/// Verified model storage rooted at one per-user models directory.
#[derive(Debug, Clone)]
pub struct ModelStore {
    models_dir: PathBuf,
}

impl ModelStore {
    pub fn new(models_dir: impl Into<PathBuf>) -> Self {
        Self {
            models_dir: models_dir.into(),
        }
    }

    /// Use the resolved per-user models directory without creating it.
    pub fn from_paths(paths: &AppPaths) -> Self {
        Self::new(paths.path(Directory::Models))
    }

    /// Destination path for an artifact inside the application's model
    /// directory. The path is not created or verified.
    pub fn path_for(&self, artifact: &ModelArtifact) -> PathBuf {
        self.models_dir.join(artifact.file_name)
    }

    pub fn path_for_model(&self, model: CatalogModel) -> PathBuf {
        self.path_for(&model.artifact())
    }

    /// Verify the installed file against the pinned size and SHA-256 digest.
    /// No network access or file modification occurs.
    pub fn verify(&self, artifact: &ModelArtifact) -> Result<(), ModelError> {
        artifact.validate()?;
        verify_file(&self.path_for(artifact), artifact)
    }

    pub fn verify_model(&self, model: CatalogModel) -> Result<(), ModelError> {
        self.verify(&model.artifact())
    }

    /// Ensure a verified local copy exists. A valid destination is reused
    /// offline without invoking the source. Otherwise bytes are staged to a
    /// sibling temporary file, size- and checksum-verified and atomically
    /// committed. Every failed path removes the temporary file and leaves any
    /// existing destination untouched.
    pub fn install(
        &self,
        artifact: &ModelArtifact,
        source: &mut impl ModelSource,
    ) -> Result<InstallOutcome, ModelError> {
        artifact.validate()?;
        let destination = self.path_for(artifact);
        if verify_file(&destination, artifact).is_ok() {
            return Ok(InstallOutcome::AlreadyVerified);
        }
        ensure_models_dir(&self.models_dir)?;
        let mut temp = TempFile::create(&self.models_dir, artifact.file_name)?;
        let (written, oversized) = {
            let file = temp.file.as_mut().ok_or(ModelError::WriteFailed)?;
            let mut limited = LimitedWriter::new(file, artifact.bytes);
            let result = source.fetch(artifact, &mut limited);
            let written = limited.written;
            let oversized = limited.exceeded;
            let flushed = limited.flush();
            if oversized {
                return Err(ModelError::Oversized);
            }
            if let Err(error) = result {
                return Err(ModelError::Download(error));
            }
            flushed.map_err(|_| ModelError::WriteFailed)?;
            (written, oversized)
        };
        if oversized {
            return Err(ModelError::Oversized);
        }
        if written != artifact.bytes {
            return Err(ModelError::SizeMismatch {
                expected: artifact.bytes,
                actual: written,
            });
        }
        temp.close()?;
        verify_file(&temp.path, artifact)?;
        commit_temp(&mut temp, &destination, artifact.file_name)?;
        Ok(InstallOutcome::Installed)
    }

    pub fn install_model(
        &self,
        model: CatalogModel,
        source: &mut impl ModelSource,
    ) -> Result<InstallOutcome, ModelError> {
        self.install(&model.artifact(), source)
    }

    /// Remove only the application's copy. Alternate copies such as Hex's are
    /// outside this directory and are never touched.
    pub fn remove(&self, artifact: &ModelArtifact) -> Result<RemoveOutcome, ModelError> {
        artifact.validate()?;
        self.remove_artifact(artifact)
    }

    pub fn remove_model(&self, model: CatalogModel) -> Result<RemoveOutcome, ModelError> {
        self.remove(&model.artifact())
    }

    fn remove_artifact(&self, artifact: &ModelArtifact) -> Result<RemoveOutcome, ModelError> {
        match fs::remove_file(self.path_for(artifact)) {
            Ok(()) => Ok(RemoveOutcome::Removed),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Ok(RemoveOutcome::NotInstalled)
            }
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                Err(ModelError::Unavailable)
            }
            Err(_) => Err(ModelError::InstallFailed),
        }
    }
}

/// Verify one file against an artifact without modifying it.
pub fn verify_file(path: &Path, artifact: &ModelArtifact) -> Result<(), ModelError> {
    artifact.validate()?;
    let metadata = fs::metadata(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => ModelError::Missing,
        _ => ModelError::Unavailable,
    })?;
    if !metadata.is_file() {
        return Err(ModelError::Missing);
    }
    if metadata.len() != artifact.bytes {
        return Err(ModelError::SizeMismatch {
            expected: artifact.bytes,
            actual: metadata.len(),
        });
    }
    let mut file = fs::File::open(path).map_err(|_| ModelError::Unavailable)?;
    let mut digest = Sha256::new();
    io::copy(&mut file, &mut digest).map_err(|_| ModelError::Unavailable)?;
    if format!("{:x}", digest.finalize()) != artifact.sha256 {
        return Err(ModelError::ChecksumMismatch);
    }
    Ok(())
}

fn ensure_models_dir(dir: &Path) -> Result<(), ModelError> {
    fs::create_dir_all(dir).map_err(|_| ModelError::Unavailable)?;
    match fs::metadata(dir) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        _ => Err(ModelError::Unavailable),
    }
}

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempFile {
    path: PathBuf,
    file: Option<fs::File>,
    committed: bool,
}

impl TempFile {
    fn create(dir: &Path, file_name: &str) -> Result<Self, ModelError> {
        for _ in 0..32 {
            let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!(
                ".{file_name}.{}.{sequence}.part",
                std::process::id()
            ));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file: Some(file),
                        committed: false,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    return Err(ModelError::Unavailable);
                }
                Err(_) => return Err(ModelError::WriteFailed),
            }
        }
        Err(ModelError::WriteFailed)
    }

    fn close(&mut self) -> Result<(), ModelError> {
        if let Some(mut file) = self.file.take() {
            file.flush().map_err(|_| ModelError::WriteFailed)?;
        }
        Ok(())
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        self.file = None;
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct LimitedWriter<'a> {
    inner: &'a mut fs::File,
    limit: u64,
    written: u64,
    exceeded: bool,
}

impl<'a> LimitedWriter<'a> {
    fn new(inner: &'a mut fs::File, limit: u64) -> Self {
        Self {
            inner,
            limit,
            written: 0,
            exceeded: false,
        }
    }
}

impl Write for LimitedWriter<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.exceeded {
            return Err(io::Error::other("artifact exceeds pinned size"));
        }
        let remaining = self.limit.saturating_sub(self.written);
        let take = buffer
            .len()
            .min(usize::try_from(remaining).unwrap_or(usize::MAX));
        if take > 0 {
            self.inner.write_all(&buffer[..take])?;
            self.written += take as u64;
        }
        if take < buffer.len() {
            self.exceeded = true;
            return Err(io::Error::other("artifact exceeds pinned size"));
        }
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(unix)]
fn commit_temp(
    temp: &mut TempFile,
    destination: &Path,
    _file_name: &str,
) -> Result<(), ModelError> {
    fs::rename(&temp.path, destination).map_err(|_| ModelError::InstallFailed)?;
    temp.committed = true;
    Ok(())
}

#[cfg(windows)]
fn commit_temp(temp: &mut TempFile, destination: &Path, file_name: &str) -> Result<(), ModelError> {
    if !destination.exists() {
        fs::rename(&temp.path, destination).map_err(|_| ModelError::InstallFailed)?;
        temp.committed = true;
        return Ok(());
    }
    // Windows rename cannot replace an existing file. Keep the previous
    // destination aside until the new verified file is in place, then restore
    // it if the second rename fails.
    let backup = temp
        .path
        .with_file_name(format!(".{file_name}.{}.backup", std::process::id()));
    let _ = fs::remove_file(&backup);
    fs::rename(destination, &backup).map_err(|_| ModelError::InstallFailed)?;
    match fs::rename(&temp.path, destination) {
        Ok(()) => {
            temp.committed = true;
            let _ = fs::remove_file(backup);
            Ok(())
        }
        Err(_) => {
            let _ = fs::rename(backup, destination);
            Err(ModelError::InstallFailed)
        }
    }
}
