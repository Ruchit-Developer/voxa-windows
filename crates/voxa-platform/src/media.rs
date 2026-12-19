//! Portable media player pause and resume contracts.
//!
//! The application core decides when dictation should pause active media and
//! when it is safe to resume what Voxa paused. A platform adapter implements
//! [`MediaPlayerControl`] over already-running media players and keeps player
//! names, bundle identifiers and process identifiers private.
//!
//! Commands must be explicit pause/resume actions — never a play/pause toggle
//! — and must never launch or relaunch a player that is not already running.

use crate::Unavailable;
use std::fmt;

/// Playback state reported by a running media player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaPlaybackState {
    Playing,
    Paused,
    Stopped,
    Other,
}

/// Opaque, non-empty track identity reported by a media player.
///
/// The underlying bytes are private and redacted in [`fmt::Debug`] so track
/// identifiers and titles never leak into diagnostics or routine logs.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct MediaTrackId(Vec<u8>);

impl MediaTrackId {
    /// Wrap a non-empty track identity. Empty input returns `None`.
    pub fn new(bytes: impl Into<Vec<u8>>) -> Option<Self> {
        let bytes = bytes.into();
        (!bytes.is_empty()).then_some(Self(bytes))
    }
}

impl fmt::Debug for MediaTrackId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("MediaTrackId(<redacted>)")
    }
}

/// Point-in-time playback snapshot for one running media player.
///
/// `position_seconds` is only retained when finite (`f64::is_finite`);
/// non-finite values are normalized to `None`.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaPlayerSnapshot {
    pub state: MediaPlaybackState,
    pub track: Option<MediaTrackId>,
    pub position_seconds: Option<f64>,
}

impl MediaPlayerSnapshot {
    pub fn new(
        state: MediaPlaybackState,
        track: Option<MediaTrackId>,
        position_seconds: Option<f64>,
    ) -> Self {
        Self {
            state,
            track,
            position_seconds: position_seconds.filter(|value| value.is_finite()),
        }
    }
}

/// Platform contract for pausing and resuming already-running media players.
///
/// Implementations run off audio callbacks and must use bounded timeouts
/// without prompting or blocking on user interaction. Every operation must
/// address only the running player instance identified by its handle and must
/// never launch or relaunch a player.
///
/// `Player` is deliberately not required to implement `Debug` or `Display` so
/// player names, bundle identifiers and PIDs do not leak into diagnostics.
pub trait MediaPlayerControl {
    /// Adapter-issued handle for one running player instance.
    type Player;

    /// Enumerate currently running controllable media players without
    /// launching any application.
    fn running_players(&mut self) -> Result<Vec<Self::Player>, Unavailable>;

    /// Read the current playback state, track identity and position of a
    /// previously returned player handle. Return an error if the player has
    /// exited, been replaced, or denied access.
    fn snapshot(&mut self, player: &Self::Player) -> Result<MediaPlayerSnapshot, Unavailable>;

    /// Send an explicit pause command (never a toggle) to the identified
    /// running player.
    fn pause(&mut self, player: &Self::Player) -> Result<(), Unavailable>;

    /// Send an explicit play/resume command (never a toggle) to the identified
    /// running player.
    fn resume(&mut self, player: &Self::Player) -> Result<(), Unavailable>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_id_rejects_empty_and_redacts_debug_output() {
        assert_eq!(MediaTrackId::new(Vec::new()), None);
        assert_eq!(MediaTrackId::new(b""), None);
        let track = MediaTrackId::new(b"SECRET_TRACK_ID").unwrap();
        let debug = format!("{track:?}");
        assert!(debug.contains("redacted"));
        assert!(!debug.contains("SECRET_TRACK_ID"));
    }

    #[test]
    fn snapshot_filters_non_finite_positions() {
        let track = MediaTrackId::new(b"track-1");
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let snapshot =
                MediaPlayerSnapshot::new(MediaPlaybackState::Playing, track.clone(), Some(bad));
            assert_eq!(snapshot.position_seconds, None);
        }
        let valid =
            MediaPlayerSnapshot::new(MediaPlaybackState::Playing, track.clone(), Some(42.5));
        assert_eq!(valid.position_seconds, Some(42.5));
        assert_eq!(valid.track, track);
    }
}
