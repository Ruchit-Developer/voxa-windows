//! Windows application lifecycle state machine and callback router.
//!
//! Separates message dispatch, activation tracking, session lock/suspend state,
//! and teardown callback invalidation from Win32 FFI. Once teardown starts or
//! `WM_DESTROY` arrives, registered handlers are dropped immediately so late
//! messages can never invoke a torn-down callback or revive the lifecycle.

use crate::messages::{MessageDisposition, RawMessage, WindowMessage, decode_message};

/// High-level phase of the Windows platform message loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecyclePhase {
    Idle,
    Running,
    Stopping,
    Stopped,
}

/// Why the Windows platform lifecycle entered shutdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownReason {
    CloseMessage,
    ExplicitShutdown,
    EndSession,
    SessionLogoff,
    WindowDestroyed,
}

/// Normalized lifecycle events emitted to the application core or UI shell.
/// Contains no window titles, text, device names, or clipboard contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleEvent {
    Started,
    Activated,
    Deactivated,
    SessionLocked,
    SessionUnlocked,
    SessionConnected { remote: bool },
    SessionDisconnected { remote: bool },
    SystemSuspending,
    SystemResumed { automatic: bool },
    Wakeup,
    ShutdownRequested { reason: ShutdownReason },
    Stopped,
}

type EventHandler = Box<dyn FnMut(LifecycleEvent)>;

/// Owns Windows lifecycle state and dispatches decoded Win32 messages into a
/// single registered callback.
pub struct LifecycleRouter {
    phase: LifecyclePhase,
    active: bool,
    session_locked: bool,
    suspended: bool,
    dispatched_events: usize,
    suppressed_after_teardown: usize,
    handler: Option<EventHandler>,
}

impl LifecycleRouter {
    pub fn new(handler: impl FnMut(LifecycleEvent) + 'static) -> Self {
        Self {
            phase: LifecyclePhase::Idle,
            active: false,
            session_locked: false,
            suspended: false,
            dispatched_events: 0,
            suppressed_after_teardown: 0,
            handler: Some(Box::new(handler)),
        }
    }

    pub fn phase(&self) -> LifecyclePhase {
        self.phase
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn is_session_locked(&self) -> bool {
        self.session_locked
    }

    pub fn is_suspended(&self) -> bool {
        self.suspended
    }

    pub fn dispatched_events(&self) -> usize {
        self.dispatched_events
    }

    pub fn suppressed_after_teardown(&self) -> usize {
        self.suppressed_after_teardown
    }

    pub fn has_handler(&self) -> bool {
        self.handler.is_some()
    }

    /// Transition from `Idle` to `Running` and notify the handler once.
    /// Calling `start` after teardown is a no-op so a stopped lifecycle can
    /// never be revived.
    pub fn start(&mut self) -> bool {
        if self.phase != LifecyclePhase::Idle {
            return false;
        }
        self.phase = LifecyclePhase::Running;
        self.emit(LifecycleEvent::Started);
        true
    }

    /// Dispatch a raw Win32 message through the lifecycle state machine.
    pub fn dispatch(&mut self, raw: RawMessage) -> MessageDisposition {
        let message = decode_message(raw);
        if self.phase == LifecyclePhase::Stopped {
            self.suppressed_after_teardown += 1;
            return match message {
                WindowMessage::Destroy | WindowMessage::NcDestroy => MessageDisposition::handled(0),
                _ => MessageDisposition::DefaultWindowProc,
            };
        }

        match message {
            WindowMessage::ActivateApp { active, .. } => {
                if self.active != active {
                    self.active = active;
                    self.emit(if active {
                        LifecycleEvent::Activated
                    } else {
                        LifecycleEvent::Deactivated
                    });
                }
                MessageDisposition::handled(0)
            }
            WindowMessage::PowerSuspend => {
                self.suspended = true;
                self.emit(LifecycleEvent::SystemSuspending);
                // Win32 WM_POWERBROADCAST requires TRUE (1) when handled.
                MessageDisposition::handled(1)
            }
            WindowMessage::PowerResume { automatic } => {
                self.suspended = false;
                self.emit(LifecycleEvent::SystemResumed { automatic });
                MessageDisposition::handled(1)
            }
            WindowMessage::SessionLock => {
                self.session_locked = true;
                self.active = false;
                self.emit(LifecycleEvent::SessionLocked);
                MessageDisposition::handled(0)
            }
            WindowMessage::SessionUnlock => {
                self.session_locked = false;
                self.emit(LifecycleEvent::SessionUnlocked);
                MessageDisposition::handled(0)
            }
            WindowMessage::SessionConnect { remote } => {
                self.emit(LifecycleEvent::SessionConnected { remote });
                MessageDisposition::handled(0)
            }
            WindowMessage::SessionDisconnect { remote } => {
                self.active = false;
                self.emit(LifecycleEvent::SessionDisconnected { remote });
                MessageDisposition::handled(0)
            }
            WindowMessage::SessionLogon => MessageDisposition::handled(0),
            WindowMessage::SessionLogoff => {
                self.begin_shutdown(ShutdownReason::SessionLogoff);
                MessageDisposition::Handled {
                    lresult: 0,
                    destroy_window: true,
                    post_quit: false,
                }
            }
            WindowMessage::QueryEndSession => {
                // Allow Windows to proceed with shutdown/logoff cleanly.
                MessageDisposition::handled(1)
            }
            WindowMessage::EndSession { ending } => {
                if ending {
                    self.begin_shutdown(ShutdownReason::EndSession);
                    MessageDisposition::Handled {
                        lresult: 0,
                        destroy_window: true,
                        post_quit: false,
                    }
                } else {
                    MessageDisposition::handled(0)
                }
            }
            WindowMessage::Close => {
                self.begin_shutdown(ShutdownReason::CloseMessage);
                MessageDisposition::Handled {
                    lresult: 0,
                    destroy_window: true,
                    post_quit: false,
                }
            }
            WindowMessage::Shutdown => {
                self.begin_shutdown(ShutdownReason::ExplicitShutdown);
                MessageDisposition::Handled {
                    lresult: 0,
                    destroy_window: true,
                    post_quit: false,
                }
            }
            WindowMessage::Wakeup => {
                self.emit(LifecycleEvent::Wakeup);
                MessageDisposition::handled(0)
            }
            WindowMessage::Destroy => {
                if self.phase == LifecyclePhase::Running {
                    self.begin_shutdown(ShutdownReason::WindowDestroyed);
                }
                self.finish_teardown();
                MessageDisposition::Handled {
                    lresult: 0,
                    destroy_window: false,
                    post_quit: true,
                }
            }
            WindowMessage::NcDestroy => {
                self.finish_teardown();
                MessageDisposition::handled(0)
            }
            WindowMessage::HotKey { .. } | WindowMessage::Unhandled { .. } => {
                MessageDisposition::DefaultWindowProc
            }
        }
    }

    /// Idempotently tear down the lifecycle, emit `Stopped` at most once, and
    /// drop the callback so no late message can ever invoke it.
    pub fn teardown(&mut self) {
        self.finish_teardown();
    }

    fn begin_shutdown(&mut self, reason: ShutdownReason) {
        if self.phase == LifecyclePhase::Running || self.phase == LifecyclePhase::Idle {
            self.phase = LifecyclePhase::Stopping;
            self.active = false;
            self.emit(LifecycleEvent::ShutdownRequested { reason });
        }
    }

    fn finish_teardown(&mut self) {
        if self.phase != LifecyclePhase::Stopped {
            self.phase = LifecyclePhase::Stopped;
            self.active = false;
            self.emit(LifecycleEvent::Stopped);
        }
        // Always drop the callback on teardown so late messages cannot fire
        // into a dropped or torn-down receiver.
        self.handler = None;
    }

    fn emit(&mut self, event: LifecycleEvent) {
        if let Some(handler) = self.handler.as_mut() {
            self.dispatched_events += 1;
            handler(event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn activation_and_deactivation_deduplicate_and_track_state() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&events);
        let mut router = LifecycleRouter::new(move |event| sink.borrow_mut().push(event));

        assert!(router.start());
        assert_eq!(router.phase(), LifecyclePhase::Running);
        assert!(!router.is_active());

        assert_eq!(
            router.dispatch(RawMessage::new(WM_ACTIVATEAPP, 1, 100)),
            MessageDisposition::handled(0)
        );
        assert!(router.is_active());

        // Duplicate activation does not spam duplicate events.
        assert_eq!(
            router.dispatch(RawMessage::new(WM_ACTIVATEAPP, 1, 101)),
            MessageDisposition::handled(0)
        );

        assert_eq!(
            router.dispatch(RawMessage::new(WM_ACTIVATEAPP, 0, 102)),
            MessageDisposition::handled(0)
        );
        assert!(!router.is_active());

        assert_eq!(
            *events.borrow(),
            vec![
                LifecycleEvent::Started,
                LifecycleEvent::Activated,
                LifecycleEvent::Deactivated,
            ]
        );
    }

    #[test]
    fn teardown_drops_callback_and_suppresses_late_messages() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&events);
        let mut router = LifecycleRouter::new(move |event| sink.borrow_mut().push(event));

        router.start();
        let close = router.dispatch(RawMessage::new(WM_CLOSE, 0, 0));
        assert_eq!(
            close,
            MessageDisposition::Handled {
                lresult: 0,
                destroy_window: true,
                post_quit: false,
            }
        );
        assert_eq!(router.phase(), LifecyclePhase::Stopping);

        let destroy = router.dispatch(RawMessage::new(WM_DESTROY, 0, 0));
        assert_eq!(
            destroy,
            MessageDisposition::Handled {
                lresult: 0,
                destroy_window: false,
                post_quit: true,
            }
        );
        assert_eq!(router.phase(), LifecyclePhase::Stopped);
        assert!(!router.has_handler());

        // Late messages after teardown must never invoke the callback or revive state.
        assert!(!router.start());
        assert_eq!(
            router.dispatch(RawMessage::new(WM_ACTIVATEAPP, 1, 7)),
            MessageDisposition::DefaultWindowProc
        );
        assert_eq!(
            router.dispatch(RawMessage::new(WM_VOXA_WAKEUP, 0, 0)),
            MessageDisposition::DefaultWindowProc
        );
        assert!(!router.is_active());
        assert_eq!(router.suppressed_after_teardown(), 2);

        // Idempotent teardown does not emit Stopped twice.
        router.teardown();
        assert_eq!(
            *events.borrow(),
            vec![
                LifecycleEvent::Started,
                LifecycleEvent::ShutdownRequested {
                    reason: ShutdownReason::CloseMessage,
                },
                LifecycleEvent::Stopped,
            ]
        );
    }

    #[test]
    fn power_and_wts_session_events_update_state_and_return_expected_lresults() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&events);
        let mut router = LifecycleRouter::new(move |event| sink.borrow_mut().push(event));
        router.start();

        assert_eq!(
            router.dispatch(RawMessage::new(WM_POWERBROADCAST, PBT_APMSUSPEND, 0)),
            MessageDisposition::handled(1)
        );
        assert!(router.is_suspended());

        assert_eq!(
            router.dispatch(RawMessage::new(
                WM_POWERBROADCAST,
                PBT_APMRESUMEAUTOMATIC,
                0
            )),
            MessageDisposition::handled(1)
        );
        assert!(!router.is_suspended());

        router.dispatch(RawMessage::new(WM_ACTIVATEAPP, 1, 0));
        assert!(router.is_active());

        assert_eq!(
            router.dispatch(RawMessage::new(WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, 1)),
            MessageDisposition::handled(0)
        );
        assert!(router.is_session_locked());
        assert!(!router.is_active());

        assert_eq!(
            router.dispatch(RawMessage::new(WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK, 1)),
            MessageDisposition::handled(0)
        );
        assert!(!router.is_session_locked());

        assert_eq!(
            router.dispatch(RawMessage::new(WM_QUERYENDSESSION, 0, 0)),
            MessageDisposition::handled(1)
        );
        assert_eq!(
            router.dispatch(RawMessage::new(WM_ENDSESSION, 1, 0)),
            MessageDisposition::Handled {
                lresult: 0,
                destroy_window: true,
                post_quit: false,
            }
        );

        assert_eq!(
            *events.borrow(),
            vec![
                LifecycleEvent::Started,
                LifecycleEvent::SystemSuspending,
                LifecycleEvent::SystemResumed { automatic: true },
                LifecycleEvent::Activated,
                LifecycleEvent::SessionLocked,
                LifecycleEvent::SessionUnlocked,
                LifecycleEvent::ShutdownRequested {
                    reason: ShutdownReason::EndSession,
                },
            ]
        );
    }
}
