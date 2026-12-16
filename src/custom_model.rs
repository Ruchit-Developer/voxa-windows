// Use the same GGUF metadata reader linked by transcribe.cpp. A null tensor
// context parses the directory without allocating weights or a GPU session.
use anyhow::{Context, Result, ensure};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    path::Path,
};
use transcribe_cpp::{Model, Session};

#[repr(C)]
struct Params {
    no_alloc: bool,
    ctx: *mut *mut c_void,
}
type Handle = *mut c_void;
unsafe extern "C" {
    fn gguf_init_from_file(path: *const c_char, params: Params) -> Handle;
    fn gguf_free(ctx: Handle);
    fn gguf_find_key(ctx: Handle, key: *const c_char) -> i64;
    fn gguf_get_kv_type(ctx: Handle, id: i64) -> i32;
    fn gguf_get_val_str(ctx: Handle, id: i64) -> *const c_char;
    fn gguf_get_n_tensors(ctx: Handle) -> i64;
    fn gguf_get_data_offset(ctx: Handle) -> usize;
    fn gguf_get_tensor_offset(ctx: Handle, id: i64) -> usize;
    fn gguf_get_tensor_size(ctx: Handle, id: i64) -> usize;
}
struct Directory(Handle);
impl Drop for Directory {
    fn drop(&mut self) {
        unsafe { gguf_free(self.0) }
    }
}
fn validate(path: &Path) -> Result<()> {
    let file = path
        .metadata()
        .context("GGUF unavailable · Check the file location")?;
    ensure!(file.is_file() && file.len() >= 24, "Invalid GGUF file");
    let name = CString::new(path.as_os_str().as_encoded_bytes())?;
    // SAFETY: the directory owns a non-null handle until the end of this
    // scope. Check key types and indices before using GGUF's typed getters.
    unsafe {
        let ctx = gguf_init_from_file(
            name.as_ptr(),
            Params {
                no_alloc: true,
                ctx: std::ptr::null_mut(),
            },
        );
        ensure!(!ctx.is_null(), "Invalid GGUF header or tensor directory");
        let _directory = Directory(ctx);
        let key = gguf_find_key(ctx, c"general.architecture".as_ptr());
        const STRING: i32 = 8;
        ensure!(
            key >= 0 && gguf_get_kv_type(ctx, key) == STRING,
            "Missing GGUF architecture"
        );
        let arch = CStr::from_ptr(gguf_get_val_str(ctx, key)).to_bytes();
        ensure!(
            matches!(arch, b"parakeet" | b"whisper"),
            "Unsupported GGUF · Choose Parakeet or Whisper"
        );
        let count = gguf_get_n_tensors(ctx);
        ensure!(count > 0, "GGUF has no speech weights");
        let offset = gguf_get_data_offset(ctx);
        for i in 0..count {
            let end = offset
                .checked_add(gguf_get_tensor_offset(ctx, i))
                .and_then(|n| n.checked_add(gguf_get_tensor_size(ctx, i)));
            ensure!(
                end.is_some_and(|n| n as u64 <= file.len()),
                "Incomplete GGUF weights"
            );
        }
    }
    Ok(())
}

pub fn load(path: &Path) -> Result<Session> {
    validate(path)?;
    let model = Model::load(path).context("Incompatible GGUF weights or backend")?;
    ensure!(
        model.capabilities()?.native_sample_rate == 16000,
        "Expected a 16 kHz speech model"
    );
    model
        .session()
        .context("GGUF cannot run speech recognition")
}

#[test]
fn reject_incompatible_files_without_changing_them() {
    let path = std::env::temp_dir().join(format!("voxa-invalid-{}.gguf", std::process::id()));
    let mut data = b"GGUF".to_vec();
    data.extend(3u32.to_le_bytes());
    data.extend(0u64.to_le_bytes());
    data.extend(1u64.to_le_bytes());
    data.extend(20u64.to_le_bytes());
    data.extend(b"general.architecture");
    data.extend(8u32.to_le_bytes());
    data.extend(5u64.to_le_bytes());
    data.extend(b"llama");
    data.resize(96, 0);
    std::fs::write(&path, &data).unwrap();
    assert!(
        validate(&path)
            .unwrap_err()
            .to_string()
            .contains("Unsupported")
    );
    assert_eq!(std::fs::read(&path).unwrap(), data);
    std::fs::write(&path, b"invalid").unwrap();
    assert!(validate(&path).is_err());
    std::fs::remove_file(&path).unwrap();
    assert!(validate(&path).is_err());
}
