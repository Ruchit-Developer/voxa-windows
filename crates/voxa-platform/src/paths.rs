//! Per-user directories for portable storage. Resolution never creates files,
//! migrates macOS preferences or enables history. Environment roots must be
//! trusted per-user locations. Temporary files belong in the user's runtime
//! or cache area, never a predictable directory under a shared system temp.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlatformOs {
    MacOs,
    Windows,
    Linux,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Directory {
    Settings,
    History,
    Models,
    Temporary,
}

/// Paths can contain personal information, so omit Debug.
pub struct AppPaths {
    settings: PathBuf,
    history: PathBuf,
    models: PathBuf,
    temporary: PathBuf,
}

impl AppPaths {
    pub fn current() -> io::Result<Self> {
        let os = match env::consts::OS {
            "macos" => PlatformOs::MacOs,
            "windows" => PlatformOs::Windows,
            "linux" => PlatformOs::Linux,
            _ => return Err(io::ErrorKind::Unsupported.into()),
        };
        Self::resolve(os, |name| env::var_os(name).map(PathBuf::from))
    }

    /// Inject environment roots without changing process-global variables.
    /// Relative or empty XDG overrides are ignored per the base directory spec.
    /// Missing mandatory roots fail closed instead of using the working directory.
    pub fn resolve(os: PlatformOs, get: impl Fn(&str) -> Option<PathBuf>) -> io::Result<Self> {
        let absolute = |name: &str| get(name).filter(|path| path.is_absolute());
        let required = |name: &str| {
            absolute(name).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Missing absolute user directory",
                )
            })
        };
        match os {
            PlatformOs::MacOs => {
                let library = required("HOME")?.join("Library");
                let support = library.join("Application Support/Voxa");
                Ok(Self {
                    settings: support.join("settings"),
                    history: support.join("history"),
                    models: support.join("models"),
                    temporary: library.join("Caches/Voxa/tmp"),
                })
            }
            PlatformOs::Windows => {
                let local = required("LOCALAPPDATA")?.join("Voxa");
                Ok(Self {
                    settings: required("APPDATA")?.join("Voxa/settings"),
                    history: local.join("history"),
                    models: local.join("models"),
                    temporary: local.join("Temp"),
                })
            }
            PlatformOs::Linux => {
                let xdg = |name: &str, fallback: &str| match absolute(name) {
                    Some(root) => Ok(root),
                    None => required("HOME").map(|home| home.join(fallback)),
                };
                let temp = match absolute("XDG_RUNTIME_DIR") {
                    Some(runtime) => runtime,
                    None => xdg("XDG_CACHE_HOME", ".cache")?,
                };
                Ok(Self {
                    settings: xdg("XDG_CONFIG_HOME", ".config")?.join("voxa"),
                    history: xdg("XDG_STATE_HOME", ".local/state")?.join("voxa/history"),
                    models: xdg("XDG_DATA_HOME", ".local/share")?.join("voxa/models"),
                    temporary: temp.join("voxa/tmp"),
                })
            }
        }
    }

    pub fn path(&self, directory: Directory) -> &Path {
        match directory {
            Directory::Settings => &self.settings,
            Directory::History => &self.history,
            Directory::Models => &self.models,
            Directory::Temporary => &self.temporary,
        }
    }

    /// Create only the requested directory and missing parents on a worker.
    /// Never replace an existing file, change permissions or probe by writing
    /// application data. Callers must still handle errors on subsequent writes.
    pub fn ensure(&self, directory: Directory) -> io::Result<&Path> {
        let path = self.path(directory);
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        // Roots supplied by the user are trusted. Check the app-owned
        // directory before creating children, since recursive creation
        // otherwise follows an existing symlink. Linux settings use the
        // app directory itself and are checked below.
        if let Some(parent) = path.parent()
            && (parent.ends_with("Voxa") || parent.ends_with("voxa"))
        {
            builder.create(parent)?;
            if !fs::symlink_metadata(parent)?.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
        }
        builder.create(path)?;
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        #[cfg(unix)]
        if matches!(directory, Directory::History | Directory::Temporary) {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        Ok(path)
    }
}
