use crate::process::ChildProcessService;
use crate::windows::DesktopWindows;
use gpui::{
    App, Application, Bounds, KeyBinding, WindowBounds, WindowOptions, actions, prelude::*, px,
    size,
};
use std::{
    cell::RefCell,
    process::{Command, ExitCode},
    rc::Rc,
    time::Duration,
};
use voxa_core::{
    ApplicationLifecycle, ReopenAction, lifecycle::Services, overlay::OverlayCapabilities,
};

use crate::{
    bridge::{AppBridge, SnapshotUpdate},
    navigation::{self, Dashboard},
    overlay::OverlayViewState,
    theme::LayoutTokens,
};

actions!(voxa, [Quit]);

fn open(cx: &mut App, bridge: &AppBridge, windows: &RefCell<DesktopWindows>) {
    let layout = LayoutTokens::standard();
    let bounds = Bounds::centered(
        None,
        size(px(layout.dashboard_width), px(layout.dashboard_height)),
        cx,
    );
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(
            px(layout.dashboard_min_width),
            px(layout.dashboard_min_height),
        )),
        ..Default::default()
    };
    let bridge = bridge.clone();
    match cx.open_window(options, move |window, cx| {
        window.set_window_title("Voxa");
        cx.new(|cx| Dashboard::new(bridge, window, cx))
    }) {
        Ok(handle) => {
            windows.borrow_mut().set_dashboard(handle.into());
            cx.activate(true);
        }
        Err(_) => {
            eprintln!("Voxa could not open a GPUI window.");
            cx.quit();
        }
    }
}

fn reopen(
    cx: &mut App,
    lifecycle: &RefCell<ApplicationLifecycle>,
    bridge: &AppBridge,
    windows: &RefCell<DesktopWindows>,
) {
    let action = lifecycle.borrow_mut().reopen_window();
    match action {
        ReopenAction::CreateWindow => open(cx, bridge, windows),
        ReopenAction::FocusExisting => {
            let dashboard = windows.borrow().dashboard();
            if let Some(handle) = dashboard.filter(|handle| cx.windows().contains(handle)) {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
                cx.activate(true);
            } else {
                open(cx, bridge, windows);
            }
        }
        ReopenAction::Ignore => {}
    }
}

pub fn run() -> ExitCode {
    // Start once before the UI loop. The synthetic worker never receives audio.
    let Ok(path) = std::env::current_exe() else {
        return ExitCode::FAILURE;
    };
    let mut command = Command::new(path);
    command.arg("--prototype-child");
    let worker = ChildProcessService::new(command);
    let Ok(services) = Services::start(vec![Box::new(worker)], Duration::from_secs(1)) else {
        eprintln!("Voxa could not start the prototype worker.");
        return ExitCode::FAILURE;
    };
    let lifecycle = Rc::new(RefCell::new(ApplicationLifecycle::new(services)));
    let bridge = match AppBridge::spawn() {
        Ok(bridge) => bridge,
        Err(_) => {
            eprintln!("Voxa could not start the application core.");
            return ExitCode::FAILURE;
        }
    };
    // GPUI 0.2.2 maps WindowKind::PopUp to NSWindowStyleMaskNonactivatingPanel on
    // macOS and supports choosing a display and window bounds.
    let windows = Rc::new(RefCell::new(DesktopWindows::new(
        OverlayCapabilities::non_activating(),
    )));
    let app = Application::new();
    let owner = lifecycle.clone();
    let reopen_bridge = bridge.clone();
    let owner_windows = windows.clone();
    app.on_reopen(move |cx| reopen(cx, &owner, &reopen_bridge, &owner_windows));
    app.run(move |cx| {
        navigation::bind_keys(cx);
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        let owner = lifecycle.clone();
        cx.on_window_closed(move |cx| {
            // The overlay is not the dashboard. Only closing the last
            // dashboard window marks the lifecycle window as closed.
            let dashboard_open = cx
                .windows()
                .iter()
                .any(|handle| handle.downcast::<Dashboard>().is_some());
            if !dashboard_open {
                owner.borrow_mut().close_window();
            }
        })
        .detach();
        cx.on_app_quit(move |cx| {
            // Signal the child synchronously. GPUI allows only 100 ms for
            // the future, so the wait must run on the background executor.
            let pending = lifecycle.borrow_mut().begin_quit();
            cx.background_spawn(async move {
                if let Some(pending) = pending
                    && !pending.wait(Duration::from_millis(80)).is_empty()
                {
                    eprintln!("Voxa could not confirm worker shutdown.");
                }
            })
        })
        .detach();
        let latest_preview: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let overlay_windows = windows.clone();
        let snapshot_preview = latest_preview.clone();
        let subscription = bridge.subscribe_app(cx, move |cx, update| {
            let mut windows = overlay_windows.borrow_mut();
            match update {
                SnapshotUpdate::Snapshot(snapshot) => {
                    let mut state = OverlayViewState::from_snapshot(snapshot);
                    if state.is_active() {
                        state.preview = snapshot_preview.borrow().clone();
                    } else {
                        *snapshot_preview.borrow_mut() = None;
                    }
                    windows.sync_from_app(cx, state);
                }
                SnapshotUpdate::Disconnected => {
                    *snapshot_preview.borrow_mut() = None;
                    windows.close(cx);
                }
            }
        });
        subscription.detach();
        let preview_windows = windows.clone();
        let preview_text = latest_preview;
        let preview_subscription = bridge.subscribe_preview_app(cx, move |cx, preview| {
            let text = preview.text().map(str::to_owned);
            *preview_text.borrow_mut() = text.clone();
            preview_windows.borrow_mut().set_preview(cx, text);
        });
        preview_subscription.detach();
        open(cx, &bridge, &windows);
    });
    ExitCode::SUCCESS
}
