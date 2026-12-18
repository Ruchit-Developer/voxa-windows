use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::Duration,
};
use voxa_core::{
    AppError,
    lifecycle::{Service, Services, ShutdownFailure},
    task::{Task, background_task},
};

const LIMIT: Duration = Duration::from_secs(5);
type Log = Arc<Mutex<Vec<i32>>>;

struct Probe {
    id: i32,
    log: Log,
    fail: bool,
    done: Option<Receiver<()>>,
}

impl Probe {
    fn new(id: i32, log: &Log) -> Self {
        Self {
            id,
            log: log.clone(),
            fail: false,
            done: None,
        }
    }
}

impl Service for Probe {
    fn start(&mut self) -> Result<(), AppError> {
        self.log.lock().unwrap().push(self.id);
        if self.fail {
            Err(AppError::CaptureFailed)
        } else {
            Ok(())
        }
    }

    fn request_stop(&mut self) -> Option<Receiver<()>> {
        self.log.lock().unwrap().push(-self.id);
        self.done.take()
    }
}

#[test]
fn explicit_shutdown_and_early_drop_release_in_reverse_once() {
    for graceful in [true, false] {
        let log = Log::default();
        let (ack, done) = mpsc::channel();
        ack.send(()).unwrap();
        let mut last = Probe::new(3, &log);
        last.done = Some(done);
        let services = Services::start(
            vec![
                Box::new(Probe::new(1, &log)),
                Box::new(Probe::new(2, &log)),
                Box::new(last),
            ],
            LIMIT,
        )
        .unwrap();
        if graceful {
            assert!(services.shutdown(Duration::ZERO).is_empty());
        } else {
            drop(services);
        }
        assert_eq!(*log.lock().unwrap(), [1, 2, 3, -3, -2, -1]);
    }
}

#[test]
fn failed_start_unwinds_partial_resources_and_preserves_both_errors() {
    let log = Log::default();
    let (ack, done) = mpsc::channel();
    drop(ack);
    let mut partial = Probe::new(2, &log);
    partial.fail = true;
    partial.done = Some(done);
    let Err(failure) = Services::start(
        vec![
            Box::new(Probe::new(1, &log)),
            Box::new(partial),
            Box::new(Probe::new(3, &log)),
        ],
        LIMIT,
    ) else {
        panic!("startup should fail")
    };
    assert_eq!(failure.index, 1);
    assert_eq!(failure.cause, AppError::CaptureFailed);
    assert_eq!(
        failure.rollback_failures,
        [ShutdownFailure {
            index: 1,
            reason: RecvTimeoutError::Disconnected
        }]
    );
    assert_eq!(*log.lock().unwrap(), [1, 2, -2, -1]);
}

#[test]
fn timeouts_do_not_skip_remaining_services() {
    let log = Log::default();
    let (_a, first) = mpsc::channel();
    let (_b, second) = mpsc::channel();
    let mut one = Probe::new(1, &log);
    one.done = Some(first);
    let mut two = Probe::new(2, &log);
    two.done = Some(second);
    let owner = Services::start(vec![Box::new(one), Box::new(two)], LIMIT).unwrap();
    assert_eq!(
        owner.shutdown(Duration::ZERO),
        [1, 0].map(|index| ShutdownFailure {
            index,
            reason: RecvTimeoutError::Timeout
        })
    );
    assert_eq!(*log.lock().unwrap(), [1, 2, -2, -1]);
}

struct Worker {
    task: Task<()>,
    run: Option<Box<dyn FnOnce() + Send>>,
    done: Option<Receiver<()>>,
}

impl Service for Worker {
    fn start(&mut self) -> Result<(), AppError> {
        thread::spawn(self.run.take().unwrap());
        Ok(())
    }

    fn request_stop(&mut self) -> Option<Receiver<()>> {
        self.task.cancel();
        self.done.take()
    }
}

#[test]
fn quitting_cancels_running_work_and_returns_before_a_stalled_worker() {
    let (started, ready) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let (observed, cancelled) = mpsc::channel();
    let (ack, done) = mpsc::channel();
    let (task, run) = background_task(move |token| {
        started.send(()).unwrap();
        gate.recv_timeout(LIMIT).unwrap();
        observed.send(token.is_cancelled()).unwrap();
    });
    let worker = Worker {
        task,
        done: Some(done),
        run: Some(Box::new(move || {
            run();
            let _ = ack.send(());
        })),
    };
    let services = Services::start(vec![Box::new(worker)], LIMIT).unwrap();
    ready.recv_timeout(LIMIT).unwrap();
    let (report, result) = mpsc::channel();
    let shutdown = thread::spawn(move || {
        report
            .send(services.shutdown(Duration::from_millis(10)))
            .unwrap();
    });
    let failures = result.recv_timeout(LIMIT).unwrap();
    assert_eq!(
        failures,
        [ShutdownFailure {
            index: 0,
            reason: RecvTimeoutError::Timeout
        }]
    );
    release.send(()).unwrap();
    assert!(cancelled.recv_timeout(LIMIT).unwrap());
    shutdown.join().unwrap();
}

#[test]
fn repeated_window_cycles_start_and_stop_each_service_once() {
    use voxa_core::{ApplicationLifecycle, ReopenAction};
    let log = Log::default();
    let stack = Services::start(
        vec![Box::new(Probe::new(1, &log)), Box::new(Probe::new(2, &log))],
        LIMIT,
    )
    .unwrap();
    let mut app = ApplicationLifecycle::new(stack);
    for _ in 0..3 {
        app.close_window();
        assert!(!app.is_window_open());
        assert_eq!(app.reopen_window(), ReopenAction::CreateWindow);
        assert_eq!(app.reopen_window(), ReopenAction::FocusExisting);
        assert_eq!(*log.lock().unwrap(), [1, 2]);
    }
    let pending = app.begin_quit().unwrap();
    assert_eq!(*log.lock().unwrap(), [1, 2, -2, -1]);
    app.close_window();
    assert_eq!(app.reopen_window(), ReopenAction::Ignore);
    assert!(app.begin_quit().is_none());
    assert!(pending.wait(LIMIT).is_empty());
}
