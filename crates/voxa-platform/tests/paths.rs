use std::{
    env, fs,
    path::PathBuf,
    process,
    sync::atomic::{AtomicUsize, Ordering},
};
use voxa_platform::paths::{AppPaths, Directory::*, PlatformOs::*};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("voxa-{}-{id}-ગુજરાતી-音", process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn macos_preserves_model_location_and_prepares_only_requested_directories() {
    let fixture = Fixture::new();
    let home = fixture.0.join("home");
    let paths = AppPaths::resolve(MacOs, |key| (key == "HOME").then(|| home.clone())).unwrap();
    assert!(!home.exists());
    assert_eq!(
        paths.path(Models),
        home.join("Library/Application Support/Voxa/models")
    );
    assert_eq!(paths.path(Temporary), home.join("Library/Caches/Voxa/tmp"));
    let models = paths.ensure(Models).unwrap();
    assert!(models.is_dir());
    assert!(!paths.path(History).exists());
    let marker = models.join("marker");
    fs::write(&marker, b"keep").unwrap();
    paths.ensure(Models).unwrap();
    assert_eq!(fs::read(marker).unwrap(), b"keep");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(models.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
}

#[test]
fn windows_keeps_history_and_models_out_of_roaming_settings() {
    let base = env::temp_dir().join("用户");
    let paths = AppPaths::resolve(Windows, |key| Some(base.join(key))).unwrap();
    assert_eq!(paths.path(Settings), base.join("APPDATA/Voxa/settings"));
    assert_eq!(paths.path(History), base.join("LOCALAPPDATA/Voxa/history"));
    assert_eq!(paths.path(Models), base.join("LOCALAPPDATA/Voxa/models"));
    assert_eq!(paths.path(Temporary), base.join("LOCALAPPDATA/Voxa/Temp"));
}

#[test]
fn linux_uses_absolute_xdg_roots_and_ignores_relative_overrides() {
    let base = env::temp_dir().join("user");
    let paths = AppPaths::resolve(Linux, |key| Some(base.join(key))).unwrap();
    assert_eq!(paths.path(Settings), base.join("XDG_CONFIG_HOME/voxa"));
    assert_eq!(
        paths.path(History),
        base.join("XDG_STATE_HOME/voxa/history")
    );
    assert_eq!(paths.path(Models), base.join("XDG_DATA_HOME/voxa/models"));
    assert_eq!(paths.path(Temporary), base.join("XDG_RUNTIME_DIR/voxa/tmp"));
    let paths = AppPaths::resolve(Linux, |key| match key {
        "HOME" => Some(base.clone()),
        "XDG_CACHE_HOME" => Some(base.join("cache")),
        "XDG_STATE_HOME" => Some(PathBuf::new()),
        _ => Some(PathBuf::from("relative")),
    })
    .unwrap();
    assert_eq!(paths.path(Settings), base.join(".config/voxa"));
    assert_eq!(paths.path(History), base.join(".local/state/voxa/history"));
    assert_eq!(paths.path(Models), base.join(".local/share/voxa/models"));
    assert_eq!(paths.path(Temporary), base.join("cache/voxa/tmp"));
}

#[test]
fn missing_or_relative_roots_never_resolve_to_the_working_directory() {
    for platform in [MacOs, Windows, Linux] {
        assert!(AppPaths::resolve(platform, |_| None).is_err());
        assert!(AppPaths::resolve(platform, |_| Some("relative".into())).is_err());
    }
}

#[test]
fn existing_file_blocks_directory_creation_without_data_loss() {
    let fixture = Fixture::new();
    let paths = AppPaths::resolve(Linux, |_| Some(fixture.0.clone())).unwrap();
    fs::write(paths.path(Settings), b"existing").unwrap();
    assert!(paths.ensure(Settings).is_err());
    assert_eq!(fs::read(paths.path(Settings)).unwrap(), b"existing");
}

#[cfg(unix)]
#[test]
fn denied_directory_creation_preserves_existing_data() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let paths = AppPaths::resolve(Linux, |_| Some(fixture.0.clone())).unwrap();
    let marker = fixture.0.join("existing");
    fs::write(&marker, b"keep").unwrap();
    fs::set_permissions(&fixture.0, fs::Permissions::from_mode(0o500)).unwrap();
    let probe = fs::create_dir(fixture.0.join("probe"));
    let result = paths.ensure(History);
    fs::set_permissions(&fixture.0, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(fs::read(marker).unwrap(), b"keep");
    // Privileged runners can bypass directory mode restrictions.
    if let Err(error) = probe {
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }
}

#[cfg(unix)]
#[test]
fn shared_temporary_directory_is_rejected_without_changing_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let paths = AppPaths::resolve(Linux, |_| Some(fixture.0.clone())).unwrap();
    let temp = paths.ensure(Temporary).unwrap();
    fs::set_permissions(temp, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        paths.ensure(Temporary).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert_eq!(temp.metadata().unwrap().permissions().mode() & 0o777, 0o755);
}

#[cfg(unix)]
#[test]
fn symlinked_application_directory_does_not_redirect_creation() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    let other = fixture.0.join("other");
    fs::create_dir(&other).unwrap();
    let paths = AppPaths::resolve(Linux, |_| Some(fixture.0.clone())).unwrap();
    symlink(&other, paths.path(Settings)).unwrap();
    for directory in [Settings, History, Models, Temporary] {
        assert!(paths.ensure(directory).is_err());
    }
    assert_eq!(fs::read_dir(other).unwrap().count(), 0);
}
