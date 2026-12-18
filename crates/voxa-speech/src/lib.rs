//! Worker-side protocol handler.
//!
//! The worker reads framed commands and PCM from stdin and writes framed
//! events to stdout. Diagnostics go to stderr. This module owns handshake
//! order, request lifetimes, chunk sequence checks and cancellation; the
//! engine boundary in `voxa-speech-engine` owns model and transcription work.
//! Until real inference lands the binary runs the deterministic mock engine.

#![forbid(unsafe_code)]

use std::{collections::HashSet, fmt, io};
use voxa_speech_engine::{
    EngineError, EngineModel, LanguageHint as EngineLanguageHint, MockEngine, SpeechEngine,
    TranscriptionRequest,
};
use voxa_speech_protocol::{
    AudioFormat, Command, Event, Handshake, LanguageHint, ModelSpec, ProtocolError, RequestId,
    ShutdownReason, TerminalError,
};
use voxa_speech_transport::{
    self as transport, Input, read_client_hello, read_input, write_event, write_worker_hello,
};

/// Default engine used by the standalone worker executable.
pub type DefaultEngine = MockEngine;

/// Errors that end the worker connection. Display strings are safe for stderr:
/// they contain frame/protocol codes and version ranges, never payload bytes,
/// audio, transcripts, paths or peer-supplied text.
#[derive(Debug)]
pub enum WorkerError {
    Io(io::Error),
    Protocol(ProtocolError),
}

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => fmt::Display::fmt(error, f),
            Self::Protocol(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for WorkerError {}

impl From<io::Error> for WorkerError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ProtocolError> for WorkerError {
    fn from(error: ProtocolError) -> Self {
        Self::Protocol(error)
    }
}

struct ActiveAudio {
    model: ModelSpec,
    language: LanguageHint,
    next_sequence: u32,
    next_preview: u32,
}

/// One worker connection. The engine lives for the life of the worker process.
pub struct Worker<E: SpeechEngine> {
    engine: E,
    loaded: Option<ModelSpec>,
    active: Option<(RequestId, ActiveAudio)>,
    finished: HashSet<RequestId>,
}

impl<E: SpeechEngine> Worker<E> {
    pub fn new(engine: E) -> Self {
        Self {
            engine,
            loaded: None,
            active: None,
            finished: HashSet::new(),
        }
    }

    /// Serve one connection until the parent closes stdin or sends a malformed
    /// frame. A clean EOF between frames returns `Ok(())` so the process exits
    /// without leaving work behind.
    pub fn serve(
        &mut self,
        input: &mut impl io::Read,
        output: &mut impl io::Write,
    ) -> Result<(), WorkerError> {
        let mut handshake = Handshake::new();
        let Some(hello) = read_client_hello(input)? else {
            return Ok(());
        };
        let reply = handshake
            .accept_client_hello(hello)
            .map_err(WorkerError::Protocol)?;
        write_worker_hello(output, &reply)?;
        while let Some(frame) = read_input(input)? {
            self.handle(frame, output)?;
        }
        Ok(())
    }

    fn handle(&mut self, frame: Input, output: &mut impl io::Write) -> Result<(), WorkerError> {
        match frame {
            Input::Command(command) => self.command(command, output),
            Input::Audio {
                request_id,
                sequence,
                samples,
            } => self.audio(request_id, sequence, &samples, output),
        }
        .map_err(WorkerError::Io)
    }

    fn command(&mut self, command: Command, output: &mut impl io::Write) -> io::Result<()> {
        match command {
            Command::LoadModel {
                request_id, model, ..
            } => self.load_model(request_id, model, output),
            Command::UnloadModel { request_id } => self.unload_model(request_id, output),
            Command::BeginAudio {
                request_id,
                model,
                format,
                options,
                ..
            } => self.begin_audio(request_id, model, format, options, output),
            Command::EndAudio {
                request_id,
                last_sequence,
            } => self.end_audio(request_id, last_sequence, output),
            Command::Cancel { request_id } => self.cancel(request_id, output),
            Command::Ping { request_id } => {
                if self.is_busy_id(request_id) {
                    return self.terminal(
                        request_id,
                        TerminalError::RequestAlreadyFinished,
                        output,
                    );
                }
                self.finished.insert(request_id);
                write_event(output, &Event::Pong { request_id })
            }
        }
    }

    fn is_busy_id(&self, request_id: RequestId) -> bool {
        self.finished.contains(&request_id)
            || self
                .active
                .as_ref()
                .is_some_and(|(active_id, _)| *active_id == request_id)
    }

    fn terminal(
        &mut self,
        request_id: RequestId,
        error: TerminalError,
        output: &mut impl io::Write,
    ) -> io::Result<()> {
        // A terminal response for the active ID must stop its work so no
        // later Final or AudioAck can follow the error for the same request.
        if self
            .active
            .as_ref()
            .is_some_and(|(active_id, _)| *active_id == request_id)
        {
            self.engine.cancel();
            self.active = None;
        }
        self.finished.insert(request_id);
        write_event(output, &Event::Error { request_id, error })
    }

    fn load_model(
        &mut self,
        request_id: RequestId,
        model: ModelSpec,
        output: &mut impl io::Write,
    ) -> io::Result<()> {
        if self.is_busy_id(request_id) {
            return self.terminal(request_id, TerminalError::RequestAlreadyFinished, output);
        }
        if self.active.is_some() {
            return self.terminal(request_id, TerminalError::NotReady, output);
        }
        write_event(
            output,
            &Event::ModelLoading {
                request_id,
                model: model.clone(),
            },
        )?;
        match self.engine.load_model(engine_model(&model)) {
            Ok(metadata) => {
                if metadata.sample_rate_hz != AudioFormat::SAMPLE_RATE_HZ
                    || metadata.channels != voxa_speech_engine::CHANNELS
                {
                    self.loaded = None;
                    let _ = self.engine.unload_model();
                    return self.terminal(
                        request_id,
                        TerminalError::UnsupportedModel { model },
                        output,
                    );
                }
                self.loaded = Some(model.clone());
                self.finished.insert(request_id);
                write_event(
                    output,
                    &Event::ModelReady {
                        request_id,
                        model,
                        audio: AudioFormat::CANONICAL,
                    },
                )
            }
            Err(error) => {
                self.loaded = None;
                self.terminal(request_id, engine_error(error, &model), output)
            }
        }
    }

    fn unload_model(
        &mut self,
        request_id: RequestId,
        output: &mut impl io::Write,
    ) -> io::Result<()> {
        if self.is_busy_id(request_id) {
            return self.terminal(request_id, TerminalError::RequestAlreadyFinished, output);
        }
        if self.active.is_some() {
            return self.terminal(request_id, TerminalError::NotReady, output);
        }
        let model = self
            .loaded
            .clone()
            .unwrap_or(ModelSpec::ParakeetUnifiedEnglish);
        match self.engine.unload_model() {
            Ok(()) => {
                self.loaded = None;
                self.finished.insert(request_id);
                write_event(output, &Event::ModelUnloaded { request_id })
            }
            Err(error) => {
                self.loaded = None;
                self.terminal(request_id, engine_error(error, &model), output)
            }
        }
    }

    fn begin_audio(
        &mut self,
        request_id: RequestId,
        model: ModelSpec,
        format: AudioFormat,
        options: voxa_speech_protocol::RecognitionOptions,
        output: &mut impl io::Write,
    ) -> io::Result<()> {
        if self.is_busy_id(request_id) {
            return self.terminal(request_id, TerminalError::RequestAlreadyFinished, output);
        }
        if self.active.is_some() {
            return self.terminal(request_id, TerminalError::NotReady, output);
        }
        if let Err(problem) = format.validate() {
            let problem = match problem {
                ProtocolError::UnsupportedAudioFormat(problem) => problem,
                _ => voxa_speech_protocol::AudioFormatProblem::Encoding,
            };
            return self.terminal(
                request_id,
                TerminalError::UnsupportedAudioFormat { problem },
                output,
            );
        }
        if self.loaded.as_ref() != Some(&model) {
            return self.terminal(request_id, TerminalError::NotReady, output);
        }
        let request = TranscriptionRequest::new(engine_model(&model), options.live_preview)
            .with_language(engine_language(&options.language));
        match self.engine.begin_transcription(request) {
            Ok(()) => {
                write_event(
                    output,
                    &Event::AudioAccepted {
                        request_id,
                        format: AudioFormat::CANONICAL,
                    },
                )?;
                self.active = Some((
                    request_id,
                    ActiveAudio {
                        model,
                        language: options.language,
                        next_sequence: 1,
                        next_preview: 1,
                    },
                ));
                Ok(())
            }
            Err(error) => self.terminal(request_id, engine_error(error, &model), output),
        }
    }

    fn audio(
        &mut self,
        request_id: RequestId,
        sequence: u32,
        samples: &[i16],
        output: &mut impl io::Write,
    ) -> io::Result<()> {
        let Some((active_id, active)) = self.active.as_mut() else {
            if self.finished.contains(&request_id) {
                return Ok(());
            }
            return self.terminal(request_id, TerminalError::UnknownRequest, output);
        };
        if *active_id != request_id {
            if self.finished.contains(&request_id) {
                return Ok(());
            }
            return self.terminal(request_id, TerminalError::UnknownRequest, output);
        }
        if sequence != active.next_sequence {
            let expected = active.next_sequence;
            self.engine.cancel();
            self.active = None;
            return self.terminal(
                request_id,
                TerminalError::SequenceOutOfOrder {
                    expected,
                    received: sequence,
                },
                output,
            );
        }
        if samples.is_empty() || samples.len() > voxa_speech_protocol::MAX_CHUNK_SAMPLES as usize {
            self.engine.cancel();
            self.active = None;
            return self.terminal(request_id, TerminalError::InvalidAudioChunk, output);
        }
        let model = active.model.clone();
        match self.engine.push_audio(samples) {
            Ok(previews) => {
                active.next_sequence += 1;
                write_event(
                    output,
                    &Event::AudioAck {
                        request_id,
                        sequence,
                        samples: samples.len() as u32,
                    },
                )?;
                for preview in previews {
                    let preview_sequence = active.next_preview;
                    active.next_preview = active.next_preview.saturating_add(1);
                    write_event(
                        output,
                        &Event::Partial {
                            request_id,
                            sequence: preview_sequence,
                            text: preview.text,
                        },
                    )?;
                }
                Ok(())
            }
            Err(error) => {
                self.engine.cancel();
                self.active = None;
                self.terminal(request_id, engine_error(error, &model), output)
            }
        }
    }

    fn end_audio(
        &mut self,
        request_id: RequestId,
        last_sequence: u32,
        output: &mut impl io::Write,
    ) -> io::Result<()> {
        let Some((active_id, active)) = self.active.take() else {
            if self.finished.contains(&request_id) {
                return Ok(());
            }
            return self.terminal(request_id, TerminalError::UnknownRequest, output);
        };
        if active_id != request_id {
            self.active = Some((active_id, active));
            if self.finished.contains(&request_id) {
                return Ok(());
            }
            return self.terminal(request_id, TerminalError::UnknownRequest, output);
        }
        let expected_last = active.next_sequence - 1;
        if last_sequence != expected_last {
            self.engine.cancel();
            let error = if expected_last == 0 || last_sequence == 0 {
                TerminalError::RequestOutOfOrder
            } else {
                TerminalError::SequenceOutOfOrder {
                    expected: expected_last,
                    received: last_sequence,
                }
            };
            return self.terminal(request_id, error, output);
        }
        match self.engine.finish_transcription() {
            Ok(transcription) => {
                self.finished.insert(request_id);
                write_event(
                    output,
                    &Event::Final {
                        request_id,
                        text: transcription.text,
                        model: active.model,
                        language: active.language,
                        duration_ms: transcription.duration_ms,
                        finalization_ms: transcription.finalization_ms,
                    },
                )
            }
            Err(error) => {
                let model = active.model.clone();
                self.engine.cancel();
                self.terminal(request_id, engine_error(error, &model), output)
            }
        }
    }

    fn cancel(&mut self, request_id: RequestId, output: &mut impl io::Write) -> io::Result<()> {
        if self
            .active
            .as_ref()
            .is_some_and(|(active_id, _)| *active_id == request_id)
        {
            self.engine.cancel();
            self.active = None;
            self.finished.insert(request_id);
            return write_event(output, &Event::Cancelled { request_id });
        }
        if self.finished.contains(&request_id) {
            return Ok(());
        }
        self.terminal(request_id, TerminalError::UnknownRequest, output)
    }
}

fn engine_model(model: &ModelSpec) -> EngineModel {
    match model {
        ModelSpec::ParakeetUnifiedEnglish => EngineModel::ParakeetUnifiedEnglish,
        ModelSpec::WhisperBase => EngineModel::WhisperBase,
        ModelSpec::WhisperSmall => EngineModel::WhisperSmall,
        ModelSpec::CustomGguf { .. } => EngineModel::Custom,
    }
}

fn engine_language(language: &LanguageHint) -> EngineLanguageHint {
    EngineLanguageHint::parse(language.as_str()).unwrap_or_default()
}

fn engine_error(error: EngineError, model: &ModelSpec) -> TerminalError {
    match error {
        EngineError::UnsupportedModel => TerminalError::UnsupportedModel {
            model: model.clone(),
        },
        EngineError::ModelUnavailable => TerminalError::ModelUnavailable,
        EngineError::NotReady => TerminalError::NotReady,
        EngineError::PreviewUnsupported => TerminalError::PreviewUnsupported,
        // Protocol version 1 has no dedicated language error. Its
        // transcription failure guidance covers unsupported languages.
        EngineError::UnsupportedLanguage => TerminalError::TranscriptionFailed,
        EngineError::TranscriptionFailed => TerminalError::TranscriptionFailed,
        EngineError::Internal => TerminalError::Internal,
    }
}

/// Run the default worker connection loop over the process pipes.
pub fn serve(input: &mut impl io::Read, output: &mut impl io::Write) -> Result<(), WorkerError> {
    Worker::new(DefaultEngine::new()).serve(input, output)
}

/// Build the `worker_shutdown` event used when a supervisor asks the worker to
/// stop after draining. Kept here so tests and future shutdown paths agree.
pub fn shutdown_event(reason: ShutdownReason) -> Event {
    Event::WorkerShutdown { reason }
}

/// Re-export the transport constant so callers do not need to depend on the
/// transport crate just to size a control frame.
pub const MAX_CONTROL_BYTES: usize = transport::MAX_CONTROL_BYTES;

#[cfg(test)]
mod tests {
    use super::*;
    use voxa_speech_protocol::{
        ClientHello, LanguageHint, ModelSpec, RecognitionOptions, RequestId, encode_client_hello,
        encode_command, encode_event,
    };
    use voxa_speech_transport::{
        read_event, read_worker_hello, write_audio, write_client_hello, write_command,
    };

    fn hello() -> ClientHello {
        ClientHello::new("test").unwrap()
    }

    fn run(
        frames: impl FnOnce(&mut Vec<u8>),
        engine: impl SpeechEngine,
    ) -> (Vec<u8>, Result<(), WorkerError>) {
        let mut input = Vec::new();
        write_client_hello(&mut input, &hello()).unwrap();
        frames(&mut input);
        let mut output = Vec::new();
        let result = Worker::new(engine).serve(&mut input.as_slice(), &mut output);
        (output, result)
    }

    fn events(mut output: &[u8]) -> Vec<Event> {
        let hello = read_worker_hello(&mut output).unwrap().unwrap();
        assert_eq!(hello.protocol_version, 1);
        let mut events = Vec::new();
        while let Some(event) = read_event(&mut output).unwrap() {
            events.push(event);
        }
        events
    }

    fn parakeet() -> ModelSpec {
        ModelSpec::ParakeetUnifiedEnglish
    }

    fn id(value: u64) -> RequestId {
        RequestId::new(value).unwrap()
    }

    #[test]
    fn handshake_load_transcribe_ping_and_clean_disconnect() {
        let (output, result) = run(
            |input| {
                write_command(
                    input,
                    &Command::LoadModel {
                        request_id: id(1),
                        model: parakeet(),
                        unload_after_minutes: None,
                    },
                )
                .unwrap();
                write_command(
                    input,
                    &Command::BeginAudio {
                        request_id: id(2),
                        model: parakeet(),
                        session_id: 7,
                        format: AudioFormat::CANONICAL,
                        options: RecognitionOptions {
                            live_preview: true,
                            language: LanguageHint::new("en").unwrap(),
                            vocabulary: vec!["Voxa".into()],
                        },
                    },
                )
                .unwrap();
                write_audio(input, id(2), 1, &[0; 640]).unwrap();
                write_audio(input, id(2), 2, &[0; 320]).unwrap();
                write_command(
                    input,
                    &Command::EndAudio {
                        request_id: id(2),
                        last_sequence: 2,
                    },
                )
                .unwrap();
                write_command(input, &Command::Ping { request_id: id(3) }).unwrap();
            },
            MockEngine::new(),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            events(&output),
            [
                Event::ModelLoading {
                    request_id: id(1),
                    model: parakeet(),
                },
                Event::ModelReady {
                    request_id: id(1),
                    model: parakeet(),
                    audio: AudioFormat::CANONICAL,
                },
                Event::AudioAccepted {
                    request_id: id(2),
                    format: AudioFormat::CANONICAL,
                },
                Event::AudioAck {
                    request_id: id(2),
                    sequence: 1,
                    samples: 640,
                },
                Event::Partial {
                    request_id: id(2),
                    sequence: 1,
                    text: "mock preview: 640 samples".into(),
                },
                Event::AudioAck {
                    request_id: id(2),
                    sequence: 2,
                    samples: 320,
                },
                Event::Partial {
                    request_id: id(2),
                    sequence: 2,
                    text: "mock preview: 960 samples".into(),
                },
                Event::Final {
                    request_id: id(2),
                    text: "mock transcript: 960 samples".into(),
                    model: parakeet(),
                    language: LanguageHint::new("en").unwrap(),
                    duration_ms: 60,
                    finalization_ms: 0,
                },
                Event::Pong { request_id: id(3) },
            ]
        );
    }

    #[test]
    fn cancel_discards_active_audio_and_ignores_late_frames() {
        let (output, result) = run(
            |input| {
                write_command(
                    input,
                    &Command::LoadModel {
                        request_id: id(1),
                        model: parakeet(),
                        unload_after_minutes: None,
                    },
                )
                .unwrap();
                write_command(
                    input,
                    &Command::BeginAudio {
                        request_id: id(2),
                        model: parakeet(),
                        session_id: 7,
                        format: AudioFormat::CANONICAL,
                        options: RecognitionOptions::default(),
                    },
                )
                .unwrap();
                write_audio(input, id(2), 1, &[1; 16]).unwrap();
                write_command(input, &Command::Cancel { request_id: id(2) }).unwrap();
                // Late frames for the cancelled request must not produce a final.
                write_audio(input, id(2), 2, &[2; 16]).unwrap();
                write_command(
                    input,
                    &Command::EndAudio {
                        request_id: id(2),
                        last_sequence: 2,
                    },
                )
                .unwrap();
                write_command(input, &Command::Cancel { request_id: id(2) }).unwrap();
            },
            MockEngine::new(),
        );
        assert!(result.is_ok(), "{result:?}");
        let events = events(&output);
        assert!(events.contains(&Event::AudioAck {
            request_id: id(2),
            sequence: 1,
            samples: 16,
        }));
        assert!(events.contains(&Event::Cancelled { request_id: id(2) }));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Final { .. }))
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Error { .. }))
        );
    }

    #[test]
    fn out_of_order_chunks_and_requests_before_readiness_fail_with_typed_errors() {
        let (output, result) = run(
            |input| {
                write_command(
                    input,
                    &Command::BeginAudio {
                        request_id: id(1),
                        model: parakeet(),
                        session_id: 7,
                        format: AudioFormat::CANONICAL,
                        options: RecognitionOptions::default(),
                    },
                )
                .unwrap();
                write_command(
                    input,
                    &Command::LoadModel {
                        request_id: id(2),
                        model: parakeet(),
                        unload_after_minutes: None,
                    },
                )
                .unwrap();
                write_command(
                    input,
                    &Command::BeginAudio {
                        request_id: id(3),
                        model: parakeet(),
                        session_id: 7,
                        format: AudioFormat::CANONICAL,
                        options: RecognitionOptions::default(),
                    },
                )
                .unwrap();
                write_audio(input, id(3), 2, &[0; 8]).unwrap();
                // The failed request is terminal; the next one can load and run.
                write_command(
                    input,
                    &Command::LoadModel {
                        request_id: id(4),
                        model: parakeet(),
                        unload_after_minutes: None,
                    },
                )
                .unwrap();
                write_command(
                    input,
                    &Command::BeginAudio {
                        request_id: id(5),
                        model: parakeet(),
                        session_id: 7,
                        format: AudioFormat::CANONICAL,
                        options: RecognitionOptions::default(),
                    },
                )
                .unwrap();
                write_command(
                    input,
                    &Command::EndAudio {
                        request_id: id(5),
                        last_sequence: 0,
                    },
                )
                .unwrap();
            },
            MockEngine::new(),
        );
        assert!(result.is_ok(), "{result:?}");
        let events = events(&output);
        assert!(events.contains(&Event::Error {
            request_id: id(1),
            error: TerminalError::NotReady,
        }));
        assert!(events.contains(&Event::Error {
            request_id: id(3),
            error: TerminalError::SequenceOutOfOrder {
                expected: 1,
                received: 2,
            },
        }));
        assert!(events.contains(&Event::Final {
            request_id: id(5),
            text: String::new(),
            model: parakeet(),
            language: LanguageHint::auto(),
            duration_ms: 0,
            finalization_ms: 0,
        }));
    }

    #[test]
    fn duplicate_and_unknown_request_ids_are_rejected() {
        let (output, result) = run(
            |input| {
                write_command(input, &Command::Ping { request_id: id(1) }).unwrap();
                write_command(input, &Command::Ping { request_id: id(1) }).unwrap();
                write_command(
                    input,
                    &Command::EndAudio {
                        request_id: id(9),
                        last_sequence: 0,
                    },
                )
                .unwrap();
                write_command(input, &Command::Cancel { request_id: id(10) }).unwrap();
            },
            MockEngine::new(),
        );
        assert!(result.is_ok(), "{result:?}");
        let events = events(&output);
        assert_eq!(
            events,
            [
                Event::Pong { request_id: id(1) },
                Event::Error {
                    request_id: id(1),
                    error: TerminalError::RequestAlreadyFinished,
                },
                Event::Error {
                    request_id: id(9),
                    error: TerminalError::UnknownRequest,
                },
                Event::Error {
                    request_id: id(10),
                    error: TerminalError::UnknownRequest,
                },
            ]
        );
    }

    #[test]
    fn unload_and_reload_are_reported() {
        let (output, result) = run(
            |input| {
                for command in [
                    Command::LoadModel {
                        request_id: id(1),
                        model: parakeet(),
                        unload_after_minutes: None,
                    },
                    Command::UnloadModel { request_id: id(2) },
                    Command::UnloadModel { request_id: id(3) },
                ] {
                    write_command(input, &command).unwrap();
                }
            },
            MockEngine::new(),
        );
        assert!(result.is_ok(), "{result:?}");
        let events = events(&output);
        assert!(events.contains(&Event::ModelUnloaded { request_id: id(2) }));
        assert!(events.contains(&Event::ModelUnloaded { request_id: id(3) }));
    }

    #[test]
    fn eof_mid_transcription_exits_without_final_or_error() {
        let (output, result) = run(
            |input| {
                write_command(
                    input,
                    &Command::LoadModel {
                        request_id: id(1),
                        model: parakeet(),
                        unload_after_minutes: None,
                    },
                )
                .unwrap();
                write_command(
                    input,
                    &Command::BeginAudio {
                        request_id: id(2),
                        model: parakeet(),
                        session_id: 7,
                        format: AudioFormat::CANONICAL,
                        options: RecognitionOptions::default(),
                    },
                )
                .unwrap();
                write_audio(input, id(2), 1, &[0; 8]).unwrap();
            },
            MockEngine::new(),
        );
        assert!(result.is_ok(), "{result:?}");
        let events = events(&output);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Final { .. }))
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Error { .. }))
        );
    }

    #[test]
    fn incompatible_handshake_reports_versions_and_closes() {
        let hello = ClientHello {
            protocol_version: 2,
            max_supported: 2,
            client_version: "future".into(),
        };
        let mut input = Vec::new();
        write_client_hello(&mut input, &hello).unwrap();
        let mut output = Vec::new();
        let error = Worker::new(MockEngine::new())
            .serve(&mut input.as_slice(), &mut output)
            .unwrap_err();
        assert!(output.is_empty());
        assert_eq!(
            error.to_string(),
            "incompatible speech protocol version. Peer offered 2. The supported version range is 1..=1"
        );
    }

    #[test]
    fn batch_only_engine_rejects_previews_and_keeps_final_delivery() {
        let engine = MockEngine::new().with_capabilities(
            voxa_speech_engine::ModelCapabilities::streaming_english().batch_only(),
        );
        let (output, result) = run(
            |input| {
                write_command(
                    input,
                    &Command::LoadModel {
                        request_id: id(1),
                        model: parakeet(),
                        unload_after_minutes: None,
                    },
                )
                .unwrap();
                write_command(
                    input,
                    &Command::BeginAudio {
                        request_id: id(2),
                        model: parakeet(),
                        session_id: 7,
                        format: AudioFormat::CANONICAL,
                        options: RecognitionOptions {
                            live_preview: true,
                            ..RecognitionOptions::default()
                        },
                    },
                )
                .unwrap();
                write_command(
                    input,
                    &Command::BeginAudio {
                        request_id: id(3),
                        model: parakeet(),
                        session_id: 7,
                        format: AudioFormat::CANONICAL,
                        options: RecognitionOptions::default(),
                    },
                )
                .unwrap();
                write_audio(input, id(3), 1, &[0; 16]).unwrap();
                write_command(
                    input,
                    &Command::EndAudio {
                        request_id: id(3),
                        last_sequence: 1,
                    },
                )
                .unwrap();
            },
            engine,
        );
        assert!(result.is_ok(), "{result:?}");
        let events = events(&output);
        assert!(events.contains(&Event::Error {
            request_id: id(2),
            error: TerminalError::PreviewUnsupported,
        }));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Partial { .. }))
        );
        assert!(events.contains(&Event::Final {
            request_id: id(3),
            text: "mock transcript: 16 samples".into(),
            model: parakeet(),
            language: LanguageHint::auto(),
            duration_ms: 1,
            finalization_ms: 0,
        }));
    }

    #[test]
    fn unsupported_language_is_rejected_before_audio_is_accepted() {
        let (output, result) = run(
            |input| {
                write_command(
                    input,
                    &Command::LoadModel {
                        request_id: id(1),
                        model: parakeet(),
                        unload_after_minutes: None,
                    },
                )
                .unwrap();
                write_command(
                    input,
                    &Command::BeginAudio {
                        request_id: id(2),
                        model: parakeet(),
                        session_id: 7,
                        format: AudioFormat::CANONICAL,
                        options: RecognitionOptions {
                            language: LanguageHint::new("es").unwrap(),
                            ..RecognitionOptions::default()
                        },
                    },
                )
                .unwrap();
            },
            MockEngine::new(),
        );
        assert!(result.is_ok(), "{result:?}");
        let events = events(&output);
        assert!(events.contains(&Event::Error {
            request_id: id(2),
            error: TerminalError::TranscriptionFailed,
        }));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::AudioAccepted { .. }))
        );
    }

    #[test]
    fn malformed_input_error_is_redacted() {
        let mut input = Vec::new();
        write_client_hello(&mut input, &hello()).unwrap();
        input.extend([1, 6, 0, 0, 0]);
        input.extend_from_slice(b"secret");
        let mut output = Vec::new();
        let error = Worker::new(MockEngine::new())
            .serve(&mut input.as_slice(), &mut output)
            .unwrap_err();
        assert!(!error.to_string().contains("secret"));
        assert!(!format!("{error:?}").contains("secret"));
        let _ = (
            encode_client_hello(&hello()).unwrap(),
            encode_command(&Command::Cancel { request_id: id(1) }).unwrap(),
            encode_event(&Event::Cancelled { request_id: id(1) }).unwrap(),
        );
    }
}
