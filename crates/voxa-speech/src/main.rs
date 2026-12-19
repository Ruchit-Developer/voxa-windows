//! Standalone speech worker process.
//!
//! Handshakes and framed commands travel over stdin and stdout; diagnostics
//! stay on stderr.
//!
//! With no arguments the worker serves the deterministic mock engine.
//! `--version` prints the binary version and exits without opening the
//! protocol. With the `parakeet` feature, `--engine parakeet [--model-dir
//! PATH] [--backend auto|cpu]` serves real Parakeet streaming inference; with
//! the `whisper` feature, `--engine whisper [--model-dir PATH] [--backend
//! auto|cpu]` serves real Whisper batch inference. Both use local model files
//! only (see `VOXA_MODEL_DIR` for the default models directory). Unknown
//! invocations fail with a usage message and exit code 2.

use std::ffi::OsStr;
#[cfg(any(feature = "parakeet", feature = "whisper"))]
use std::path::PathBuf;
use std::process::ExitCode;
use voxa_speech::WorkerError;
#[cfg(any(feature = "parakeet", feature = "whisper"))]
use voxa_speech_engine::BackendPreference;

enum Invocation {
    Mock,
    Version,
    #[cfg(feature = "parakeet")]
    Parakeet {
        models_dir: Option<PathBuf>,
        backend: BackendPreference,
    },
    #[cfg(feature = "whisper")]
    Whisper {
        models_dir: Option<PathBuf>,
        backend: BackendPreference,
    },
}

fn main() -> ExitCode {
    match parse_args() {
        Ok(Invocation::Mock) => run(serve_stdio()),
        Ok(Invocation::Version) => {
            println!("voxa-speech {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        #[cfg(feature = "parakeet")]
        Ok(Invocation::Parakeet {
            models_dir,
            backend,
        }) => run(serve_parakeet_stdio(models_dir, backend)),
        #[cfg(feature = "whisper")]
        Ok(Invocation::Whisper {
            models_dir,
            backend,
        }) => run(serve_whisper_stdio(models_dir, backend)),
        Err(()) => {
            eprintln!("voxa-speech: unsupported invocation");
            eprintln!("{}", voxa_speech::USAGE);
            ExitCode::from(2)
        }
    }
}

fn run(result: Result<(), WorkerError>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // WorkerError only carries safe frame or protocol diagnostics.
            eprintln!("voxa-speech: {error}");
            ExitCode::from(1)
        }
    }
}

fn parse_args() -> Result<Invocation, ()> {
    let mut args = std::env::args_os().skip(1);
    match args.next() {
        None => Ok(Invocation::Mock),
        Some(arg) if arg == OsStr::new("--version") && args.next().is_none() => {
            Ok(Invocation::Version)
        }
        #[cfg(any(feature = "parakeet", feature = "whisper"))]
        Some(arg) if arg == OsStr::new("--engine") => {
            let engine = args.next().ok_or(())?;
            let mut models_dir = None;
            let mut backend = None;
            while let Some(flag) = args.next() {
                let value = args.next().ok_or(())?;
                if flag == OsStr::new("--model-dir") && models_dir.is_none() {
                    models_dir = Some(PathBuf::from(value));
                } else if flag == OsStr::new("--backend") && backend.is_none() {
                    backend = Some(match value.as_os_str() {
                        value if value == OsStr::new("auto") => BackendPreference::Auto,
                        value if value == OsStr::new("cpu") => BackendPreference::Cpu,
                        _ => return Err(()),
                    });
                } else {
                    return Err(());
                }
            }
            let backend = backend.unwrap_or_default();
            if cfg!(feature = "parakeet") && engine == OsStr::new("parakeet") {
                #[cfg(feature = "parakeet")]
                return Ok(Invocation::Parakeet {
                    models_dir,
                    backend,
                });
                #[allow(unreachable_code)]
                return Err(());
            }
            if cfg!(feature = "whisper") && engine == OsStr::new("whisper") {
                #[cfg(feature = "whisper")]
                return Ok(Invocation::Whisper {
                    models_dir,
                    backend,
                });
                #[allow(unreachable_code)]
                return Err(());
            }
            Err(())
        }
        Some(_) => Err(()),
    }
}

fn serve_stdio() -> Result<(), WorkerError> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    voxa_speech::serve(&mut input, &mut output)
}

#[cfg(feature = "parakeet")]
fn serve_parakeet_stdio(
    models_dir: Option<PathBuf>,
    backend: BackendPreference,
) -> Result<(), WorkerError> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    voxa_speech::serve_parakeet_with_preference(
        &mut input,
        &mut output,
        models_dir.as_deref(),
        backend,
    )
}

#[cfg(feature = "whisper")]
fn serve_whisper_stdio(
    models_dir: Option<PathBuf>,
    backend: BackendPreference,
) -> Result<(), WorkerError> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    voxa_speech::serve_whisper_with_preference(stdin, &mut output, models_dir.as_deref(), backend)
}
