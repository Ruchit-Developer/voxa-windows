//! Keep a single protocol writer responsive while the native decoder runs.
use super::*;
use std::{sync::mpsc, thread};
use voxa_speech_engine::{BackendPreference, CancelToken, WhisperEngine};

enum Message {
    Frame(Input),
    Closed(io::Result<()>),
    Decoded(Result<voxa_speech_engine::Transcription, EngineError>),
}

/// Serve local Whisper models. The process owns the blocking pipe reader so
/// a failed output write can terminate the worker even if stdin stays open.
pub fn serve_whisper(
    input: impl io::Read + Send + 'static,
    output: &mut impl io::Write,
    models_dir: Option<&std::path::Path>,
) -> Result<(), WorkerError> {
    serve_whisper_with_preference(input, output, models_dir, BackendPreference::Auto)
}

/// Serve local Whisper models with an explicit backend policy.
pub fn serve_whisper_with_preference(
    input: impl io::Read + Send + 'static,
    output: &mut impl io::Write,
    models_dir: Option<&std::path::Path>,
    preference: BackendPreference,
) -> Result<(), WorkerError> {
    serve_whisper_with_preference_and_idle_minute(
        input,
        output,
        models_dir,
        preference,
        Duration::from_secs(60),
    )
}

/// Serve local Whisper models with an explicit backend policy and protocol
/// minute duration, used for deterministic idle-timer coverage.
pub fn serve_whisper_with_preference_and_idle_minute(
    mut input: impl io::Read + Send + 'static,
    output: &mut impl io::Write,
    models_dir: Option<&std::path::Path>,
    preference: BackendPreference,
    idle_minute: Duration,
) -> Result<(), WorkerError> {
    let Some(hello) = read_client_hello(&mut input)? else {
        return Ok(());
    };
    let reply = Handshake::new().accept_client_hello(hello)?;
    write_worker_hello(output, &reply)?;
    let dir = models_dir
        .map(std::path::Path::to_path_buf)
        .or_else(default_models_dir)
        .unwrap_or_default();
    let mut worker = Worker::new(WhisperEngine::new(dir).with_backend_preference(preference))
        .with_idle_minute(idle_minute);

    // PCM and completion notifications share one bounded FIFO. A cancel read
    // before completion wins even if the decoder has already returned.
    let (tx, rx) = mpsc::sync_channel(4);
    let reader = tx.clone();
    thread::Builder::new()
        .name("speech-input".into())
        .spawn(move || {
            loop {
                let message = match read_input(&mut input) {
                    Ok(Some(frame)) => Message::Frame(frame),
                    Ok(None) => Message::Closed(Ok(())),
                    Err(error) => Message::Closed(Err(error)),
                };
                let done = matches!(message, Message::Closed(_));
                if reader.send(message).is_err() || done {
                    break;
                }
            }
        })?;

    let mut last_tick = Instant::now();
    loop {
        let wait = worker.next_idle_wait();
        let message = match wait {
            Some(wait) => match rx.recv_timeout(wait) {
                Ok(message) => Some(message),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            },
            None => match rx.recv() {
                Ok(message) => Some(message),
                Err(_) => return Ok(()),
            },
        };
        let elapsed = last_tick.elapsed();
        last_tick = Instant::now();
        worker.advance_idle(elapsed, output)?;
        let Some(message) = message else {
            continue;
        };
        let (id, active) = match message {
            Message::Closed(result) => return result.map_err(Into::into),
            Message::Frame(Input::Command(Command::EndAudio {
                request_id,
                last_sequence,
            })) => {
                let Some(active) = worker.take_for_decode(request_id, last_sequence, output)?
                else {
                    last_tick = Instant::now();
                    continue;
                };
                (request_id, active)
            }
            Message::Frame(frame) => {
                worker.handle(frame, output)?;
                last_tick = Instant::now();
                continue;
            }
            Message::Decoded(_) => unreachable!("only one decode may run"),
        };

        let token = CancelToken::new();
        let mut closed = None;
        let result = thread::scope(|scope| {
            let engine = &mut worker.engine;
            let cancel = token.clone();
            let sender = tx.clone();
            scope.spawn(move || {
                // Wake the dispatcher even if native bindings panic. Never
                // reuse a session after unwinding across a decode.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    engine.finish_with_token(&cancel)
                }));
                let Ok(result) = result else {
                    let _ = sender.send(Message::Decoded(Err(EngineError::Internal)));
                    std::panic::resume_unwind(result.unwrap_err());
                };
                let _ = sender.send(Message::Decoded(result));
            });
            // Always drain through completion before joining. This releases a
            // decoder waiting for space even on EOF or a broken output pipe.
            loop {
                match rx.recv().unwrap() {
                    Message::Decoded(result) => break result,
                    Message::Closed(status) => {
                        token.cancel();
                        let _ = closed.get_or_insert(status);
                    }
                    Message::Frame(_) if closed.is_some() => {}
                    Message::Frame(Input::Command(Command::Cancel { request_id }))
                        if request_id == id =>
                    {
                        token.cancel()
                    }
                    Message::Frame(frame) => {
                        if let Err(error) = while_decoding(frame, id, &mut worker.finished, output)
                        {
                            token.cancel();
                            closed = Some(Err(error));
                        }
                    }
                }
            }
        });
        if let Some(status) = closed {
            return status.map_err(Into::into);
        }
        if token.is_cancelled() {
            worker.finished.insert(id);
            worker.reset_idle();
            write_event(output, &Event::Cancelled { request_id: id })?;
        } else {
            worker.complete(id, active, result, output)?;
        }
        last_tick = Instant::now();
    }
}

// Keep probes live, ignore late frames and refuse overlapping model/session
// work until the single resident session is available again.
fn while_decoding(
    frame: Input,
    active: RequestId,
    finished: &mut HashSet<RequestId>,
    output: &mut impl io::Write,
) -> io::Result<()> {
    let request_id = match &frame {
        Input::Command(command) => command.request_id(),
        Input::Audio { request_id, .. } => *request_id,
    };
    if request_id == active || !finished.insert(request_id) {
        return Ok(());
    }
    let event = match frame {
        Input::Command(Command::Ping { .. }) => Event::Pong { request_id },
        Input::Command(
            Command::LoadModel { .. } | Command::UnloadModel { .. } | Command::BeginAudio { .. },
        ) => Event::Error {
            request_id,
            error: TerminalError::NotReady,
        },
        _ => Event::Error {
            request_id,
            error: TerminalError::UnknownRequest,
        },
    };
    write_event(output, &event)
}
