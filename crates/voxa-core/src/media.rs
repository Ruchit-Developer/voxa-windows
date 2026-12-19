//! Portable media pause and resume for recording sessions.
//!
//! [`MediaPauser`] pauses actively playing media only when configured, tracks
//! specifically which players Voxa paused, and resumes only those players once
//! recording ends. It owns the safety rules that were previously macOS-only:
//!
//! - Never query or pause players when the setting is disabled.
//! - Skip players that are already paused, stopped, or do not report a
//!   verifiable track identity and finite playback position.
//! - Claim only a confirmed pause: after sending pause, re-read the player and
//!   track it only if it is now paused on the same track with a finite
//!   position. Never toggle playback or guess on errors.
//! - Respect manual intervention during recording: before resuming, verify the
//!   player is still paused on the exact same track and position. If the user
//!   resumed, stopped, changed tracks, seeked, or quit the player, leave it
//!   untouched.
//! - Restore on stop, cancellation, failure and shutdown (`Drop`), always
//!   clearing tracked state so a second end never sends a duplicate play.
//!
//! Platform adapters implement [`MediaPlayerControl`]. The controller contains
//! no player names, bundle identifiers, PIDs or track titles in its `Debug`
//! output.

use std::fmt;
use voxa_platform::media::{
    MediaPlaybackState, MediaPlayerControl, MediaPlayerSnapshot, MediaTrackId,
};

use crate::RecordingState;

/// Result of trying to pause active media when recording starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaPauseOutcome {
    /// Media pausing is disabled in configuration.
    Disabled,
    /// One or more paused players are already tracked for this session.
    AlreadyActive,
    /// At least one actively playing player was paused and confirmed.
    Paused { count: usize },
    /// Controllable players were inspected, but none were actively playing
    /// with verifiable state (for example none running, already paused, or
    /// unreadable).
    NothingToPause,
    /// The platform adapter reported media control as unavailable or
    /// unsupported. Recording continues without tracking any players.
    Unavailable,
}

/// Result of resuming media paused by Voxa when recording ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaResumeOutcome {
    /// No players were paused by Voxa for the current recording.
    NotActive,
    /// Summary of every player tracked by Voxa for the finished recording:
    /// - `resumed`: players still paused at the same track and position that
    ///   were resumed.
    /// - `preserved`: players whose state, track or position changed during
    ///   recording (manual intervention), left untouched.
    /// - `unavailable`: players that exited, became unreachable, or failed to
    ///   resume.
    Completed {
        resumed: usize,
        preserved: usize,
        unavailable: usize,
    },
}

/// Result of synchronizing the controller with a recording state transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaPauseTransition {
    Paused(MediaPauseOutcome),
    Resumed(MediaResumeOutcome),
}

struct PausedPlayer<Player> {
    player: Player,
    track: MediaTrackId,
    position_seconds: f64,
}

/// Owns one recording's paused media players and their safe resumption.
///
/// `MediaPauser` is platform-independent; a platform adapter supplies
/// [`MediaPlayerControl`]. Call [`Self::begin`] when recording starts and
/// [`Self::end`] on stop, cancellation or failure, or drive both through
/// [`Self::sync`] with the core [`RecordingState`]. Dropping an active
/// controller attempts the same best-effort resume.
pub struct MediaPauser<C: MediaPlayerControl> {
    control: C,
    enabled: bool,
    paused: Vec<PausedPlayer<C::Player>>,
}

impl<C: MediaPlayerControl> fmt::Debug for MediaPauser<C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MediaPauser")
            .field("enabled", &self.enabled)
            .field("paused_count", &self.paused.len())
            .finish_non_exhaustive()
    }
}

impl<C: MediaPlayerControl> MediaPauser<C> {
    /// Create a controller with the configured pause-media setting.
    pub fn new(control: C, enabled: bool) -> Self {
        Self {
            control,
            enabled,
            paused: Vec::new(),
        }
    }

    /// Whether pausing active media is enabled for the next [`Self::begin`].
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Change the configured pause-media setting. Changing the setting while
    /// players are already paused does not drop them; players paused by Voxa
    /// are still resumed when the recording ends.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// True while one or more players paused by Voxa are being tracked.
    pub fn is_active(&self) -> bool {
        !self.paused.is_empty()
    }

    /// Number of players currently tracked as paused by Voxa.
    pub fn paused_count(&self) -> usize {
        self.paused.len()
    }

    /// Borrow the platform adapter.
    pub fn control(&self) -> &C {
        &self.control
    }

    /// Borrow the platform adapter mutably.
    pub fn control_mut(&mut self) -> &mut C {
        &mut self.control
    }

    /// Inspect running players and pause those that are actively playing with
    /// verifiable state.
    ///
    /// A second call while already active returns
    /// [`MediaPauseOutcome::AlreadyActive`] without touching any player.
    /// Failed reads or pause commands never record a player, so a later
    /// [`Self::end`] will not resume a player that Voxa did not confirm
    /// pausing.
    pub fn begin(&mut self) -> MediaPauseOutcome {
        if !self.paused.is_empty() {
            return MediaPauseOutcome::AlreadyActive;
        }
        if !self.enabled {
            return MediaPauseOutcome::Disabled;
        }
        let players = match self.control.running_players() {
            Ok(players) => players,
            Err(_) => return MediaPauseOutcome::Unavailable,
        };
        for player in players {
            let Ok(before) = self.control.snapshot(&player) else {
                continue;
            };
            let Some(track) = verifiable_playing_track(&before) else {
                continue;
            };
            if self.control.pause(&player).is_err() {
                continue;
            }
            // Claim only a confirmed pause on the same track with a finite
            // position. Never toggle playback or guess on errors.
            let Ok(after) = self.control.snapshot(&player) else {
                continue;
            };
            let Some(position_seconds) = confirmed_paused_position(&after, &track) else {
                continue;
            };
            self.paused.push(PausedPlayer {
                player,
                track,
                position_seconds,
            });
        }
        if self.paused.is_empty() {
            MediaPauseOutcome::NothingToPause
        } else {
            MediaPauseOutcome::Paused {
                count: self.paused.len(),
            }
        }
    }

    /// Resume every player paused by Voxa whose state, track and position
    /// remain unchanged. Always clears the tracked set, even on failure, so a
    /// later call never sends a duplicate play command.
    pub fn end(&mut self) -> MediaResumeOutcome {
        let paused = std::mem::take(&mut self.paused);
        if paused.is_empty() {
            return MediaResumeOutcome::NotActive;
        }
        let mut resumed = 0;
        let mut preserved = 0;
        let mut unavailable = 0;
        for entry in paused {
            let Ok(current) = self.control.snapshot(&entry.player) else {
                unavailable += 1;
                continue;
            };
            if !pause_matches(&current, &entry.track, entry.position_seconds) {
                preserved += 1;
                continue;
            }
            if self.control.resume(&entry.player).is_ok() {
                resumed += 1;
            } else {
                unavailable += 1;
            }
        }
        MediaResumeOutcome::Completed {
            resumed,
            preserved,
            unavailable,
        }
    }

    /// Synchronize media pause/resume with a recording state transition.
    ///
    /// `Recording` pauses active media when configured and every other state
    /// (`Finalizing`, `Inferring`, `Delivering`, `Idle`) resumes what Voxa
    /// paused. Returns `None` when the state requires no change.
    pub fn sync(&mut self, state: RecordingState) -> Option<MediaPauseTransition> {
        if matches!(state, RecordingState::Recording { .. }) {
            if !self.paused.is_empty() {
                None
            } else {
                Some(MediaPauseTransition::Paused(self.begin()))
            }
        } else if !self.paused.is_empty() {
            Some(MediaPauseTransition::Resumed(self.end()))
        } else {
            None
        }
    }
}

fn verifiable_playing_track(snapshot: &MediaPlayerSnapshot) -> Option<MediaTrackId> {
    if snapshot.state != MediaPlaybackState::Playing {
        return None;
    }
    if !snapshot.position_seconds.is_some_and(f64::is_finite) {
        return None;
    }
    snapshot.track.clone()
}

fn confirmed_paused_position(
    snapshot: &MediaPlayerSnapshot,
    expected_track: &MediaTrackId,
) -> Option<f64> {
    if snapshot.state != MediaPlaybackState::Paused {
        return None;
    }
    if snapshot.track.as_ref() != Some(expected_track) {
        return None;
    }
    snapshot.position_seconds.filter(|value| value.is_finite())
}

fn pause_matches(
    current: &MediaPlayerSnapshot,
    expected_track: &MediaTrackId,
    expected_position: f64,
) -> bool {
    current.state == MediaPlaybackState::Paused
        && current.track.as_ref() == Some(expected_track)
        && current.position_seconds == Some(expected_position)
}

impl<C: MediaPlayerControl> Drop for MediaPauser<C> {
    fn drop(&mut self) {
        let _ = self.end();
    }
}
