// Trusted user scripts only. Keep this work on the transcription worker and
// pass both source and transcript through a pipe, never command arguments.
use std::{
    ffi::{CStr, c_char},
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const LIMIT: usize = 65536;
const RUNNER: &str = include_str!("transform.js");

#[derive(Debug, PartialEq)]
#[repr(i32)]
enum Failure {
    Runtime = -1,
    Invalid = -2,
    Timeout = -3,
}

fn transform(source: &str, text: &str) -> Result<String, Failure> {
    if source.trim().is_empty() || source.len() > 8192 || text.len() > LIMIT {
        return Err(Failure::Invalid);
    }
    let node = ["/opt/homebrew/bin/node", "/usr/local/bin/node"]
        .into_iter()
        .find(|path| Path::new(path).is_file())
        .ok_or(Failure::Runtime)?;
    let payload = serde_json::to_vec(&(source, text)).map_err(|_| Failure::Invalid)?;
    let deadline = Instant::now() + Duration::from_millis(1500);
    let mut child = Command::new(node)
        .env_clear()
        .current_dir("/")
        .args([
            "--permission",
            "--no-addons",
            "--disable-proto=throw",
            "--disallow-code-generation-from-strings",
            "--max-old-space-size=48",
            "-e",
            RUNNER,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Failure::Runtime)?;
    // Drain and feed concurrently so a full pipe cannot defeat the deadline.
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let writer = thread::spawn(move || stdin.write_all(&payload));
    let reader = thread::spawn(move || {
        let mut data = Vec::new();
        stdout
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut data)
            .map(|_| data)
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(if result.is_err() {
                    Failure::Runtime
                } else {
                    Failure::Timeout
                });
            }
        }
    };
    let sent = writer.join();
    let received = reader.join();
    match status?.code() {
        Some(0) => {}
        Some(2) => return Err(Failure::Runtime),
        Some(4) => return Err(Failure::Timeout),
        _ => return Err(Failure::Invalid),
    }
    sent.map_err(|_| Failure::Runtime)?
        .map_err(|_| Failure::Runtime)?;
    let data = received
        .map_err(|_| Failure::Runtime)?
        .map_err(|_| Failure::Runtime)?;
    let result = String::from_utf8(data).map_err(|_| Failure::Invalid)?;
    if result.len() > LIMIT || result.trim().is_empty() || result.contains('\0') {
        return Err(Failure::Invalid);
    }
    Ok(result)
}

// The caller owns the result buffer. Return a byte count or a negative code.
#[unsafe(no_mangle)]
unsafe extern "C" fn run_typescript(
    source: *const c_char,
    text: *const c_char,
    output: *mut u8,
    size: usize,
) -> i32 {
    let (Ok(source), Ok(text)) = (
        unsafe { CStr::from_ptr(source) }.to_str(),
        unsafe { CStr::from_ptr(text) }.to_str(),
    ) else {
        return Failure::Invalid as i32;
    };
    match transform(source, text) {
        Ok(value) if value.len() <= size => {
            unsafe { std::ptr::copy_nonoverlapping(value.as_ptr(), output, value.len()) };
            value.len() as i32
        }
        Ok(_) => Failure::Invalid as i32,
        Err(code) => code as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn enforce_input_limits_before_launch() {
        assert_eq!(transform("", "hello"), Err(Failure::Invalid));
        assert_eq!(
            transform("x", &"a".repeat(LIMIT + 1)),
            Err(Failure::Invalid)
        );
        assert_eq!(transform(&"a".repeat(8193), "hello"), Err(Failure::Invalid));
    }

    #[test]
    #[ignore = "requires local Node 26+"]
    fn typescript_runtime() {
        let run = |body: &str| {
            transform(
                &format!("function transform(text:string):string {{ {body} }}"),
                "héllo\n世界",
            )
        };
        assert_eq!(run("return text.toUpperCase()").unwrap(), "HÉLLO\n世界");
        assert_eq!(run("while(true) {}"), Err(Failure::Timeout));
        for body in [
            "return 42",
            "throw Error()",
            "return ' '",
            "return 'x'.repeat(65537)",
            "return process.env.HOME",
            "return require('fs')",
            "return fetch('')",
            "invalid ! syntax",
        ] {
            assert_eq!(run(body), Err(Failure::Invalid), "{body}");
        }
        let max = "a".repeat(LIMIT);
        assert_eq!(
            transform("const transform=(s:string)=>s", &max).unwrap(),
            max
        );
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires local Node 26+"]
fn typescript_workflow() {
    use serde_json::json;
    use std::ffi::CString;
    // Exercise the actual worker -> AppKit -> Rust -> Node round trip.
    let run = |source: &str, enabled: bool, steps: &[&str], paused: bool| {
        let flow = json!({
            "base":0,"script":source,"scriptEnabled":enabled,"steps":steps,
            "disabledSteps":if paused {vec!["dictionary","style","typescript"]} else {vec!["dictionary","style"]},
            "format":"prefix {text}"
        });
        let mut flags = 0;
        let snapshot = CString::new(flow.to_string()).unwrap();
        let text = crate::take_string(unsafe {
            crate::run_workflow(c"sample".as_ptr(), snapshot.as_ptr(), false, &mut flags)
        })
        .unwrap()
        .into_string()
        .unwrap();
        (text, flags)
    };
    let script = "function transform(text: string): string {return text.toUpperCase()}";
    let first = ["typescript", "template"];
    assert_eq!(
        run(script, false, &first, false),
        ("prefix sample".into(), 1)
    );
    assert_eq!(run(script, true, &first, true), ("prefix sample".into(), 1));
    assert_eq!(
        run(script, true, &first, false),
        ("prefix SAMPLE".into(), 9)
    );
    assert_eq!(
        run(script, true, &["template", "typescript"], false),
        ("PREFIX SAMPLE".into(), 9)
    );
    assert_eq!(
        run("function transform(){throw Error()}", true, &first, false),
        ("prefix sample".into(), 33)
    );
    assert_eq!(
        run("function transform(){while(true){}}", true, &first, false),
        ("prefix sample".into(), 65)
    );
}
