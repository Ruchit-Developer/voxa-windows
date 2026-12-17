use std::{
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};
use voxa_core::task::{TaskStatus::*, background_task};

const TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn cancellation_before_start_skips_work() {
    let (mut task, run) = background_task(|_| panic!("cancelled job ran"));
    task.cancel();
    task.cancel();
    run();
    assert_eq!(task.try_apply(|_| panic!("late update")), Cancelled);
}

#[test]
fn cancellation_during_work_discards_even_an_uncooperative_result() {
    let (started, ready) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let (mut task, run) = background_task(move |token| {
        started.send(()).unwrap();
        gate.recv_timeout(TIMEOUT).unwrap();
        assert!(token.is_cancelled());
        7
    });
    let worker = thread::spawn(run);
    ready.recv_timeout(TIMEOUT).unwrap();
    let mut view = 0;
    assert_eq!(task.try_apply(|v| view = v), Pending);
    task.cancel();
    release.send(()).unwrap();
    worker.join().unwrap();
    assert_eq!(task.try_apply(|v| view = v), Cancelled);
    assert_eq!(view, 0);
}

#[test]
fn cancellation_releases_a_queued_result_before_application() {
    let value = Arc::new(());
    let weak = Arc::downgrade(&value);
    let (mut task, run) = background_task(move |_| value);
    run();
    assert!(weak.upgrade().is_some());
    task.cancel();
    assert!(weak.upgrade().is_none());
    assert_eq!(task.try_apply(|_| panic!("late update")), Cancelled);
}

#[test]
fn dropping_owner_signals_running_work_without_joining() {
    let (started, ready) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let (task, run) = background_task(move |token| {
        started.send(()).unwrap();
        gate.recv_timeout(TIMEOUT).unwrap();
        assert!(token.is_cancelled());
    });
    let worker = thread::spawn(run);
    ready.recv_timeout(TIMEOUT).unwrap();
    drop(task);
    release.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn successful_result_is_applied_once_on_owner_thread() {
    let (mut task, run) = background_task(|_| thread::current().id());
    thread::spawn(run).join().unwrap();
    let mut updates = 0;
    for _ in 0..2 {
        assert_eq!(
            task.try_apply(|worker| {
                assert_ne!(thread::current().id(), worker);
                updates += 1;
            }),
            Applied
        );
    }
    assert_eq!(updates, 1);
}

#[test]
fn abandoned_and_panicking_jobs_end_without_updates() {
    let (mut task, run) = background_task(|_| ());
    drop(run);
    assert_eq!(
        task.try_apply(|_| panic!("unexpected update")),
        WorkerStopped
    );
    let (mut task, run) = background_task(|_| panic!("synthetic worker failure"));
    assert!(thread::spawn(run).join().is_err());
    assert_eq!(
        task.try_apply(|_| panic!("unexpected update")),
        WorkerStopped
    );
}

#[test]
fn cancelled_load_cannot_publish_readiness_for_a_replacement_model() {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };
    use voxa_core::{AppState, ModelSelection, WorkerReadiness, snapshot::SnapshotPublisher};

    let mut state = AppState::default();
    state.worker_starting().unwrap();
    let (mut old, finish_old) = background_task(|_| ());
    finish_old();
    old.cancel();

    state.select_model(ModelSelection::WhisperBase).unwrap();
    state.worker_starting().unwrap();
    let (mut current, finish_current) = background_task(|_| ());
    let publisher = SnapshotPublisher::new(&state);
    let mut view = publisher.subscribe();
    let mut cx = Context::from_waker(Waker::noop());
    assert!(pin!(view.changed()).poll(&mut cx).is_ready());
    let mut next = pin!(view.changed());
    assert!(next.as_mut().poll(&mut cx).is_pending());

    // Both loads have the same readiness transition. The old task must
    // suppress its callback even though the new state would accept it.
    let mut publish_ready = |()| {
        state.worker_ready().unwrap();
        publisher.publish(&state);
    };
    assert_eq!(old.try_apply(&mut publish_ready), Cancelled);
    assert!(next.as_mut().poll(&mut cx).is_pending());
    finish_current();
    assert_eq!(current.try_apply(publish_ready), Applied);
    let Poll::Ready(Some(snapshot)) = next.as_mut().poll(&mut cx) else {
        panic!("missing ready snapshot")
    };
    assert_eq!(snapshot.worker, WorkerReadiness::Ready);
    assert_eq!(snapshot.model, ModelSelection::WhisperBase);
}
