// Exercise the local spoken-command passes without loading the speech model.
#[path = "../../src/tagger/spoken_formatting.rs"]
mod spoken_formatting;
#[path = "../../src/tagger/spoken_symbols.rs"]
mod spoken_symbols;

use std::ffi::{CStr, c_char};

#[unsafe(no_mangle)]
unsafe extern "C" fn tear_spoken(input: *const c_char, out: *mut u8, capacity: usize) -> usize {
    let text = unsafe { CStr::from_ptr(input) }.to_str().unwrap();
    let result = spoken_formatting::apply(&spoken_symbols::apply(text, "en"));
    if result.len() <= capacity {
        unsafe { result.as_ptr().copy_to_nonoverlapping(out, result.len()) };
    }
    result.len()
}
