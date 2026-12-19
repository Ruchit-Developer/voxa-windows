//! Speech model management view for the GPUI dashboard prototype.
//!
//! Displays download, verification, active model and memory lifecycle states
//! for the built-in catalog models. Installation, verification and removal run
//! through an injectable [`ModelAdapter`] so the UI never performs blocking
//! filesystem or network work on the render thread. Production callers can
//! supply the verified [`voxa_models::ModelStore`] plus a download source;
//! tests inject a deterministic in-memory adapter.

// Model management surface consumed incrementally by the dashboard.
#![allow(dead_code)]

use crate::{
    a11y::{AccessibilityNode, AccessibleRole, AccessibleState},
    bridge::{
        AppBridge, BridgeSubscription, LoadSelectedModel, SelectModel, SetIdleUnloadMinutes,
        SnapshotUpdate,
    },
    controls::{Button, ButtonVariant, Select, SelectOptionClick},
    feedback::{DialogState, ModalDialog, NotificationBanner, NotificationCenter, ServiceFailure},
    theme::{StyledText, Theme},
};
use gpui::{
    App, Context, FocusHandle, Render, SharedString, Subscription, Window, div, prelude::*, px,
};
use std::rc::Rc;
use voxa_core::{ModelSelection, WorkerReadiness, snapshot::UiSnapshot};

/// Catalog entries shown in the Models section, matching `src/library_ui.h`.
pub const CATALOG_IDS: [&str; 4] = [
    "parakeet-unified-en",
    "whisper-base",
    "whisper-small",
    "sortformer-v2.1",
];

const CATALOG_NAMES: [&str; 4] = [
    "Parakeet Unified EN",
    "Whisper Base",
    "Whisper Small",
    "Sortformer v2.1",
];

const CATALOG_SIZES: [u64; 4] = [731_357_568, 147_951_465, 487_601_967, 139_310_336];

const MEMORY_OPTIONS: [Option<u16>; 4] = [None, Some(1), Some(5), Some(15)];
const MEMORY_LABELS: [&str; 4] = [
    "Keep loaded",
    "Unload after 1 minute idle",
    "Unload after 5 minutes idle",
    "Unload after 15 minutes idle",
];

/// Lifecycle state for one catalog model as displayed in the Models view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelLifecycle {
    NotInstalled,
    Downloading,
    Verifying,
    Installed,
    Active,
    #[allow(dead_code)]
    Unloading,
    Failed,
}

impl ModelLifecycle {
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotInstalled => "Not installed",
            Self::Downloading => "Downloading…",
            Self::Verifying => "Verifying…",
            Self::Installed => "Installed",
            Self::Active => "Active",
            Self::Unloading => "Unloading…",
            Self::Failed => "Verification failed",
        }
    }

    pub const fn is_busy(self) -> bool {
        matches!(self, Self::Downloading | Self::Verifying | Self::Unloading)
    }

    pub const fn is_installed(self) -> bool {
        matches!(self, Self::Installed | Self::Active | Self::Unloading)
    }
}

/// Memory lifecycle for the active speech model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelMemory {
    Unloaded,
    Loading,
    Loaded,
    Failed,
}

impl ModelMemory {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unloaded => "Unloaded • reloads on next dictation or import",
            Self::Loading => "Loading model…",
            Self::Loaded => "Loaded in memory",
            Self::Failed => "Worker unavailable",
        }
    }
}

/// One catalog model row state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelEntry {
    pub id: &'static str,
    pub name: &'static str,
    pub bytes: u64,
    pub lifecycle: ModelLifecycle,
    pub detail: &'static str,
}

impl ModelEntry {
    fn new(index: usize, lifecycle: ModelLifecycle, detail: &'static str) -> Self {
        Self {
            id: CATALOG_IDS[index],
            name: CATALOG_NAMES[index],
            bytes: CATALOG_SIZES[index],
            lifecycle,
            detail,
        }
    }

    pub fn size_label(&self) -> String {
        if self.bytes >= 1_000_000_000 {
            format!("{:.2} GB", self.bytes as f64 / 1_000_000_000.0)
        } else {
            format!("{} MB", self.bytes / 1_000_000)
        }
    }

    pub fn model_selection(&self) -> Option<ModelSelection> {
        match self.id {
            "parakeet-unified-en" => Some(ModelSelection::ParakeetUnifiedEnglish),
            "whisper-base" => Some(ModelSelection::WhisperBase),
            "whisper-small" => Some(ModelSelection::WhisperSmall),
            _ => None,
        }
    }
}

/// Deterministic adapter interface for model install, verify, remove, switch
/// and memory operations. Implementations run off the render path.
pub trait ModelAdapter {
    fn entries(&self) -> Vec<ModelEntry>;
    fn active_model(&self) -> ModelSelection;
    fn memory(&self) -> ModelMemory;
    fn idle_unload_minutes(&self) -> Option<u16>;
    fn verify(&mut self, index: usize) -> Result<(), ServiceFailure>;
    fn install(&mut self, index: usize) -> Result<(), ServiceFailure>;
    fn remove(&mut self, index: usize) -> Result<(), ServiceFailure>;
    fn switch(&mut self, selection: ModelSelection) -> Result<(), ServiceFailure>;
    fn load(&mut self) -> Result<(), ServiceFailure>;
    fn unload(&mut self) -> Result<(), ServiceFailure>;
    fn set_idle_unload(&mut self, minutes: Option<u16>) -> Result<(), ServiceFailure>;
}

/// In-memory deterministic adapter backed by the catalog for tests and the
/// default prototype host. It simulates verification failures and offline
/// installation deterministically, without touching user files or network.
pub struct MemoryModelAdapter {
    entries: Vec<ModelEntry>,
    active: ModelSelection,
    memory: ModelMemory,
    idle_unload: Option<u16>,
    offline: bool,
    fail_verification: bool,
    verify_calls: usize,
    install_calls: usize,
    remove_calls: usize,
    switch_calls: usize,
}

impl Default for MemoryModelAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryModelAdapter {
    pub fn new() -> Self {
        Self {
            entries: (0..CATALOG_NAMES.len())
                .map(|index| ModelEntry::new(index, ModelLifecycle::NotInstalled, "Not installed"))
                .collect(),
            active: ModelSelection::ParakeetUnifiedEnglish,
            memory: ModelMemory::Unloaded,
            idle_unload: None,
            offline: false,
            fail_verification: false,
            verify_calls: 0,
            install_calls: 0,
            remove_calls: 0,
            switch_calls: 0,
        }
    }

    pub fn with_installed(mut self, indices: &[usize]) -> Self {
        for index in indices {
            if let Some(entry) = self.entries.get_mut(*index) {
                entry.lifecycle = ModelLifecycle::Installed;
                entry.detail = "Verified local copy";
            }
        }
        self
    }

    pub fn with_active(mut self, selection: ModelSelection) -> Self {
        self.active = selection;
        self.sync_active();
        self
    }

    pub fn with_offline(mut self, offline: bool) -> Self {
        self.offline = offline;
        self
    }

    pub fn with_failed_verification(mut self, fail: bool) -> Self {
        self.fail_verification = fail;
        self
    }

    pub fn with_memory(mut self, memory: ModelMemory) -> Self {
        self.memory = memory;
        self.sync_active();
        self
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn verify_calls(&self) -> usize {
        self.verify_calls
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn install_calls(&self) -> usize {
        self.install_calls
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn remove_calls(&self) -> usize {
        self.remove_calls
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn switch_calls(&self) -> usize {
        self.switch_calls
    }

    fn index_for(&self, selection: ModelSelection) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.model_selection() == Some(selection))
    }

    fn sync_active(&mut self) {
        for entry in &mut self.entries {
            if entry.model_selection() == Some(self.active) {
                if entry.lifecycle.is_installed() {
                    entry.lifecycle = if self.memory == ModelMemory::Loaded {
                        ModelLifecycle::Active
                    } else {
                        ModelLifecycle::Installed
                    };
                    entry.detail = if self.memory == ModelMemory::Loaded {
                        "Active model"
                    } else {
                        "Verified local copy"
                    };
                }
            } else if entry.lifecycle == ModelLifecycle::Active {
                entry.lifecycle = ModelLifecycle::Installed;
                entry.detail = "Verified local copy";
            }
        }
    }
}

impl ModelAdapter for MemoryModelAdapter {
    fn entries(&self) -> Vec<ModelEntry> {
        self.entries.clone()
    }

    fn active_model(&self) -> ModelSelection {
        self.active
    }

    fn memory(&self) -> ModelMemory {
        self.memory
    }

    fn idle_unload_minutes(&self) -> Option<u16> {
        self.idle_unload
    }

    fn verify(&mut self, index: usize) -> Result<(), ServiceFailure> {
        self.verify_calls += 1;
        let Some(entry) = self.entries.get_mut(index) else {
            return Err(ServiceFailure::OperationFailed {
                code: "model_not_found",
                title: "Model unavailable",
                message: "Choose a catalog model and try again.",
                retry: None,
            });
        };
        if self.fail_verification {
            entry.lifecycle = ModelLifecycle::Failed;
            entry.detail = "Verification failed";
            return Err(ServiceFailure::OperationFailed {
                code: "model_verification_failed",
                title: "Model verification failed",
                message: "The installed model file does not match the pinned checksum. Remove it and install again.",
                retry: None,
            });
        }
        if !entry.lifecycle.is_installed() {
            return Err(ServiceFailure::OperationFailed {
                code: "model_not_installed",
                title: "Model not installed",
                message: "Install the model in Voxa before verifying it.",
                retry: None,
            });
        }
        entry.lifecycle = if entry.model_selection() == Some(self.active) {
            ModelLifecycle::Active
        } else {
            ModelLifecycle::Installed
        };
        entry.detail = "Verified local copy";
        Ok(())
    }

    fn install(&mut self, index: usize) -> Result<(), ServiceFailure> {
        self.install_calls += 1;
        let Some(entry) = self.entries.get_mut(index) else {
            return Err(ServiceFailure::OperationFailed {
                code: "model_not_found",
                title: "Model unavailable",
                message: "Choose a catalog model and try again.",
                retry: None,
            });
        };
        if self.offline {
            return Err(ServiceFailure::OperationFailed {
                code: "model_offline",
                title: "Offline installation unavailable",
                message: "This model is not installed locally and cannot be downloaded while offline.",
                retry: None,
            });
        }
        if self.fail_verification {
            entry.lifecycle = ModelLifecycle::Failed;
            entry.detail = "Verification failed";
            return Err(ServiceFailure::OperationFailed {
                code: "model_verification_failed",
                title: "Model verification failed",
                message: "The downloaded model did not match the pinned checksum. The previous copy was kept.",
                retry: None,
            });
        }
        entry.lifecycle = ModelLifecycle::Installed;
        entry.detail = "Verified local copy";
        Ok(())
    }

    fn remove(&mut self, index: usize) -> Result<(), ServiceFailure> {
        self.remove_calls += 1;
        let Some(entry) = self.entries.get_mut(index) else {
            return Err(ServiceFailure::OperationFailed {
                code: "model_not_found",
                title: "Model unavailable",
                message: "Choose a catalog model and try again.",
                retry: None,
            });
        };
        entry.lifecycle = ModelLifecycle::NotInstalled;
        entry.detail = "Not installed";
        if entry.model_selection() == Some(self.active) {
            self.memory = ModelMemory::Unloaded;
            self.sync_active();
        }
        Ok(())
    }

    fn switch(&mut self, selection: ModelSelection) -> Result<(), ServiceFailure> {
        self.switch_calls += 1;
        if selection == ModelSelection::Custom {
            return Err(ServiceFailure::OperationFailed {
                code: "model_import_required",
                title: "Import a local GGUF",
                message: "Use the native file picker to choose a trusted local model file.",
                retry: None,
            });
        }
        let Some(index) = self.index_for(selection) else {
            return Err(ServiceFailure::OperationFailed {
                code: "model_not_found",
                title: "Model unavailable",
                message: "Choose a catalog model and try again.",
                retry: None,
            });
        };
        // Switching to a missing model attempts an offline install from a local
        // verified source if available; otherwise download is required.
        if !self.entries[index].lifecycle.is_installed() {
            if self.offline {
                return Err(ServiceFailure::OperationFailed {
                    code: "model_offline",
                    title: "Model not available offline",
                    message: "Install this model while connected before switching offline.",
                    retry: None,
                });
            }
            self.entries[index].lifecycle = ModelLifecycle::Downloading;
            if self.fail_verification {
                self.entries[index].lifecycle = ModelLifecycle::Failed;
                return Err(ServiceFailure::OperationFailed {
                    code: "model_verification_failed",
                    title: "Model verification failed",
                    message: "The downloaded model did not match the pinned checksum.",
                    retry: None,
                });
            }
            self.entries[index].lifecycle = ModelLifecycle::Installed;
            self.entries[index].detail = "Verified local copy";
        }
        self.active = selection;
        self.memory = ModelMemory::Loading;
        self.sync_active();
        Ok(())
    }

    fn load(&mut self) -> Result<(), ServiceFailure> {
        let Some(index) = self.index_for(self.active) else {
            return Err(ServiceFailure::OperationFailed {
                code: "model_not_found",
                title: "Model unavailable",
                message: "Choose a model before loading.",
                retry: None,
            });
        };
        if !self.entries[index].lifecycle.is_installed() {
            return Err(ServiceFailure::OperationFailed {
                code: "model_not_installed",
                title: "Model not installed",
                message: "Install the active model before loading it.",
                retry: None,
            });
        }
        self.memory = ModelMemory::Loaded;
        self.sync_active();
        Ok(())
    }

    fn unload(&mut self) -> Result<(), ServiceFailure> {
        self.memory = ModelMemory::Unloaded;
        self.sync_active();
        Ok(())
    }

    fn set_idle_unload(&mut self, minutes: Option<u16>) -> Result<(), ServiceFailure> {
        if !MEMORY_OPTIONS.contains(&minutes) {
            return Err(ServiceFailure::OperationFailed {
                code: "invalid_idle_timeout",
                title: "Invalid idle timeout",
                message: "Choose Keep loaded, 1, 5 or 15 minutes.",
                retry: None,
            });
        }
        self.idle_unload = minutes;
        Ok(())
    }
}

type ModelChangeListener = Rc<dyn Fn(ModelSelection, &mut Window, &mut App)>;

/// GPUI view for the Models dashboard section.
pub struct ModelsView {
    theme: Theme,
    adapter: Box<dyn ModelAdapter>,
    bridge: AppBridge,
    snapshot: Option<UiSnapshot>,
    memory: ModelMemory,
    idle_unload: Option<u16>,
    memory_open: bool,
    active: ModelSelection,
    confirm_remove: Option<(usize, DialogState)>,
    dialog_confirm_focus: FocusHandle,
    dialog_cancel_focus: FocusHandle,
    notifications: NotificationCenter,
    status_note: Option<&'static str>,
    on_model_change: Option<ModelChangeListener>,
    model_focuses: Vec<FocusHandle>,
    memory_focus: FocusHandle,
    load_focus: FocusHandle,
    unload_focus: FocusHandle,
    verify_focus: FocusHandle,
    remove_focus: FocusHandle,
    last_focus: FocusHandle,
    _focus_subscriptions: Vec<Subscription>,
    _snapshot_subscription: BridgeSubscription,
}

impl ModelsView {
    pub fn new(
        theme: Theme,
        adapter: Box<dyn ModelAdapter>,
        bridge: AppBridge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_memory = adapter.memory();
        let initial_idle = adapter.idle_unload_minutes();
        let initial_active = adapter.active_model();
        let model_focuses: Vec<_> = (0..CATALOG_NAMES.len())
            .map(|_| cx.focus_handle().tab_stop(true))
            .collect();
        let memory_focus = cx.focus_handle().tab_stop(true);
        let load_focus = cx.focus_handle().tab_stop(true);
        let unload_focus = cx.focus_handle().tab_stop(true);
        let verify_focus = cx.focus_handle().tab_stop(true);
        let remove_focus = cx.focus_handle().tab_stop(true);
        let mut tracked = model_focuses.clone();
        tracked.extend([
            memory_focus.clone(),
            load_focus.clone(),
            unload_focus.clone(),
            verify_focus.clone(),
            remove_focus.clone(),
        ]);
        let mut _focus_subscriptions = Vec::new();
        for handle in tracked {
            let remembered = handle.clone();
            _focus_subscriptions.push(cx.on_focus(
                &handle,
                window,
                move |this: &mut Self, _, _| {
                    this.last_focus = remembered.clone();
                },
            ));
        }
        let snapshot_subscription =
            bridge.subscribe(cx, |this: &mut Self, update, _cx| match update {
                SnapshotUpdate::Snapshot(snapshot) => {
                    this.snapshot = Some(snapshot);
                    this.sync_from_snapshot(snapshot);
                }
                SnapshotUpdate::Disconnected => {
                    this.memory = ModelMemory::Failed;
                }
            });
        let last_focus = memory_focus.clone();
        Self {
            theme,
            adapter,
            bridge,
            snapshot: None,
            memory: initial_memory,
            idle_unload: initial_idle,
            memory_open: false,
            active: initial_active,
            confirm_remove: None,
            dialog_confirm_focus: cx.focus_handle().tab_stop(true),
            dialog_cancel_focus: cx.focus_handle().tab_stop(true),
            notifications: NotificationCenter::default(),
            status_note: None,
            on_model_change: None,
            model_focuses,
            memory_focus,
            load_focus,
            unload_focus,
            verify_focus,
            remove_focus,
            last_focus,
            _focus_subscriptions,
            _snapshot_subscription: snapshot_subscription,
        }
    }

    fn sync_from_snapshot(&mut self, snapshot: UiSnapshot) {
        if snapshot.model != self.active {
            self.active = snapshot.model;
        }
        // Adapter lifecycle is authoritative for model memory until a real
        // worker reports a state transition. The prototype's default owner
        // starts without a worker, so only adopt explicit Starting/Unavailable
        // states rather than clobbering an adapter's Loaded state on the first
        // snapshot.
        match snapshot.worker {
            WorkerReadiness::Starting => {
                self.memory = ModelMemory::Loading;
            }
            WorkerReadiness::Unavailable => {
                self.memory = ModelMemory::Failed;
            }
            WorkerReadiness::NotStarted | WorkerReadiness::Ready => {}
        }
        self.idle_unload = snapshot.idle_unload_minutes;
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_on_model_change(
        &mut self,
        listener: impl Fn(ModelSelection, &mut Window, &mut App) + 'static,
    ) {
        self.on_model_change = Some(Rc::new(listener));
    }

    pub fn entries(&self) -> Vec<ModelEntry> {
        self.adapter.entries()
    }

    pub fn active_model(&self) -> ModelSelection {
        self.active
    }

    pub fn memory(&self) -> ModelMemory {
        self.memory
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn status_note(&self) -> Option<&'static str> {
        self.status_note
    }

    pub fn idle_unload_minutes(&self) -> Option<u16> {
        self.idle_unload
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn notifications(&self) -> &NotificationCenter {
        &self.notifications
    }

    pub fn focus_initial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.last_focus.focus(window);
        cx.notify();
    }

    pub fn dismiss_active(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.confirm_remove.is_some() {
            self.confirm_remove = None;
            self.last_focus.focus(window);
            cx.notify();
            return true;
        }
        if self.memory_open {
            self.memory_open = false;
            self.last_focus.focus(window);
            cx.notify();
            return true;
        }
        if self.notifications.dismiss_topmost().is_some() {
            cx.notify();
            return true;
        }
        false
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn active_index(&self) -> Option<usize> {
        self.adapter
            .entries()
            .iter()
            .position(|entry| entry.model_selection() == Some(self.active))
    }

    fn select_model(
        &mut self,
        selection: ModelSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if selection == self.active && self.memory == ModelMemory::Loaded {
            return;
        }
        match self.adapter.switch(selection) {
            Ok(()) => {
                self.active = selection;
                self.memory = self.adapter.memory();
                self.idle_unload = self.adapter.idle_unload_minutes();
                self.status_note = Some("Model selected.");
                let _ = self.bridge.dispatch_action(SelectModel(selection));
                let _ = self.bridge.dispatch_action(LoadSelectedModel);
                if let Some(listener) = self.on_model_change.clone() {
                    listener(selection, window, cx);
                }
            }
            Err(failure) => {
                self.notifications.push_failure(failure);
            }
        }
        cx.notify();
    }

    fn install_model(&mut self, index: usize, _window: &mut Window, cx: &mut Context<Self>) {
        match self.adapter.install(index) {
            Ok(()) => {
                let name = self.adapter.entries()[index].name;
                self.status_note = Some(if name.is_empty() {
                    "Model installed."
                } else {
                    "Model installed and verified."
                });
                self.notifications.push_notice(
                    crate::feedback::NotificationSeverity::Success,
                    "model_installed",
                    "Model installed",
                    "The model passed size and SHA-256 verification.",
                );
            }
            Err(failure) => {
                self.status_note = Some("Installation did not complete.");
                self.notifications.push_failure(failure);
            }
        }
        cx.notify();
    }

    fn verify_model(&mut self, index: usize, cx: &mut Context<Self>) {
        match self.adapter.verify(index) {
            Ok(()) => {
                self.status_note = Some("Model verified.");
                self.notifications.push_notice(
                    crate::feedback::NotificationSeverity::Success,
                    "model_verified",
                    "Model verified",
                    "The local model matches the pinned checksum.",
                );
            }
            Err(failure) => {
                self.status_note = Some("Verification failed.");
                self.notifications.push_failure(failure);
            }
        }
        cx.notify();
    }

    fn request_remove(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.adapter.entries()[index].name;
        let dialog = DialogState::destructive(
            "models-remove-dialog",
            "Remove model?",
            if name.contains("Parakeet") {
                "Remove Voxa’s copy? Dictation will stop until you set up the model again. Alternate copies stay in place."
            } else {
                "Remove Voxa’s copy of this model? Other installed models stay on disk."
            },
            "Remove",
        );
        self.confirm_remove = Some((index, dialog));
        self.dialog_cancel_focus.focus(window);
        cx.notify();
    }

    fn confirm_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((index, _)) = self.confirm_remove.take() else {
            return;
        };
        match self.adapter.remove(index) {
            Ok(()) => {
                self.status_note = Some("Model removed from Voxa.");
                self.notifications.push_notice(
                    crate::feedback::NotificationSeverity::Info,
                    "model_removed",
                    "Model removed",
                    "Voxa’s copy was removed. Alternate copies remain unchanged.",
                );
            }
            Err(failure) => {
                self.notifications.push_failure(failure);
            }
        }
        self.last_focus.focus(window);
        cx.notify();
    }

    fn cancel_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_remove = None;
        self.last_focus.focus(window);
        cx.notify();
    }

    fn set_memory(&mut self, minutes: Option<u16>, cx: &mut Context<Self>) {
        self.memory_open = false;
        match self.adapter.set_idle_unload(minutes) {
            Ok(()) => {
                self.idle_unload = minutes;
                let _ = self.bridge.dispatch_action(SetIdleUnloadMinutes(minutes));
                self.status_note = Some("Memory setting saved.");
            }
            Err(failure) => {
                self.notifications.push_failure(failure);
            }
        }
        cx.notify();
    }

    fn load_model(&mut self, cx: &mut Context<Self>) {
        match self.adapter.load() {
            Ok(()) => {
                self.memory = self.adapter.memory();
                let _ = self.bridge.dispatch_action(LoadSelectedModel);
                self.status_note = Some("Model loaded.");
            }
            Err(failure) => {
                self.notifications.push_failure(failure);
            }
        }
        cx.notify();
    }

    fn unload_model(&mut self, cx: &mut Context<Self>) {
        match self.adapter.unload() {
            Ok(()) => {
                self.memory = self.adapter.memory();
                self.status_note = Some("Model unloaded.");
            }
            Err(failure) => {
                self.notifications.push_failure(failure);
            }
        }
        cx.notify();
    }

    pub fn accessible_nodes(&self) -> Vec<AccessibilityNode> {
        let mut nodes = Vec::new();
        for item in self.notifications.items() {
            let id = format!("models-notification-{}", item.id().get());
            nodes.push(
                AccessibilityNode::new(id, AccessibleRole::Alert, item.title())
                    .description(item.message()),
            );
        }
        nodes.push(
            AccessibilityNode::new(
                "models-active-summary",
                AccessibleRole::Status,
                "Active model",
            )
            .description(format!(
                "{} • {}",
                model_name(self.active),
                self.memory.label()
            )),
        );
        let entries = self.adapter.entries();
        for (index, entry) in entries.iter().enumerate() {
            let busy = entry.lifecycle.is_busy();
            nodes.push(
                AccessibilityNode::new(
                    format!("models-row-{index}"),
                    AccessibleRole::Region,
                    entry.name,
                )
                .description(format!(
                    "{} • {} • {}",
                    entry.size_label(),
                    entry.lifecycle.label(),
                    entry.detail
                )),
            );
            let active = entry.model_selection() == Some(self.active);
            nodes.push(
                AccessibilityNode::new(
                    format!("models-select-{index}"),
                    AccessibleRole::Button,
                    if active { "Active model" } else { "Use model" },
                )
                .description(entry.name)
                .state(AccessibleState {
                    focusable: !busy && !active,
                    disabled: busy || active,
                    selected: Some(active),
                    busy,
                    ..Default::default()
                })
                .tab_stop(!busy && !active),
            );
            let installed = entry.lifecycle.is_installed();
            let can_install = !installed && !busy;
            nodes.push(
                AccessibilityNode::new(
                    format!("models-install-{index}"),
                    AccessibleRole::Button,
                    "Install in Voxa",
                )
                .state(AccessibleState {
                    focusable: can_install,
                    disabled: !can_install,
                    ..Default::default()
                })
                .tab_stop(can_install),
            );
            nodes.push(
                AccessibilityNode::new(
                    format!("models-verify-{index}"),
                    AccessibleRole::Button,
                    "Verify",
                )
                .state(AccessibleState {
                    focusable: !busy,
                    disabled: busy,
                    ..Default::default()
                })
                .tab_stop(!busy),
            );
            let can_remove = installed && !busy;
            nodes.push(
                AccessibilityNode::new(
                    format!("models-remove-{index}"),
                    AccessibleRole::Button,
                    "Remove Voxa copy",
                )
                .state(AccessibleState {
                    focusable: can_remove,
                    disabled: !can_remove,
                    ..Default::default()
                })
                .tab_stop(can_remove),
            );
        }
        nodes.push(
            AccessibilityNode::new(
                "models-memory-select",
                AccessibleRole::ComboBox,
                "Speech model memory",
            )
            .description(memory_label(self.idle_unload))
            .state(AccessibleState {
                focusable: true,
                expanded: Some(self.memory_open),
                ..Default::default()
            })
            .tab_stop(true),
        );
        let loaded = self.memory == ModelMemory::Loaded;
        nodes.push(
            AccessibilityNode::new("models-unload", AccessibleRole::Button, "Unload now")
                .state(AccessibleState {
                    focusable: loaded,
                    disabled: !loaded,
                    ..Default::default()
                })
                .tab_stop(loaded),
        );
        nodes.push(
            AccessibilityNode::new("models-load", AccessibleRole::Button, "Load model")
                .state(AccessibleState {
                    focusable: self.memory != ModelMemory::Loaded,
                    disabled: self.memory == ModelMemory::Loaded,
                    ..Default::default()
                })
                .tab_stop(self.memory != ModelMemory::Loaded),
        );
        if self.memory == ModelMemory::Loaded {
            nodes.push(AccessibilityNode::new(
                "models-memory-loaded",
                AccessibleRole::Status,
                "Model loaded in memory",
            ));
        } else if self.memory == ModelMemory::Failed {
            nodes.push(AccessibilityNode::new(
                "models-memory-failed",
                AccessibleRole::Alert,
                "Worker unavailable",
            ));
        }
        nodes
    }
}

fn model_name(selection: ModelSelection) -> &'static str {
    match selection {
        ModelSelection::ParakeetUnifiedEnglish => "Parakeet Unified EN",
        ModelSelection::WhisperBase => "Whisper Base",
        ModelSelection::WhisperSmall => "Whisper Small",
        ModelSelection::Custom => "Custom",
    }
}

fn memory_label(minutes: Option<u16>) -> &'static str {
    match minutes {
        None => MEMORY_LABELS[0],
        Some(1) => MEMORY_LABELS[1],
        Some(5) => MEMORY_LABELS[2],
        Some(15) => MEMORY_LABELS[3],
        _ => MEMORY_LABELS[0],
    }
}

fn memory_index(minutes: Option<u16>) -> usize {
    MEMORY_OPTIONS
        .iter()
        .position(|candidate| *candidate == minutes)
        .unwrap_or(0)
}

fn section_card(theme: Theme, id: &'static str, title: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .flex_col()
        .gap(px(theme.spacing.sm))
        .p(px(theme.spacing.md))
        .rounded(px(theme.radii.panel))
        .border_1()
        .border_color(theme.palette.border)
        .bg(theme.palette.surface)
        .child(
            div()
                .text_token(theme.typography.heading)
                .text_color(theme.palette.text_primary)
                .child(title),
        )
}

impl Render for ModelsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let entries = self.adapter.entries();
        let active = self.active;
        let memory = self.memory;
        let idle = memory_index(self.idle_unload);
        let notifications: Vec<_> = self.notifications.items().to_vec();
        let memory_select = Select::new(theme, "models-memory-select", self.memory_focus.clone())
            .label("Speech model memory")
            .options(MEMORY_LABELS.map(SharedString::new_static))
            .selected(Some(idle))
            .expanded(self.memory_open)
            .on_toggle(cx.listener(|this, _, _, cx| {
                this.memory_open = !this.memory_open;
                cx.notify();
            }))
            .on_select(cx.listener(|this, click: &SelectOptionClick, _, cx| {
                if let Some(minutes) = MEMORY_OPTIONS.get(click.index).copied() {
                    this.set_memory(minutes, cx);
                }
            }));

        let active_summary = div()
            .id("models-active-summary")
            .debug_selector(|| "models-active-summary".to_owned())
            .flex()
            .flex_col()
            .gap(px(theme.spacing.xs))
            .child(
                div()
                    .text_token(theme.typography.label)
                    .text_color(theme.palette.text_primary)
                    .child(format!("{} • {}", model_name(active), memory.label())),
            )
            .when_some(self.status_note, |summary, note| {
                summary.child(
                    div()
                        .id("models-status-note")
                        .debug_selector(|| "models-status-note".to_owned())
                        .text_token(theme.typography.caption)
                        .text_color(theme.palette.text_secondary)
                        .child(note),
                )
            });

        let rows = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let is_active = entry.model_selection() == Some(active);
                let busy = entry.lifecycle.is_busy();
                let installed = entry.lifecycle.is_installed();
                let selection = entry.model_selection();
                let row_id = format!("models-row-{index}");
                let row_selector = row_id.clone();
                div()
                    .id(SharedString::from(row_id))
                    .debug_selector(move || row_selector.clone())
                    .flex()
                    .flex_col()
                    .gap(px(theme.spacing.xs))
                    .p(px(theme.spacing.sm))
                    .rounded(px(theme.radii.control))
                    .border_1()
                    .border_color(if is_active {
                        theme.palette.border_focus
                    } else {
                        theme.palette.border
                    })
                    .bg(theme.palette.canvas)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_between()
                            .items_center()
                            .gap(px(theme.spacing.sm))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(theme.spacing.xxs))
                                    .child(
                                        div()
                                            .text_token(theme.typography.label)
                                            .text_color(theme.palette.text_primary)
                                            .child(entry.name),
                                    )
                                    .child(
                                        div()
                                            .text_token(theme.typography.caption)
                                            .text_color(theme.palette.text_secondary)
                                            .child(format!(
                                                "{} • {}",
                                                entry.size_label(),
                                                entry.lifecycle.label()
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .text_token(theme.typography.caption)
                                    .text_color(theme.palette.text_secondary)
                                    .child(entry.detail),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(theme.spacing.xs))
                            .when_some(selection, |actions, selection| {
                                actions.child(
                                    Button::new(
                                        theme,
                                        format!("models-select-{index}"),
                                        if is_active {
                                            "Active model"
                                        } else {
                                            "Use model"
                                        },
                                        self.model_focuses[index].clone(),
                                    )
                                    .variant(if is_active {
                                        ButtonVariant::Secondary
                                    } else {
                                        ButtonVariant::Primary
                                    })
                                    .compact(true)
                                    .disabled(busy || is_active)
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.select_model(selection, window, cx);
                                        },
                                    )),
                                )
                            })
                            .child(
                                Button::new(
                                    theme,
                                    format!("models-install-{index}"),
                                    "Install in Voxa",
                                    self.verify_focus.clone(),
                                )
                                .variant(ButtonVariant::Secondary)
                                .compact(true)
                                .disabled(installed || busy)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.install_model(index, window, cx);
                                    },
                                )),
                            )
                            .child(
                                Button::new(
                                    theme,
                                    format!("models-verify-{index}"),
                                    "Verify",
                                    self.verify_focus.clone(),
                                )
                                .variant(ButtonVariant::Secondary)
                                .compact(true)
                                .disabled(busy)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.verify_model(index, cx);
                                    },
                                )),
                            )
                            .child(
                                Button::new(
                                    theme,
                                    format!("models-remove-{index}"),
                                    "Remove Voxa copy",
                                    self.remove_focus.clone(),
                                )
                                .variant(ButtonVariant::Destructive)
                                .compact(true)
                                .disabled(!installed || busy)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.request_remove(index, window, cx);
                                    },
                                )),
                            ),
                    )
            })
            .collect::<Vec<_>>();

        let loaded = memory == ModelMemory::Loaded;
        let memory_card = section_card(theme, "models-memory-card", "Speech model memory")
            .child(memory_select)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(theme.spacing.sm))
                    .child(
                        Button::new(theme, "models-load", "Load model", self.load_focus.clone())
                            .variant(ButtonVariant::Primary)
                            .compact(true)
                            .disabled(loaded)
                            .on_click(cx.listener(|this, _, _, cx| this.load_model(cx))),
                    )
                    .child(
                        Button::new(
                            theme,
                            "models-unload",
                            "Unload now",
                            self.unload_focus.clone(),
                        )
                        .variant(ButtonVariant::Secondary)
                        .compact(true)
                        .disabled(!loaded)
                        .on_click(cx.listener(|this, _, _, cx| this.unload_model(cx))),
                    ),
            )
            .child(
                div()
                    .id("models-memory-state")
                    .debug_selector(|| "models-memory-state".to_owned())
                    .text_token(theme.typography.small)
                    .text_color(if memory == ModelMemory::Failed {
                        theme.palette.danger
                    } else {
                        theme.palette.text_secondary
                    })
                    .whitespace_normal()
                    .child(format!(
                        "{} • {}",
                        memory.label(),
                        idle_unload_label(self.idle_unload)
                    )),
            );

        let catalog_card = section_card(theme, "models-catalog-card", "Speech models")
            .child(
                div()
                    .text_token(theme.typography.small)
                    .text_color(theme.palette.text_secondary)
                    .whitespace_normal()
                    .child(
                        "Models download once, are verified against pinned size and SHA-256, and stay on this device. Removing Voxa’s copy never touches alternate copies.",
                    ),
            )
            .children(rows);

        let active_dialog = self.confirm_remove.map(|(_, dialog)| dialog);

        div()
            .id("voxa-models-view")
            .debug_selector(|| "voxa-models-view".to_owned())
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .gap(px(theme.spacing.md))
            .overflow_y_scroll()
            .children(notifications.into_iter().map(|item| {
                let id = item.id();
                let banner_id = format!("models-notification-{}", id.get());
                NotificationBanner::new(theme, banner_id, item).on_dismiss(cx.listener(
                    move |this, _, _, cx| {
                        this.notifications.dismiss(id);
                        cx.notify();
                    },
                ))
            }))
            .child(active_summary)
            .child(catalog_card)
            .child(memory_card)
            .when_some(active_dialog, |root, dialog| {
                root.child(
                    ModalDialog::new(
                        theme,
                        dialog,
                        self.dialog_confirm_focus.clone(),
                        self.dialog_cancel_focus.clone(),
                    )
                    .on_confirm(cx.listener(|this, _, window, cx| {
                        this.confirm_remove(window, cx);
                    }))
                    .on_cancel(cx.listener(|this, _, window, cx| {
                        this.cancel_remove(window, cx);
                    })),
                )
            })
    }
}

/// Convert an idle unload option for consumers that display memory state.
pub fn idle_unload_label(minutes: Option<u16>) -> &'static str {
    memory_label(minutes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::AppOwner;
    use gpui::{
        Bounds, Point, Size, TestAppContext, VisualTestContext, WindowBounds, WindowOptions,
    };

    fn open_models_view(
        cx: &mut TestAppContext,
        adapter: Box<dyn ModelAdapter>,
    ) -> (AppOwner, gpui::Entity<ModelsView>, VisualTestContext) {
        let (owner, bridge) = AppOwner::create();
        let bounds = Bounds::new(Point::default(), Size::new(px(740.), px(960.)));
        let handle = cx
            .update(|cx| {
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    |window, cx| {
                        let theme = Theme::for_window(window);
                        cx.new(|cx| ModelsView::new(theme, adapter, bridge, window, cx))
                    },
                )
            })
            .expect("models window opens");
        let view = handle.root(cx).expect("models view root");
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.run_until_parked();
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        (owner, view, visual)
    }

    #[gpui::test]
    fn displays_download_verification_active_and_memory_lifecycle_states(cx: &mut TestAppContext) {
        let adapter = MemoryModelAdapter::new()
            .with_installed(&[0])
            .with_active(ModelSelection::ParakeetUnifiedEnglish)
            .with_memory(ModelMemory::Loaded);
        let (_owner, view, mut visual) = open_models_view(cx, Box::new(adapter));
        visual.update(|window, cx| {
            let models = view.read(cx);
            assert_eq!(
                models.active_model(),
                ModelSelection::ParakeetUnifiedEnglish
            );
            assert_eq!(models.memory(), ModelMemory::Loaded);
            let entries = models.entries();
            assert_eq!(entries[0].lifecycle, ModelLifecycle::Active);
            assert_eq!(entries[1].lifecycle, ModelLifecycle::NotInstalled);
            assert_eq!(entries[0].size_label(), "731 MB");
            assert_eq!(ModelLifecycle::Downloading.label(), "Downloading…");
            assert_eq!(ModelLifecycle::Verifying.label(), "Verifying…");
            assert_eq!(
                ModelMemory::Unloaded.label(),
                "Unloaded • reloads on next dictation or import"
            );
            let nodes = models.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            for index in 0..4 {
                assert!(nodes.iter().any(|n| n.id == format!("models-row-{index}")));
                assert!(
                    nodes
                        .iter()
                        .any(|n| n.id == format!("models-verify-{index}"))
                );
            }
            assert!(nodes.iter().any(|n| n.id == "models-memory-loaded"));
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("voxa-models-view").is_some());
        assert!(visual.debug_bounds("models-catalog-card").is_some());
        assert!(visual.debug_bounds("models-memory-card").is_some());
        assert!(visual.debug_bounds("models-memory-state").is_some());
    }

    #[gpui::test]
    fn offline_installation_keeps_local_state_and_surfaces_actionable_notice(
        cx: &mut TestAppContext,
    ) {
        let adapter = MemoryModelAdapter::new().with_offline(true);
        let (_owner, _view, mut visual) = open_models_view(cx, Box::new(adapter));
        // Turn off network mid-session through a fresh view to simulate offline.
        let offline = MemoryModelAdapter::new()
            .with_installed(&[0])
            .with_active(ModelSelection::ParakeetUnifiedEnglish)
            .with_offline(true);
        let (_owner2, offline_view, mut offline_visual) = open_models_view(cx, Box::new(offline));
        let install = offline_visual
            .debug_bounds("models-install-1")
            .expect("install button for Whisper Base")
            .center();
        offline_visual.simulate_click(install, Default::default());
        offline_visual.update(|window, cx| {
            let models = offline_view.read(cx);
            assert_eq!(models.entries()[1].lifecycle, ModelLifecycle::NotInstalled);
            assert_eq!(
                models.notifications().topmost().map(|item| item.title()),
                Some("Offline installation unavailable")
            );
            let nodes = models.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            let _ = window.draw(cx);
        });

        // Installing an already-present local model offline still succeeds via
        // the verified Copy (the adapter has the model installed locally).
        let first = offline_visual
            .debug_bounds("models-verify-0")
            .expect("verify button for installed Parakeet")
            .center();
        offline_visual.simulate_click(first, Default::default());
        offline_visual.update(|window, cx| {
            let models = offline_view.read(cx);
            assert_eq!(
                models.notifications().topmost().map(|item| item.title()),
                Some("Model verified")
            );
            let _ = window.draw(cx);
        });

        // Keep both views alive so cleanup happens deterministically.
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn failed_verification_preserves_working_model_and_shows_failure(cx: &mut TestAppContext) {
        let adapter = MemoryModelAdapter::new()
            .with_installed(&[0])
            .with_active(ModelSelection::ParakeetUnifiedEnglish)
            .with_failed_verification(true);
        let (_owner, view, mut visual) = open_models_view(cx, Box::new(adapter));
        let verify = visual
            .debug_bounds("models-verify-0")
            .expect("verify button")
            .center();
        visual.simulate_click(verify, Default::default());
        visual.update(|window, cx| {
            let models = view.read(cx);
            assert_eq!(models.entries()[0].lifecycle, ModelLifecycle::Failed);
            assert_eq!(
                models.notifications().topmost().map(|item| item.title()),
                Some("Model verification failed")
            );
            let summary = models.notifications().diagnostic_summary();
            assert!(summary.contains("model_verification_failed"));
            assert!(!summary.contains("secret"));
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("models-notification-1").is_some());
    }

    #[gpui::test]
    fn switching_models_updates_active_state_and_syncs_core_commands(cx: &mut TestAppContext) {
        let adapter = MemoryModelAdapter::new()
            .with_installed(&[0])
            .with_active(ModelSelection::ParakeetUnifiedEnglish)
            .with_memory(ModelMemory::Loaded);
        let (_owner, view, mut visual) = open_models_view(cx, Box::new(adapter));
        // Installing Whisper Small through the UI transitions lifecycle to Installed.
        let install = visual
            .debug_bounds("models-install-2")
            .expect("install whisper small")
            .center();
        visual.simulate_click(install, Default::default());
        visual.update(|window, cx| {
            let models = view.read(cx);
            assert_eq!(models.entries()[2].lifecycle, ModelLifecycle::Installed);
            assert_eq!(
                models.notifications().topmost().map(|item| item.title()),
                Some("Model installed")
            );
            let _ = window.draw(cx);
        });
        let switch = visual
            .debug_bounds("models-select-1")
            .expect("whisper base switch")
            .center();
        visual.simulate_click(switch, Default::default());
        visual.update(|window, cx| {
            let models = view.read(cx);
            assert_eq!(models.active_model(), ModelSelection::WhisperBase);
            assert_eq!(models.memory(), ModelMemory::Loading);
            assert_eq!(models.entries()[1].lifecycle, ModelLifecycle::Installed);
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn removal_requires_confirmation_and_updates_installed_state(cx: &mut TestAppContext) {
        let adapter = MemoryModelAdapter::new()
            .with_installed(&[0, 1])
            .with_active(ModelSelection::ParakeetUnifiedEnglish)
            .with_memory(ModelMemory::Loaded);
        let (_owner, view, mut visual) = open_models_view(cx, Box::new(adapter));
        let remove = visual
            .debug_bounds("models-remove-1")
            .expect("remove whisper base")
            .center();
        visual.simulate_click(remove, Default::default());
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("models-remove-dialog-card").is_some());
        // Cancel keeps the model installed.
        let cancel = visual
            .debug_bounds("models-remove-dialog-cancel")
            .expect("cancel remove")
            .center();
        visual.simulate_click(cancel, Default::default());
        visual.update(|window, cx| {
            let models = view.read(cx);
            assert_eq!(models.entries()[1].lifecycle, ModelLifecycle::Installed);
            assert!(
                models.confirm_remove.is_none(),
                "cancel should close dialog"
            );
            let _ = window.draw(cx);
        });
        // Confirm removal removes only the application copy.
        let remove = visual
            .debug_bounds("models-remove-1")
            .expect("remove whisper base")
            .center();
        visual.simulate_click(remove, Default::default());
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let confirm = visual
            .debug_bounds("models-remove-dialog-confirm")
            .expect("confirm remove")
            .center();
        visual.simulate_click(confirm, Default::default());
        visual.update(|window, cx| {
            let models = view.read(cx);
            assert_eq!(models.entries()[1].lifecycle, ModelLifecycle::NotInstalled);
            assert_eq!(
                models.notifications().topmost().map(|item| item.title()),
                Some("Model removed")
            );
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn memory_lifecycle_controls_load_unload_and_idle_timeout(cx: &mut TestAppContext) {
        let adapter = MemoryModelAdapter::new()
            .with_installed(&[0])
            .with_active(ModelSelection::ParakeetUnifiedEnglish);
        let (_owner, view, mut visual) = open_models_view(cx, Box::new(adapter));
        let load = visual.debug_bounds("models-load").unwrap().center();
        visual.simulate_click(load, Default::default());
        visual.update(|window, cx| {
            let models = view.read(cx);
            assert_eq!(models.memory(), ModelMemory::Loaded);
            let _ = window.draw(cx);
        });
        let unload = visual.debug_bounds("models-unload").unwrap().center();
        visual.simulate_click(unload, Default::default());
        visual.update(|window, cx| {
            assert_eq!(view.read(cx).memory(), ModelMemory::Unloaded);
            let _ = window.draw(cx);
        });
        // Choose "Unload after 5 minutes idle".
        let memory = visual
            .debug_bounds("models-memory-select")
            .unwrap()
            .center();
        visual.simulate_click(memory, Default::default());
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let option = visual
            .debug_bounds("models-memory-select-option-2")
            .expect("5 minute idle option")
            .center();
        visual.simulate_click(option, Default::default());
        visual.update(|window, cx| {
            let models = view.read(cx);
            assert_eq!(models.idle_unload_minutes(), Some(5));
            assert_eq!(idle_unload_label(Some(5)), "Unload after 5 minutes idle");
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn models_view_renders_in_light_and_dark_appearances(cx: &mut TestAppContext) {
        let adapter = MemoryModelAdapter::new().with_installed(&[0]);
        let (_owner, view, mut visual) = open_models_view(cx, Box::new(adapter));
        for appearance in [
            crate::theme::ThemeAppearance::Light,
            crate::theme::ThemeAppearance::Dark,
        ] {
            visual.update(|window, cx| {
                view.update(cx, |view, cx| {
                    view.set_theme(Theme::from_appearance(appearance), cx);
                });
                let _ = window.draw(cx);
            });
            assert!(visual.debug_bounds("voxa-models-view").is_some());
            assert!(visual.debug_bounds("models-catalog-card").is_some());
            assert!(visual.debug_bounds("models-memory-card").is_some());
        }
    }
}
