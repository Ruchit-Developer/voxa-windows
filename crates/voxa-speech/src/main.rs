//! Separate speech worker process. Protocol and inference are not wired yet.

use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let version = args
        .next()
        .is_some_and(|arg| arg.to_str() == Some("--version"));
    if version && args.next().is_none() {
        println!("voxa-speech {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    eprintln!("voxa-speech: unsupported invocation; worker protocol is not implemented yet");
    eprintln!("usage: voxa-speech --version");
    ExitCode::from(2)
}
