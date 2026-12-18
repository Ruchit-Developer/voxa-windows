use crate::process::ChildProcessService;
use gpui::{
    App, Application, Bounds, Context, FocusHandle, KeyBinding, Window, WindowBounds,
    WindowOptions, actions, div, prelude::*, px, rgb, size,
};
use std::{
    cell::RefCell,
    process::{Command, ExitCode},
    rc::Rc,
    time::Duration,
};
use voxa_core::{ApplicationLifecycle, ReopenAction, lifecycle::Services};

actions!(voxa, [CloseWindow, Quit]);

struct PrototypeWindow(FocusHandle);

impl Render for PrototypeWindow {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.0)
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .bg(rgb(0x15212c))
            .text_color(rgb(0xf5fafb))
            .child(div().text_3xl().child("Voxa"))
            .child(
                div()
                    .text_color(rgb(0x87e2ce))
                    .child("Window lifecycle prototype"),
            )
            .child(
                div()
                    .text_sm()
                    .child("⌘W to close   ·   Dock icon to reopen   ·   ⌘Q to quit"),
            )
    }
}

fn open(cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(520.), px(300.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        ..Default::default()
    };
    if cx
        .open_window(options, |window, cx| {
            window.set_window_title("Voxa");
            cx.new(|cx| {
                let focus = cx.focus_handle();
                focus.focus(window);
                PrototypeWindow(focus)
            })
        })
        .is_err()
    {
        eprintln!("Voxa could not open a GPUI window.");
        cx.quit();
    } else {
        cx.activate(true);
    }
}

fn reopen(cx: &mut App, lifecycle: &RefCell<ApplicationLifecycle>) {
    let action = lifecycle.borrow_mut().reopen_window();
    match action {
        ReopenAction::CreateWindow => open(cx),
        ReopenAction::FocusExisting => {
            if let Some(handle) = cx.windows().first() {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
                cx.activate(true);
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
    let app = Application::new();
    let owner = lifecycle.clone();
    app.on_reopen(move |cx| reopen(cx, &owner));
    app.run(move |cx| {
        cx.bind_keys([
            KeyBinding::new("cmd-w", CloseWindow, None),
            KeyBinding::new("cmd-q", Quit, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        let owner = lifecycle.clone();
        cx.on_window_closed(move |cx| {
            if cx.windows().is_empty() {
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
        open(cx);
    });
    ExitCode::SUCCESS
}
