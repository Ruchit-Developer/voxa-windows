//! Submit Ctrl-V as one serial SendInput batch.
#![cfg(any(target_os = "windows", test))]
use voxa_platform::Unavailable;
#[cfg(target_os = "windows")]
use voxa_platform::insertion::{InsertionFacility, PasteGesture};

const CONTROL: u16 = 0x11;
const V: u16 = 0x56;
const KEY_UP: u32 = 2;

// Win32 INPUT with the KEYBDINPUT arm active. Its union's largest arm
// (MOUSEINPUT) has two additional 32-bit words before dwExtraInfo.
#[repr(C)]
struct Input {
    kind: u32,
    keyboard: Keyboard,
    unused: [u32; 2],
}

#[repr(C)]
struct Keyboard {
    key: u16,
    scan: u16,
    flags: u32,
    time: u32,
    extra_info: usize,
}

const _: () = {
    assert!(
        size_of::<Input>()
            == if cfg!(target_pointer_width = "64") {
                40
            } else {
                28
            }
    );
    assert!(std::mem::offset_of!(Input, keyboard) == size_of::<usize>());
};

impl Input {
    fn key(key: u16, flags: u32) -> Self {
        Self {
            kind: 1, // INPUT_KEYBOARD
            keyboard: Keyboard {
                key,
                scan: 0,
                flags,
                time: 0,
                extra_info: 0,
            },
            unused: [0; 2],
        }
    }
}

#[cfg(target_os = "windows")]
#[link(name = "user32")]
unsafe extern "system" {
    fn SendInput(count: u32, inputs: *const Input, size: i32) -> u32;
}

fn paste(
    mut send: impl FnMut(&[Input]) -> u32,
    still_current: &mut dyn FnMut() -> bool,
) -> Result<(), Unavailable> {
    let batch = [
        Input::key(CONTROL, 0),
        Input::key(V, 0),
        Input::key(V, KEY_UP),
        Input::key(CONTROL, KEY_UP),
    ];
    if !still_current() {
        return Err(Unavailable::TemporarilyUnavailable);
    }
    let sent = send(&batch);
    // A partial batch must never re-send a key-down. Release only keys
    // pressed by this batch. After V-down the editor may have pasted, so
    // keep the clipboard lease armed even if releasing keys fails.
    let mut released = sent;
    if sent == 2 {
        released += send(&batch[2..]);
    }
    if matches!(released, 1..=3) {
        // Also release Ctrl independently when both cleanup events failed.
        send(&batch[3..]);
    }
    if sent < 2 {
        return Err(Unavailable::TemporarilyUnavailable);
    }
    Ok(())
}

#[cfg(target_os = "windows")]
pub struct WindowsPaste;

#[cfg(target_os = "windows")]
impl PasteGesture for WindowsPaste {
    fn facility(&self) -> InsertionFacility {
        InsertionFacility::WindowsSendInput
    }

    fn post(&mut self, still_current: &mut dyn FnMut() -> bool) -> Result<(), Unavailable> {
        paste(
            |inputs| {
                // SAFETY: The slice contains at most four ABI-sized INPUTs
                // and remains live through this synchronous, input-only call.
                unsafe {
                    SendInput(
                        inputs.len() as u32,
                        inputs.as_ptr(),
                        size_of::<Input>() as i32,
                    )
                }
            },
            still_current,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_lease_posts_nothing() {
        assert!(paste(|_| panic!("unexpected SendInput"), &mut || false).is_err());
    }

    #[test]
    fn partial_batches_release_only_held_keys_and_never_repeat_v() {
        for count in 0..=4 {
            let mut calls = Vec::new();
            let result = paste(
                |inputs| {
                    calls.push(
                        inputs
                            .iter()
                            .map(|i| (i.keyboard.key, i.keyboard.flags))
                            .collect::<Vec<_>>(),
                    );
                    if calls.len() == 1 {
                        count
                    } else {
                        inputs.len() as u32
                    }
                },
                &mut || true,
            );
            assert_eq!(result.is_ok(), count >= 2);
            assert_eq!(
                calls[0],
                [(CONTROL, 0), (V, 0), (V, KEY_UP), (CONTROL, KEY_UP)]
            );
            match count {
                1 | 3 => assert_eq!(calls[1..], [vec![(CONTROL, KEY_UP)]]),
                2 => assert_eq!(calls[1..], [vec![(V, KEY_UP), (CONTROL, KEY_UP)]]),
                _ => assert_eq!(calls.len(), 1),
            }
        }
    }
}
