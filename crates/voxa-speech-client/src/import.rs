//! Speech client adapter for the portable audio-file import workflow.
//!
//! [`SpeechImportBackend`] maps `voxa_core::import` requests onto the framed
//! speech worker protocol: it begins one canonical-format audio session, sends
//! normalized PCM in protocol chunks, waits with cooperative cancellation and
//! translates partial/final events without leaking transcript text into
//! diagnostics. It never opens a microphone or reads files.

use crate::{AudioSession, ClientError, SpeechClient};
use std::{collections::HashMap, time::Duration};
use voxa_core::{
    ModelSelection,
    import::{
        ImportBackend, ImportBackendError, ImportBackendEvent, ImportBackendRequest, ImportId,
    },
};
use voxa_speech_protocol::{Event, LanguageHint, ModelSpec, RecognitionOptions, TerminalError};

/// Adapts one [`SpeechClient`] connection to [`ImportBackend`].
pub struct SpeechImportBackend {
    client: SpeechClient,
    sessions: HashMap<ImportId, AudioSession>,
    accept_timeout: Duration,
}

impl SpeechImportBackend {
    /// Create an adapter using the client's default request timeout while
    /// waiting for the worker to accept the audio stream.
    pub fn new(client: SpeechClient) -> Self {
        Self {
            client,
            sessions: HashMap::new(),
            accept_timeout: crate::DEFAULT_REQUEST_TIMEOUT,
        }
    }

    /// Override the timeout used while waiting for `audio_accepted`.
    pub const fn with_accept_timeout(mut self, timeout: Duration) -> Self {
        self.accept_timeout = timeout;
        self
    }

    /// Borrow the underlying client.
    pub const fn client(&self) -> &SpeechClient {
        &self.client
    }

    /// Return the underlying client after cancelling any unfinished import
    /// sessions.
    pub fn into_client(mut self) -> SpeechClient {
        for (_, mut session) in self.sessions.drain() {
            let _ = session.cancel();
        }
        self.client
    }
}

impl ImportBackend for SpeechImportBackend {
    fn begin_audio(&mut self, request: ImportBackendRequest) -> Result<(), ImportBackendError> {
        if self.sessions.contains_key(&request.import) {
            return Err(ImportBackendError::Rejected);
        }
        let model = model_spec(request.model)?;
        let language = match request.language {
            Some(language) => {
                LanguageHint::new(language).map_err(|_| ImportBackendError::Rejected)?
            }
            None => LanguageHint::auto(),
        };
        let options = RecognitionOptions {
            live_preview: request.live_preview,
            language,
            vocabulary: Vec::new(),
        };
        let mut audio = self
            .client
            .begin_audio(model, request.import.get(), options)
            .map_err(map_client_error)?;
        audio
            .wait_accepted_timeout(self.accept_timeout)
            .map_err(map_client_error)?;
        self.sessions.insert(request.import, audio);
        Ok(())
    }

    fn send_audio(&mut self, import: ImportId, samples: &[i16]) -> Result<(), ImportBackendError> {
        let audio = self
            .sessions
            .get_mut(&import)
            .ok_or(ImportBackendError::Rejected)?;
        audio
            .send_recording(samples)
            .map(|_| ())
            .map_err(map_client_error)
    }

    fn end_audio(&mut self, import: ImportId) -> Result<(), ImportBackendError> {
        let audio = self
            .sessions
            .get_mut(&import)
            .ok_or(ImportBackendError::Rejected)?;
        audio.end_audio().map_err(map_client_error)
    }

    fn next_event(
        &mut self,
        import: ImportId,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<ImportBackendEvent, ImportBackendError> {
        loop {
            let event = {
                let audio = self
                    .sessions
                    .get_mut(&import)
                    .ok_or(ImportBackendError::Rejected)?;
                audio.recv_or_cancelled(cancelled)
            };
            let event = match event {
                Ok(event) => event,
                Err(error) => {
                    self.sessions.remove(&import);
                    return Err(map_client_error(error));
                }
            };
            match event {
                Event::AudioAck { .. } => continue,
                Event::Partial { sequence, text, .. } => {
                    return Ok(ImportBackendEvent::Partial {
                        sequence: u64::from(sequence),
                        text,
                    });
                }
                Event::Final {
                    text,
                    language,
                    finalization_ms,
                    ..
                } => {
                    self.sessions.remove(&import);
                    let language = if language.as_str() == "auto" {
                        None
                    } else {
                        Some(language.as_str().to_owned())
                    };
                    return Ok(ImportBackendEvent::Final {
                        text,
                        language,
                        finalization: Duration::from_millis(finalization_ms),
                    });
                }
                Event::Cancelled { .. } => {
                    self.sessions.remove(&import);
                    return Err(ImportBackendError::Cancelled);
                }
                Event::Error { error, .. } => {
                    self.sessions.remove(&import);
                    return Err(map_terminal_error(error));
                }
                _ => {
                    self.sessions.remove(&import);
                    return Err(ImportBackendError::Rejected);
                }
            }
        }
    }

    fn cancel_audio(&mut self, import: ImportId) {
        if let Some(mut audio) = self.sessions.remove(&import) {
            let _ = audio.cancel();
        }
    }
}

fn model_spec(model: ModelSelection) -> Result<ModelSpec, ImportBackendError> {
    match model {
        ModelSelection::ParakeetUnifiedEnglish => Ok(ModelSpec::ParakeetUnifiedEnglish),
        ModelSelection::WhisperBase => Ok(ModelSpec::WhisperBase),
        ModelSelection::WhisperSmall => Ok(ModelSpec::WhisperSmall),
        // A custom GGUF path is adapter configuration owned by the host; the
        // portable request intentionally carries no filesystem path.
        ModelSelection::Custom => Err(ImportBackendError::Rejected),
    }
}

fn map_terminal_error(error: TerminalError) -> ImportBackendError {
    match error {
        TerminalError::RequestCancelled => ImportBackendError::Cancelled,
        TerminalError::NotReady | TerminalError::ModelUnavailable => {
            ImportBackendError::Unavailable
        }
        TerminalError::UnsupportedModel { .. }
        | TerminalError::UnsupportedAudioFormat { .. }
        | TerminalError::InvalidAudioChunk
        | TerminalError::SequenceOutOfOrder { .. }
        | TerminalError::AudioOverflow { .. }
        | TerminalError::RequestAlreadyFinished
        | TerminalError::RequestOutOfOrder
        | TerminalError::PreviewUnsupported
        | TerminalError::InvalidPreviewSequence
        | TerminalError::TranscriptionFailed
        | TerminalError::InvalidRequest
        | TerminalError::UnknownRequest
        | TerminalError::Internal => ImportBackendError::Rejected,
    }
}

fn map_client_error(error: ClientError) -> ImportBackendError {
    match error {
        ClientError::Cancelled { .. } => ImportBackendError::Cancelled,
        ClientError::Disconnected
        | ClientError::WorkerShutdown { .. }
        | ClientError::Transport(_) => ImportBackendError::Disconnected,
        ClientError::Timeout => ImportBackendError::Timeout,
        ClientError::Worker { error, .. } => map_terminal_error(error),
        ClientError::Handshake(_) | ClientError::Protocol(_) | ClientError::RequestFinished => {
            ImportBackendError::Rejected
        }
    }
}
