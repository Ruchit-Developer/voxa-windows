//! Validated cross-OS GPU backend selection matrix and passive driver probing.
//!
//! This module defines the supported `(OS, Engine, Accelerator)` combinations
//! backed by `transcribe.cpp` / GGML and resolves an ordered backend selection
//! plan for each operating system:
//!
//! - **macOS**: Metal (3.0+) -> CPU
//! - **Windows**: CUDA (12.0+) -> Vulkan (1.2+) -> CPU
//! - **Linux**: CUDA (12.0+) -> ROCm / HIP (6.0+) -> Vulkan (1.2+) -> CPU
//!
//! Probing is passive and pure-Rust (`#![forbid(unsafe_code)]`): it checks
//! standard runtime library locations and `TRANSCRIBE_BACKENDS` narrowing
//! without invoking GPU drivers that may be absent or broken. When
//! [`BackendPreference::Cpu`] is requested or no GPU backend was compiled in,
//! the probe is never called and strict CPU inference is returned directly.

use std::{
    env, fmt,
    path::{Path, PathBuf},
};

use crate::{BackendPreference, ComputeBackend, EngineModel};

/// Target operating system for backend compatibility evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetOs {
    MacOs,
    Windows,
    Linux,
    Other,
}

impl TargetOs {
    /// Operating system of the current compilation target.
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }

    /// Stable lowercase name safe for diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Other => "other",
        }
    }
}

/// Speech engine family supported by the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EngineKind {
    Parakeet,
    Whisper,
}

impl EngineKind {
    /// Map a built-in [`EngineModel`] to its engine family. Returns `None` for
    /// [`EngineModel::Custom`] whose architecture is determined from the file.
    pub const fn from_model(model: EngineModel) -> Option<Self> {
        match model {
            EngineModel::ParakeetUnifiedEnglish => Some(Self::Parakeet),
            EngineModel::WhisperBase | EngineModel::WhisperSmall => Some(Self::Whisper),
            EngineModel::Custom => None,
        }
    }

    /// Stable lowercase name safe for diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Parakeet => "parakeet",
            Self::Whisper => "whisper",
        }
    }
}

/// Major/minor version of a GPU driver or runtime API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DriverVersion {
    pub major: u32,
    pub minor: u32,
}

impl DriverVersion {
    pub const fn new(major: u32, minor: u32) -> Self {
        Self { major, minor }
    }
}

impl fmt::Display for DriverVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// Set of GPU acceleration backends compiled into the current build for one
/// engine family. CPU is always compiled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompiledBackends {
    pub metal: bool,
    pub cuda: bool,
    pub vulkan: bool,
    pub rocm: bool,
}

impl CompiledBackends {
    /// Compiled accelerator features for `engine` in the current crate build.
    pub const fn for_engine(engine: EngineKind) -> Self {
        match engine {
            EngineKind::Parakeet => Self {
                metal: cfg!(feature = "parakeet-metal"),
                cuda: cfg!(feature = "parakeet-cuda"),
                vulkan: cfg!(feature = "parakeet-vulkan"),
                rocm: cfg!(feature = "parakeet-rocm"),
            },
            EngineKind::Whisper => Self {
                metal: cfg!(feature = "whisper-metal"),
                cuda: cfg!(feature = "whisper-cuda"),
                vulkan: cfg!(feature = "whisper-vulkan"),
                rocm: cfg!(feature = "whisper-rocm"),
            },
        }
    }

    /// Whether `backend` is compiled into this build. CPU is always supported.
    pub const fn supports(self, backend: ComputeBackend) -> bool {
        match backend {
            ComputeBackend::Cpu => true,
            ComputeBackend::Metal => self.metal,
            ComputeBackend::Cuda => self.cuda,
            ComputeBackend::Vulkan => self.vulkan,
            ComputeBackend::Rocm => self.rocm,
            ComputeBackend::Other => false,
        }
    }

    /// Whether at least one GPU acceleration backend is compiled in.
    pub const fn has_any_gpu(self) -> bool {
        self.metal || self.cuda || self.vulkan || self.rocm
    }
}

/// One validated `(OS, Engine, Accelerator)` entry in the compatibility matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendMatrixEntry {
    pub os: TargetOs,
    pub engine: EngineKind,
    pub backend: ComputeBackend,
    /// Lower numbers are attempted first; CPU fallback uses `u8::MAX`.
    pub priority: u8,
    /// Minimum validated driver/runtime version when applicable.
    pub min_driver_version: Option<DriverVersion>,
    /// Runtime libraries checked passively for driver availability.
    pub runtime_libraries: &'static [&'static str],
}

/// Minimum validated Metal runtime version (macOS 13+ / Metal 3).
pub const MIN_METAL_VERSION: DriverVersion = DriverVersion::new(3, 0);
/// Minimum validated CUDA driver API version (NVIDIA R525+ / CUDA 12.0).
pub const MIN_CUDA_VERSION: DriverVersion = DriverVersion::new(12, 0);
/// Minimum validated Vulkan API version (1.2 with 16-bit storage).
pub const MIN_VULKAN_VERSION: DriverVersion = DriverVersion::new(1, 2);
/// Minimum validated ROCm / HIP runtime version (6.0).
pub const MIN_ROCM_VERSION: DriverVersion = DriverVersion::new(6, 0);

const MACOS_METAL_LIBS: &[&str] = &["Metal.framework"];
const WINDOWS_CUDA_LIBS: &[&str] = &["nvcuda.dll"];
const WINDOWS_VULKAN_LIBS: &[&str] = &["vulkan-1.dll"];
const LINUX_CUDA_LIBS: &[&str] = &["libcuda.so.1", "libcuda.so"];
const LINUX_ROCM_LIBS: &[&str] = &["libamdhip64.so.6", "libamdhip64.so"];
const LINUX_VULKAN_LIBS: &[&str] = &["libvulkan.so.1", "libvulkan.so"];

/// Return the validated backends for `(os, engine)` in preference order.
///
/// Both Parakeet and Whisper execute through `transcribe.cpp` / GGML and share
/// the same validated OS accelerator matrix. Every OS ends with
/// [`ComputeBackend::Cpu`] as the guaranteed fallback.
pub fn supported_backends(os: TargetOs, engine: EngineKind) -> Vec<BackendMatrixEntry> {
    let mut entries = match os {
        TargetOs::MacOs => vec![BackendMatrixEntry {
            os,
            engine,
            backend: ComputeBackend::Metal,
            priority: 1,
            min_driver_version: Some(MIN_METAL_VERSION),
            runtime_libraries: MACOS_METAL_LIBS,
        }],
        TargetOs::Windows => vec![
            BackendMatrixEntry {
                os,
                engine,
                backend: ComputeBackend::Cuda,
                priority: 1,
                min_driver_version: Some(MIN_CUDA_VERSION),
                runtime_libraries: WINDOWS_CUDA_LIBS,
            },
            BackendMatrixEntry {
                os,
                engine,
                backend: ComputeBackend::Vulkan,
                priority: 2,
                min_driver_version: Some(MIN_VULKAN_VERSION),
                runtime_libraries: WINDOWS_VULKAN_LIBS,
            },
        ],
        TargetOs::Linux => vec![
            BackendMatrixEntry {
                os,
                engine,
                backend: ComputeBackend::Cuda,
                priority: 1,
                min_driver_version: Some(MIN_CUDA_VERSION),
                runtime_libraries: LINUX_CUDA_LIBS,
            },
            BackendMatrixEntry {
                os,
                engine,
                backend: ComputeBackend::Rocm,
                priority: 2,
                min_driver_version: Some(MIN_ROCM_VERSION),
                runtime_libraries: LINUX_ROCM_LIBS,
            },
            BackendMatrixEntry {
                os,
                engine,
                backend: ComputeBackend::Vulkan,
                priority: 3,
                min_driver_version: Some(MIN_VULKAN_VERSION),
                runtime_libraries: LINUX_VULKAN_LIBS,
            },
        ],
        TargetOs::Other => Vec::new(),
    };
    entries.push(BackendMatrixEntry {
        os,
        engine,
        backend: ComputeBackend::Cpu,
        priority: u8::MAX,
        min_driver_version: None,
        runtime_libraries: &[],
    });
    entries
}

/// Outcome of passively probing one GPU runtime/driver on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeProbeStatus {
    /// Runtime/driver appears present and ready to be initialized by the
    /// native engine. `driver_version` is `Some` when the probe can read a
    /// version number; `device_count` must be at least 1 to use the backend.
    Available {
        driver_version: Option<DriverVersion>,
        device_count: usize,
    },
    /// Required driver or runtime shared library is absent.
    DriverMissing,
    /// Driver or runtime is present but older than the minimum validated
    /// version for this backend.
    DriverTooOld {
        found: DriverVersion,
        minimum: DriverVersion,
    },
    /// Driver/runtime is present, but no compatible GPU device was detected
    /// (for example headless VM, software adapter only, or disabled by policy).
    NoCompatibleDevice,
    /// Backend is disabled by `TRANSCRIBE_BACKENDS` environment narrowing.
    DisabledByEnv,
    /// Backend is not supported on this operating system.
    UnsupportedOs,
    /// Backend feature was not compiled into this binary.
    NotCompiled,
}

/// Passive probe for GPU driver/runtime availability.
///
/// Implementations must never panic or crash when drivers are absent or
/// incompatible. Tests inject fake probes to exercise Windows, Linux, macOS,
/// and driver-absent hosts deterministically.
pub trait GpuRuntimeProbe {
    fn probe(&self, os: TargetOs, backend: ComputeBackend) -> RuntimeProbeStatus;
}

/// One GPU backend in the OS matrix that was skipped during planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedBackend {
    pub backend: ComputeBackend,
    pub reason: RuntimeProbeStatus,
}

/// Result of evaluating the validated backend selection matrix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendSelectionPlan {
    pub os: TargetOs,
    pub engine: EngineKind,
    pub preference: BackendPreference,
    /// Ordered backends to attempt. Always non-empty and always ends with
    /// [`ComputeBackend::Cpu`].
    pub candidates: Vec<ComputeBackend>,
    /// Supported GPU backends for `os` that were skipped and why.
    pub skipped: Vec<SkippedBackend>,
}

impl BackendSelectionPlan {
    /// Highest-priority backend to try first.
    pub fn preferred(&self) -> ComputeBackend {
        self.candidates
            .first()
            .copied()
            .unwrap_or(ComputeBackend::Cpu)
    }

    /// True when no GPU backends are eligible and only strict CPU will run.
    pub fn is_cpu_only(&self) -> bool {
        self.candidates.len() == 1 && self.candidates[0] == ComputeBackend::Cpu
    }
}

/// Evaluate the validated `(os, engine)` matrix and return an ordered backend
/// selection plan.
///
/// Guarantees:
/// - [`BackendPreference::Cpu`] never calls `probe` and returns strict `[Cpu]`.
/// - Builds with no compiled GPU features never call `probe` and return `[Cpu]`.
/// - Individual uncompiled GPU backends are marked [`RuntimeProbeStatus::NotCompiled`]
///   without calling `probe`.
/// - Drivers below the matrix's minimum version or reporting 0 devices are
///   skipped with typed reasons.
/// - [`ComputeBackend::Cpu`] is always appended as the final fallback.
pub fn select_backend_plan(
    os: TargetOs,
    engine: EngineKind,
    preference: BackendPreference,
    compiled: CompiledBackends,
    probe: &dyn GpuRuntimeProbe,
) -> BackendSelectionPlan {
    if preference == BackendPreference::Cpu {
        return BackendSelectionPlan {
            os,
            engine,
            preference,
            candidates: vec![ComputeBackend::Cpu],
            skipped: Vec::new(),
        };
    }

    let matrix = supported_backends(os, engine);
    let mut candidates = Vec::new();
    let mut skipped = Vec::new();

    for entry in matrix {
        if entry.backend == ComputeBackend::Cpu {
            continue;
        }
        if !compiled.supports(entry.backend) {
            skipped.push(SkippedBackend {
                backend: entry.backend,
                reason: RuntimeProbeStatus::NotCompiled,
            });
            continue;
        }
        match probe.probe(os, entry.backend) {
            RuntimeProbeStatus::Available {
                driver_version,
                device_count,
            } => {
                if device_count == 0 {
                    skipped.push(SkippedBackend {
                        backend: entry.backend,
                        reason: RuntimeProbeStatus::NoCompatibleDevice,
                    });
                    continue;
                }
                if let (Some(minimum), Some(found)) = (entry.min_driver_version, driver_version)
                    && found < minimum
                {
                    skipped.push(SkippedBackend {
                        backend: entry.backend,
                        reason: RuntimeProbeStatus::DriverTooOld { found, minimum },
                    });
                    continue;
                }
                candidates.push(entry.backend);
            }
            reason => skipped.push(SkippedBackend {
                backend: entry.backend,
                reason,
            }),
        }
    }

    candidates.push(ComputeBackend::Cpu);
    BackendSelectionPlan {
        os,
        engine,
        preference,
        candidates,
        skipped,
    }
}

/// Passive host probe that checks `TRANSCRIBE_BACKENDS` narrowing and standard
/// OS runtime library locations without loading or executing GPU drivers.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRuntimeProbe;

impl SystemRuntimeProbe {
    /// Parse the optional `TRANSCRIBE_BACKENDS` environment variable (matching
    /// `transcribe.cpp`'s comma-separated allowlist, e.g. `"cpu"` or
    /// `"cuda,cpu"`). Returns `true` if `backend` is permitted.
    pub fn env_allows_backend(env_value: Option<&str>, backend: ComputeBackend) -> bool {
        if backend == ComputeBackend::Cpu {
            return true;
        }
        let Some(raw) = env_value else {
            return true;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return true;
        }
        trimmed.split(',').any(|token| {
            let item = token.trim().to_ascii_lowercase();
            item == "all" || ComputeBackend::from_device_kind(&item) == backend
        })
    }

    fn probe_with_env(
        os: TargetOs,
        backend: ComputeBackend,
        env_value: Option<&str>,
    ) -> RuntimeProbeStatus {
        if backend == ComputeBackend::Cpu {
            return RuntimeProbeStatus::Available {
                driver_version: None,
                device_count: 1,
            };
        }
        if !Self::env_allows_backend(env_value, backend) {
            return RuntimeProbeStatus::DisabledByEnv;
        }
        match (os, backend) {
            (TargetOs::MacOs, ComputeBackend::Metal) => {
                if Path::new("/System/Library/Frameworks/Metal.framework").exists() {
                    RuntimeProbeStatus::Available {
                        driver_version: None,
                        device_count: 1,
                    }
                } else {
                    RuntimeProbeStatus::DriverMissing
                }
            }
            (TargetOs::Windows, ComputeBackend::Cuda) => {
                probe_windows_system_libraries(WINDOWS_CUDA_LIBS)
            }
            (TargetOs::Windows, ComputeBackend::Vulkan) => {
                probe_windows_system_libraries(WINDOWS_VULKAN_LIBS)
            }
            (TargetOs::Linux, ComputeBackend::Cuda) => {
                probe_linux_libraries(LINUX_CUDA_LIBS, &["/usr/local/cuda/lib64"])
            }
            (TargetOs::Linux, ComputeBackend::Rocm) => {
                probe_linux_libraries(LINUX_ROCM_LIBS, &["/opt/rocm/lib", "/opt/rocm/lib64"])
            }
            (TargetOs::Linux, ComputeBackend::Vulkan) => {
                probe_linux_libraries(LINUX_VULKAN_LIBS, &[])
            }
            _ => RuntimeProbeStatus::UnsupportedOs,
        }
    }
}

impl GpuRuntimeProbe for SystemRuntimeProbe {
    fn probe(&self, os: TargetOs, backend: ComputeBackend) -> RuntimeProbeStatus {
        let env_value = env::var("TRANSCRIBE_BACKENDS").ok();
        Self::probe_with_env(os, backend, env_value.as_deref())
    }
}

fn probe_windows_system_libraries(names: &[&str]) -> RuntimeProbeStatus {
    let system_root = env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let system32 = system_root.join("System32");
    if names.iter().any(|name| system32.join(name).is_file()) {
        RuntimeProbeStatus::Available {
            driver_version: None,
            device_count: 1,
        }
    } else {
        RuntimeProbeStatus::DriverMissing
    }
}

fn probe_linux_libraries(names: &[&str], extra_dirs: &[&str]) -> RuntimeProbeStatus {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(ld_path) = env::var_os("LD_LIBRARY_PATH") {
        dirs.extend(env::split_paths(&ld_path));
    }
    for dir in extra_dirs {
        dirs.push(PathBuf::from(dir));
    }
    for dir in [
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
        "/usr/lib64",
        "/usr/lib",
        "/lib/x86_64-linux-gnu",
        "/lib/aarch64-linux-gnu",
        "/lib64",
    ] {
        dirs.push(PathBuf::from(dir));
    }
    if dirs
        .iter()
        .any(|dir| names.iter().any(|name| dir.join(name).exists()))
    {
        RuntimeProbeStatus::Available {
            driver_version: None,
            device_count: 1,
        }
    } else {
        RuntimeProbeStatus::DriverMissing
    }
}
