use std::{cell::Cell, time::Instant};

use voxa_speech_engine::{
    BackendPreference, CompiledBackends, ComputeBackend, DriverVersion, EngineKind, EngineModel,
    GpuRuntimeProbe, MIN_CUDA_VERSION, MIN_METAL_VERSION, MIN_ROCM_VERSION, MIN_VULKAN_VERSION,
    MockEngine, RuntimeProbeStatus, SAMPLE_RATE_HZ, SkippedBackend, SpeechEngine,
    SystemRuntimeProbe, TargetOs, TranscriptionRequest, select_backend_plan, supported_backends,
};

struct CountingProbe<F> {
    calls: Cell<usize>,
    handler: F,
}

impl<F> CountingProbe<F>
where
    F: Fn(TargetOs, ComputeBackend) -> RuntimeProbeStatus,
{
    fn new(handler: F) -> Self {
        Self {
            calls: Cell::new(0),
            handler,
        }
    }

    fn call_count(&self) -> usize {
        self.calls.get()
    }
}

impl<F> GpuRuntimeProbe for CountingProbe<F>
where
    F: Fn(TargetOs, ComputeBackend) -> RuntimeProbeStatus,
{
    fn probe(&self, os: TargetOs, backend: ComputeBackend) -> RuntimeProbeStatus {
        self.calls.set(self.calls.get() + 1);
        (self.handler)(os, backend)
    }
}

fn all_gpu_compiled() -> CompiledBackends {
    CompiledBackends {
        metal: true,
        cuda: true,
        vulkan: true,
        rocm: true,
    }
}

/// Generate a deterministic canonical 16 kHz mono signed 16-bit PCM synthetic
/// reference recording (modulated speech-band multi-harmonic bursts with short
/// pauses). Contains no personal audio or external fixture data.
fn generate_reference_recording(duration_secs: u32) -> Vec<i16> {
    let total_samples = (duration_secs as usize) * (SAMPLE_RATE_HZ as usize);
    let mut pcm = Vec::with_capacity(total_samples);
    let sr = SAMPLE_RATE_HZ as f32;
    let tau = std::f32::consts::TAU;
    for i in 0..total_samples {
        let t = i as f32 / sr;
        // 0.8s active phrase bursts separated by 0.2s pauses.
        let cycle = t % 1.0;
        if cycle >= 0.8 {
            pcm.push(0);
            continue;
        }
        // Smooth envelope to avoid clicks.
        let env = (cycle * 12.5).min(1.0).min(((0.8 - cycle) * 12.5).min(1.0));
        // Speech-band formants (~180 Hz fundamental + 540 Hz + 1420 Hz).
        let f0 = 180.0 + 35.0 * (tau * 1.5 * t).sin();
        let sample = 0.45 * (tau * f0 * t).sin()
            + 0.30 * (tau * (f0 * 3.0) * t).sin()
            + 0.15 * (tau * 1420.0 * t).sin();
        let scaled = (sample * env * 12_000.0).clamp(i16::MIN as f32, i16::MAX as f32);
        pcm.push(scaled as i16);
    }
    pcm
}

#[derive(Debug, Clone, Copy)]
struct BenchmarkResult {
    audio_duration_ms: u64,
    wall_clock_ms: u64,
    finalization_ms: u64,
    rtf: f64,
}

fn measure_engine(
    engine: &mut impl SpeechEngine,
    model: EngineModel,
    samples: &[i16],
) -> BenchmarkResult {
    let started = Instant::now();
    let result = engine
        .transcribe(TranscriptionRequest::new(model, false), samples)
        .expect("reference recording transcription");
    let wall_clock_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let audio_duration_ms = result.duration_ms.max(1);
    let rtf = wall_clock_ms as f64 / audio_duration_ms as f64;
    BenchmarkResult {
        audio_duration_ms: result.duration_ms,
        wall_clock_ms,
        finalization_ms: result.finalization_ms,
        rtf,
    }
}

#[test]
fn supported_matrix_matches_validated_os_priority_order() {
    for engine in [EngineKind::Parakeet, EngineKind::Whisper] {
        let mac: Vec<ComputeBackend> = supported_backends(TargetOs::MacOs, engine)
            .into_iter()
            .map(|e| e.backend)
            .collect();
        assert_eq!(mac, vec![ComputeBackend::Metal, ComputeBackend::Cpu]);

        let win: Vec<ComputeBackend> = supported_backends(TargetOs::Windows, engine)
            .into_iter()
            .map(|e| e.backend)
            .collect();
        assert_eq!(
            win,
            vec![
                ComputeBackend::Cuda,
                ComputeBackend::Vulkan,
                ComputeBackend::Cpu,
            ]
        );

        let linux: Vec<ComputeBackend> = supported_backends(TargetOs::Linux, engine)
            .into_iter()
            .map(|e| e.backend)
            .collect();
        assert_eq!(
            linux,
            vec![
                ComputeBackend::Cuda,
                ComputeBackend::Rocm,
                ComputeBackend::Vulkan,
                ComputeBackend::Cpu,
            ]
        );

        let other: Vec<ComputeBackend> = supported_backends(TargetOs::Other, engine)
            .into_iter()
            .map(|e| e.backend)
            .collect();
        assert_eq!(other, vec![ComputeBackend::Cpu]);
    }
}

#[test]
fn windows_selection_prefers_cuda_then_vulkan_and_falls_back_to_cpu() {
    // Both CUDA 12.4 and Vulkan 1.3 available.
    let both = CountingProbe::new(|_, backend| match backend {
        ComputeBackend::Cuda => RuntimeProbeStatus::Available {
            driver_version: Some(DriverVersion::new(12, 4)),
            device_count: 1,
        },
        ComputeBackend::Vulkan => RuntimeProbeStatus::Available {
            driver_version: Some(DriverVersion::new(1, 3)),
            device_count: 1,
        },
        _ => RuntimeProbeStatus::UnsupportedOs,
    });
    let plan = select_backend_plan(
        TargetOs::Windows,
        EngineKind::Whisper,
        BackendPreference::Auto,
        all_gpu_compiled(),
        &both,
    );
    assert_eq!(
        plan.candidates,
        vec![
            ComputeBackend::Cuda,
            ComputeBackend::Vulkan,
            ComputeBackend::Cpu
        ]
    );
    assert_eq!(plan.preferred(), ComputeBackend::Cuda);
    assert!(!plan.is_cpu_only());
    assert!(plan.skipped.is_empty());

    // CUDA driver too old (11.8 < 12.0); Vulkan 1.3 takes over.
    let old_cuda = CountingProbe::new(|_, backend| match backend {
        ComputeBackend::Cuda => RuntimeProbeStatus::Available {
            driver_version: Some(DriverVersion::new(11, 8)),
            device_count: 1,
        },
        ComputeBackend::Vulkan => RuntimeProbeStatus::Available {
            driver_version: Some(DriverVersion::new(1, 3)),
            device_count: 1,
        },
        _ => RuntimeProbeStatus::DriverMissing,
    });
    let plan = select_backend_plan(
        TargetOs::Windows,
        EngineKind::Parakeet,
        BackendPreference::Auto,
        all_gpu_compiled(),
        &old_cuda,
    );
    assert_eq!(
        plan.candidates,
        vec![ComputeBackend::Vulkan, ComputeBackend::Cpu]
    );
    assert_eq!(
        plan.skipped,
        vec![SkippedBackend {
            backend: ComputeBackend::Cuda,
            reason: RuntimeProbeStatus::DriverTooOld {
                found: DriverVersion::new(11, 8),
                minimum: MIN_CUDA_VERSION,
            },
        }]
    );

    // Driverless Windows machine (no nvcuda.dll or vulkan-1.dll): clean CPU fallback.
    let driverless = CountingProbe::new(|_, _| RuntimeProbeStatus::DriverMissing);
    let plan = select_backend_plan(
        TargetOs::Windows,
        EngineKind::Whisper,
        BackendPreference::Auto,
        all_gpu_compiled(),
        &driverless,
    );
    assert_eq!(plan.candidates, vec![ComputeBackend::Cpu]);
    assert!(plan.is_cpu_only());
    assert_eq!(plan.skipped.len(), 2);
}

#[test]
fn linux_selection_handles_cuda_rocm_vulkan_headless_and_driverless() {
    // AMD GPU on Linux: CUDA absent, ROCm 6.2 and Vulkan 1.3 present.
    let amd_host = CountingProbe::new(|_, backend| match backend {
        ComputeBackend::Cuda => RuntimeProbeStatus::DriverMissing,
        ComputeBackend::Rocm => RuntimeProbeStatus::Available {
            driver_version: Some(DriverVersion::new(6, 2)),
            device_count: 1,
        },
        ComputeBackend::Vulkan => RuntimeProbeStatus::Available {
            driver_version: Some(DriverVersion::new(1, 3)),
            device_count: 1,
        },
        _ => RuntimeProbeStatus::UnsupportedOs,
    });
    let plan = select_backend_plan(
        TargetOs::Linux,
        EngineKind::Parakeet,
        BackendPreference::Auto,
        all_gpu_compiled(),
        &amd_host,
    );
    assert_eq!(
        plan.candidates,
        vec![
            ComputeBackend::Rocm,
            ComputeBackend::Vulkan,
            ComputeBackend::Cpu,
        ]
    );
    assert_eq!(
        plan.skipped,
        vec![SkippedBackend {
            backend: ComputeBackend::Cuda,
            reason: RuntimeProbeStatus::DriverMissing,
        }]
    );

    // Old ROCm (5.7 < 6.0) + headless Vulkan (0 devices) -> CPU fallback.
    let incompatible = CountingProbe::new(|_, backend| match backend {
        ComputeBackend::Cuda => RuntimeProbeStatus::DriverMissing,
        ComputeBackend::Rocm => RuntimeProbeStatus::Available {
            driver_version: Some(DriverVersion::new(5, 7)),
            device_count: 1,
        },
        ComputeBackend::Vulkan => RuntimeProbeStatus::Available {
            driver_version: Some(DriverVersion::new(1, 3)),
            device_count: 0,
        },
        _ => RuntimeProbeStatus::UnsupportedOs,
    });
    let plan = select_backend_plan(
        TargetOs::Linux,
        EngineKind::Whisper,
        BackendPreference::Auto,
        all_gpu_compiled(),
        &incompatible,
    );
    assert_eq!(plan.candidates, vec![ComputeBackend::Cpu]);
    assert!(plan.is_cpu_only());
    assert_eq!(
        plan.skipped,
        vec![
            SkippedBackend {
                backend: ComputeBackend::Cuda,
                reason: RuntimeProbeStatus::DriverMissing,
            },
            SkippedBackend {
                backend: ComputeBackend::Rocm,
                reason: RuntimeProbeStatus::DriverTooOld {
                    found: DriverVersion::new(5, 7),
                    minimum: MIN_ROCM_VERSION,
                },
            },
            SkippedBackend {
                backend: ComputeBackend::Vulkan,
                reason: RuntimeProbeStatus::NoCompatibleDevice,
            },
        ]
    );
}

#[test]
fn macos_selection_only_considers_metal_and_falls_back_to_cpu() {
    let metal_ok = CountingProbe::new(|_, backend| match backend {
        ComputeBackend::Metal => RuntimeProbeStatus::Available {
            driver_version: Some(MIN_METAL_VERSION),
            device_count: 1,
        },
        _ => RuntimeProbeStatus::UnsupportedOs,
    });
    let plan = select_backend_plan(
        TargetOs::MacOs,
        EngineKind::Parakeet,
        BackendPreference::Auto,
        all_gpu_compiled(),
        &metal_ok,
    );
    assert_eq!(
        plan.candidates,
        vec![ComputeBackend::Metal, ComputeBackend::Cpu]
    );
    assert_eq!(metal_ok.call_count(), 1);

    let metal_old = CountingProbe::new(|_, _| RuntimeProbeStatus::Available {
        driver_version: Some(DriverVersion::new(2, 4)),
        device_count: 1,
    });
    let plan = select_backend_plan(
        TargetOs::MacOs,
        EngineKind::Whisper,
        BackendPreference::Auto,
        all_gpu_compiled(),
        &metal_old,
    );
    assert!(plan.is_cpu_only());
    assert_eq!(
        plan.skipped,
        vec![SkippedBackend {
            backend: ComputeBackend::Metal,
            reason: RuntimeProbeStatus::DriverTooOld {
                found: DriverVersion::new(2, 4),
                minimum: MIN_METAL_VERSION,
            },
        }]
    );
}

#[test]
fn cpu_preference_and_cpu_only_builds_never_probe_any_gpu_driver() {
    let panic_probe = CountingProbe::new(|_, _| {
        panic!("GPU runtime probe must not be called for CPU preference or CPU-only builds")
    });

    for os in [TargetOs::MacOs, TargetOs::Windows, TargetOs::Linux] {
        let cpu_pref = select_backend_plan(
            os,
            EngineKind::Whisper,
            BackendPreference::Cpu,
            all_gpu_compiled(),
            &panic_probe,
        );
        assert!(cpu_pref.is_cpu_only());
        assert!(cpu_pref.skipped.is_empty());

        let cpu_build = select_backend_plan(
            os,
            EngineKind::Parakeet,
            BackendPreference::Auto,
            CompiledBackends::default(),
            &panic_probe,
        );
        assert!(cpu_build.is_cpu_only());
        assert!(
            cpu_build
                .skipped
                .iter()
                .all(|s| s.reason == RuntimeProbeStatus::NotCompiled)
        );
    }
    assert_eq!(panic_probe.call_count(), 0);
}

#[test]
fn partial_gpu_build_skips_uncompiled_backends_without_probing_them() {
    let vulkan_only = CompiledBackends {
        vulkan: true,
        ..CompiledBackends::default()
    };
    let probe = CountingProbe::new(|_, backend| {
        assert_eq!(backend, ComputeBackend::Vulkan);
        RuntimeProbeStatus::Available {
            driver_version: Some(MIN_VULKAN_VERSION),
            device_count: 1,
        }
    });
    let plan = select_backend_plan(
        TargetOs::Windows,
        EngineKind::Whisper,
        BackendPreference::Auto,
        vulkan_only,
        &probe,
    );
    assert_eq!(probe.call_count(), 1);
    assert_eq!(
        plan.candidates,
        vec![ComputeBackend::Vulkan, ComputeBackend::Cpu]
    );
    assert_eq!(
        plan.skipped,
        vec![SkippedBackend {
            backend: ComputeBackend::Cuda,
            reason: RuntimeProbeStatus::NotCompiled,
        }]
    );
}

#[test]
fn system_probe_env_filtering_and_backend_parsing() {
    assert!(SystemRuntimeProbe::env_allows_backend(
        None,
        ComputeBackend::Cuda
    ));
    assert!(SystemRuntimeProbe::env_allows_backend(
        Some(""),
        ComputeBackend::Vulkan
    ));
    assert!(!SystemRuntimeProbe::env_allows_backend(
        Some("cpu"),
        ComputeBackend::Metal
    ));
    assert!(!SystemRuntimeProbe::env_allows_backend(
        Some("cpu"),
        ComputeBackend::Cuda
    ));
    assert!(SystemRuntimeProbe::env_allows_backend(
        Some("cpu"),
        ComputeBackend::Cpu
    ));
    assert!(SystemRuntimeProbe::env_allows_backend(
        Some("vulkan,cpu"),
        ComputeBackend::Vulkan
    ));
    assert!(!SystemRuntimeProbe::env_allows_backend(
        Some("vulkan,cpu"),
        ComputeBackend::Cuda
    ));
    assert!(SystemRuntimeProbe::env_allows_backend(
        Some("all"),
        ComputeBackend::Rocm
    ));

    assert!(!ComputeBackend::Cpu.is_gpu());
    assert!(ComputeBackend::Metal.is_gpu());
    assert!(ComputeBackend::Cuda.is_gpu());
    assert!(ComputeBackend::Vulkan.is_gpu());
    assert!(ComputeBackend::Rocm.is_gpu());
    assert!(!ComputeBackend::Other.is_gpu());

    assert_eq!(ComputeBackend::from_native("CUDA0"), ComputeBackend::Cuda);
    assert_eq!(
        ComputeBackend::from_native("Vulkan0"),
        ComputeBackend::Vulkan
    );
    assert_eq!(ComputeBackend::from_native("VK0"), ComputeBackend::Vulkan);
    assert_eq!(ComputeBackend::from_native("HIP0"), ComputeBackend::Rocm);
    assert_eq!(ComputeBackend::from_native("ROCm0"), ComputeBackend::Rocm);
    assert_eq!(
        ComputeBackend::from_device_kind("hip"),
        ComputeBackend::Rocm
    );
    assert_eq!(
        ComputeBackend::from_device_kind("vk"),
        ComputeBackend::Vulkan
    );
}

#[test]
fn reference_recording_benchmark_harness_is_deterministic_on_mock_engine() {
    let first = generate_reference_recording(5);
    let second = generate_reference_recording(5);
    assert_eq!(first.len(), 5 * SAMPLE_RATE_HZ as usize);
    assert_eq!(first, second);

    let mut engine = MockEngine::new();
    engine.load_model(EngineModel::WhisperBase).unwrap();
    let bench = measure_engine(&mut engine, EngineModel::WhisperBase, &first);
    assert_eq!(bench.audio_duration_ms, 5_000);
    assert_eq!(bench.finalization_ms, 0);
    assert!(bench.wall_clock_ms < 10_000);
    assert!(bench.rtf >= 0.0);
}

#[cfg(feature = "whisper")]
#[test]
#[ignore = "requires local Whisper model weights in VOXA_MODELS_DIR (e.g. target/ggml-base.bin)"]
fn benchmark_whisper_reference_recording_cpu_vs_gpu_and_driver_absent_fallback() {
    use std::path::PathBuf;
    use std::process::Command;
    use voxa_speech_engine::{WHISPER_BASE_FILE, WHISPER_SMALL_FILE, WhisperEngine};

    const DRIVER_ABSENT_CHILD: &str = "VOXA_GPU_BENCH_DRIVER_ABSENT_CHILD";
    let models_dir = std::env::var_os("VOXA_MODELS_DIR")
        .map(PathBuf::from)
        .expect("set VOXA_MODELS_DIR to a directory containing verified Whisper weights");
    let samples = generate_reference_recording(5);

    if std::env::var_os(DRIVER_ABSENT_CHILD).is_some() {
        let mut fallback =
            WhisperEngine::new(&models_dir).with_backend_preference(BackendPreference::Auto);
        fallback
            .load_model(EngineModel::WhisperBase)
            .expect("load WhisperBase with TRANSCRIBE_BACKENDS=cpu");
        assert_eq!(fallback.active_backend(), Some(ComputeBackend::Cpu));
        let bench = measure_engine(&mut fallback, EngineModel::WhisperBase, &samples);
        eprintln!(
            "whisper-base driver-absent fallback: backend={} audio_ms={} wall_ms={} finalization_ms={} rtf={:.4}",
            fallback.active_backend().unwrap().as_str(),
            bench.audio_duration_ms,
            bench.wall_clock_ms,
            bench.finalization_ms,
            bench.rtf
        );
        return;
    }

    for (model, file, label) in [
        (EngineModel::WhisperBase, WHISPER_BASE_FILE, "whisper-base"),
        (
            EngineModel::WhisperSmall,
            WHISPER_SMALL_FILE,
            "whisper-small",
        ),
    ] {
        if !models_dir.join(file).is_file() {
            continue;
        }
        let mut cpu =
            WhisperEngine::new(&models_dir).with_backend_preference(BackendPreference::Cpu);
        cpu.load_model(model).expect("load Whisper on CPU");
        assert_eq!(cpu.active_backend(), Some(ComputeBackend::Cpu));
        let cpu_bench = measure_engine(&mut cpu, model, &samples);
        cpu.unload_model().unwrap();

        let mut auto =
            WhisperEngine::new(&models_dir).with_backend_preference(BackendPreference::Auto);
        auto.load_model(model).expect("load Whisper with Auto");
        let auto_backend = auto.active_backend().expect("active backend");
        let auto_bench = measure_engine(&mut auto, model, &samples);
        auto.unload_model().unwrap();

        let speedup = if auto_bench.wall_clock_ms > 0 {
            cpu_bench.wall_clock_ms as f64 / auto_bench.wall_clock_ms as f64
        } else {
            1.0
        };
        eprintln!(
            "{label} CPU:  backend=cpu audio_ms={} wall_ms={} finalization_ms={} rtf={:.4}",
            cpu_bench.audio_duration_ms,
            cpu_bench.wall_clock_ms,
            cpu_bench.finalization_ms,
            cpu_bench.rtf
        );
        eprintln!(
            "{label} Auto: backend={} audio_ms={} wall_ms={} finalization_ms={} rtf={:.4} speedup={:.2}x",
            auto_backend.as_str(),
            auto_bench.audio_duration_ms,
            auto_bench.wall_clock_ms,
            auto_bench.finalization_ms,
            auto_bench.rtf,
            speedup
        );
    }

    // Exercise driver-absent fallback in a clean child process via TRANSCRIBE_BACKENDS=cpu.
    let status = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("benchmark_whisper_reference_recording_cpu_vs_gpu_and_driver_absent_fallback")
        .arg("--ignored")
        .arg("--nocapture")
        .env(DRIVER_ABSENT_CHILD, "1")
        .env("TRANSCRIBE_BACKENDS", "cpu")
        .env("VOXA_MODELS_DIR", &models_dir)
        .status()
        .expect("spawn driver-absent fallback child");
    assert!(status.success(), "driver-absent fallback child failed");
}

#[cfg(feature = "parakeet")]
#[test]
#[ignore = "requires local Parakeet GGUF weights in VOXA_MODELS_DIR"]
fn benchmark_parakeet_reference_recording_cpu_vs_gpu_and_driver_absent_fallback() {
    use std::path::PathBuf;
    use std::process::Command;
    use voxa_speech_engine::ParakeetEngine;

    const DRIVER_ABSENT_CHILD: &str = "VOXA_GPU_BENCH_PARAKEET_DRIVER_ABSENT_CHILD";
    let models_dir = std::env::var_os("VOXA_MODELS_DIR")
        .map(PathBuf::from)
        .expect("set VOXA_MODELS_DIR to a directory containing verified Parakeet weights");
    let samples = generate_reference_recording(5);

    if std::env::var_os(DRIVER_ABSENT_CHILD).is_some() {
        let mut fallback =
            ParakeetEngine::new(&models_dir).with_backend_preference(BackendPreference::Auto);
        fallback
            .load_model(EngineModel::ParakeetUnifiedEnglish)
            .expect("load Parakeet with TRANSCRIBE_BACKENDS=cpu");
        assert_eq!(fallback.active_backend(), Some(ComputeBackend::Cpu));
        let bench = measure_engine(&mut fallback, EngineModel::ParakeetUnifiedEnglish, &samples);
        eprintln!(
            "parakeet driver-absent fallback: backend={} audio_ms={} wall_ms={} finalization_ms={} rtf={:.4}",
            fallback.active_backend().unwrap().as_str(),
            bench.audio_duration_ms,
            bench.wall_clock_ms,
            bench.finalization_ms,
            bench.rtf
        );
        return;
    }

    let mut cpu = ParakeetEngine::new(&models_dir).with_backend_preference(BackendPreference::Cpu);
    cpu.load_model(EngineModel::ParakeetUnifiedEnglish)
        .expect("load Parakeet on CPU");
    assert_eq!(cpu.active_backend(), Some(ComputeBackend::Cpu));
    let cpu_bench = measure_engine(&mut cpu, EngineModel::ParakeetUnifiedEnglish, &samples);
    cpu.unload_model().unwrap();

    let mut auto =
        ParakeetEngine::new(&models_dir).with_backend_preference(BackendPreference::Auto);
    auto.load_model(EngineModel::ParakeetUnifiedEnglish)
        .expect("load Parakeet with Auto");
    let auto_backend = auto.active_backend().expect("active backend");
    let auto_bench = measure_engine(&mut auto, EngineModel::ParakeetUnifiedEnglish, &samples);
    auto.unload_model().unwrap();

    let speedup = if auto_bench.wall_clock_ms > 0 {
        cpu_bench.wall_clock_ms as f64 / auto_bench.wall_clock_ms as f64
    } else {
        1.0
    };
    eprintln!(
        "parakeet CPU:  backend=cpu audio_ms={} wall_ms={} finalization_ms={} rtf={:.4}",
        cpu_bench.audio_duration_ms,
        cpu_bench.wall_clock_ms,
        cpu_bench.finalization_ms,
        cpu_bench.rtf
    );
    eprintln!(
        "parakeet Auto: backend={} audio_ms={} wall_ms={} finalization_ms={} rtf={:.4} speedup={:.2}x",
        auto_backend.as_str(),
        auto_bench.audio_duration_ms,
        auto_bench.wall_clock_ms,
        auto_bench.finalization_ms,
        auto_bench.rtf,
        speedup
    );

    let status = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("benchmark_parakeet_reference_recording_cpu_vs_gpu_and_driver_absent_fallback")
        .arg("--ignored")
        .arg("--nocapture")
        .env(DRIVER_ABSENT_CHILD, "1")
        .env("TRANSCRIBE_BACKENDS", "cpu")
        .env("VOXA_MODELS_DIR", &models_dir)
        .status()
        .expect("spawn driver-absent fallback child");
    assert!(status.success(), "driver-absent fallback child failed");
}
