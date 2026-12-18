//! Bounded, private temporary retention of canonical recording audio.
//!
//! The main process appends each captured canonical frame to a
//! [`RecordingRetention`] while streaming the same PCM to a speech worker. The
//! retained copy is independent of the worker process: if the worker crashes or
//! is restarted, the recording remains untouched and can be replayed from the
//! beginning as the exact same ordered sample sequence under a fresh request.
//! Retained audio is temporary recovery data, never history or a transcript.
//!
//! Storage is a unique owner-only temporary directory and raw little-endian
//! PCM file created under a caller-supplied private temporary root, such as
//! [`voxa_platform::paths::AppPaths::path`] for `Directory::Temporary` after
//! `AppPaths::ensure`. Memory use is bounded by fixed 4 KiB I/O buffers plus a
//! single canonical frame, regardless of recording length. The configured
//! byte, sample and duration limits are enforced before each append; exceeding
//! a limit returns [`RetentionError::LimitExceeded`] without silently
//! truncating already retained audio.
//!
//! On Unix the owned directory is created with mode `0700` and the audio file
//! with mode `0600`, and both permissions are verified. On Windows standard
//! library file creation cannot apply a custom ACL, so the file inherits the
//! ACL of the caller-supplied per-user temporary root (for example Voxa's
//! `%LOCALAPPDATA%\Voxa\Temp`). Keep that root private to the current user.
//! Files and their owning directory are removed explicitly by
//! [`RecordingRetention::cleanup`], on expiry, and on drop. `Debug` output never
//! includes audio samples or filesystem paths.

use std::{
    collections::HashMap,
    fmt, fs,
    fs::{File, OpenOptions},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use crate::{CANONICAL_SAMPLE_RATE_HZ, CaptureFrame, MAX_FRAME_SAMPLES};
use voxa_core::{
    Frame, SessionId,
    recovery::{RetainError, RetainedAudio},
};

/// Bytes per canonical signed 16-bit sample.
pub const BYTES_PER_SAMPLE: u64 = 2;

/// Nanoseconds represented by one canonical sample at 16 kHz.
pub const NANOS_PER_SAMPLE: u64 = 1_000_000_000 / CANONICAL_SAMPLE_RATE_HZ as u64;

/// Fixed in-memory buffer used for temporary retention I/O. Retained audio
/// never accumulates in memory beyond this buffer and one canonical frame.
pub const RETENTION_IO_BUFFER_BYTES: usize = 4 * 1024;

/// Default maximum retained audio duration: ten minutes of canonical PCM.
pub const DEFAULT_RETENTION_DURATION: Duration = Duration::from_secs(10 * 60);

/// Default recovery window after recording starts.
pub const DEFAULT_RECOVERY_MAX_AGE: Duration = Duration::from_secs(5 * 60);

/// Which configured retention bound was exceeded by an append.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetentionLimit {
    /// Maximum retained byte count.
    Bytes,
    /// Maximum retained sample count.
    Samples,
    /// Maximum retained audio duration.
    Duration,
}

/// Explicit bounds for retained canonical audio.
///
/// The canonical format is mono 16 kHz signed 16-bit PCM, so bytes, samples
/// and duration describe the same stream. Each configured bound is enforced
/// independently; the smallest effective bound wins. Use [`Self::from_bytes`],
/// [`Self::from_samples`], [`Self::from_duration`] or [`Self::new`] to configure
/// a policy. At least one sample must fit under every bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionLimits {
    /// Maximum bytes written to temporary storage.
    pub max_bytes: u64,
    /// Maximum canonical samples retained.
    pub max_samples: u64,
    /// Maximum audio duration retained.
    pub max_duration: Duration,
}

impl RetentionLimits {
    /// Create explicit bounds. Validation happens when a retention is started.
    pub const fn new(max_bytes: u64, max_samples: u64, max_duration: Duration) -> Self {
        Self {
            max_bytes,
            max_samples,
            max_duration,
        }
    }

    /// Derive all bounds from a maximum retained audio duration.
    pub fn from_duration(duration: Duration) -> Self {
        let samples = samples_for_duration(duration);
        Self {
            max_bytes: samples.saturating_mul(BYTES_PER_SAMPLE),
            max_samples: samples,
            max_duration: duration,
        }
    }

    /// Derive all bounds from a maximum retained sample count.
    pub fn from_samples(max_samples: u64) -> Self {
        Self {
            max_bytes: max_samples.saturating_mul(BYTES_PER_SAMPLE),
            max_samples,
            max_duration: duration_for_samples(max_samples),
        }
    }

    /// Derive all bounds from a maximum retained byte count.
    pub fn from_bytes(max_bytes: u64) -> Self {
        let max_samples = max_bytes / BYTES_PER_SAMPLE;
        Self {
            max_bytes,
            max_samples,
            max_duration: duration_for_samples(max_samples),
        }
    }

    /// Largest number of canonical samples these limits can retain when every
    /// configured bound is enforced.
    pub fn effective_max_samples(&self) -> u64 {
        self.max_samples
            .min(self.max_bytes / BYTES_PER_SAMPLE)
            .min(samples_for_duration(self.max_duration))
    }

    fn validate(&self) -> Result<(), RetentionError> {
        if self.max_bytes < BYTES_PER_SAMPLE
            || self.max_samples == 0
            || samples_for_duration(self.max_duration) == 0
        {
            return Err(RetentionError::InvalidPolicy);
        }
        Ok(())
    }
}

impl Default for RetentionLimits {
    fn default() -> Self {
        Self::from_duration(DEFAULT_RETENTION_DURATION)
    }
}

/// Bounds plus the recovery window for one retained recording.
///
/// `max_age` is measured from when [`RecordingRetention::start`] created the
/// temporary recording. Callers check and clean up expired recovery data with
/// [`RecordingRetention::is_expired_at`] or
/// [`RecordingRetention::cleanup_if_expired_at`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionPolicy {
    /// Maximum bytes, samples and audio duration retained.
    pub limits: RetentionLimits,
    /// How long after recording start the retained audio may still be replayed.
    pub max_age: Duration,
}

impl RetentionPolicy {
    /// Create an explicit retention policy.
    pub const fn new(limits: RetentionLimits, max_age: Duration) -> Self {
        Self { limits, max_age }
    }

    fn validate(&self) -> Result<(), RetentionError> {
        if self.max_age.is_zero() {
            return Err(RetentionError::InvalidPolicy);
        }
        self.limits.validate()
    }
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            limits: RetentionLimits::default(),
            max_age: DEFAULT_RECOVERY_MAX_AGE,
        }
    }
}

/// Why temporary audio retention could not start or complete an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetentionError {
    /// The policy has a zero or too-small bound, or a zero recovery window.
    InvalidPolicy,
    /// Appending would exceed a configured byte, sample or duration bound.
    /// Previously retained audio stays intact and replayable.
    LimitExceeded(RetentionLimit),
    /// Replay was requested before sealing the recording.
    NotSealed,
    /// Appending was requested after sealing the recording.
    Sealed,
    /// The temporary audio was already cleaned up.
    Cleaned,
    /// The recovery window elapsed before replay or cleanup.
    Expired { age: Duration, max_age: Duration },
    /// Temporary storage failed. Native error paths and audio are omitted.
    Io(io::ErrorKind),
}

impl fmt::Display for RetentionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPolicy => f.write_str("invalid audio retention policy"),
            Self::LimitExceeded(limit) => match limit {
                RetentionLimit::Bytes => f.write_str("audio retention byte limit exceeded"),
                RetentionLimit::Samples => f.write_str("audio retention sample limit exceeded"),
                RetentionLimit::Duration => f.write_str("audio retention duration limit exceeded"),
            },
            Self::NotSealed => f.write_str("audio retention is not sealed"),
            Self::Sealed => f.write_str("audio retention is sealed"),
            Self::Cleaned => f.write_str("audio retention is cleaned up"),
            Self::Expired { age, max_age } => write!(
                f,
                "retained audio expired after {age:?} (recovery window {max_age:?})"
            ),
            Self::Io(kind) => write!(f, "audio retention storage failed: {kind:?}"),
        }
    }
}

impl std::error::Error for RetentionError {}

impl From<io::Error> for RetentionError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Recording,
    Sealed,
    Failed(io::ErrorKind),
    Cleaned,
}

impl State {
    fn label(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::Sealed => "sealed",
            Self::Failed(_) => "failed",
            Self::Cleaned => "cleaned",
        }
    }
}

/// Main-process owner of one temporary retained recording.
///
/// Start retention before capture begins, append every canonical frame while
/// streaming the same samples to the speech worker, and seal after capture
/// stops. A worker crash only abandons the caller's replay; the temporary file
/// is untouched. Any number of replay attempts read from the start and yield
/// the exact same ordered PCM samples. Call [`Self::cleanup`] after successful
/// delivery or cancellation; dropping the value also removes the temporary
/// file and directory. Never log samples or filesystem paths from this type.
pub struct RecordingRetention {
    dir_path: PathBuf,
    file_path: PathBuf,
    writer: Option<BufWriter<File>>,
    state: State,
    started_at: Instant,
    policy: RetentionPolicy,
    retained_samples: u64,
}

impl RecordingRetention {
    /// Validate `policy` and create a unique private temporary directory and
    /// audio file under `temp_root`.
    ///
    /// `temp_root` must already exist and be a directory, such as the path
    /// returned by `AppPaths::ensure(Directory::Temporary)`. Temporary storage
    /// below it is always created exclusively; an existing path is never
    /// reused or overwritten. On Unix the owned directory is `0700` and the
    /// file is `0600`. On Windows the owned file inherits the per-user
    /// `temp_root` ACL, since the standard library cannot apply custom ACLs.
    pub fn start(temp_root: &Path, policy: RetentionPolicy) -> Result<Self, RetentionError> {
        policy.validate()?;
        let root = fs::symlink_metadata(temp_root)?;
        if !root.is_dir() {
            return Err(RetentionError::Io(io::ErrorKind::NotADirectory));
        }
        let dir_path = create_private_dir(temp_root)?;
        let file_path = dir_path.join("audio.pcm");
        let file = match create_private_file(&file_path) {
            Ok(file) => file,
            Err(error) => {
                let _ = fs::remove_file(&file_path);
                let _ = fs::remove_dir(&dir_path);
                return Err(error.into());
            }
        };
        Ok(Self {
            dir_path,
            file_path,
            writer: Some(BufWriter::with_capacity(RETENTION_IO_BUFFER_BYTES, file)),
            state: State::Recording,
            started_at: Instant::now(),
            policy,
            retained_samples: 0,
        })
    }

    /// Append one captured canonical frame while it is also sent to a worker.
    ///
    /// Frames larger than the canonical chunk size are rejected as invalid
    /// policy input by the capture contract; this method retains the valid
    /// samples in `frame`.
    pub fn append_frame(&mut self, frame: &CaptureFrame) -> Result<(), RetentionError> {
        self.append_samples(frame.samples())
    }

    /// Append canonical mono 16 kHz signed 16-bit samples.
    ///
    /// The limit is checked before writing, so an over-limit append writes
    /// nothing and leaves the previously retained audio intact. Empty slices
    /// are accepted without changing storage.
    pub fn append_samples(&mut self, samples: &[i16]) -> Result<(), RetentionError> {
        match self.state {
            State::Recording => {}
            State::Sealed => return Err(RetentionError::Sealed),
            State::Failed(kind) => return Err(RetentionError::Io(kind)),
            State::Cleaned => return Err(RetentionError::Cleaned),
        }
        let new_samples = self
            .retained_samples
            .checked_add(samples.len() as u64)
            .ok_or(RetentionError::LimitExceeded(RetentionLimit::Samples))?;
        let new_bytes = new_samples
            .checked_mul(BYTES_PER_SAMPLE)
            .ok_or(RetentionError::LimitExceeded(RetentionLimit::Bytes))?;
        if new_bytes > self.policy.limits.max_bytes {
            return Err(RetentionError::LimitExceeded(RetentionLimit::Bytes));
        }
        if new_samples > self.policy.limits.max_samples {
            return Err(RetentionError::LimitExceeded(RetentionLimit::Samples));
        }
        if new_samples > samples_for_duration(self.policy.limits.max_duration) {
            return Err(RetentionError::LimitExceeded(RetentionLimit::Duration));
        }
        if samples.is_empty() {
            return Ok(());
        }
        let Some(writer) = self.writer.as_mut() else {
            self.state = State::Failed(io::ErrorKind::BrokenPipe);
            return Err(RetentionError::Io(io::ErrorKind::BrokenPipe));
        };
        let mut buffer = [0u8; MAX_FRAME_SAMPLES * BYTES_PER_SAMPLE as usize];
        for chunk in samples.chunks(MAX_FRAME_SAMPLES) {
            let byte_len = chunk.len() * BYTES_PER_SAMPLE as usize;
            for (index, sample) in chunk.iter().enumerate() {
                let offset = index * BYTES_PER_SAMPLE as usize;
                buffer[offset..offset + BYTES_PER_SAMPLE as usize]
                    .copy_from_slice(&sample.to_le_bytes());
            }
            if let Err(error) = writer.write_all(&buffer[..byte_len]) {
                self.state = State::Failed(error.kind());
                return Err(error.into());
            }
        }
        self.retained_samples = new_samples;
        Ok(())
    }

    /// Flush buffered writes and make the retained recording available for
    /// replay. Sealing does not discard audio, and sealing an already sealed
    /// recording is a no-op. Further appends are rejected.
    pub fn seal(&mut self) -> Result<(), RetentionError> {
        match self.state {
            State::Recording => {}
            State::Sealed => return Ok(()),
            State::Failed(kind) => return Err(RetentionError::Io(kind)),
            State::Cleaned => return Err(RetentionError::Cleaned),
        }
        let Some(mut writer) = self.writer.take() else {
            self.state = State::Failed(io::ErrorKind::BrokenPipe);
            return Err(RetentionError::Io(io::ErrorKind::BrokenPipe));
        };
        if let Err(error) = writer.flush() {
            self.state = State::Failed(error.kind());
            return Err(error.into());
        }
        self.state = State::Sealed;
        Ok(())
    }

    /// True after a successful [`Self::seal`].
    pub fn is_sealed(&self) -> bool {
        matches!(self.state, State::Sealed)
    }

    /// True after [`Self::cleanup`] removed temporary storage.
    pub fn is_cleaned(&self) -> bool {
        matches!(self.state, State::Cleaned)
    }

    /// When this recording started retaining audio.
    pub fn started_at(&self) -> Instant {
        self.started_at
    }

    /// Configured retention policy.
    pub const fn policy(&self) -> RetentionPolicy {
        self.policy
    }

    /// Bytes currently retained, derived from accepted samples.
    pub fn retained_bytes(&self) -> u64 {
        self.retained_samples.saturating_mul(BYTES_PER_SAMPLE)
    }

    /// Canonical samples currently retained.
    pub const fn retained_samples(&self) -> u64 {
        self.retained_samples
    }

    /// Audio duration currently retained.
    pub fn retained_duration(&self) -> Duration {
        duration_for_samples(self.retained_samples)
    }

    /// Bytes that may still be appended before the effective limit is reached.
    pub fn remaining_capacity_bytes(&self) -> u64 {
        let effective_bytes = self
            .policy
            .limits
            .effective_max_samples()
            .saturating_mul(BYTES_PER_SAMPLE);
        effective_bytes.saturating_sub(self.retained_bytes())
    }

    /// Time elapsed since retention started.
    pub fn age_at(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.started_at)
    }

    /// True once `now` is at or beyond the policy's recovery window.
    pub fn is_expired_at(&self, now: Instant) -> bool {
        self.age_at(now) >= self.policy.max_age
    }

    /// Replay retained samples from the start using the current time.
    ///
    /// The recording must be sealed. Each call opens a new read cursor and
    /// does not consume or modify the retained audio, so worker death during
    /// replay never prevents another exact replay attempt.
    pub fn replay(&self) -> Result<RetentionReplay<'_>, RetentionError> {
        self.replay_at(Instant::now())
    }

    /// Replay retained samples from the start at an explicit time, failing
    /// closed with [`RetentionError::Expired`] after the recovery window.
    pub fn replay_at(&self, now: Instant) -> Result<RetentionReplay<'_>, RetentionError> {
        match self.state {
            State::Sealed => {}
            State::Recording => return Err(RetentionError::NotSealed),
            State::Failed(kind) => return Err(RetentionError::Io(kind)),
            State::Cleaned => return Err(RetentionError::Cleaned),
        }
        if self.is_expired_at(now) {
            return Err(RetentionError::Expired {
                age: self.age_at(now),
                max_age: self.policy.max_age,
            });
        }
        let file = File::open(&self.file_path)?;
        Ok(RetentionReplay {
            reader: BufReader::with_capacity(RETENTION_IO_BUFFER_BYTES, file),
            total_bytes: self.retained_bytes(),
            consumed_bytes: 0,
            remaining_samples: self.retained_samples,
            failed: None,
            _retained: std::marker::PhantomData,
        })
    }

    /// Replay audio retained so far while the recording is still open.
    ///
    /// Flushes buffered writes, then opens a read snapshot of all appended
    /// samples without sealing. Later appends remain possible, so a worker
    /// can fail and retry mid-recording while capture continues. A sealed
    /// recording replays the same way.
    pub fn replay_live(&mut self) -> Result<RetentionReplay<'_>, RetentionError> {
        self.replay_live_at(Instant::now())
    }

    /// Replay current retained audio at an explicit time, failing closed
    /// after the configured recovery window.
    pub fn replay_live_at(&mut self, now: Instant) -> Result<RetentionReplay<'_>, RetentionError> {
        match self.state {
            State::Recording => {
                let Some(writer) = self.writer.as_mut() else {
                    self.state = State::Failed(io::ErrorKind::BrokenPipe);
                    return Err(RetentionError::Io(io::ErrorKind::BrokenPipe));
                };
                if let Err(error) = writer.flush() {
                    self.state = State::Failed(error.kind());
                    return Err(error.into());
                }
            }
            State::Sealed => {}
            State::Failed(kind) => return Err(RetentionError::Io(kind)),
            State::Cleaned => return Err(RetentionError::Cleaned),
        }
        if self.is_expired_at(now) {
            return Err(RetentionError::Expired {
                age: self.age_at(now),
                max_age: self.policy.max_age,
            });
        }
        let file = File::open(&self.file_path)?;
        Ok(RetentionReplay {
            reader: BufReader::with_capacity(RETENTION_IO_BUFFER_BYTES, file),
            total_bytes: self.retained_bytes(),
            consumed_bytes: 0,
            remaining_samples: self.retained_samples,
            failed: None,
            _retained: std::marker::PhantomData,
        })
    }

    /// Remove temporary audio and its parent temporary directory. Call after
    /// successful delivery or cancellation. Idempotent; dropping the value
    /// also attempts the same cleanup.
    pub fn cleanup(&mut self) -> Result<(), RetentionError> {
        if matches!(self.state, State::Cleaned) {
            return Ok(());
        }
        // Release the write handle before deleting so Windows permits removal.
        self.writer = None;
        match remove_owned_paths(&self.dir_path, &self.file_path) {
            Ok(()) => {
                self.state = State::Cleaned;
                Ok(())
            }
            Err(error) => {
                let kind = error.kind();
                self.state = State::Failed(kind);
                Err(RetentionError::Io(kind))
            }
        }
    }

    /// Remove temporary audio if `now` is past the recovery window. Returns
    /// true when this call cleaned expired storage, false while still within
    /// the window or already cleaned.
    pub fn cleanup_if_expired_at(&mut self, now: Instant) -> Result<bool, RetentionError> {
        if matches!(self.state, State::Cleaned) || !self.is_expired_at(now) {
            return Ok(false);
        }
        self.cleanup()?;
        Ok(true)
    }
}

impl fmt::Debug for RecordingRetention {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordingRetention")
            .field("state", &self.state.label())
            .field("retained_samples", &self.retained_samples)
            .field("retained_bytes", &self.retained_bytes())
            .field("remaining_capacity_bytes", &self.remaining_capacity_bytes())
            .field("limits", &self.policy.limits)
            .field("max_age", &self.policy.max_age)
            .finish_non_exhaustive()
    }
}

impl Drop for RecordingRetention {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

/// Streaming replay cursor over sealed retained audio.
///
/// Chunks are canonical [`Frame`]s of at most [`MAX_FRAME_SAMPLES`] samples in
/// the exact order they were appended; the final chunk may be partial. The
/// underlying temporary audio is never modified, so dropping a cursor during a
/// worker failure leaves it intact for another replay. Reads use a bounded
/// fixed buffer and never load the whole recording into memory.
pub struct RetentionReplay<'a> {
    reader: BufReader<File>,
    total_bytes: u64,
    consumed_bytes: u64,
    remaining_samples: u64,
    failed: Option<io::ErrorKind>,
    _retained: std::marker::PhantomData<&'a RecordingRetention>,
}

impl RetentionReplay<'_> {
    /// Next canonical chunk, or `None` at the end of the recording.
    pub fn next_chunk(&mut self) -> Result<Option<Frame>, RetentionError> {
        if let Some(kind) = self.failed {
            return Err(RetentionError::Io(kind));
        }
        if self.remaining_samples == 0 {
            return Ok(None);
        }
        let count = self.remaining_samples.min(MAX_FRAME_SAMPLES as u64) as usize;
        let byte_len = count * BYTES_PER_SAMPLE as usize;
        let mut bytes = [0u8; MAX_FRAME_SAMPLES * BYTES_PER_SAMPLE as usize];
        if let Err(error) = self.reader.read_exact(&mut bytes[..byte_len]) {
            let kind = error.kind();
            self.failed = Some(kind);
            return Err(RetentionError::Io(kind));
        }
        let mut frame = Frame {
            data: [0; MAX_FRAME_SAMPLES],
            len: count,
        };
        for (index, sample) in frame.data[..count].iter_mut().enumerate() {
            let offset = index * BYTES_PER_SAMPLE as usize;
            *sample = i16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
        }
        self.remaining_samples -= count as u64;
        self.consumed_bytes += byte_len as u64;
        Ok(Some(frame))
    }

    /// Bytes present in the retained recording when replay opened.
    pub const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// Bytes already handed to the caller by this replay cursor.
    pub const fn consumed_bytes(&self) -> u64 {
        self.consumed_bytes
    }

    /// Bytes not yet consumed by this replay cursor.
    pub const fn remaining_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.consumed_bytes)
    }

    /// Canonical samples not yet consumed by this replay cursor.
    pub const fn remaining_samples(&self) -> u64 {
        self.remaining_samples
    }
}

impl Iterator for RetentionReplay<'_> {
    type Item = Result<Frame, RetentionError>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_chunk().transpose()
    }
}

impl fmt::Debug for RetentionReplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetentionReplay")
            .field("total_bytes", &self.total_bytes)
            .field("consumed_bytes", &self.consumed_bytes)
            .field("remaining_bytes", &self.remaining_bytes())
            .field("remaining_samples", &self.remaining_samples)
            .finish_non_exhaustive()
    }
}

/// Per-session retention store implementing the core recovery boundary.
///
/// Each active dictation session owns one private temporary
/// [`RecordingRetention`] under the configured temporary root. Calling
/// [`RetainedAudio::clear`] or dropping the store removes temporary storage.
pub struct RecoveryAudioStore {
    temp_root: PathBuf,
    policy: RetentionPolicy,
    sessions: HashMap<SessionId, RecordingRetention>,
}

impl RecoveryAudioStore {
    /// Create an empty per-session retention store. Temporary directories are
    /// created lazily on the first appended sample for a session.
    pub fn new(temp_root: impl Into<PathBuf>, policy: RetentionPolicy) -> Self {
        Self {
            temp_root: temp_root.into(),
            policy,
            sessions: HashMap::new(),
        }
    }

    /// Retained sample count for one session.
    pub fn retained_samples(&self, session: SessionId) -> u64 {
        self.sessions
            .get(&session)
            .map_or(0, RecordingRetention::retained_samples)
    }

    /// True while a session has a retained recording.
    pub fn contains(&self, session: SessionId) -> bool {
        self.sessions.contains_key(&session)
    }

    /// Number of sessions currently holding retained audio.
    pub fn active_sessions(&self) -> usize {
        self.sessions.len()
    }

    /// Remove retained audio whose recovery window has expired at `now`.
    /// Returns the number of sessions cleaned up.
    pub fn cleanup_expired_at(&mut self, now: Instant) -> usize {
        let expired: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, retention)| retention.is_expired_at(now))
            .map(|(session, _)| *session)
            .collect();
        for session in &expired {
            if let Some(mut retention) = self.sessions.remove(session) {
                let _ = retention.cleanup();
            }
        }
        expired.len()
    }
}

impl fmt::Debug for RecoveryAudioStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RecoveryAudioStore")
            .field("active_sessions", &self.sessions.len())
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

fn map_retention_error(error: RetentionError) -> RetainError {
    match error {
        RetentionError::LimitExceeded(_) => RetainError::Full,
        RetentionError::InvalidPolicy => RetainError::Unavailable,
        RetentionError::Cleaned | RetentionError::Expired { .. } => RetainError::Missing,
        RetentionError::NotSealed | RetentionError::Sealed => RetainError::Unavailable,
        RetentionError::Io(_) => RetainError::Io,
    }
}

impl RetainedAudio for RecoveryAudioStore {
    fn append(&mut self, session: SessionId, samples: &[i16]) -> Result<(), RetainError> {
        if let Some(retention) = self.sessions.get_mut(&session) {
            return retention
                .append_samples(samples)
                .map_err(map_retention_error);
        }
        let mut retention =
            RecordingRetention::start(&self.temp_root, self.policy).map_err(map_retention_error)?;
        if let Err(error) = retention.append_samples(samples) {
            let _ = retention.cleanup();
            return Err(map_retention_error(error));
        }
        self.sessions.insert(session, retention);
        Ok(())
    }

    fn replay(
        &mut self,
        session: SessionId,
        consumer: &mut dyn FnMut(&[i16]),
    ) -> Result<(), RetainError> {
        let expired = self
            .sessions
            .get(&session)
            .ok_or(RetainError::Missing)?
            .is_expired_at(Instant::now());
        if expired {
            if let Some(mut retention) = self.sessions.remove(&session) {
                let _ = retention.cleanup();
            }
            return Err(RetainError::Missing);
        }
        let retention = self
            .sessions
            .get_mut(&session)
            .ok_or(RetainError::Missing)?;
        let mut replay = retention.replay_live().map_err(map_retention_error)?;
        loop {
            match replay.next_chunk() {
                Ok(Some(frame)) => consumer(&frame.data[..frame.len]),
                Ok(None) => return Ok(()),
                Err(error) => return Err(map_retention_error(error)),
            }
        }
    }

    fn clear(&mut self, session: SessionId) {
        if let Some(mut retention) = self.sessions.remove(&session) {
            let _ = retention.cleanup();
        }
    }
}

fn samples_for_duration(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos() / NANOS_PER_SAMPLE as u128).unwrap_or(u64::MAX)
}

fn duration_for_samples(samples: u64) -> Duration {
    let rate = CANONICAL_SAMPLE_RATE_HZ as u64;
    let seconds = samples / rate;
    let remainder = samples % rate;
    Duration::from_secs(seconds).saturating_add(Duration::from_nanos(remainder * NANOS_PER_SAMPLE))
}

#[cfg(unix)]
fn private_dir_builder() -> fs::DirBuilder {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    builder
}

#[cfg(not(unix))]
fn private_dir_builder() -> fs::DirBuilder {
    fs::DirBuilder::new()
}

fn create_private_dir(root: &Path) -> Result<PathBuf, RetentionError> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    for _ in 0..256 {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!("voxa-retention-{}-{id}", std::process::id()));
        let builder = private_dir_builder();
        match builder.create(&path) {
            Ok(()) => {
                if let Err(error) = restrict_dir(&path) {
                    let _ = fs::remove_dir(&path);
                    return Err(error.into());
                }
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(RetentionError::Io(io::ErrorKind::AlreadyExists))
}

fn create_private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    restrict_file(path)?;
    Ok(file)
}

#[cfg(unix)]
fn restrict_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    let mode = fs::symlink_metadata(path)?.permissions().mode();
    if mode & 0o777 != 0o700 {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict_dir(_path: &Path) -> io::Result<()> {
    // Standard library APIs cannot set custom ACLs on Windows. The caller
    // supplies a per-user private temporary root and files inherit its ACL.
    Ok(())
}

#[cfg(unix)]
fn restrict_file(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    let mode = fs::symlink_metadata(path)?.permissions().mode();
    if mode & 0o777 != 0o600 {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict_file(_path: &Path) -> io::Result<()> {
    // See `restrict_dir`: Windows inherits the per-user root ACL.
    Ok(())
}

fn remove_owned_paths(dir_path: &Path, file_path: &Path) -> io::Result<()> {
    match fs::remove_file(file_path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    match fs::remove_dir(dir_path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(())
}
