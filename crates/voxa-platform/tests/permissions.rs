use voxa_platform::{
    Authorization,
    Permission::{self, Microphone, TextInsertion},
    Permissions, Unavailable,
    permissions::{Access, Desktop, PermissionManager},
};

struct Adapter {
    status: Result<Authorization, Unavailable>,
    requests: Vec<Permission>,
    request_result: Result<(), Unavailable>,
}

impl Default for Adapter {
    fn default() -> Self {
        Self {
            status: Ok(Authorization::NotDetermined),
            requests: vec![],
            request_result: Ok(()),
        }
    }
}

impl Permissions for Adapter {
    fn authorization(&self, _: Permission) -> Result<Authorization, Unavailable> {
        self.status
    }
    fn request_permission(&mut self, permission: Permission) -> Result<(), Unavailable> {
        self.requests.push(permission);
        self.request_result
    }
}

#[test]
fn passive_checks_never_prompt_and_user_requests_are_independent() {
    let mut adapter = Adapter::default();
    let mut manager = PermissionManager::new(Desktop::MacOS);
    for permission in [Microphone, TextInsertion] {
        for _ in 0..5 {
            assert_eq!(
                manager.check(&adapter, permission).access,
                Access::NotDetermined
            );
        }
        for _ in 0..5 {
            assert_eq!(
                manager.request(&mut adapter, permission).access,
                Access::Requested
            );
        }
    }
    assert_eq!(adapter.requests, [Microphone, TextInsertion]);
}

#[test]
fn denial_and_revocation_use_desktop_specific_guidance_without_reprompting() {
    for (desktop, mic, insertion) in [
        (Desktop::MacOS, "Microphone", "Accessibility"),
        (Desktop::Windows, "desktop apps", "non-elevated"),
        (Desktop::X11, "Linux", "X11"),
        (Desktop::Wayland, "Linux", "Wayland"),
    ] {
        let mut manager = PermissionManager::new(desktop);
        let mut adapter = Adapter::default();
        for (permission, hint) in [(Microphone, mic), (TextInsertion, insertion)] {
            adapter.status = Ok(Authorization::Denied);
            let denied = manager.request(&mut adapter, permission);
            assert_eq!(denied.access, Access::Denied);
            assert!(denied.remediation.unwrap().contains(hint));
            adapter.status = Ok(Authorization::Granted);
            let granted = manager.request(&mut adapter, permission);
            assert_eq!(granted.access, Access::Granted);
            assert_eq!(granted.remediation, None);
            for status in [Authorization::Denied, Authorization::NotDetermined] {
                adapter.status = Ok(status);
                let revoked = manager.request(&mut adapter, permission);
                assert_eq!(revoked.access, Access::Revoked);
                assert_eq!(revoked.remediation, denied.remediation);
            }
            adapter.status = Ok(Authorization::Granted);
            assert_eq!(manager.check(&adapter, permission).access, Access::Granted);
        }
        assert!(adapter.requests.is_empty());
    }
}

#[test]
fn unsupported_restricted_and_failed_probes_do_not_reuse_a_grant() {
    let mut manager = PermissionManager::new(Desktop::Wayland);
    let mut adapter = Adapter::default();
    for permission in [Microphone, TextInsertion] {
        adapter.status = Ok(Authorization::Granted);
        assert_eq!(manager.check(&adapter, permission).access, Access::Granted);
        for (status, expected) in [
            (Err(Unavailable::Unsupported), Access::Unsupported),
            (Ok(Authorization::Restricted), Access::Restricted),
            (
                Err(Unavailable::TemporarilyUnavailable),
                Access::Unavailable,
            ),
            (
                Err(Unavailable::PermissionRequired(permission)),
                Access::Revoked,
            ),
        ] {
            adapter.status = status;
            let report = manager.request(&mut adapter, permission);
            assert_eq!(report.access, expected);
            assert!(report.remediation.is_some());
        }
    }
    assert!(adapter.requests.is_empty());
}

#[test]
fn failed_dispatch_can_be_retried_only_by_user_action() {
    let mut manager = PermissionManager::new(Desktop::Windows);
    let mut adapter = Adapter {
        request_result: Err(Unavailable::TemporarilyUnavailable),
        ..Adapter::default()
    };
    assert_eq!(
        manager.request(&mut adapter, Microphone).access,
        Access::Unavailable
    );
    adapter.request_result = Ok(());
    assert_eq!(
        manager.check(&adapter, Microphone).access,
        Access::NotDetermined
    );
    assert_eq!(adapter.requests, [Microphone]);
    assert_eq!(
        manager.request(&mut adapter, Microphone).access,
        Access::Requested
    );
    adapter.status = Ok(Authorization::Denied);
    assert_eq!(
        manager.request(&mut adapter, Microphone).access,
        Access::Denied
    );
    assert_eq!(adapter.requests, [Microphone, Microphone]);
}
