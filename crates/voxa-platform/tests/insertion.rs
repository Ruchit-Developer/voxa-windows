use voxa_platform::{
    Authorization, Capability, Clipboard, Fallback, Permission, Platform, Restoration, Shortcuts,
    SystemIntegration, Unavailable,
    insertion::{
        Blocked, Destination, DestinationState, InsertionFacility, InsertionOutcome,
        NativeInsertion, PasteGesture, TextInsertion, copy_manually, finish_insertion, insert_text,
    },
    permissions::Desktop,
};

#[derive(Default)]
struct Mock {
    insertion_access: Option<Authorization>,
    clipboard: String,
    generation: u64,
    leased: Option<u64>,
    stage_calls: usize,
    copy_calls: usize,
    restore_count: usize,
    ownership_checks: usize,
    replace_at: Option<usize>,
    unreadable: bool,
    probe_error: Option<Unavailable>,
}

impl Platform for Mock {
    fn probe(&self, _: Capability) -> Result<(), Unavailable> {
        self.probe_error.map_or(Ok(()), Err)
    }
}
impl voxa_platform::Permissions for Mock {
    fn authorization(&self, _: Permission) -> Result<Authorization, Unavailable> {
        Ok(self.insertion_access.unwrap_or(Authorization::Granted))
    }
    fn request_permission(&mut self, _: Permission) -> Result<(), Unavailable> {
        Ok(())
    }
}
impl Shortcuts for Mock {
    type Registration = ();
    fn register(&mut self, _: voxa_platform::Shortcut) -> Result<(), Unavailable> {
        Ok(())
    }
}
struct Lease(u64);
impl Clipboard for Mock {
    type Lease = Lease;
    fn copy(&mut self, text: &str) -> Result<(), Unavailable> {
        self.copy_calls += 1;
        self.clipboard = text.to_owned();
        self.generation += 1;
        self.leased = None;
        Ok(())
    }
    fn stage_local(&mut self, text: &str) -> Result<Lease, Unavailable> {
        self.stage_calls += 1;
        if self.leased.is_some() {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        self.clipboard = text.to_owned();
        self.generation += 1;
        self.leased = Some(self.generation);
        Ok(Lease(self.generation))
    }
    fn is_current(&mut self, lease: &Lease) -> Result<bool, Unavailable> {
        self.ownership_checks += 1;
        if self.replace_at == Some(self.ownership_checks) {
            self.copy("newer")?;
        }
        if self.unreadable {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        Ok(self.leased == Some(lease.0) && self.generation == lease.0)
    }
    fn restore_if_current(&mut self, lease: Lease) -> Result<Restoration, Unavailable> {
        self.restore_count += 1;
        self.leased = None;
        if lease.0 != self.generation {
            return Ok(Restoration::PreservedNewerCopy);
        }
        self.clipboard = "old".into();
        self.generation += 1;
        Ok(Restoration::Restored)
    }
}
impl SystemIntegration for Mock {
    fn open_permission_settings(&mut self, _: Permission) -> Result<(), Unavailable> {
        Ok(())
    }
    fn set_launch_at_login(&mut self, _: bool) -> Result<(), Unavailable> {
        Ok(())
    }
}

struct FakeInsertion {
    state: DestinationState,
    modifiers: bool,
    posts: usize,
    insert_result: Option<Unavailable>,
    ticks: Option<usize>,
    changed_on_tick: usize,
    state_on_tick: Option<(usize, DestinationState)>,
    modifier_on_tick: Option<usize>,
}

impl TextInsertion for FakeInsertion {
    type Target = &'static str;
    fn capture(&mut self) -> Result<Self::Target, Unavailable> {
        Ok("window")
    }
    fn check(&mut self, _: &Self::Target) -> DestinationState {
        if let Some(ticks) = &mut self.ticks {
            *ticks += 1;
            if let Some((tick, state)) = self.state_on_tick
                && *ticks == tick
            {
                return state;
            }
            if *ticks == self.changed_on_tick {
                return DestinationState::Changed;
            }
        }
        self.state
    }
    fn modifiers_down(&mut self) -> bool {
        if let Some(ticks) = &mut self.ticks {
            *ticks += 1;
            if self.modifier_on_tick == Some(*ticks) {
                return true;
            }
        }
        self.modifiers
    }
    fn insert(
        &mut self,
        _: &Self::Target,
        still_current: &mut dyn FnMut() -> Result<(), Blocked>,
    ) -> Result<(), Blocked> {
        still_current()?;
        self.posts += 1;
        match self.insert_result {
            Some(error) => Err(error.into()),
            None => Ok(()),
        }
    }
}

fn insertion() -> FakeInsertion {
    FakeInsertion {
        state: DestinationState::Ready,
        modifiers: false,
        posts: 0,
        insert_result: None,
        ticks: None,
        changed_on_tick: 0,
        state_on_tick: None,
        modifier_on_tick: None,
    }
}

#[test]
fn unicode_and_multiline_text_is_staged_once_then_restored() {
    let mut platform = Mock::default();
    let mut target = insertion();
    let text = "héllo\n世界\n— Voilà";
    let outcome = insert_text(&mut platform, &mut target, &"window", text);
    let InsertionOutcome::Inserted(lease) = outcome else {
        panic!("expected insertion")
    };
    assert_eq!(target.posts, 1);
    assert_eq!(platform.clipboard, text);
    assert_eq!(platform.leased, Some(platform.generation));
    assert_eq!(target.state, DestinationState::Ready);
    assert_eq!(platform.restore_count, 0);
    // A second insertion cannot reuse the active temporary lease or post twice.
    assert!(matches!(
        insert_text(&mut platform, &mut target, &"window", text),
        InsertionOutcome::Blocked(Blocked::ClipboardBusy)
    ));
    assert_eq!(target.posts, 1);
    assert_eq!(
        finish_insertion(&mut platform, lease),
        Ok(Restoration::Restored)
    );
    assert_eq!(platform.clipboard, "old");
    assert_eq!(platform.restore_count, 1);
}

#[test]
fn newer_copy_during_paste_is_preserved() {
    let mut platform = Mock::default();
    let mut target = insertion();
    let InsertionOutcome::Inserted(lease) =
        insert_text(&mut platform, &mut target, &"window", "Sample")
    else {
        panic!("expected insertion")
    };
    platform.copy("Newer copy").unwrap();
    assert_eq!(
        finish_insertion(&mut platform, lease),
        Ok(Restoration::PreservedNewerCopy)
    );
    assert_eq!(platform.clipboard, "Newer copy");
}

#[test]
fn missing_permission_and_changed_focus_never_post_or_touch_clipboard() {
    let mut platform = Mock {
        insertion_access: Some(Authorization::Denied),
        ..Mock::default()
    };
    let mut target = insertion();
    assert!(matches!(
        insert_text(&mut platform, &mut target, &"window", "Sample"),
        InsertionOutcome::Blocked(Blocked::Permission(Permission::TextInsertion))
    ));
    assert_eq!(target.posts, 0);
    assert_eq!(platform.generation, 0);

    platform.insertion_access = Some(Authorization::Granted);
    target.state = DestinationState::Changed;
    assert!(matches!(
        insert_text(&mut platform, &mut target, &"window", "Sample"),
        InsertionOutcome::Blocked(Blocked::ChangedDestination)
    ));
    assert_eq!(target.posts, 0);
    assert_eq!(platform.restore_count, 0);
    assert_eq!(platform.generation, 0);
}

#[test]
fn focus_change_after_staging_restores_and_never_posts() {
    let mut platform = Mock::default();
    // Pre-check and both modifier probes pass. The second check happens after
    // staging and reports Changed. Temporary copy restores without a paste.
    let mut target = FakeInsertion {
        ticks: Some(0),
        changed_on_tick: 4,
        ..insertion()
    };
    assert!(matches!(
        insert_text(&mut platform, &mut target, &"window", "Sample"),
        InsertionOutcome::Blocked(Blocked::ChangedDestination)
    ));
    assert_eq!(target.posts, 0);
    assert_eq!(platform.restore_count, 1);
    assert_eq!(platform.clipboard, "old");
}

#[test]
fn held_modifiers_after_staging_restore_and_never_post() {
    let mut platform = Mock::default();
    // check (tick 1), modifiers before staging (tick 2), modifiers after
    // staging (tick 3) reports held, so no paste is posted.
    let mut target = FakeInsertion {
        ticks: Some(0),
        modifier_on_tick: Some(3),
        ..insertion()
    };
    assert!(matches!(
        insert_text(&mut platform, &mut target, &"window", "Sample"),
        InsertionOutcome::Blocked(Blocked::ModifiersDown)
    ));
    assert_eq!(target.posts, 0);
    assert_eq!(platform.restore_count, 1);
    assert_eq!(platform.clipboard, "old");
}

#[test]
fn adapter_failure_restores_clipboard_without_retrying_paste() {
    for (error, expected) in [
        (
            Unavailable::PermissionRequired(Permission::TextInsertion),
            Blocked::Permission(Permission::TextInsertion),
        ),
        (Unavailable::Unsupported, Blocked::Unsupported),
        (
            Unavailable::TemporarilyUnavailable,
            Blocked::PlatformUnavailable,
        ),
    ] {
        let mut platform = Mock::default();
        let mut target = FakeInsertion {
            insert_result: Some(error),
            ..insertion()
        };
        let outcome = insert_text(&mut platform, &mut target, &"window", "Sample");
        assert!(matches!(outcome, InsertionOutcome::Blocked(reason) if reason == expected));
        assert_eq!(target.posts, 1);
        assert_eq!(platform.restore_count, 1);
        assert_eq!(platform.clipboard, "old");
    }
}

#[test]
fn protected_destination_blocks_without_paste() {
    let mut platform = Mock::default();
    let mut target = insertion();
    target.state = DestinationState::Protected;
    assert!(matches!(
        insert_text(&mut platform, &mut target, &"window", "Sample"),
        InsertionOutcome::Blocked(Blocked::ProtectedDestination)
    ));
    target.state = DestinationState::Unavailable;
    assert!(matches!(
        insert_text(&mut platform, &mut target, &"window", "Sample"),
        InsertionOutcome::Blocked(Blocked::Unsupported)
    ));
    target.state = DestinationState::Ready;
    target.modifiers = true;
    assert!(matches!(
        insert_text(&mut platform, &mut target, &"window", "Sample"),
        InsertionOutcome::Blocked(Blocked::ModifiersDown)
    ));
    assert_eq!(target.posts, 0);
    assert_eq!(platform.generation, 0);
    assert_eq!(platform.stage_calls, 0);
}

#[test]
fn protected_and_unknown_targets_never_stage_or_copy_automatically() {
    for (state, expected, fallback) in [
        (
            DestinationState::Protected,
            Blocked::ProtectedDestination,
            Fallback::SelectTextManually,
        ),
        (
            DestinationState::Unavailable,
            Blocked::Unsupported,
            Fallback::SelectTextManually,
        ),
    ] {
        let mut platform = Mock::default();
        let mut target = FakeInsertion {
            state,
            ..insertion()
        };
        let InsertionOutcome::Blocked(reason) =
            insert_text(&mut platform, &mut target, &"window", "password secret")
        else {
            panic!("expected blocked delivery for {state:?}");
        };
        assert_eq!(reason, expected);
        assert_eq!(reason.fallback(), fallback);
        assert_eq!(target.posts, 0);
        assert_eq!(platform.stage_calls, 0);
        assert_eq!(platform.copy_calls, 0);
        assert_eq!(platform.generation, 0);
        assert_eq!(platform.clipboard, "");
    }
}

#[test]
fn protection_and_unknown_capability_are_rechecked_after_staging_before_posting() {
    for (state, expected) in [
        (DestinationState::Protected, Blocked::ProtectedDestination),
        (DestinationState::Unavailable, Blocked::Unsupported),
    ] {
        let mut platform = Mock::default();
        // First check and both modifier probes pass. The check after staging
        // reports the protected or unverifiable target, so no key is posted
        // and the temporary clipboard payload is restored.
        let mut target = FakeInsertion {
            ticks: Some(0),
            state_on_tick: Some((4, state)),
            ..insertion()
        };
        let InsertionOutcome::Blocked(reason) =
            insert_text(&mut platform, &mut target, &"window", "secret")
        else {
            panic!("expected blocked delivery for {state:?}");
        };
        assert_eq!(reason, expected);
        assert_eq!(target.posts, 0);
        assert_eq!(platform.stage_calls, 1);
        assert_eq!(platform.restore_count, 1);
        assert_eq!(platform.clipboard, "old");
    }
}

#[test]
fn manual_copy_fallback_is_explicit_and_platform_facilities_select_by_desktop() {
    let mut platform = Mock::default();
    copy_manually(&mut platform, "Sample").unwrap();
    assert_eq!(platform.clipboard, "Sample");
    assert_eq!(platform.copy_calls, 1);
    assert_eq!(platform.stage_calls, 0);
    assert_eq!(
        Blocked::ProtectedDestination.fallback(),
        Fallback::SelectTextManually
    );
    assert_eq!(
        Blocked::Unsupported.fallback(),
        Fallback::SelectTextManually
    );
    assert_eq!(
        DestinationState::Unavailable.ensure_ready(),
        Err(Blocked::Unsupported)
    );
    assert_eq!(
        DestinationState::Protected.ensure_ready(),
        Err(Blocked::ProtectedDestination)
    );
    assert_eq!(DestinationState::Ready.ensure_ready(), Ok(()));
    for (desktop, portal, expected) in [
        (
            Desktop::MacOS,
            false,
            Some(InsertionFacility::MacOsAccessibility),
        ),
        (
            Desktop::Windows,
            false,
            Some(InsertionFacility::WindowsSendInput),
        ),
        (Desktop::X11, false, Some(InsertionFacility::X11XTest)),
        (
            Desktop::Wayland,
            true,
            Some(InsertionFacility::WaylandRemoteDesktopPortal),
        ),
        (Desktop::Wayland, false, None),
    ] {
        assert_eq!(InsertionFacility::select(desktop, portal), expected);
    }
    assert_eq!(Blocked::PlatformUnavailable.fallback(), Fallback::Retry);
    assert_eq!(
        Blocked::ChangedDestination.fallback(),
        Fallback::SelectTextManually
    );
    assert_eq!(
        Blocked::Permission(Permission::TextInsertion).fallback(),
        Fallback::ReviewPermission(Permission::TextInsertion)
    );
}

#[test]
fn unavailable_capability_blocks_before_staging_or_posting() {
    for (error, expected) in [
        (Unavailable::Unsupported, Blocked::Unsupported),
        (
            Unavailable::TemporarilyUnavailable,
            Blocked::PlatformUnavailable,
        ),
        (
            Unavailable::PermissionRequired(Permission::TextInsertion),
            Blocked::Permission(Permission::TextInsertion),
        ),
    ] {
        let mut platform = Mock {
            probe_error: Some(error),
            ..Mock::default()
        };
        let mut target = insertion();
        let outcome = insert_text(&mut platform, &mut target, &"window", "Sample");
        assert!(matches!(outcome, InsertionOutcome::Blocked(reason) if reason == expected));
        assert_eq!(target.posts, 0);
        assert_eq!(platform.generation, 0);
        assert_eq!(platform.restore_count, 0);
    }
}

#[test]
fn changed_or_unverifiable_lease_never_posts() {
    for replace_at in [Some(1), Some(2), None] {
        let mut platform = Mock {
            replace_at,
            unreadable: replace_at.is_none(),
            ..Mock::default()
        };
        let mut target = insertion();
        assert!(matches!(
            insert_text(&mut platform, &mut target, &"window", "staged"),
            InsertionOutcome::Blocked(Blocked::ClipboardUnavailable)
        ));
        assert_eq!(target.posts, 0);
        assert_eq!(platform.restore_count, 1);
        assert_eq!(platform.leased, None);
        assert_eq!(
            platform.clipboard,
            if replace_at.is_some() { "newer" } else { "old" }
        );
    }
}

struct Field;
impl Destination for Field {
    type Target = u32;
    fn capture(&mut self) -> Result<u32, Unavailable> {
        Ok(42)
    }
    fn check(&mut self, target: &u32) -> DestinationState {
        if *target == 42 {
            DestinationState::Ready
        } else {
            DestinationState::Changed
        }
    }
    fn modifiers_down(&mut self) -> bool {
        false
    }
}
struct Portal<'a>(&'a mut usize);
impl PasteGesture for Portal<'_> {
    fn facility(&self) -> InsertionFacility {
        InsertionFacility::WaylandRemoteDesktopPortal
    }
    fn post(&mut self, guard: &mut dyn FnMut() -> bool) -> Result<(), Unavailable> {
        // The second guard runs after a simulated modifier round trip.
        if !guard() || !guard() {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        *self.0 += 1;
        Ok(())
    }
}

#[test]
fn native_transport_requires_matching_desktop_and_current_lease_at_v_down() {
    let mut posts = 0;
    for (desktop, available) in [(Desktop::X11, true), (Desktop::Wayland, false)] {
        assert!(matches!(
            NativeInsertion::new(desktop, available, Field, Portal(&mut posts)),
            Err(Unavailable::Unsupported)
        ));
    }
    let mut adapter =
        NativeInsertion::new(Desktop::Wayland, true, Field, Portal(&mut posts)).unwrap();
    let field = adapter.capture().unwrap();
    let mut platform = Mock {
        replace_at: Some(3),
        ..Mock::default()
    };
    assert!(matches!(
        insert_text(&mut platform, &mut adapter, &field, "payload"),
        InsertionOutcome::Blocked(Blocked::ClipboardUnavailable)
    ));
    assert_eq!(platform.clipboard, "newer");
    assert!(matches!(
        insert_text(&mut platform, &mut adapter, &field, "payload"),
        InsertionOutcome::Inserted(_)
    ));
    assert_eq!(posts, 1);
}
