use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use voxa_models::{
    CatalogModel, CurlSource, FileSource, InstallOutcome, ModelArtifact, ModelError, ModelSource,
    ModelStore, RemoveOutcome, SourceError, verify_file,
};
use voxa_platform::paths::{AppPaths, Directory, PlatformOs};

const PAYLOAD: &[u8] = b"verified model payload";
const TAMPERED: &[u8] = b"tampered model payload";
const PAYLOAD_SHA: &str = "1d8fe724b30b9c9179845ea1fd1cc2e095dd718085bd55e2155a580b41c8dfe5";

fn artifact() -> ModelArtifact {
    ModelArtifact {
        file_name: "synthetic-model.gguf",
        bytes: PAYLOAD.len() as u64,
        sha256: PAYLOAD_SHA,
        url: "https://example.invalid/synthetic-model.gguf",
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "voxa-models-{label}-{}-{id}-{nanos}-音",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn store(&self, label: &str) -> ModelStore {
        ModelStore::new(self.0.join(label))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct BytesSource {
    bytes: Vec<u8>,
    calls: usize,
    interrupt_after: Option<usize>,
}

impl BytesSource {
    fn new(bytes: &[u8]) -> Self {
        Self {
            bytes: bytes.to_vec(),
            calls: 0,
            interrupt_after: None,
        }
    }

    fn interrupted(bytes: &[u8], after: usize) -> Self {
        Self {
            bytes: bytes.to_vec(),
            calls: 0,
            interrupt_after: Some(after),
        }
    }
}

impl ModelSource for BytesSource {
    fn fetch(
        &mut self,
        _artifact: &ModelArtifact,
        output: &mut dyn Write,
    ) -> Result<(), SourceError> {
        self.calls += 1;
        if let Some(after) = self.interrupt_after {
            let split = after.min(self.bytes.len());
            output
                .write_all(&self.bytes[..split])
                .map_err(|_| SourceError::Interrupted)?;
            return Err(SourceError::Interrupted);
        }
        output
            .write_all(&self.bytes)
            .map_err(|_| SourceError::Interrupted)
    }
}

struct SinkSource {
    write: fn(&mut dyn Write) -> io::Result<()>,
    calls: usize,
}

impl ModelSource for SinkSource {
    fn fetch(
        &mut self,
        _artifact: &ModelArtifact,
        output: &mut dyn Write,
    ) -> Result<(), SourceError> {
        self.calls += 1;
        (self.write)(output).map_err(|_| SourceError::Failed)
    }
}

fn temp_entries(store: &ModelStore, artifact: &ModelArtifact) -> Vec<PathBuf> {
    let dir = store.path_for(artifact).parent().unwrap().to_path_buf();
    match fs::read_dir(&dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.contains(".part") || name.contains(".backup"))
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

#[test]
fn catalog_pins_match_the_legacy_desktop_artifacts() {
    assert_eq!(CatalogModel::ALL.len(), 4);
    let parakeet = CatalogModel::ParakeetUnifiedEnglish.artifact();
    assert_eq!(parakeet.file_name, "parakeet-unified-en-0.6b-Q8_0.gguf");
    assert_eq!(parakeet.bytes, 731_357_568);
    assert_eq!(
        parakeet.sha256,
        "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795"
    );
    assert!(parakeet.url.starts_with("https://"));
    let base = CatalogModel::WhisperBase.artifact();
    assert_eq!(base.file_name, "ggml-base.bin");
    assert_eq!(base.bytes, 147_951_465);
    assert_eq!(
        base.sha256,
        "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe"
    );
    let small = CatalogModel::WhisperSmall.artifact();
    assert_eq!(small.file_name, "ggml-small.bin");
    assert_eq!(small.bytes, 487_601_967);
    assert_eq!(
        small.sha256,
        "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b"
    );
    let sortformer = CatalogModel::SortformerV21.artifact();
    assert_eq!(
        sortformer.file_name,
        "diar_streaming_sortformer_4spk-v2.1-Q8_0.gguf"
    );
    assert_eq!(sortformer.bytes, 139_310_336);
    assert_eq!(
        sortformer.sha256,
        "a5dacdc650790266c7a362e54e6bf51952015487edaa606c4e11632bc32442a9"
    );
}

#[test]
fn pinned_checksum_is_verified_before_atomic_installation() {
    let temp = TempDir::new("install");
    let store = temp.store("models");
    let artifact = artifact();
    let mut source = BytesSource::new(PAYLOAD);
    assert_eq!(
        store.install(&artifact, &mut source),
        Ok(InstallOutcome::Installed)
    );
    assert_eq!(source.calls, 1);
    let path = store.path_for(&artifact);
    assert_eq!(fs::read(&path).unwrap(), PAYLOAD);
    assert_eq!(store.verify(&artifact), Ok(()));
    assert_eq!(verify_file(&path, &artifact), Ok(()));
    assert!(temp_entries(&store, &artifact).is_empty());

    // A second request reuses the verified local copy offline.
    source.calls = 0;
    assert_eq!(
        store.install(&artifact, &mut source),
        Ok(InstallOutcome::AlreadyVerified)
    );
    assert_eq!(source.calls, 0);
    assert_eq!(fs::read(&path).unwrap(), PAYLOAD);
}

#[test]
fn interrupted_download_cleans_up_and_preserves_working_copy() {
    let temp = TempDir::new("interrupted");
    let store = temp.store("models");
    let artifact = artifact();
    let path = store.path_for(&artifact);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // First install a working copy.
    let mut good = BytesSource::new(PAYLOAD);
    assert_eq!(
        store.install(&artifact, &mut good),
        Ok(InstallOutcome::Installed)
    );
    let before = fs::read(&path).unwrap();

    // An interrupted attempt for an already-valid copy never calls the source.
    let mut interrupted = BytesSource::interrupted(PAYLOAD, 7);
    assert_eq!(
        store.install(&artifact, &mut interrupted),
        Ok(InstallOutcome::AlreadyVerified)
    );
    assert_eq!(interrupted.calls, 0);
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(temp_entries(&store, &artifact).is_empty());

    // If the destination is missing, an interrupted download leaves no target
    // and no partial temporary file behind.
    store.remove(&artifact).unwrap();
    let mut interrupted = BytesSource::interrupted(PAYLOAD, 7);
    assert_eq!(
        store.install(&artifact, &mut interrupted),
        Err(ModelError::Download(SourceError::Interrupted))
    );
    assert!(!path.exists());
    assert!(temp_entries(&store, &artifact).is_empty());
}

#[test]
fn tampered_files_are_detected_and_only_replaced_after_verified_download() {
    let temp = TempDir::new("tampered");
    let store = temp.store("models");
    let artifact = artifact();
    let path = store.path_for(&artifact);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, TAMPERED).unwrap();
    assert_eq!(store.verify(&artifact), Err(ModelError::ChecksumMismatch));
    assert_eq!(
        verify_file(&path, &artifact),
        Err(ModelError::ChecksumMismatch)
    );

    // A failed replacement leaves the existing file untouched.
    let mut failed = BytesSource::new(PAYLOAD);
    failed.bytes[0] ^= 0xff;
    assert_eq!(
        store.install(&artifact, &mut failed),
        Err(ModelError::ChecksumMismatch)
    );
    assert_eq!(fs::read(&path).unwrap(), TAMPERED);
    assert!(temp_entries(&store, &artifact).is_empty());

    // A verified download atomically replaces the tampered file.
    let mut good = BytesSource::new(PAYLOAD);
    assert_eq!(
        store.install(&artifact, &mut good),
        Ok(InstallOutcome::Installed)
    );
    assert_eq!(fs::read(&path).unwrap(), PAYLOAD);
    assert_eq!(store.verify(&artifact), Ok(()));
    assert!(temp_entries(&store, &artifact).is_empty());
}

#[test]
fn wrong_size_oversized_and_tampered_local_sources_are_rejected() {
    let temp = TempDir::new("sizes");
    let store = temp.store("models");
    let artifact = artifact();
    let path = store.path_for(&artifact);

    let mut short = BytesSource::new(b"short");
    assert_eq!(
        store.install(&artifact, &mut short),
        Err(ModelError::SizeMismatch {
            expected: artifact.bytes,
            actual: 5,
        })
    );
    assert!(!path.exists());
    assert!(temp_entries(&store, &artifact).is_empty());

    // A source that writes beyond the pinned byte count is stopped by the
    // bounded writer and never committed.
    let mut oversized = SinkSource {
        write: |output| {
            output.write_all(PAYLOAD)?;
            output.write_all(b"extra")?;
            Ok(())
        },
        calls: 0,
    };
    assert_eq!(
        store.install(&artifact, &mut oversized),
        Err(ModelError::Oversized)
    );
    assert_eq!(oversized.calls, 1);
    assert!(!path.exists());
    assert!(temp_entries(&store, &artifact).is_empty());

    // A local file with the wrong bytes fails verification and is not copied.
    let source_path = temp.path().join("tampered-copy.gguf");
    fs::write(&source_path, TAMPERED).unwrap();
    let mut file_source = FileSource::new(&source_path);
    assert_eq!(
        store.install(&artifact, &mut file_source),
        Err(ModelError::ChecksumMismatch)
    );
    assert_eq!(fs::read(&source_path).unwrap(), TAMPERED);
    assert!(!path.exists());
}

#[test]
fn removal_deletes_only_the_application_copy_and_keeps_alternate_copies() {
    let temp = TempDir::new("remove");
    let store = temp.store("models");
    let other = temp.path().join("hex-models");
    fs::create_dir_all(&other).unwrap();
    let artifact = artifact();
    let alternate = other.join(artifact.file_name);
    fs::write(&alternate, PAYLOAD).unwrap();

    assert_eq!(store.remove(&artifact), Ok(RemoveOutcome::NotInstalled));
    assert_eq!(fs::read(&alternate).unwrap(), PAYLOAD);

    let mut source = FileSource::new(&alternate);
    assert_eq!(
        store.install(&artifact, &mut source),
        Ok(InstallOutcome::Installed)
    );
    let installed = store.path_for(&artifact);
    assert_eq!(fs::read(&installed).unwrap(), PAYLOAD);
    assert_eq!(fs::read(&alternate).unwrap(), PAYLOAD);

    assert_eq!(store.remove(&artifact), Ok(RemoveOutcome::Removed));
    assert!(!installed.exists());
    assert_eq!(store.verify(&artifact), Err(ModelError::Missing));
    assert_eq!(fs::read(&alternate).unwrap(), PAYLOAD);
    assert_eq!(
        store.install(&artifact, &mut BytesSource::new(PAYLOAD)),
        Ok(InstallOutcome::Installed)
    );
}

#[test]
fn invalid_artifacts_are_rejected_before_creating_files() {
    let temp = TempDir::new("invalid");
    let store = temp.store("models");
    for bad in [
        ModelArtifact {
            file_name: "../escape.gguf",
            ..artifact()
        },
        ModelArtifact {
            file_name: "",
            ..artifact()
        },
        ModelArtifact {
            bytes: 0,
            ..artifact()
        },
        ModelArtifact {
            sha256: "not-a-hash",
            ..artifact()
        },
        ModelArtifact {
            sha256: "1D8FE724B30B9C9179845EA1FD1CC2E095DD718085BD55E2155A580B41C8DFE5",
            ..artifact()
        },
    ] {
        assert_eq!(
            store.install(&bad, &mut BytesSource::new(PAYLOAD)),
            Err(ModelError::InvalidArtifact)
        );
        assert_eq!(store.verify(&bad), Err(ModelError::InvalidArtifact));
        assert_eq!(store.remove(&bad), Err(ModelError::InvalidArtifact));
    }
    assert!(!temp.path().join("models").exists());
}

#[test]
fn app_paths_resolve_the_models_directory_without_creating_it() {
    let temp = TempDir::new("paths");
    let base = temp.path().join("home");
    let paths = AppPaths::resolve(PlatformOs::MacOs, |key| {
        (key == "HOME").then(|| base.clone())
    })
    .unwrap();
    let store = ModelStore::from_paths(&paths);
    assert_eq!(
        store.path_for(&artifact()),
        paths.path(Directory::Models).join("synthetic-model.gguf")
    );
    assert!(!paths.path(Directory::Models).exists());
}

#[cfg(unix)]
#[test]
fn curl_source_streams_the_download_and_rejects_failure_exit() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new("curl");
    let script = temp.path().join("fake-curl");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\ncase \"$*\" in *--retry*) printf '%s' '{}' ;; *) exit 7 ;; esac\n",
            String::from_utf8_lossy(PAYLOAD)
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let store = temp.store("models");
    let artifact = artifact();
    let mut source = CurlSource::new(&script);
    assert_eq!(
        store.install(&artifact, &mut source),
        Ok(InstallOutcome::Installed)
    );
    assert_eq!(fs::read(store.path_for(&artifact)).unwrap(), PAYLOAD);

    // A non-zero downloader exit fails without committing a partial file.
    store.remove(&artifact).unwrap();
    let failing = temp.path().join("failing-curl");
    fs::write(&failing, "#!/bin/sh\nprintf 'partial'\nexit 7\n").unwrap();
    fs::set_permissions(&failing, fs::Permissions::from_mode(0o700)).unwrap();
    let mut source = CurlSource::new(&failing);
    assert_eq!(
        store.install(&artifact, &mut source),
        Err(ModelError::Download(SourceError::Failed))
    );
    assert!(!store.path_for(&artifact).exists());
    assert!(temp_entries(&store, &artifact).is_empty());
}
