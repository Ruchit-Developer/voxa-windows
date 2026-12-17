use std::{
    future::Future,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    task::{Context, Poll, Wake, Waker},
    thread,
    time::Duration,
};
use voxa_core::{
    AppCommand, AppState, ModelSelection, WorkerReadiness,
    snapshot::{SnapshotPublisher, UiSnapshot},
};

#[derive(Default)]
struct Counter(AtomicUsize);

impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn ready<T>(future: impl Future<Output = T>) -> T {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("expected an immediate snapshot or shutdown"),
    }
}

#[test]
fn late_view_receives_current_state_and_unchanged_publication_is_silent() {
    let mut state = AppState::default();
    let publisher = SnapshotPublisher::new(&state);
    let mut view = publisher.subscribe();
    let original = ready(view.changed()).unwrap();
    let counter = Arc::new(Counter::default());
    let waker = Waker::from(counter.clone());
    let mut cx = Context::from_waker(&waker);
    let mut next = pin!(view.changed());
    assert!(next.as_mut().poll(&mut cx).is_pending());
    publisher.publish(&state);
    assert_eq!(counter.0.load(Ordering::Relaxed), 0);
    state
        .apply_command(AppCommand::SetLiveTranscription(true))
        .unwrap();
    publisher.publish(&state);
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    let current = UiSnapshot::from(&state);
    assert!(!original.live_transcription);
    assert_eq!(next.as_mut().poll(&mut cx), Poll::Ready(Some(current)));
    assert_eq!(ready(publisher.subscribe().changed()), Some(current));
}

#[test]
fn cancelling_a_wait_releases_the_listener_without_another_publish() {
    let publisher = SnapshotPublisher::new(&AppState::default());
    let counter = Arc::new(Counter::default());
    let waker = Waker::from(counter.clone());
    let mut cx = Context::from_waker(&waker);
    for _ in 0..1000 {
        let mut view = publisher.subscribe();
        ready(view.changed()).unwrap();
        {
            let mut wait = pin!(view.changed());
            for _ in 0..3 {
                assert!(wait.as_mut().poll(&mut cx).is_pending());
            }
            assert_eq!(Arc::strong_count(&counter), 3);
        }
        assert_eq!(Arc::strong_count(&counter), 2);
    }
    drop(publisher);
    assert_eq!(counter.0.load(Ordering::Relaxed), 0);
}

#[test]
fn concurrent_views_coalesce_rapid_updates_and_drain_before_shutdown() {
    let mut state = AppState::default();
    let publisher = SnapshotPublisher::new(&state);
    let (registered, registrations) = mpsc::channel();
    let timeout = Duration::from_secs(5);
    let mut views = Vec::new();
    for _ in 0..8 {
        let mut view = publisher.subscribe();
        let registered = registered.clone();
        let (release, finished) = mpsc::channel();
        views.push((
            release,
            thread::spawn(move || {
                ready(view.changed()).unwrap();
                let counter = Arc::new(Counter::default());
                let waker = Waker::from(counter.clone());
                let mut cx = Context::from_waker(&waker);
                let snapshot = {
                    let mut next = pin!(view.changed());
                    assert!(next.as_mut().poll(&mut cx).is_pending());
                    registered.send(()).unwrap();
                    finished.recv_timeout(timeout).unwrap();
                    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
                    next.as_mut().poll(&mut cx)
                };
                assert_eq!(ready(view.changed()), None);
                snapshot
            }),
        ));
    }
    drop(registered);
    for _ in &views {
        registrations.recv_timeout(timeout).unwrap();
    }
    for i in 0..10_000 {
        state
            .apply_command(AppCommand::SetLiveTranscription(i % 2 == 1))
            .unwrap();
        publisher.publish(&state);
    }
    state.select_model(ModelSelection::WhisperBase).unwrap();
    state.worker_starting().unwrap();
    publisher.publish(&state);
    drop(publisher);
    for (release, _) in &views {
        release.send(()).unwrap();
    }
    assert_eq!(state.worker_readiness(), WorkerReadiness::Starting);
    for (_, handle) in views {
        assert_eq!(
            handle.join().unwrap(),
            Poll::Ready(Some(UiSnapshot::from(&state)))
        );
    }
}

#[test]
fn shutdown_wakes_idle_view() {
    let publisher = SnapshotPublisher::new(&AppState::default());
    let mut view = publisher.subscribe();
    ready(view.changed()).unwrap();
    let counter = Arc::new(Counter::default());
    let waker = Waker::from(counter.clone());
    let mut next = pin!(view.changed());
    let mut cx = Context::from_waker(&waker);
    assert!(next.as_mut().poll(&mut cx).is_pending());
    drop(publisher);
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    assert_eq!(next.as_mut().poll(&mut cx), Poll::Ready(None));
}
