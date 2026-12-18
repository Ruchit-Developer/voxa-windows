use super::{Frame, engine, tagger};
use anyhow::{Result, ensure};
use std::ffi::{CStr, c_char, c_void};
use transcribe_cpp::Session;
unsafe extern "C" {
    fn audio_open(path: *const c_char) -> *mut c_void;
    fn audio_read(reader: *mut c_void, buffer: *mut i16, count: u32) -> i32;
    fn audio_close(reader: *mut c_void);
    fn import_cancelled() -> bool;
}
pub struct Reader(*mut c_void);
impl Reader {
    pub fn open(path: &CStr) -> Result<Self> {
        let reader = Self(unsafe { audio_open(path.as_ptr()) });
        ensure!(!reader.0.is_null(), "Cannot decode this file");
        Ok(reader)
    }
    pub fn read(&mut self, samples: &mut [i16]) -> Result<usize> {
        let n = unsafe { audio_read(self.0, samples.as_mut_ptr(), samples.len() as u32) };
        ensure!(n >= 0, "Audio decoding failed");
        Ok(n as usize)
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        unsafe { audio_close(self.0) }
    }
}
pub struct Output {
    pub raw: String,
    pub cleaned: String,
    pub seconds: f64,
    pub language: String,
}
// Bound decoded PCM independently of file length. Cut near a pause in the
// last five seconds of each minute, carrying every remaining sample forward.
fn boundary(samples: &[i16]) -> usize {
    let start = samples.len() - 5 * 16000;
    let quiet = samples[start..]
        .as_chunks::<1600>()
        .0
        .iter()
        .enumerate()
        .min_by_key(|(_, block)| block.iter().map(|v| v.unsigned_abs() as u64).sum::<u64>())
        .unwrap()
        .0;
    start + quiet * 1600 + 800
}
pub fn run(
    path: &CStr,
    session: &mut Session,
    index: usize,
    lang: &str,
    tagger: Option<&tagger::Tagger>,
    options: &tagger::Options,
) -> Result<Output> {
    let mut reader = Reader::open(path)?;
    let mut buffer = vec![0i16; 60 * 16000];
    let mut used = 0;
    let mut total = 0usize;
    let mut raw = Vec::new();
    let mut cleaned = Vec::new();
    let mut language = lang.to_owned();
    loop {
        ensure!(!unsafe { import_cancelled() }, "Cancelled");
        let n = reader.read(&mut buffer[used..])?;
        total += n;
        used += n;
        if n > 0 && used < buffer.len() {
            continue;
        }
        let end = if n == 0 { used } else { boundary(&buffer) };
        if end >= 1600 && buffer[..end].iter().any(|v| v.unsigned_abs() > 16) {
            let frames = buffer[..end].chunks(640).map(|b| {
                let mut f = Frame {
                    data: [0; 640],
                    len: b.len(),
                };
                f.data[..b.len()].copy_from_slice(b);
                f
            });
            match engine::recognize(session, index, lang, frames, |_| {}) {
                Ok(speech) => {
                    if language.is_empty() {
                        language = speech.language.clone()
                    } else if language != speech.language {
                        language = "mixed".into()
                    }
                    cleaned.push(if speech.language == "en" {
                        tagger::process(tagger, &speech.text, options).0
                    } else {
                        speech.text.clone()
                    });
                    raw.push(speech.text);
                }
                Err(e) if e.to_string() == "No speech detected" => {}
                Err(e) => return Err(e),
            }
        }
        if n == 0 {
            break;
        }
        buffer.copy_within(end..used, 0);
        used -= end;
    }
    ensure!(!unsafe { import_cancelled() }, "Cancelled");
    ensure!(!raw.is_empty(), "No speech detected");
    Ok(Output {
        raw: raw.join("\n"),
        cleaned: cleaned.join("\n"),
        language,
        seconds: total as f64 / 16000.,
    })
}

#[test]
fn splits_inside_pause() {
    let mut audio = vec![500; 960000];
    audio[900800..902400].fill(0);
    assert_eq!(boundary(&audio), 901600);
}
