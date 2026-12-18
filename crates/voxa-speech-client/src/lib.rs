//! Client side of the speech worker protocol.
//!
//! [`SpeechClient`] owns one framed connection, negotiates protocol version 1
//! and multiplexes asynchronous responses by request ID. Each model, ping or
//! transcription call gets a fresh nonzero ID from a shared [`RequestIdSource`]
//! so a supervisor can keep the allocator across worker restarts.
//!
//! The connection uses one blocking reader thread and one writer guarded by a
//! mutex. A reader EOF, failed write or `worker_shutdown` event fails every
//! pending request with a typed [`ClientError`] instead of hanging. Late
//! responses for abandoned requests are discarded, and unknown IDs are kept in
//! a small bounded queue for diagnostics instead of being misrouted.

#![forbid(unsafe_code)]

use std::{
    collections::{HashMap, VecDeque},
    fmt, io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use voxa_speech_protocol::{
    AudioFormat, ClientHello, Command, Event, Handshake, MAX_AUDIO_CHUNKS, MAX_CHUNK_SAMPLES,
    ModelSpec, ProtocolError, RecognitionOptions, RequestId, RequestIdAllocator, ShutdownReason,
    TerminalError, WorkerHello,
};
use voxa_speech_transport as transport;

mod supervisor;
pub use supervisor::WorkerSupervisor;

/// Maximum number of unexpected events retained for callers to inspect.
pub const MAX_UNMATCHED_EVENTS: usize = 64;

/// A safe, redacted transport failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    /// The pipe closed between frames.
    Disconnected,
    /// A frame was malformed, truncated or otherwise invalid.
    InvalidData,
    /// Another I/O failure occurred. Details are intentionally not retained.
    Io,
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disconnected => f.write_str("speech transport disconnected"),
            Self::InvalidData => f.write_str("speech transport received invalid data"),
            Self::Io => f.write_str("speech transport I/O failed"),
        }
    }
}

/// Typed failures surfaced to client callers. No variant contains audio,
/// transcript text, paths or free-form peer text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// Handshake negotiation failed with a readable protocol diagnostic.
    Handshake(ProtocolError),
    /// A protocol value could not be encoded or a peer broke message order.
    Protocol(ProtocolError),
    /// The transport failed for a reason other than a clean disconnect.
    Transport(TransportError),
    /// The worker closed its pipe or the connection was lost.
    Disconnected,
    /// The worker announced that it is exiting.
    WorkerShutdown { reason: ShutdownReason },
    /// The worker returned a terminal error for a request.
    Worker {
        request_id: RequestId,
        error: TerminalError,
    },
    /// The request was cancelled before or during its work.
    Cancelled { request_id: RequestId },
    /// The request already completed or was already cancelled.
    RequestFinished,
    /// A blocking wait exceeded its deadline.
    Timeout,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Handshake(error) | Self::Protocol(error) => fmt::Display::fmt(error, f),
            Self::Transport(error) => fmt::Display::fmt(error, f),
            Self::Disconnected => f.write_str("speech worker disconnected"),
            Self::WorkerShutdown { .. } => f.write_str("speech worker is shutting down"),
            Self::Worker { error, .. } => f.write_str(error.message()),
            Self::Cancelled { .. } => f.write_str("speech request was cancelled"),
            Self::RequestFinished => f.write_str("speech request already finished"),
            Self::Timeout => f.write_str("speech request timed out"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<ProtocolError> for ClientError {
    fn from(error: ProtocolError) -> Self {
        Self::Protocol(error)
    }
}

/// Shared monotonic request ID allocator. Clone this before starting a worker
/// and reuse it after a restart so IDs are never reused across processes.
#[derive(Clone, Default)]
pub struct RequestIdSource {
    inner: Arc<Mutex<RequestIdAllocator>>,
}

impl RequestIdSource {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn allocate(&self) -> Result<RequestId, ClientError> {
        self.inner
            .lock()
            .unwrap()
            .allocate()
            .map_err(ClientError::Protocol)
    }
}

/// Writer half of a framed speech connection. Implementations must flush each
/// frame before returning.
pub trait CommandWriter: Send + 'static {
    fn write_client_hello(&mut self, hello: &ClientHello) -> Result<(), TransportError>;
    fn write_command(&mut self, command: &Command) -> Result<(), TransportError>;
    fn write_audio(
        &mut self,
        request_id: RequestId,
        sequence: u32,
        samples: &[i16],
    ) -> Result<(), TransportError>;
}

/// Blocking reader half of a framed speech connection. `Ok(None)` means a
/// clean EOF between frames. Malformed or truncated frames must return an
/// error, not `Ok(None)`.
pub trait EventReader: Send + 'static {
    fn read_worker_hello(&mut self) -> Result<Option<WorkerHello>, TransportError>;
    fn read_event(&mut self) -> Result<Option<Event>, TransportError>;
}

fn map_io(error: io::Error) -> TransportError {
    match error.kind() {
        io::ErrorKind::BrokenPipe
        | io::ErrorKind::NotConnected
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted => TransportError::Disconnected,
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => TransportError::InvalidData,
        _ => TransportError::Io,
    }
}

/// Adapter for a worker stdin pipe.
pub struct PipeWriter<W> {
    writer: W,
}

impl<W: io::Write + Send + 'static> PipeWriter<W> {
    pub fn new(writer: W) -> Self {
        Self { writer }
    }
}

impl<W: io::Write + Send + 'static> CommandWriter for PipeWriter<W> {
    fn write_client_hello(&mut self, hello: &ClientHello) -> Result<(), TransportError> {
        transport::write_client_hello(&mut self.writer, hello).map_err(map_io)
    }

    fn write_command(&mut self, command: &Command) -> Result<(), TransportError> {
        transport::write_command(&mut self.writer, command).map_err(map_io)
    }

    fn write_audio(
        &mut self,
        request_id: RequestId,
        sequence: u32,
        samples: &[i16],
    ) -> Result<(), TransportError> {
        transport::write_audio(&mut self.writer, request_id, sequence, samples).map_err(map_io)
    }
}

/// Adapter for a worker stdout pipe.
pub struct PipeReader<R> {
    reader: R,
}

impl<R: io::Read + Send + 'static> PipeReader<R> {
    pub fn new(reader: R) -> Self {
        Self { reader }
    }
}

impl<R: io::Read + Send + 'static> EventReader for PipeReader<R> {
    fn read_worker_hello(&mut self) -> Result<Option<WorkerHello>, TransportError> {
        transport::read_worker_hello(&mut self.reader).map_err(map_io)
    }

    fn read_event(&mut self) -> Result<Option<Event>, TransportError> {
        transport::read_event(&mut self.reader).map_err(map_io)
    }
}

enum Delivery {
    Event(Event),
    Error(ClientError),
}

struct ConnectionState {
    pending: HashMap<RequestId, Sender<Delivery>>,
    closed: Option<ClientError>,
}

struct Shared {
    state: Mutex<ConnectionState>,
    unmatched: Mutex<VecDeque<Event>>,
    unmatched_dropped: AtomicU64,
}

impl Shared {
    fn new() -> Self {
        Self {
            state: Mutex::new(ConnectionState {
                pending: HashMap::new(),
                closed: None,
            }),
            unmatched: Mutex::new(VecDeque::new()),
            unmatched_dropped: AtomicU64::new(0),
        }
    }

    fn register(&self, id: RequestId) -> Result<Receiver<Delivery>, ClientError> {
        let mut state = self.state.lock().unwrap();
        if let Some(error) = &state.closed {
            return Err(error.clone());
        }
        let (sender, receiver) = mpsc::channel();
        state.pending.insert(id, sender);
        Ok(receiver)
    }

    fn abandon(&self, id: RequestId) {
        self.state.lock().unwrap().pending.remove(&id);
    }

    fn close(&self, error: ClientError) {
        let pending = {
            let mut state = self.state.lock().unwrap();
            if state.closed.is_some() {
                return;
            }
            state.closed = Some(error.clone());
            std::mem::take(&mut state.pending)
        };
        for (_, sender) in pending {
            let _ = sender.send(Delivery::Error(error.clone()));
        }
    }

    fn closed_error(&self) -> Option<ClientError> {
        self.state.lock().unwrap().closed.clone()
    }

    fn dispatch(&self, event: Event) -> bool {
        if let Event::WorkerShutdown { reason } = &event {
            self.close(ClientError::WorkerShutdown { reason: *reason });
            return false;
        }
        let Some(id) = event.request_id() else {
            return true;
        };
        let terminal = event.is_terminal();
        let sender = {
            let mut state = self.state.lock().unwrap();
            if state.closed.is_some() {
                return false;
            }
            let sender = state.pending.get(&id).cloned();
            if sender.is_some() && terminal {
                state.pending.remove(&id);
            }
            sender
        };
        match sender {
            Some(sender) => {
                // A dropped request is abandoned; discard its late response.
                let _ = sender.send(Delivery::Event(event));
            }
            None => self.record_unmatched(event),
        }
        true
    }

    fn record_unmatched(&self, event: Event) {
        let mut unmatched = self.unmatched.lock().unwrap();
        if unmatched.len() >= MAX_UNMATCHED_EVENTS {
            unmatched.pop_front();
            self.unmatched_dropped.fetch_add(1, Ordering::Relaxed);
        }
        unmatched.push_back(event);
    }
}

struct ClientHandle {
    writer: Mutex<Option<Box<dyn CommandWriter>>>,
    ids: RequestIdSource,
    shared: Arc<Shared>,
}

/// Multiplexed speech worker client. Clones share one connection and allocator.
#[derive(Clone)]
pub struct SpeechClient {
    inner: Arc<ClientHandle>,
}

impl SpeechClient {
    /// Connect using a fresh request ID allocator.
    pub fn connect<W, R>(writer: W, reader: R, client_version: &str) -> Result<Self, ClientError>
    where
        W: CommandWriter,
        R: EventReader,
    {
        Self::connect_with_ids(writer, reader, client_version, RequestIdSource::new())
    }

    /// Connect with a caller-owned ID allocator so IDs survive worker restarts.
    pub fn connect_with_ids<W, R>(
        mut writer: W,
        mut reader: R,
        client_version: &str,
        ids: RequestIdSource,
    ) -> Result<Self, ClientError>
    where
        W: CommandWriter,
        R: EventReader,
    {
        let hello = ClientHello::new(client_version).map_err(ClientError::Protocol)?;
        let mut handshake = Handshake::new();
        handshake
            .offer_client_hello(hello.clone())
            .map_err(ClientError::Protocol)?;
        writer
            .write_client_hello(&hello)
            .map_err(map_transport_error)?;
        let reply = match reader.read_worker_hello().map_err(map_transport_error)? {
            Some(reply) => reply,
            None => return Err(ClientError::Disconnected),
        };
        handshake
            .accept_worker_hello(reply)
            .map_err(ClientError::Handshake)?;
        handshake.verify().map_err(ClientError::Handshake)?;

        let shared = Arc::new(Shared::new());
        let reader_shared = shared.clone();
        thread::Builder::new()
            .name("voxa-speech-client".into())
            .spawn(move || reader_loop(reader, reader_shared))
            .map_err(|_| ClientError::Transport(TransportError::Io))?;

        Ok(Self {
            inner: Arc::new(ClientHandle {
                writer: Mutex::new(Some(Box::new(writer))),
                ids,
                shared,
            }),
        })
    }

    pub fn request_id_source(&self) -> RequestIdSource {
        self.inner.ids.clone()
    }

    /// Close the connection and drop the writer pipe. The worker observes
    /// EOF on its input and exits; every pending request fails with
    /// `ClientError::Disconnected`. Calling close more than once is harmless.
    pub fn close(&self) {
        self.close_connection(ClientError::Disconnected);
    }

    /// Return true after the connection has failed or closed.
    pub fn is_disconnected(&self) -> bool {
        self.inner.shared.closed_error().is_some()
    }

    /// Return the typed reason the connection closed, if any.
    pub fn closed_error(&self) -> Option<ClientError> {
        self.inner.shared.closed_error()
    }

    /// Drain events that referenced an unknown or already completed request ID.
    pub fn take_unmatched_events(&self) -> Vec<Event> {
        self.inner
            .shared
            .unmatched
            .lock()
            .unwrap()
            .drain(..)
            .collect()
    }

    /// Number of unmatched events dropped because the diagnostic queue was full.
    pub fn dropped_unmatched_events(&self) -> u64 {
        self.inner.shared.unmatched_dropped.load(Ordering::Relaxed)
    }

    fn allocate_id(&self) -> Result<RequestId, ClientError> {
        self.inner.ids.allocate()
    }

    fn register(&self, id: RequestId) -> Result<Receiver<Delivery>, ClientError> {
        self.inner.shared.register(id)
    }

    fn write_command(&self, command: &Command) -> Result<(), ClientError> {
        let result = {
            let mut writer = self.inner.writer.lock().unwrap();
            match writer.as_mut() {
                Some(writer) => writer.write_command(command),
                None => Err(TransportError::Disconnected),
            }
        };
        result.map_err(|error| self.fail_write(error))
    }

    fn write_audio(
        &self,
        request_id: RequestId,
        sequence: u32,
        samples: &[i16],
    ) -> Result<(), ClientError> {
        let result = {
            let mut writer = self.inner.writer.lock().unwrap();
            match writer.as_mut() {
                Some(writer) => writer.write_audio(request_id, sequence, samples),
                None => Err(TransportError::Disconnected),
            }
        };
        result.map_err(|error| self.fail_write(error))
    }

    fn fail_write(&self, error: TransportError) -> ClientError {
        let error = map_transport_error(error);
        self.close_connection(error.clone());
        error
    }

    fn close_connection(&self, error: ClientError) {
        let writer = {
            let mut writer = self.inner.writer.lock().unwrap();
            writer.take()
        };
        // Drop outside the lock so a pipe close never blocks other callers
        // waiting to observe the closed connection.
        drop(writer);
        self.inner.shared.close(error);
    }

    fn send_request(
        &self,
        build: impl FnOnce(RequestId) -> Command,
    ) -> Result<Request, ClientError> {
        let id = self.allocate_id()?;
        let command = build(id);
        command.validate().map_err(ClientError::Protocol)?;
        let receiver = self.register(id)?;
        if let Err(error) = self.write_command(&command) {
            self.inner.shared.abandon(id);
            return Err(error);
        }
        Ok(Request {
            request_id: id,
            receiver,
            shared: self.inner.shared.clone(),
        })
    }

    /// Ask the worker to load a model. Wait for `model_ready` with [`Request::wait`].
    pub fn load_model(
        &self,
        model: ModelSpec,
        unload_after_minutes: Option<u16>,
    ) -> Result<Request, ClientError> {
        self.send_request(|request_id| Command::LoadModel {
            request_id,
            model,
            unload_after_minutes,
        })
    }

    /// Ask the worker to release its loaded model.
    pub fn unload_model(&self) -> Result<Request, ClientError> {
        self.send_request(|request_id| Command::UnloadModel { request_id })
    }

    /// Send a liveness probe.
    pub fn ping(&self) -> Result<Request, ClientError> {
        self.send_request(|request_id| Command::Ping { request_id })
    }

    /// Begin a batch or streaming transcription attempt. The returned
    /// [`AudioSession`] waits for `audio_accepted`, accepts either ordered PCM
    /// chunks or one complete recording and always requires an explicit end
    /// marker before the worker produces its final response.
    pub fn begin_audio(
        &self,
        model: ModelSpec,
        session_id: u64,
        options: RecognitionOptions,
    ) -> Result<AudioSession, ClientError> {
        let id = self.allocate_id()?;
        let command = Command::BeginAudio {
            request_id: id,
            model,
            session_id,
            format: AudioFormat::CANONICAL,
            options,
        };
        command.validate().map_err(ClientError::Protocol)?;
        let receiver = self.register(id)?;
        if let Err(error) = self.write_command(&command) {
            self.inner.shared.abandon(id);
            return Err(error);
        }
        Ok(AudioSession {
            request_id: id,
            receiver,
            shared: self.inner.shared.clone(),
            client: self.clone(),
            next_sequence: 1,
            accepted: false,
            ended: false,
            terminal: false,
            last_preview_sequence: 0,
        })
    }

    /// Transcribe one complete recording through the normal ordered audio
    /// protocol. The recording is split into bounded PCM chunks and finished
    /// with an explicit end marker. Batch-only models emit no previews; a
    /// successful request completes with exactly one final event.
    ///
    /// This blocks until the worker returns a terminal event. The terminal
    /// event is returned as `Ok(Event::Final { .. })`, `Ok(Event::Cancelled)`
    /// or `Ok(Event::Error { .. })`; transport and cancellation failures are
    /// returned as `Err`.
    pub fn transcribe_recording(
        &self,
        model: ModelSpec,
        session_id: u64,
        options: RecognitionOptions,
        samples: &[i16],
    ) -> Result<Event, ClientError> {
        let mut audio = self.begin_audio(model, session_id, options)?;
        audio.wait_accepted()?;
        audio.finish_recording(samples)?;
        audio.wait_terminal()
    }

    /// Complete-recording variant of [`SpeechClient::transcribe_recording`]
    /// with a caller-provided deadline for the terminal response.
    pub fn transcribe_recording_timeout(
        &self,
        model: ModelSpec,
        session_id: u64,
        options: RecognitionOptions,
        samples: &[i16],
        timeout: Duration,
    ) -> Result<Event, ClientError> {
        let mut audio = self.begin_audio(model, session_id, options)?;
        audio.wait_accepted()?;
        audio.finish_recording(samples)?;
        audio.wait_terminal_timeout(timeout)
    }

    /// Send cooperative cancellation for an existing request ID.
    pub fn cancel(&self, request_id: RequestId) -> Result<(), ClientError> {
        let command = Command::Cancel { request_id };
        command.validate().map_err(ClientError::Protocol)?;
        self.write_command(&command)
    }
}

fn map_transport_error(error: TransportError) -> ClientError {
    match error {
        TransportError::Disconnected => ClientError::Disconnected,
        other => ClientError::Transport(other),
    }
}

fn reader_loop<R: EventReader>(mut reader: R, shared: Arc<Shared>) {
    loop {
        match reader.read_event() {
            Ok(Some(event)) => {
                if !shared.dispatch(event) {
                    break;
                }
            }
            Ok(None) | Err(TransportError::Disconnected) => {
                shared.close(ClientError::Disconnected);
                break;
            }
            Err(error) => {
                shared.close(ClientError::Transport(error));
                break;
            }
        }
    }
}

/// One pending request scoped to a single request ID.
pub struct Request {
    request_id: RequestId,
    receiver: Receiver<Delivery>,
    shared: Arc<Shared>,
}

impl Request {
    pub fn request_id(&self) -> RequestId {
        self.request_id
    }

    /// Receive the next event for this request.
    pub fn recv(&self) -> Result<Event, ClientError> {
        self.recv_timeout_opt(None)
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<Event, ClientError> {
        self.recv_timeout_opt(Some(timeout))
    }

    fn recv_timeout_opt(&self, timeout: Option<Duration>) -> Result<Event, ClientError> {
        let delivery = match timeout {
            Some(timeout) => self
                .receiver
                .recv_timeout(timeout)
                .map_err(|error| match error {
                    RecvTimeoutError::Timeout => ClientError::Timeout,
                    RecvTimeoutError::Disconnected => ClientError::Disconnected,
                })?,
            None => self
                .receiver
                .recv()
                .map_err(|_| ClientError::Disconnected)?,
        };
        match delivery {
            Delivery::Event(event) => Ok(event),
            Delivery::Error(error) => Err(error),
        }
    }

    /// Wait for a terminal response. Intermediate events such as
    /// `model_loading` are skipped. A worker `error` event is returned as
    /// `Ok(Event::Error { .. })`; transport failures return `Err`.
    pub fn wait(self) -> Result<Event, ClientError> {
        loop {
            let event = self.recv()?;
            if event.is_terminal() {
                return Ok(event);
            }
        }
    }

    pub fn wait_timeout(self, timeout: Duration) -> Result<Event, ClientError> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .filter(|remaining| !remaining.is_zero())
                .ok_or(ClientError::Timeout)?;
            let event = self.recv_timeout(remaining)?;
            if event.is_terminal() {
                return Ok(event);
            }
        }
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        self.shared.abandon(self.request_id);
    }
}

/// An in-progress transcription stream. It owns ordered PCM chunk sequencing
/// and surfaces acknowledgements, previews and the terminal event.
pub struct AudioSession {
    request_id: RequestId,
    receiver: Receiver<Delivery>,
    shared: Arc<Shared>,
    client: SpeechClient,
    next_sequence: u32,
    accepted: bool,
    ended: bool,
    terminal: bool,
    last_preview_sequence: u32,
}

impl AudioSession {
    pub fn request_id(&self) -> RequestId {
        self.request_id
    }

    /// Wait for the worker to accept the stream before sending PCM.
    pub fn wait_accepted(&mut self) -> Result<AudioFormat, ClientError> {
        if self.accepted {
            return Err(ClientError::RequestFinished);
        }
        match self.recv()? {
            Event::AudioAccepted { format, .. } => {
                self.accepted = true;
                Ok(format)
            }
            Event::Error { request_id, error } => Err(ClientError::Worker { request_id, error }),
            Event::Cancelled { request_id } => Err(ClientError::Cancelled { request_id }),
            other => Err(ClientError::Protocol(ProtocolError::UnexpectedMessage {
                expected: "audio_accepted",
                received: other.kind(),
            })),
        }
    }

    /// Send the next ordered PCM chunk. The sequence starts at one.
    pub fn send_audio(&mut self, samples: &[i16]) -> Result<u32, ClientError> {
        if !self.accepted {
            return Err(ClientError::Protocol(ProtocolError::UnexpectedMessage {
                expected: "audio_accepted",
                received: "audio",
            }));
        }
        if self.ended || self.terminal {
            return Err(ClientError::RequestFinished);
        }
        if samples.is_empty() || samples.len() > MAX_CHUNK_SAMPLES as usize {
            return Err(ClientError::Protocol(ProtocolError::InvalidAudioChunk));
        }
        let sequence = self.next_sequence;
        if sequence > MAX_AUDIO_CHUNKS {
            return Err(ClientError::Protocol(ProtocolError::InvalidAudioSequence));
        }
        self.client
            .write_audio(self.request_id, sequence, samples)?;
        self.next_sequence = sequence
            .checked_add(1)
            .ok_or(ClientError::Protocol(ProtocolError::InvalidAudioSequence))?;
        Ok(sequence)
    }

    /// Send a complete recording as ordered bounded PCM chunks. Empty input
    /// sends no audio frames; callers still need [`AudioSession::end_audio`] to
    /// provide the explicit end marker. Returns the number of chunks sent.
    pub fn send_recording(&mut self, samples: &[i16]) -> Result<u32, ClientError> {
        if !self.accepted {
            return Err(ClientError::Protocol(ProtocolError::UnexpectedMessage {
                expected: "audio_accepted",
                received: "audio",
            }));
        }
        if self.ended || self.terminal {
            return Err(ClientError::RequestFinished);
        }
        let chunks = samples.len().div_ceil(MAX_CHUNK_SAMPLES as usize);
        let remaining = MAX_AUDIO_CHUNKS as usize - (self.next_sequence as usize - 1);
        if chunks > remaining {
            return Err(ClientError::Protocol(ProtocolError::InvalidAudioSequence));
        }
        let mut sent = 0u32;
        for chunk in samples.chunks(MAX_CHUNK_SAMPLES as usize) {
            self.send_audio(chunk)?;
            sent += 1;
        }
        Ok(sent)
    }

    /// Send a complete recording and then its explicit end marker. Returns the
    /// number of PCM chunks sent before the end marker.
    pub fn finish_recording(&mut self, samples: &[i16]) -> Result<u32, ClientError> {
        let chunks = self.send_recording(samples)?;
        self.end_audio()?;
        Ok(chunks)
    }

    /// End the chunk stream with the last sent sequence, or zero for an empty
    /// recording.
    pub fn end_audio(&mut self) -> Result<(), ClientError> {
        if !self.accepted {
            return Err(ClientError::Protocol(ProtocolError::UnexpectedMessage {
                expected: "audio_accepted",
                received: "end_audio",
            }));
        }
        if self.ended || self.terminal {
            return Err(ClientError::RequestFinished);
        }
        let last_sequence = self.next_sequence - 1;
        let command = Command::EndAudio {
            request_id: self.request_id,
            last_sequence,
        };
        command.validate().map_err(ClientError::Protocol)?;
        self.client.write_command(&command)?;
        self.ended = true;
        Ok(())
    }

    /// Receive the next stream event: acknowledgement, preview, final,
    /// cancellation or typed worker error.
    pub fn recv(&mut self) -> Result<Event, ClientError> {
        self.recv_timeout_opt(None)
    }

    pub fn recv_timeout(&mut self, timeout: Duration) -> Result<Event, ClientError> {
        self.recv_timeout_opt(Some(timeout))
    }

    fn recv_timeout_opt(&mut self, timeout: Option<Duration>) -> Result<Event, ClientError> {
        if self.terminal {
            return Err(ClientError::RequestFinished);
        }
        let delivery = match timeout {
            Some(timeout) => self
                .receiver
                .recv_timeout(timeout)
                .map_err(|error| match error {
                    RecvTimeoutError::Timeout => ClientError::Timeout,
                    RecvTimeoutError::Disconnected => ClientError::Disconnected,
                })?,
            None => self
                .receiver
                .recv()
                .map_err(|_| ClientError::Disconnected)?,
        };
        match delivery {
            Delivery::Event(event) => self.accept_event(event),
            Delivery::Error(error) => Err(error),
        }
    }

    /// Validate the worker event stream for this request: previews must carry
    /// strictly increasing sequence numbers and a terminal event ends the
    /// session so no later event can be consumed as a second final.
    fn accept_event(&mut self, event: Event) -> Result<Event, ClientError> {
        if let Event::Partial { sequence, .. } = &event
            && *sequence <= self.last_preview_sequence
        {
            return Err(ClientError::Protocol(ProtocolError::InvalidPreviewSequence));
        }
        if let Event::Partial { sequence, .. } = &event {
            self.last_preview_sequence = *sequence;
        }
        if event.is_terminal() {
            self.terminal = true;
        }
        Ok(event)
    }

    /// Wait for the terminal event. Preview and acknowledgement events are
    /// skipped; `Final`, `Cancelled` and `Error` are returned.
    pub fn wait_terminal(mut self) -> Result<Event, ClientError> {
        loop {
            let event = self.recv()?;
            if event.is_terminal() {
                return Ok(event);
            }
        }
    }

    pub fn wait_terminal_timeout(mut self, timeout: Duration) -> Result<Event, ClientError> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .filter(|remaining| !remaining.is_zero())
                .ok_or(ClientError::Timeout)?;
            let event = self.recv_timeout(remaining)?;
            if event.is_terminal() {
                return Ok(event);
            }
        }
    }
}

impl Drop for AudioSession {
    fn drop(&mut self) {
        self.shared.abandon(self.request_id);
    }
}
