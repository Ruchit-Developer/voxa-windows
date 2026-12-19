use std::collections::HashSet;
use voxa_platform::{
    Fallback, Shortcut, Unavailable,
    shortcuts::{
        BackendError, KeyChord, KeyCode, Modifiers, RawKeyEdge, ShortcutBackend, ShortcutError,
        ShortcutEvent, ShortcutEventKind, ShortcutId, ShortcutManager, ShortcutMode, ShortcutSpec,
    },
};

#[derive(Default)]
struct MockBackend {
    availability: Option<Unavailable>,
    system_conflicts: HashSet<KeyChord>,
    registered: HashSet<(ShortcutId, KeyChord)>,
    register_calls: usize,
    unregister_calls: usize,
}

impl ShortcutBackend for MockBackend {
    type Token = (ShortcutId, KeyChord);

    fn availability(&self) -> Result<(), Unavailable> {
        match self.availability {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn register_native(
        &mut self,
        native_id: ShortcutId,
        chord: KeyChord,
    ) -> Result<Self::Token, BackendError> {
        self.register_calls += 1;
        if let Some(err) = self.availability {
            return Err(BackendError::Unavailable(err));
        }
        if self.system_conflicts.contains(&chord)
            || self.registered.iter().any(|(_, c)| *c == chord)
        {
            return Err(BackendError::SystemConflict);
        }
        let token = (native_id, chord);
        self.registered.insert(token);
        Ok(token)
    }

    fn unregister_native(&mut self, token: Self::Token) {
        self.unregister_calls += 1;
        self.registered.remove(&token);
    }
}

#[test]
fn press_release_press_and_release_and_toggle_modes_emit_expected_events() {
    let mut mgr = ShortcutManager::new(MockBackend::default());

    let press_chord = KeyChord::new(Modifiers::CONTROL | Modifiers::ALT, KeyCode::A);
    let release_chord = KeyChord::new(Modifiers::CONTROL | Modifiers::ALT, KeyCode::B);
    let hold_chord = KeyChord::new(Modifiers::NONE, KeyCode::F19);
    let toggle_chord = KeyChord::new(Modifiers::SUPER | Modifiers::SHIFT, KeyCode::Space);

    let press_id = mgr
        .register(ShortcutSpec::new(
            Shortcut::Cancel,
            press_chord,
            ShortcutMode::Press,
        ))
        .unwrap();
    let release_id = mgr
        .register(ShortcutSpec::new(
            Shortcut::Replay,
            release_chord,
            ShortcutMode::Release,
        ))
        .unwrap();
    let hold_id = mgr
        .register(ShortcutSpec::new(
            Shortcut::HoldToTalk,
            hold_chord,
            ShortcutMode::PressAndRelease,
        ))
        .unwrap();
    let toggle_id = mgr
        .register(ShortcutSpec::new(
            Shortcut::ToggleRecording,
            toggle_chord,
            ShortcutMode::Toggle,
        ))
        .unwrap();

    let press_native = mgr.native_id(press_id).unwrap();
    let release_native = mgr.native_id(release_id).unwrap();
    let hold_native = mgr.native_id(hold_id).unwrap();
    let toggle_native = mgr.native_id(toggle_id).unwrap();

    // Press mode: emits once on down, suppresses key repeat, emits nothing on up.
    assert_eq!(
        mgr.handle_edge(press_native, RawKeyEdge::Pressed),
        Some(ShortcutEvent {
            id: press_id,
            action: Shortcut::Cancel,
            chord: press_chord,
            kind: ShortcutEventKind::Pressed,
            synthetic: false,
        })
    );
    assert_eq!(mgr.handle_edge(press_native, RawKeyEdge::Pressed), None);
    assert_eq!(mgr.handle_edge(press_native, RawKeyEdge::Released), None);

    // Release mode: emits nothing on down, emits Released on up.
    assert_eq!(mgr.handle_edge(release_native, RawKeyEdge::Pressed), None);
    assert_eq!(
        mgr.handle_edge(release_native, RawKeyEdge::Released),
        Some(ShortcutEvent {
            id: release_id,
            action: Shortcut::Replay,
            chord: release_chord,
            kind: ShortcutEventKind::Released,
            synthetic: false,
        })
    );
    // Spurious release without prior press is ignored.
    assert_eq!(mgr.handle_edge(release_native, RawKeyEdge::Released), None);

    // PressAndRelease (push-to-talk): emits Pressed then Released, suppressing repeats.
    assert_eq!(
        mgr.handle_edge(hold_native, RawKeyEdge::Pressed),
        Some(ShortcutEvent {
            id: hold_id,
            action: Shortcut::HoldToTalk,
            chord: hold_chord,
            kind: ShortcutEventKind::Pressed,
            synthetic: false,
        })
    );
    assert_eq!(mgr.handle_edge(hold_native, RawKeyEdge::Pressed), None);
    assert_eq!(
        mgr.handle_edge(hold_native, RawKeyEdge::Released),
        Some(ShortcutEvent {
            id: hold_id,
            action: Shortcut::HoldToTalk,
            chord: hold_chord,
            kind: ShortcutEventKind::Released,
            synthetic: false,
        })
    );

    // Toggle mode: alternates active state on each non-repeating key-down.
    assert_eq!(
        mgr.handle_edge(toggle_native, RawKeyEdge::Pressed),
        Some(ShortcutEvent {
            id: toggle_id,
            action: Shortcut::ToggleRecording,
            chord: toggle_chord,
            kind: ShortcutEventKind::Toggled { active: true },
            synthetic: false,
        })
    );
    assert!(mgr.is_toggle_active(toggle_id));
    assert_eq!(mgr.handle_edge(toggle_native, RawKeyEdge::Pressed), None);
    assert_eq!(mgr.handle_edge(toggle_native, RawKeyEdge::Released), None);
    assert_eq!(
        mgr.handle_edge(toggle_native, RawKeyEdge::Pressed),
        Some(ShortcutEvent {
            id: toggle_id,
            action: Shortcut::ToggleRecording,
            chord: toggle_chord,
            kind: ShortcutEventKind::Toggled { active: false },
            synthetic: false,
        })
    );
    assert!(!mgr.is_toggle_active(toggle_id));
}

#[test]
fn reports_invalid_specs_local_conflicts_and_system_conflicts() {
    let mut backend = MockBackend::default();
    let system_chord = KeyChord::new(Modifiers::SUPER, KeyCode::Space);
    backend.system_conflicts.insert(system_chord);

    let mut mgr = ShortcutManager::new(backend);

    // Plain letter without modifiers is rejected as InvalidSpec.
    let invalid = KeyChord::new(Modifiers::NONE, KeyCode::A);
    let err = mgr
        .register(ShortcutSpec::new(
            Shortcut::HoldToTalk,
            invalid,
            ShortcutMode::PressAndRelease,
        ))
        .unwrap_err();
    assert_eq!(err, ShortcutError::InvalidSpec);
    assert_eq!(err.fallback(), Fallback::SelectAnotherShortcut);

    // Register a valid chord.
    let chord = KeyChord::new(Modifiers::CONTROL | Modifiers::SHIFT, KeyCode::Space);
    let first_id = mgr
        .register(ShortcutSpec::new(
            Shortcut::HoldToTalk,
            chord,
            ShortcutMode::PressAndRelease,
        ))
        .unwrap();

    // Local conflict reports the existing registration and action without touching backend.
    let before = mgr.backend().register_calls;
    let err = mgr
        .register(ShortcutSpec::new(
            Shortcut::ToggleRecording,
            chord,
            ShortcutMode::Toggle,
        ))
        .unwrap_err();
    assert_eq!(
        err,
        ShortcutError::Conflict {
            existing_id: first_id,
            existing_action: Shortcut::HoldToTalk,
            chord,
        }
    );
    assert_eq!(err.fallback(), Fallback::SelectAnotherShortcut);
    assert_eq!(mgr.backend().register_calls, before);

    // OS-level conflict maps to SystemConflict.
    let err = mgr
        .register(ShortcutSpec::new(
            Shortcut::ToggleRecording,
            system_chord,
            ShortcutMode::Toggle,
        ))
        .unwrap_err();
    assert_eq!(
        err,
        ShortcutError::SystemConflict {
            chord: system_chord
        }
    );
    assert_eq!(err.fallback(), Fallback::SelectAnotherShortcut);
}

#[test]
fn rebind_swaps_binding_atomically_and_preserves_old_binding_on_conflict() {
    let mut backend = MockBackend::default();
    let taken_by_os = KeyChord::new(Modifiers::ALT, KeyCode::Tab);
    backend.system_conflicts.insert(taken_by_os);

    let mut mgr = ShortcutManager::new(backend);
    let chord_a = KeyChord::new(Modifiers::CONTROL | Modifiers::ALT, KeyCode::D);
    let chord_b = KeyChord::new(Modifiers::CONTROL | Modifiers::ALT, KeyCode::T);
    let chord_c = KeyChord::new(Modifiers::CONTROL | Modifiers::ALT, KeyCode::R);

    let id_a = mgr
        .register(ShortcutSpec::new(
            Shortcut::HoldToTalk,
            chord_a,
            ShortcutMode::PressAndRelease,
        ))
        .unwrap();
    let id_b = mgr
        .register(ShortcutSpec::new(
            Shortcut::ToggleRecording,
            chord_b,
            ShortcutMode::Toggle,
        ))
        .unwrap();

    let original_native_a = mgr.native_id(id_a).unwrap();

    // Rebinding A onto B's chord fails with local Conflict and leaves A intact.
    let err = mgr
        .rebind(
            id_a,
            ShortcutSpec::new(Shortcut::HoldToTalk, chord_b, ShortcutMode::PressAndRelease),
        )
        .unwrap_err();
    assert_eq!(
        err,
        ShortcutError::Conflict {
            existing_id: id_b,
            existing_action: Shortcut::ToggleRecording,
            chord: chord_b,
        }
    );
    assert_eq!(mgr.get(id_a).unwrap().chord, chord_a);
    assert_eq!(mgr.native_id(id_a), Some(original_native_a));

    // Rebinding A onto an OS-owned chord fails with SystemConflict and never unregisters A.
    let unregisters_before = mgr.backend().unregister_calls;
    let err = mgr
        .rebind(
            id_a,
            ShortcutSpec::new(
                Shortcut::HoldToTalk,
                taken_by_os,
                ShortcutMode::PressAndRelease,
            ),
        )
        .unwrap_err();
    assert_eq!(err, ShortcutError::SystemConflict { chord: taken_by_os });
    assert_eq!(mgr.backend().unregister_calls, unregisters_before);
    assert_eq!(mgr.get(id_a).unwrap().chord, chord_a);
    assert_eq!(mgr.native_id(id_a), Some(original_native_a));

    // Hold A down, then rebind A to chord C: emits synthetic release and activates chord C.
    assert!(
        mgr.handle_edge(original_native_a, RawKeyEdge::Pressed)
            .is_some()
    );
    assert!(mgr.is_pressed(id_a));

    let synthetic = mgr
        .rebind(
            id_a,
            ShortcutSpec::new(Shortcut::HoldToTalk, chord_c, ShortcutMode::PressAndRelease),
        )
        .unwrap();
    assert_eq!(
        synthetic,
        Some(ShortcutEvent {
            id: id_a,
            action: Shortcut::HoldToTalk,
            chord: chord_a,
            kind: ShortcutEventKind::Released,
            synthetic: true,
        })
    );
    assert!(!mgr.is_pressed(id_a));
    assert_eq!(mgr.get(id_a).unwrap().chord, chord_c);

    // Late edges for the superseded native ID are ignored.
    assert_eq!(
        mgr.handle_edge(original_native_a, RawKeyEdge::Pressed),
        None
    );

    // New native ID works immediately.
    let new_native_a = mgr.native_id(id_a).unwrap();
    assert_ne!(new_native_a, original_native_a);
    assert_eq!(
        mgr.handle_edge(new_native_a, RawKeyEdge::Pressed)
            .unwrap()
            .chord,
        chord_c
    );
}

#[test]
fn lost_focus_synthesizes_releases_and_clears_stuck_press_state() {
    let mut mgr = ShortcutManager::new(MockBackend::default());
    let hold_chord = KeyChord::new(Modifiers::NONE, KeyCode::F18);
    let toggle_chord = KeyChord::new(Modifiers::CONTROL, KeyCode::F18);

    let hold_id = mgr
        .register(ShortcutSpec::new(
            Shortcut::HoldToTalk,
            hold_chord,
            ShortcutMode::PressAndRelease,
        ))
        .unwrap();
    let toggle_id = mgr
        .register(ShortcutSpec::new(
            Shortcut::ToggleRecording,
            toggle_chord,
            ShortcutMode::Toggle,
        ))
        .unwrap();

    let hold_native = mgr.native_id(hold_id).unwrap();
    let toggle_native = mgr.native_id(toggle_id).unwrap();

    assert!(mgr.handle_edge(hold_native, RawKeyEdge::Pressed).is_some());
    assert!(
        mgr.handle_edge(toggle_native, RawKeyEdge::Pressed)
            .is_some()
    );
    assert!(mgr.is_pressed(hold_id));
    assert!(mgr.is_pressed(toggle_id));

    // Focus loss releases the held push-to-talk shortcut and clears pressed state on Toggle.
    let released = mgr.on_focus_lost();
    assert_eq!(
        released,
        vec![ShortcutEvent {
            id: hold_id,
            action: Shortcut::HoldToTalk,
            chord: hold_chord,
            kind: ShortcutEventKind::Released,
            synthetic: true,
        }]
    );
    assert!(!mgr.is_pressed(hold_id));
    assert!(!mgr.is_pressed(toggle_id));

    // Subsequent focus loss is a no-op, and next press on either shortcut works immediately.
    assert!(mgr.on_focus_lost().is_empty());
    assert_eq!(
        mgr.handle_edge(hold_native, RawKeyEdge::Pressed)
            .unwrap()
            .kind,
        ShortcutEventKind::Pressed
    );
    assert_eq!(
        mgr.handle_edge(toggle_native, RawKeyEdge::Pressed)
            .unwrap()
            .kind,
        ShortcutEventKind::Toggled { active: false }
    );
}

#[test]
fn unavailable_backend_reports_use_app_controls_fallback() {
    let backend = MockBackend {
        availability: Some(Unavailable::Unsupported),
        ..MockBackend::default()
    };
    let mut mgr = ShortcutManager::new(backend);
    assert_eq!(mgr.availability(), Err(Unavailable::Unsupported));
    assert_eq!(mgr.fallback(), Some(Fallback::UseAppControls));

    let err = mgr
        .register(ShortcutSpec::new(
            Shortcut::HoldToTalk,
            KeyChord::new(Modifiers::NONE, KeyCode::F19),
            ShortcutMode::PressAndRelease,
        ))
        .unwrap_err();
    assert_eq!(err, ShortcutError::Unavailable(Unavailable::Unsupported));
    assert_eq!(err.fallback(), Fallback::UseAppControls);
    assert_eq!(mgr.backend().register_calls, 0);
}
