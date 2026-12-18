//! Standalone speech worker process.
//!
//! With no arguments the worker speaks the versioned protocol over stdin and
//! stdout using the deterministic mock engine. Diagnostics stay on stderr.
//! `--version` prints the binary version and exits without opening the
//! protocol. Unknown invocations fail with a usage message and exit code 2.

use std::{ffi::OsStr, process::ExitCode};
use voxa_speech::WorkerError;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    match args.next() {
        None => match serve_stdio() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                // WorkerError only carries safe frame or protocol diagnostics.
                eprintln!("voxa-speech: {error}");
                ExitCode::from(1)
            }
        },
        Some(arg) if arg == OsStr::new("--version") && args.next().is_none() => {
            println!("voxa-speech {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(_) => {
            eprintln!("voxa-speech: unsupported invocation");
            eprintln!("usage: voxa-speech [--version]");
            ExitCode::from(2)
        }
    }
}

fn serve_stdio() -> Result<(), WorkerError> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    voxa_speech::serve(&mut input, &mut output)
}
