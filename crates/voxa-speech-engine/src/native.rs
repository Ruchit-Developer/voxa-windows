//! Backend selection, Metal device choice and CPU fallback for native engines.
//!
//! Both real engines load models through the same policy: prefer a registered,
//! supported Metal device when the engine was built with its Metal feature,
//! then retry with strict CPU inference if a Metal device fails to initialize.
//! Backend registration is owned by the worker process and never depends on
//! GPUI or desktop rendering.

use std::path::Path;

use transcribe_cpp::{
    Backend, Device, DeviceType, ErrorKind, Model, ModelOptions, backend_available, devices,
    init_backends_default,
};

use crate::{BackendPreference, ComputeBackend, EngineError};

/// Outcome of one native model load attempt. Only a backend initialization
/// failure triggers the CPU retry; bad or missing model files fail directly.
enum LoadAttempt<T> {
    Loaded(T),
    BackendFailed,
    ModelUnavailable,
}

/// One backend/device attempt in preference order.
struct Candidate {
    backend: Backend,
    device: Option<Device>,
}

impl Candidate {
    fn cpu() -> Self {
        Self {
            backend: Backend::Cpu,
            device: None,
        }
    }

    fn options(&self) -> ModelOptions {
        ModelOptions {
            backend: self.backend,
            device: self.device.clone(),
            ..ModelOptions::default()
        }
    }
}

/// Run attempts in order, retrying only when an accelerator backend fails to
/// initialize. Kept generic over the attempt value so unit tests exercise the
/// retry policy without native hardware.
fn run_attempts<T, C>(
    attempts: Vec<C>,
    mut load: impl FnMut(&C) -> LoadAttempt<T>,
) -> Result<T, EngineError> {
    for candidate in &attempts {
        match load(candidate) {
            LoadAttempt::Loaded(value) => return Ok(value),
            LoadAttempt::BackendFailed => continue,
            LoadAttempt::ModelUnavailable => return Err(EngineError::ModelUnavailable),
        }
    }
    Err(EngineError::ModelUnavailable)
}

/// Ordered backend candidates. CPU is always the final fallback, and a CPU
/// preference or CPU-only build never initializes the Metal backend.
fn candidates(preference: BackendPreference, metal_build: bool) -> Vec<Candidate> {
    if preference == BackendPreference::Cpu || !metal_build {
        return vec![Candidate::cpu()];
    }
    // Static builds treat this as a no-op; dynamic builds register their
    // provider modules before enumeration. It is safe and idempotent.
    let _ = init_backends_default();
    if !backend_available(Backend::Metal) {
        return vec![Candidate::cpu()];
    }
    let mut metal: Vec<Device> = devices()
        .into_iter()
        .filter(|device| {
            device.kind.eq_ignore_ascii_case("metal")
                && !matches!(device.device_type, DeviceType::Cpu | DeviceType::Accel)
        })
        .collect();
    // Prefer dedicated GPUs and devices with more memory, then enumerate the
    // remaining supported Metal devices. Exact selection fails rather than
    // silently choosing another device, so a failed device can be retried in
    // order before falling back to CPU.
    metal.sort_by(|left, right| {
        device_rank(right)
            .cmp(&device_rank(left))
            .then_with(|| right.memory_total.cmp(&left.memory_total))
            .then_with(|| left.index.cmp(&right.index))
    });
    if metal.is_empty() {
        return vec![Candidate::cpu()];
    }
    metal
        .into_iter()
        .map(|device| Candidate {
            backend: Backend::Metal,
            device: Some(device),
        })
        .chain(std::iter::once(Candidate::cpu()))
        .collect()
}

fn device_rank(device: &Device) -> u8 {
    match device.device_type {
        DeviceType::Gpu => 2,
        DeviceType::Igpu | DeviceType::Unknown => 1,
        DeviceType::Cpu | DeviceType::Accel => 0,
    }
}

/// Load a verified native model with the engine's compiled accelerator policy,
/// then run `open` to validate capabilities and build the engine-specific
/// session. `open` failures do not retry because model loading already
/// succeeded.
pub(crate) fn load_with_fallback<T>(
    path: &Path,
    preference: BackendPreference,
    metal_build: bool,
    mut open: impl FnMut(&Model, ComputeBackend) -> Result<T, EngineError>,
) -> Result<(T, ComputeBackend), EngineError> {
    let choices = candidates(preference, metal_build);
    let loaded = run_attempts(choices, |candidate| {
        match Model::load_with(path, &candidate.options()) {
            Ok(model) => {
                let active = active_backend(&model);
                LoadAttempt::Loaded((model, active))
            }
            Err(error) if matches!(error.kind(), ErrorKind::Backend) => LoadAttempt::BackendFailed,
            Err(_) => LoadAttempt::ModelUnavailable,
        }
    })?;
    let (model, active) = loaded;
    let opened = open(&model, active)?;
    Ok((opened, active))
}

fn active_backend(model: &Model) -> ComputeBackend {
    if let Ok(device) = model.device() {
        let backend = ComputeBackend::from_device_kind(&device.kind);
        if backend != ComputeBackend::Other {
            return backend;
        }
    }
    ComputeBackend::from_native(&model.backend())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum FakeCandidate {
        Metal,
        Cpu,
    }

    #[test]
    fn accelerator_failure_retries_on_cpu() {
        let attempts = run_attempts(
            vec![FakeCandidate::Metal, FakeCandidate::Cpu],
            |candidate| match candidate {
                FakeCandidate::Metal => LoadAttempt::BackendFailed,
                FakeCandidate::Cpu => LoadAttempt::Loaded(FakeCandidate::Cpu),
            },
        );
        assert_eq!(attempts, Ok(FakeCandidate::Cpu));
    }

    #[test]
    fn model_failure_does_not_retry_and_returns_unavailable() {
        let mut visited = Vec::new();
        let result: Result<(), EngineError> = run_attempts(
            vec![FakeCandidate::Metal, FakeCandidate::Cpu],
            |candidate| {
                visited.push(*candidate);
                LoadAttempt::ModelUnavailable
            },
        );
        assert_eq!(result, Err(EngineError::ModelUnavailable));
        assert_eq!(visited, vec![FakeCandidate::Metal]);
    }

    #[test]
    fn cpu_preference_and_cpu_only_builds_never_try_metal() {
        let cpu = candidates(BackendPreference::Cpu, true);
        assert_eq!(cpu.len(), 1);
        assert_eq!(cpu[0].backend, Backend::Cpu);
        assert!(cpu[0].device.is_none());

        let cpu_only = candidates(BackendPreference::Auto, false);
        assert_eq!(cpu_only.len(), 1);
        assert_eq!(cpu_only[0].backend, Backend::Cpu);
        assert!(cpu_only[0].device.is_none());
    }

    #[test]
    fn native_backend_names_map_to_stable_values() {
        assert_eq!(ComputeBackend::from_native("cpu"), ComputeBackend::Cpu);
        assert_eq!(ComputeBackend::from_native("CPU"), ComputeBackend::Cpu);
        assert_eq!(ComputeBackend::from_native("metal"), ComputeBackend::Metal);
        assert_eq!(ComputeBackend::from_native("Metal "), ComputeBackend::Metal);
        assert_eq!(ComputeBackend::from_native("MTL0"), ComputeBackend::Metal);
        assert_eq!(ComputeBackend::from_native("vulkan"), ComputeBackend::Other);
        assert_eq!(
            ComputeBackend::from_device_kind("metal"),
            ComputeBackend::Metal
        );
        assert_eq!(ComputeBackend::from_device_kind("cpu"), ComputeBackend::Cpu);
        assert_eq!(ComputeBackend::Cpu.as_str(), "cpu");
        assert_eq!(ComputeBackend::Metal.as_str(), "metal");
    }
}
