//! Media pause and resume lifecycle, multi-player tracking, manual
//! intervention, failure/cancellation/drop restoration and redaction coverage.
//! Uses a fake media control adapter and never touches real players.

use std::{cell::RefCell, collections::HashMap, rc::Rc};
use voxa_core::{
    AppCommand, AppError, AppEvent, AppState, MediaPauseOutcome, MediaPauseTransition, MediaPauser,
    MediaResumeOutcome,
};
use voxa_platform::{
    Capability, Fallback, Unavailable,
    media::{MediaPlaybackState, MediaPlayerControl, MediaPlayerSnapshot, MediaTrackId},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PlayerHandle {
    id: u32,
    generation: u32,
}

#[derive(Clone, Debug)]
struct FakePlayer {
    generation: u32,
    state: MediaPlaybackState,
    track: Option<MediaTrackId>,
    position: Option<f64>,
    running: bool,
    fail_snapshot: bool,
    fail_pause: bool,
    fail_resume: bool,
    ignore_pause: bool,
    advance_on_pause: f64,
}

impl FakePlayer {
    fn playing(track: &str, position: f64) -> Self {
        Self {
            generation: 1,
            state: MediaPlaybackState::Playing,
            track: MediaTrackId::new(track.as_bytes()),
            position: Some(position),
            running: true,
            fail_snapshot: false,
            fail_pause: false,
            fail_resume: false,
            ignore_pause: false,
            advance_on_pause: 0.0,
        }
    }

    fn paused(track: &str, position: f64) -> Self {
        Self {
            state: MediaPlaybackState::Paused,
            ..Self::playing(track, position)
        }
    }

    fn stopped() -> Self {
        Self {
            state: MediaPlaybackState::Stopped,
            track: None,
            position: None,
            ..Self::playing("unused", 0.0)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Pause,
    Resume,
}

#[derive(Default)]
struct FakeMediaState {
    order: Vec<u32>,
    players: HashMap<u32, FakePlayer>,
    running_error: Option<Unavailable>,
    running_queries: usize,
    commands: Vec<(PlayerHandle, Command)>,
}

#[derive(Clone, Default)]
struct FakeMediaControl {
    shared: Rc<RefCell<FakeMediaState>>,
}

impl FakeMediaControl {
    fn with_players(players: impl IntoIterator<Item = (u32, FakePlayer)>) -> Self {
        let control = Self::default();
        for (id, player) in players {
            control.add_player(id, player);
        }
        control
    }

    fn add_player(&self, id: u32, player: FakePlayer) {
        let mut state = self.shared.borrow_mut();
        if !state.order.contains(&id) {
            state.order.push(id);
        }
        state.players.insert(id, player);
    }

    fn with_player_mut(&self, id: u32, update: impl FnOnce(&mut FakePlayer)) {
        let mut state = self.shared.borrow_mut();
        update(state.players.get_mut(&id).unwrap());
    }

    fn player_state(&self, id: u32) -> MediaPlaybackState {
        self.shared.borrow().players[&id].state
    }

    fn commands(&self) -> Vec<(PlayerHandle, Command)> {
        self.shared.borrow().commands.clone()
    }

    fn running_queries(&self) -> usize {
        self.shared.borrow().running_queries
    }

    fn set_running_error(&self, error: Option<Unavailable>) {
        self.shared.borrow_mut().running_error = error;
    }
}

impl MediaPlayerControl for FakeMediaControl {
    type Player = PlayerHandle;

    fn running_players(&mut self) -> Result<Vec<Self::Player>, Unavailable> {
        let mut state = self.shared.borrow_mut();
        state.running_queries += 1;
        if let Some(error) = state.running_error {
            return Err(error);
        }
        Ok(state
            .order
            .iter()
            .filter_map(|&id| {
                let player = state.players.get(&id)?;
                player.running.then_some(PlayerHandle {
                    id,
                    generation: player.generation,
                })
            })
            .collect())
    }

    fn snapshot(&mut self, handle: &Self::Player) -> Result<MediaPlayerSnapshot, Unavailable> {
        let state = self.shared.borrow();
        let player = state
            .players
            .get(&handle.id)
            .ok_or(Unavailable::TemporarilyUnavailable)?;
        if !player.running || player.generation != handle.generation || player.fail_snapshot {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        Ok(MediaPlayerSnapshot::new(
            player.state,
            player.track.clone(),
            player.position,
        ))
    }

    fn pause(&mut self, handle: &Self::Player) -> Result<(), Unavailable> {
        let mut state = self.shared.borrow_mut();
        let (running, generation, fail_pause, ignore_pause, advance) = {
            let player = state
                .players
                .get(&handle.id)
                .ok_or(Unavailable::TemporarilyUnavailable)?;
            (
                player.running,
                player.generation,
                player.fail_pause,
                player.ignore_pause,
                player.advance_on_pause,
            )
        };
        if !running || generation != handle.generation {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        state.commands.push((*handle, Command::Pause));
        if fail_pause {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        if !ignore_pause {
            let player = state.players.get_mut(&handle.id).unwrap();
            player.state = MediaPlaybackState::Paused;
            if let Some(pos) = player.position.as_mut() {
                *pos += advance;
            }
        }
        Ok(())
    }

    fn resume(&mut self, handle: &Self::Player) -> Result<(), Unavailable> {
        let mut state = self.shared.borrow_mut();
        let (running, generation, fail_resume) = {
            let player = state
                .players
                .get(&handle.id)
                .ok_or(Unavailable::TemporarilyUnavailable)?;
            (player.running, player.generation, player.fail_resume)
        };
        if !running || generation != handle.generation {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        state.commands.push((*handle, Command::Resume));
        if fail_resume {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        state.players.get_mut(&handle.id).unwrap().state = MediaPlaybackState::Playing;
        Ok(())
    }
}

#[test]
fn disabled_setting_never_queries_or_pauses_players() {
    let fake = FakeMediaControl::with_players([(1, FakePlayer::playing("TRACK_A", 12.7))]);
    let mut pauser = MediaPauser::new(fake.clone(), false);
    assert!(!pauser.is_enabled());
    assert_eq!(pauser.begin(), MediaPauseOutcome::Disabled);
    assert!(!pauser.is_active());
    assert_eq!(pauser.end(), MediaResumeOutcome::NotActive);
    assert_eq!(fake.running_queries(), 0);
    assert!(fake.commands().is_empty());
    assert_eq!(fake.player_state(1), MediaPlaybackState::Playing);
}

#[test]
fn active_media_is_paused_and_resumed_once() {
    let fake = FakeMediaControl::with_players([(1, FakePlayer::playing("ABCD1234", 12.7))]);
    let mut pauser = MediaPauser::new(fake.clone(), true);

    assert_eq!(pauser.begin(), MediaPauseOutcome::Paused { count: 1 });
    assert_eq!(pauser.begin(), MediaPauseOutcome::AlreadyActive);
    assert!(pauser.is_active());
    assert_eq!(pauser.paused_count(), 1);
    assert_eq!(fake.player_state(1), MediaPlaybackState::Paused);

    assert_eq!(
        pauser.end(),
        MediaResumeOutcome::Completed {
            resumed: 1,
            preserved: 0,
            unavailable: 0,
        }
    );
    // Second end is a no-op and never sends a duplicate play.
    assert_eq!(pauser.end(), MediaResumeOutcome::NotActive);
    assert!(!pauser.is_active());
    assert_eq!(fake.player_state(1), MediaPlaybackState::Playing);
    assert_eq!(
        fake.commands(),
        vec![
            (
                PlayerHandle {
                    id: 1,
                    generation: 1
                },
                Command::Pause
            ),
            (
                PlayerHandle {
                    id: 1,
                    generation: 1
                },
                Command::Resume
            ),
        ]
    );
}

#[test]
fn already_paused_stopped_and_unverifiable_players_are_left_alone() {
    let mut no_track = FakePlayer::playing("X", 10.0);
    no_track.track = None;
    let mut nan_position = FakePlayer::playing("Y", 10.0);
    nan_position.position = Some(f64::NAN);
    let mut other_state = FakePlayer::playing("Z", 10.0);
    other_state.state = MediaPlaybackState::Other;

    let fake = FakeMediaControl::with_players([
        (1, FakePlayer::paused("PAUSED_TRACK", 45.0)),
        (2, FakePlayer::stopped()),
        (3, no_track),
        (4, nan_position),
        (5, other_state),
    ]);
    let mut pauser = MediaPauser::new(fake.clone(), true);

    assert_eq!(pauser.begin(), MediaPauseOutcome::NothingToPause);
    assert!(!pauser.is_active());
    assert_eq!(pauser.end(), MediaResumeOutcome::NotActive);
    assert!(fake.commands().is_empty());
    assert_eq!(fake.player_state(1), MediaPlaybackState::Paused);
    assert_eq!(fake.player_state(2), MediaPlaybackState::Stopped);
}

#[test]
fn tracks_only_players_voxa_paused_across_multiple_players() {
    let fake = FakeMediaControl::with_players([
        (1, FakePlayer::playing("MUSIC_TRACK", 30.0)),
        (2, FakePlayer::paused("TV_EPISODE", 120.0)),
        (3, FakePlayer::playing("PODCAST", 5.5)),
    ]);
    let mut pauser = MediaPauser::new(fake.clone(), true);

    assert_eq!(pauser.begin(), MediaPauseOutcome::Paused { count: 2 });
    assert_eq!(fake.player_state(1), MediaPlaybackState::Paused);
    assert_eq!(fake.player_state(2), MediaPlaybackState::Paused);
    assert_eq!(fake.player_state(3), MediaPlaybackState::Paused);

    assert_eq!(
        pauser.end(),
        MediaResumeOutcome::Completed {
            resumed: 2,
            preserved: 0,
            unavailable: 0,
        }
    );
    assert_eq!(fake.player_state(1), MediaPlaybackState::Playing);
    // Player 2 was already paused before recording and must stay paused.
    assert_eq!(fake.player_state(2), MediaPlaybackState::Paused);
    assert_eq!(fake.player_state(3), MediaPlaybackState::Playing);
    assert!(
        fake.commands()
            .iter()
            .all(|(handle, _)| handle.id == 1 || handle.id == 3)
    );
}

#[test]
fn unconfirmed_or_denied_pause_is_never_claimed_or_resumed() {
    // Denied pause followed by user manually pausing: must NOT resume.
    let mut denied = FakePlayer::playing("TRACK_1", 12.7);
    denied.fail_pause = true;
    let fake = FakeMediaControl::with_players([(1, denied)]);
    let mut pauser = MediaPauser::new(fake.clone(), true);
    assert_eq!(pauser.begin(), MediaPauseOutcome::NothingToPause);
    fake.with_player_mut(1, |player| {
        player.state = MediaPlaybackState::Paused;
    });
    assert_eq!(pauser.end(), MediaResumeOutcome::NotActive);
    assert_eq!(fake.player_state(1), MediaPlaybackState::Paused);
    assert_eq!(
        fake.commands(),
        vec![(
            PlayerHandle {
                id: 1,
                generation: 1
            },
            Command::Pause
        )]
    );

    // Player accepts pause command but does not actually enter Paused state.
    let mut ignored = FakePlayer::playing("TRACK_2", 12.7);
    ignored.ignore_pause = true;
    let fake = FakeMediaControl::with_players([(1, ignored)]);
    let mut pauser = MediaPauser::new(fake.clone(), true);
    assert_eq!(pauser.begin(), MediaPauseOutcome::NothingToPause);
    assert_eq!(pauser.end(), MediaResumeOutcome::NotActive);
}

#[test]
fn manual_intervention_during_recording_is_preserved() {
    // Case 1: User manually resumes playback during recording.
    let fake = FakeMediaControl::with_players([(1, FakePlayer::playing("TRACK_A", 12.7))]);
    let mut pauser = MediaPauser::new(fake.clone(), true);
    assert_eq!(pauser.begin(), MediaPauseOutcome::Paused { count: 1 });
    fake.with_player_mut(1, |p| p.state = MediaPlaybackState::Playing);
    assert_eq!(
        pauser.end(),
        MediaResumeOutcome::Completed {
            resumed: 0,
            preserved: 1,
            unavailable: 0,
        }
    );
    assert_eq!(fake.commands().len(), 1);

    // Case 2: User switches to a different track while paused.
    let fake = FakeMediaControl::with_players([(1, FakePlayer::playing("TRACK_A", 12.7))]);
    let mut pauser = MediaPauser::new(fake.clone(), true);
    assert_eq!(pauser.begin(), MediaPauseOutcome::Paused { count: 1 });
    fake.with_player_mut(1, |p| p.track = MediaTrackId::new(b"OTHER_TRACK"));
    assert_eq!(
        pauser.end(),
        MediaResumeOutcome::Completed {
            resumed: 0,
            preserved: 1,
            unavailable: 0,
        }
    );
    assert_eq!(fake.commands().len(), 1);

    // Case 3: User scrubs/seeks to a different position while paused.
    let fake = FakeMediaControl::with_players([(1, FakePlayer::playing("TRACK_A", 12.7))]);
    let mut pauser = MediaPauser::new(fake.clone(), true);
    assert_eq!(pauser.begin(), MediaPauseOutcome::Paused { count: 1 });
    fake.with_player_mut(1, |p| p.position = Some(13.7));
    assert_eq!(
        pauser.end(),
        MediaResumeOutcome::Completed {
            resumed: 0,
            preserved: 1,
            unavailable: 0,
        }
    );
    assert_eq!(fake.commands().len(), 1);

    // Case 4: Track becomes missing / cleared while paused.
    let fake = FakeMediaControl::with_players([(1, FakePlayer::playing("TRACK_A", 12.7))]);
    let mut pauser = MediaPauser::new(fake.clone(), true);
    assert_eq!(pauser.begin(), MediaPauseOutcome::Paused { count: 1 });
    fake.with_player_mut(1, |p| p.track = None);
    assert_eq!(
        pauser.end(),
        MediaResumeOutcome::Completed {
            resumed: 0,
            preserved: 1,
            unavailable: 0,
        }
    );
    assert_eq!(fake.commands().len(), 1);

    // Case 5: Player quits or relaunches with a new process generation.
    let fake = FakeMediaControl::with_players([
        (1, FakePlayer::playing("TRACK_A", 12.7)),
        (2, FakePlayer::playing("TRACK_B", 20.0)),
        (3, FakePlayer::playing("TRACK_C", 50.0)),
    ]);
    let mut pauser = MediaPauser::new(fake.clone(), true);
    assert_eq!(pauser.begin(), MediaPauseOutcome::Paused { count: 3 });
    // Player 1 stays untouched -> resumed.
    // Player 2 manually sought -> preserved.
    fake.with_player_mut(2, |p| p.position = Some(25.0));
    // Player 3 quit and relaunched with new generation -> unavailable.
    fake.with_player_mut(3, |p| p.generation += 1);
    assert_eq!(
        pauser.end(),
        MediaResumeOutcome::Completed {
            resumed: 1,
            preserved: 1,
            unavailable: 1,
        }
    );
    assert_eq!(fake.player_state(1), MediaPlaybackState::Playing);
    assert_eq!(fake.player_state(2), MediaPlaybackState::Paused);
    assert_eq!(fake.player_state(3), MediaPlaybackState::Paused);
}

#[test]
fn records_confirmed_post_pause_position_for_resume_check() {
    let mut player = FakePlayer::playing("TRACK_A", 12.0);
    // Playback advances slightly before the pause takes effect.
    player.advance_on_pause = 0.25;
    let fake = FakeMediaControl::with_players([(1, player)]);
    let mut pauser = MediaPauser::new(fake.clone(), true);

    assert_eq!(pauser.begin(), MediaPauseOutcome::Paused { count: 1 });
    assert_eq!(
        pauser.end(),
        MediaResumeOutcome::Completed {
            resumed: 1,
            preserved: 0,
            unavailable: 0,
        }
    );
    assert_eq!(fake.player_state(1), MediaPlaybackState::Playing);
}

#[test]
fn sync_restores_on_stop_cancellation_and_recording_failure() {
    let mut state = AppState::default();
    let fake = FakeMediaControl::with_players([(1, FakePlayer::playing("TRACK_A", 10.0))]);
    let mut pauser = MediaPauser::new(fake.clone(), true);
    assert_eq!(pauser.sync(state.recording()), None);

    // 1. Normal recording start and stop.
    let session = state.begin_recording().unwrap();
    assert_eq!(
        pauser.sync(state.recording()),
        Some(MediaPauseTransition::Paused(MediaPauseOutcome::Paused {
            count: 1
        }))
    );
    assert_eq!(pauser.sync(state.recording()), None);
    assert_eq!(fake.player_state(1), MediaPlaybackState::Paused);

    state
        .apply_command(AppCommand::StopRecording(session))
        .unwrap();
    assert_eq!(
        pauser.sync(state.recording()),
        Some(MediaPauseTransition::Resumed(
            MediaResumeOutcome::Completed {
                resumed: 1,
                preserved: 0,
                unavailable: 0,
            }
        ))
    );
    assert_eq!(fake.player_state(1), MediaPlaybackState::Playing);
    assert_eq!(pauser.sync(state.recording()), None);

    // Finish the stopped session before starting the next one.
    assert!(
        state
            .accept_event(AppEvent::CaptureFinalized(session))
            .is_some()
    );
    assert!(
        state
            .accept_event(AppEvent::Completed {
                session,
                text: "synthetic".into(),
            })
            .is_some()
    );
    assert!(state.accept_event(AppEvent::Delivered(session)).is_some());

    // 2. Cancellation resumes paused media.
    let cancelled = state.begin_recording().unwrap();
    assert!(matches!(
        pauser.sync(state.recording()),
        Some(MediaPauseTransition::Paused(MediaPauseOutcome::Paused {
            count: 1
        }))
    ));
    assert_eq!(fake.player_state(1), MediaPlaybackState::Paused);
    state.cancel_recording(cancelled).unwrap();
    assert_eq!(
        pauser.sync(state.recording()),
        Some(MediaPauseTransition::Resumed(
            MediaResumeOutcome::Completed {
                resumed: 1,
                preserved: 0,
                unavailable: 0,
            }
        ))
    );
    assert_eq!(fake.player_state(1), MediaPlaybackState::Playing);

    // 3. Recording failure resumes paused media.
    let failed = state.begin_recording().unwrap();
    assert!(matches!(
        pauser.sync(state.recording()),
        Some(MediaPauseTransition::Paused(MediaPauseOutcome::Paused {
            count: 1
        }))
    ));
    assert_eq!(fake.player_state(1), MediaPlaybackState::Paused);
    state
        .fail_recording(failed, AppError::CaptureFailed)
        .unwrap();
    assert_eq!(
        pauser.sync(state.recording()),
        Some(MediaPauseTransition::Resumed(
            MediaResumeOutcome::Completed {
                resumed: 1,
                preserved: 0,
                unavailable: 0,
            }
        ))
    );
    assert_eq!(fake.player_state(1), MediaPlaybackState::Playing);
}

#[test]
fn drop_resumes_paused_media_on_shutdown() {
    let fake = FakeMediaControl::with_players([(1, FakePlayer::playing("TRACK_A", 10.0))]);
    {
        let mut pauser = MediaPauser::new(fake.clone(), true);
        assert_eq!(pauser.begin(), MediaPauseOutcome::Paused { count: 1 });
        assert_eq!(fake.player_state(1), MediaPlaybackState::Paused);
    }
    assert_eq!(fake.player_state(1), MediaPlaybackState::Playing);
}

#[test]
fn disabling_while_recording_still_resumes_already_paused_media() {
    let fake = FakeMediaControl::with_players([(1, FakePlayer::playing("TRACK_A", 10.0))]);
    let mut pauser = MediaPauser::new(fake.clone(), true);
    assert_eq!(pauser.begin(), MediaPauseOutcome::Paused { count: 1 });

    pauser.set_enabled(false);
    assert!(!pauser.is_enabled());
    assert_eq!(
        pauser.end(),
        MediaResumeOutcome::Completed {
            resumed: 1,
            preserved: 0,
            unavailable: 0,
        }
    );
    assert_eq!(fake.player_state(1), MediaPlaybackState::Playing);
    assert_eq!(pauser.begin(), MediaPauseOutcome::Disabled);
}

#[test]
fn platform_unavailable_and_resume_errors_are_handled_gracefully() {
    // Unsupported platform never breaks recording or leaves tracked state.
    let fake = FakeMediaControl::with_players([(1, FakePlayer::playing("TRACK_A", 10.0))]);
    fake.set_running_error(Some(Unavailable::Unsupported));
    let mut pauser = MediaPauser::new(fake.clone(), true);
    assert_eq!(pauser.begin(), MediaPauseOutcome::Unavailable);
    assert!(!pauser.is_active());
    assert_eq!(pauser.end(), MediaResumeOutcome::NotActive);

    // Resume command failure is reported once and not retried later.
    let fake = FakeMediaControl::with_players([(1, FakePlayer::playing("TRACK_A", 10.0))]);
    let mut pauser = MediaPauser::new(fake.clone(), true);
    assert_eq!(pauser.begin(), MediaPauseOutcome::Paused { count: 1 });
    fake.with_player_mut(1, |p| p.fail_resume = true);
    assert_eq!(
        pauser.end(),
        MediaResumeOutcome::Completed {
            resumed: 0,
            preserved: 0,
            unavailable: 1,
        }
    );
    fake.with_player_mut(1, |p| p.fail_resume = false);
    assert_eq!(pauser.end(), MediaResumeOutcome::NotActive);
}

#[test]
fn debug_output_redacts_player_and_track_details_and_capability_has_manual_fallback() {
    let fake = FakeMediaControl::with_players([(1, FakePlayer::playing("SECRET_TRACK", 10.0))]);
    let mut pauser = MediaPauser::new(fake, true);
    assert_eq!(pauser.begin(), MediaPauseOutcome::Paused { count: 1 });
    let debug = format!("{pauser:?}");
    assert!(debug.contains("enabled: true"));
    assert!(debug.contains("paused_count: 1"));
    assert!(!debug.contains("SECRET_TRACK"));
    assert_eq!(
        Capability::MediaPause.fallback(Unavailable::Unsupported),
        Fallback::PauseMediaManually
    );
}
