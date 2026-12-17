use std::{
    sync::mpsc::{self, TrySendError},
    thread,
    time::Duration,
};
use voxa_core::{
    AppCommand::*, AppState, CommandError, CommandOutcome::*, dispatch::command_channel,
};

#[test]
fn saturated_queue_preserves_release_and_ignores_stale_controls() {
    let (tx, mut rx) = command_channel();
    let mut state = AppState::default();
    let old = state.begin_recording().unwrap();
    state.cancel_recording(old).unwrap();
    let active = state.begin_recording().unwrap();
    let ordinary = SetLiveTranscription(true);
    let mut count = 0;
    while tx.try_send(ordinary).is_ok() {
        count += 1;
        assert!(count < 1024);
    }
    assert!(count > 0);
    assert_eq!(tx.try_send(ordinary), Err(TrySendError::Full(ordinary)));
    tx.try_send(StopRecording(active)).unwrap();
    tx.try_send(StopRecording(active)).unwrap();
    tx.try_send(StopRecording(old)).unwrap();
    tx.try_send(CancelRecording(old)).unwrap();
    drop(tx);
    let mut routed = vec![];
    rx.dispatch_next(&mut state, |event, _| routed.push(event))
        .unwrap()
        .unwrap();
    for _ in 0..count {
        assert!(
            rx.dispatch_next(&mut state, |_, _| panic!())
                .unwrap()
                .is_err()
        );
    }
    assert!(rx.dispatch_next(&mut state, |_, _| panic!()).is_none());
    assert_eq!(routed, [Finalizing(active)]);
}

#[test]
fn cancellation_supersedes_stop_and_queued_start_without_blocking_future_starts() {
    let (tx, mut rx) = command_channel();
    let mut state = AppState::default();
    let id = state.begin_recording().unwrap();
    tx.try_send(StartRecording).unwrap();
    tx.try_send(StopRecording(id)).unwrap();
    tx.try_send(CancelRecording(id)).unwrap();
    let mut routed = vec![];
    rx.dispatch_next(&mut state, |event, _| routed.push(event))
        .unwrap()
        .unwrap();
    assert_eq!(routed, [Cancelled(id)]);
    assert_eq!(state.active_session(), None);
    tx.try_send(StartRecording).unwrap();
    drop(tx);
    rx.dispatch_next(&mut state, |event, _| routed.push(event))
        .unwrap()
        .unwrap();
    assert!(matches!(routed[1], RecordingStarted(next) if next>id));
    assert!(rx.dispatch_next(&mut state, |_, _| panic!()).is_none());
}

#[test]
fn service_runs_off_producer_thread_and_shutdown_wakes_receiver() {
    let (tx, mut rx) = command_channel();
    let (report, results) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut state = AppState::default();
        while let Some(result) = rx.dispatch_next(&mut state, |event, state| {
            report
                .send((event, state.live_transcription(), thread::current().id()))
                .unwrap();
        }) {
            result.unwrap();
        }
    });
    tx.try_send(SetLiveTranscription(true)).unwrap();
    let (event, enabled, service_thread) = results.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(event, SettingsUpdated);
    assert!(enabled);
    assert_ne!(service_thread, thread::current().id());
    drop(tx);
    assert_eq!(
        results.recv_timeout(Duration::from_secs(5)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    worker.join().unwrap();
}

#[test]
fn closed_receiver_returns_unsent_commands_and_rejections_never_reach_services() {
    let (tx, mut rx) = command_channel();
    let mut state = AppState::default();
    tx.try_send(SetIdleUnloadMinutes(Some(0))).unwrap();
    assert_eq!(
        rx.dispatch_next(&mut state, |_, _| panic!()),
        Some(Err(CommandError::InvalidIdleTimeout))
    );
    drop(rx);
    let id = state.begin_recording().unwrap();
    for command in [StartRecording, StopRecording(id), CancelRecording(id)] {
        assert_eq!(
            tx.try_send(command),
            Err(TrySendError::Disconnected(command))
        );
    }
}

#[test]
fn release_reaches_capture_service_while_normal_backlog_is_full() {
    let (tx, mut rx) = command_channel();
    let (report, results) = mpsc::channel();
    let (resume, gate) = mpsc::channel();
    let timeout = Duration::from_secs(5);
    let worker = thread::spawn(move || {
        let mut state = AppState::default();
        for _ in 0..2 {
            rx.dispatch_next(&mut state, |outcome, _| {
                report.send(outcome).unwrap();
                if matches!(outcome, RecordingStarted(_)) {
                    // Hold the consumer until the producer has filled the queue.
                    gate.recv_timeout(timeout).unwrap();
                }
            })
            .unwrap()
            .unwrap();
        }
    });
    tx.try_send(StartRecording).unwrap();
    let RecordingStarted(id) = results.recv_timeout(timeout).unwrap() else {
        panic!()
    };
    let settings = tx.clone();
    while settings.try_send(SetLiveTranscription(false)).is_ok() {}
    tx.try_send(StopRecording(id)).unwrap();
    resume.send(()).unwrap();
    assert_eq!(results.recv_timeout(timeout).unwrap(), Finalizing(id));
    worker.join().unwrap();
    assert_eq!(
        tx.try_send(StartRecording),
        Err(TrySendError::Disconnected(StartRecording))
    );
}
