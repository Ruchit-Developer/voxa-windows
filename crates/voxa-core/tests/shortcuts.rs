//! Portable shortcut configuration validation and atomic rebinding coverage.
//!
//! All OS interactions use an in-memory [`ShortcutBackend`]; no native hot
//! key is registered and no keyboard, window or microphone is touched.

use std::collections::HashSet;
use voxa_core::{
    shortcuts::{
        BackendError, KeyChord, KeyCode, Modifiers, Shortcut, ShortcutAction, ShortcutBinding,
        ShortcutConfig, ShortcutConfigController, ShortcutConfigError, ShortcutId, ShortcutManager,
        ShortcutMode, ShortcutSpec, key_label, modifiers_label,
    },
    trigger::TriggerMode as CoreTriggerMode,
    trigger::TriggerMode,
};
use voxa_platform::Unavailable;

#[derive(Default)]
struct MockBackend {
    availability: Option<Unavailable>,
    system_conflicts: HashSet<KeyChord>,
    registered: HashSet<(ShortcutId, KeyChord)>,
    register_calls: usize,
    unregister_calls: usize,
}

impl MockBackend {
    fn with_conflict(chord: KeyChord) -> Self {
        let mut backend = Self::default();
        backend.system_conflicts.insert(chord);
        backend
    }

    fn active_count(&self) -> usize {
        self.registered.len()
    }
}

impl voxa_platform::shortcuts::ShortcutBackend for MockBackend {
    type Token = (ShortcutId, KeyChord);

    fn availability(&self) -> Result<(), Unavailable> {
        match self.availability {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }

    fn register_native(
        &mut self,
        native_id: ShortcutId,
        chord: KeyChord,
    ) -> Result<Self::Token, BackendError> {
        self.register_calls += 1;
        if let Some(reason) = self.availability {
            return Err(BackendError::Unavailable(reason));
        }
        if self.system_conflicts.contains(&chord)
            || self
                .registered
                .iter()
                .any(|(_, existing)| *existing == chord)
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

fn chord(modifiers: Modifiers, key: KeyCode) -> ShortcutBinding {
    ShortcutBinding::Chord(KeyChord::new(modifiers, key))
}

#[test]
fn defaults_validate_and_match_legacy_labels() {
    let config = ShortcutConfig::default();
    assert_eq!(config.gesture, CoreTriggerMode::Hold);
    assert_eq!(config.primary, ShortcutBinding::Function);
    assert_eq!(config.primary.label(), "Fn");
    assert_eq!(config.toggle.label(), "⌃ ⇧ Return");
    assert_eq!(config.replay.label(), "⌃ ⇧ V");
    assert_eq!(config.validate(), Ok(()));

    // Legacy symbolic labels for every modifier preset and representative key.
    assert_eq!(
        modifiers_label(Modifiers::CONTROL.union(Modifiers::SHIFT)),
        "⌃ ⇧"
    );
    assert_eq!(
        modifiers_label(Modifiers::CONTROL.union(Modifiers::ALT)),
        "⌃ ⌥"
    );
    assert_eq!(
        modifiers_label(Modifiers::SHIFT.union(Modifiers::SUPER)),
        "⇧ ⌘"
    );
    assert_eq!(
        modifiers_label(Modifiers::ALT.union(Modifiers::SUPER)),
        "⌥ ⌘"
    );
    assert_eq!(key_label(KeyCode::Enter), "Return");
    assert_eq!(key_label(KeyCode::Space), "Space");
    assert_eq!(key_label(KeyCode::V), "V");
    assert_eq!(key_label(KeyCode::F19), "F19");
}

#[test]
fn bindings_round_trip_through_storage_keys() {
    for binding in [
        ShortcutBinding::Function,
        chord(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::Enter),
        chord(Modifiers::ALT.union(Modifiers::SUPER), KeyCode::Space),
        chord(Modifiers::SUPER, KeyCode::F19),
    ] {
        let storage = binding.storage_key();
        assert_eq!(
            ShortcutBinding::parse_storage(&storage),
            Some(binding),
            "round trip {storage}"
        );
    }
    assert_eq!(
        ShortcutBinding::parse_storage("fn"),
        Some(ShortcutBinding::Function)
    );
    assert_eq!(ShortcutBinding::parse_storage("a"), None);
    assert_eq!(ShortcutBinding::parse_storage("control+a+super"), None);
    assert_eq!(ShortcutBinding::parse_storage("unknown+a"), None);
}

#[test]
fn invalid_and_duplicate_bindings_are_rejected_before_registration() {
    let defaults = ShortcutConfig::default();
    let (mut controller, result) = ShortcutConfigController::new(MockBackend::default(), defaults);
    assert_eq!(result, Ok(()));
    assert_eq!(controller.manager().len(), 2);

    // Unmodified letter is invalid for any global shortcut.
    let mut invalid = defaults;
    invalid.toggle = chord(Modifiers::NONE, KeyCode::K);
    assert_eq!(
        controller.apply(invalid),
        Err(ShortcutConfigError::InvalidBinding(ShortcutAction::Toggle))
    );
    // Fn / Globe is only valid for the primary action.
    let mut function_toggle = defaults;
    function_toggle.toggle = ShortcutBinding::Function;
    assert_eq!(
        controller.apply(function_toggle),
        Err(ShortcutConfigError::InvalidBinding(ShortcutAction::Toggle))
    );
    let mut function_replay = defaults;
    function_replay.replay = ShortcutBinding::Function;
    assert_eq!(
        controller.apply(function_replay),
        Err(ShortcutConfigError::InvalidBinding(ShortcutAction::Replay))
    );

    // Duplicate chords are rejected locally without contacting the OS backend.
    let mut duplicate = defaults;
    duplicate.replay = duplicate.toggle;
    assert_eq!(
        controller.apply(duplicate),
        Err(ShortcutConfigError::Duplicate {
            first: ShortcutAction::Toggle,
            second: ShortcutAction::Replay,
        })
    );

    // Previous bindings are still active and unchanged.
    assert_eq!(controller.config(), &defaults);
    assert_eq!(controller.manager().backend().active_count(), 2);
    assert_eq!(
        controller
            .active_spec(ShortcutAction::Toggle)
            .unwrap()
            .chord,
        chord(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::Enter)
            .chord()
            .unwrap()
    );
    assert_eq!(
        controller
            .active_spec(ShortcutAction::Replay)
            .unwrap()
            .chord,
        chord(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::V)
            .chord()
            .unwrap()
    );
    assert!(controller.active_spec(ShortcutAction::Primary).is_none());
}

#[test]
fn system_conflict_keeps_previous_shortcut_active_and_rolls_back_new_native_ids() {
    let defaults = ShortcutConfig::default();
    let taken = KeyChord::new(Modifiers::ALT, KeyCode::R);
    let (mut controller, result) =
        ShortcutConfigController::new(MockBackend::with_conflict(taken), defaults);
    assert_eq!(result, Ok(()));
    let before_registers = controller.manager().backend().register_calls;
    let before_unregisters = controller.manager().backend().unregister_calls;

    // Primary switches from Fn to a chord (new registration) while Replay
    // moves onto an OS-owned chord. The new primary registration must be
    // rolled back and the previous config retained.
    let mut candidate = defaults;
    candidate.primary = chord(Modifiers::CONTROL.union(Modifiers::ALT), KeyCode::D);
    candidate.replay = chord(Modifiers::ALT, KeyCode::R);
    assert_eq!(
        controller.apply(candidate),
        Err(ShortcutConfigError::SystemConflict {
            action: ShortcutAction::Replay,
            chord: taken,
        })
    );

    assert_eq!(controller.config(), &defaults);
    assert!(controller.active_spec(ShortcutAction::Primary).is_none());
    let replay = controller.active_spec(ShortcutAction::Replay).unwrap();
    assert_eq!(
        replay.chord,
        KeyChord::new(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::V)
    );
    let toggle = controller.active_spec(ShortcutAction::Toggle).unwrap();
    assert_eq!(
        toggle.chord,
        KeyChord::new(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::Enter)
    );
    assert!(controller.manager().backend().register_calls > before_registers);
    // The staged primary registration was removed; replay was never touched.
    assert_eq!(controller.manager().backend().active_count(), 2);
    assert_eq!(
        controller.manager().backend().unregister_calls,
        before_unregisters + 1
    );
}

#[test]
fn rebinding_primary_to_chord_and_back_to_fn_keeps_other_bindings() {
    let defaults = ShortcutConfig::default();
    let (mut controller, result) = ShortcutConfigController::new(MockBackend::default(), defaults);
    assert_eq!(result, Ok(()));
    assert_eq!(controller.manager().len(), 2);

    let mut custom = defaults;
    custom.gesture = TriggerMode::DoubleTap;
    custom.primary = chord(Modifiers::CONTROL.union(Modifiers::ALT), KeyCode::D);
    custom.toggle = chord(Modifiers::SHIFT.union(Modifiers::SUPER), KeyCode::Space);
    assert_eq!(controller.apply(custom), Ok(()));
    assert_eq!(controller.config(), &custom);
    assert_eq!(controller.manager().len(), 3);
    assert_eq!(
        controller.active_spec(ShortcutAction::Primary).unwrap(),
        ShortcutSpec::new(
            Shortcut::HoldToTalk,
            KeyChord::new(Modifiers::CONTROL.union(Modifiers::ALT), KeyCode::D),
            ShortcutMode::PressAndRelease,
        )
    );
    assert_eq!(
        controller.active_spec(ShortcutAction::Toggle).unwrap().mode,
        ShortcutMode::Toggle
    );
    assert_eq!(
        controller.active_spec(ShortcutAction::Replay).unwrap().mode,
        ShortcutMode::Press
    );

    // Reset to defaults unregisters the chord primary and restores the legacy
    // toggle/replay chords.
    assert_eq!(controller.apply(defaults), Ok(()));
    assert_eq!(controller.config(), &defaults);
    assert_eq!(controller.manager().len(), 2);
    assert!(controller.active_spec(ShortcutAction::Primary).is_none());
    assert_eq!(
        controller
            .active_spec(ShortcutAction::Toggle)
            .unwrap()
            .chord,
        KeyChord::new(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::Enter)
    );
    assert_eq!(
        controller
            .active_spec(ShortcutAction::Replay)
            .unwrap()
            .chord,
        KeyChord::new(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::V)
    );
}

#[test]
fn initial_registration_failure_rolls_back_partial_shortcuts() {
    let config = ShortcutConfig {
        replay: chord(Modifiers::ALT, KeyCode::Tab),
        ..ShortcutConfig::default()
    };
    let taken = KeyChord::new(Modifiers::ALT, KeyCode::Tab);
    let (controller, result) =
        ShortcutConfigController::new(MockBackend::with_conflict(taken), config);
    assert_eq!(
        result,
        Err(ShortcutConfigError::SystemConflict {
            action: ShortcutAction::Replay,
            chord: taken,
        })
    );
    // Toggle had registered before Replay failed; it must be rolled back.
    assert_eq!(controller.manager().len(), 0);
    assert_eq!(controller.manager().backend().active_count(), 0);
    assert!(!controller.is_ready());
    let _ = controller.config();
}

#[test]
fn unavailable_backend_reports_an_actionable_error() {
    let backend = MockBackend {
        availability: Some(Unavailable::Unsupported),
        ..MockBackend::default()
    };
    let (controller, result) = ShortcutConfigController::new(backend, ShortcutConfig::default());
    assert_eq!(
        result,
        Err(ShortcutConfigError::Unavailable(Unavailable::Unsupported))
    );
    assert_eq!(controller.manager().len(), 0);
    assert_eq!(
        ShortcutConfigError::Unavailable(Unavailable::Unsupported).code(),
        "shortcuts_unavailable"
    );
    assert_eq!(
        ShortcutConfigError::Duplicate {
            first: ShortcutAction::Primary,
            second: ShortcutAction::Toggle,
        }
        .message(),
        "Choose three different shortcuts."
    );
}

#[test]
fn platform_manager_batch_rebind_is_atomic_on_conflict() {
    let take = KeyChord::new(Modifiers::ALT, KeyCode::Tab);
    let mut manager = ShortcutManager::new(MockBackend::with_conflict(take));
    let a = KeyChord::new(Modifiers::CONTROL.union(Modifiers::ALT), KeyCode::D);
    let b = KeyChord::new(Modifiers::CONTROL.union(Modifiers::ALT), KeyCode::T);
    let id_a = manager
        .register(ShortcutSpec::new(
            Shortcut::HoldToTalk,
            a,
            ShortcutMode::PressAndRelease,
        ))
        .unwrap();
    let id_b = manager
        .register(ShortcutSpec::new(
            Shortcut::ToggleRecording,
            b,
            ShortcutMode::Toggle,
        ))
        .unwrap();
    let conflict = manager
        .rebind_batch(&[(
            id_a,
            ShortcutSpec::new(Shortcut::HoldToTalk, take, ShortcutMode::PressAndRelease),
        )])
        .unwrap_err();
    assert_eq!(
        conflict,
        voxa_platform::shortcuts::ShortcutError::SystemConflict { chord: take }
    );
    assert_eq!(manager.get(id_a).unwrap().chord, a);
    assert_eq!(manager.get(id_b).unwrap().chord, b);

    let released = manager
        .rebind_batch(&[
            (
                id_a,
                ShortcutSpec::new(
                    Shortcut::HoldToTalk,
                    KeyChord::new(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::D),
                    ShortcutMode::PressAndRelease,
                ),
            ),
            (
                id_b,
                ShortcutSpec::new(
                    Shortcut::ToggleRecording,
                    KeyChord::new(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::T),
                    ShortcutMode::Toggle,
                ),
            ),
        ])
        .unwrap();
    assert!(released.is_empty());
    assert_eq!(
        manager.get(id_a).unwrap().chord,
        KeyChord::new(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::D)
    );
    assert_eq!(
        manager.get(id_b).unwrap().chord,
        KeyChord::new(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::T)
    );
}
