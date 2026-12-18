use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};
use transcribe_cpp::{Model, RunOptions, Session, StreamOptions};

// UI selection only. Never use it as an index into the download catalog.
pub const CUSTOM: usize = 4;

struct Spec {
    name: &'static str,
    bytes: u64,
    hash: &'static str,
    repository: &'static str,
}
const WHISPER: &str = "ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1";
const SPECS: [Spec; 4] = [
    Spec {
        name: "parakeet-unified-en-0.6b-Q8_0.gguf",
        bytes: 731357568,
        hash: "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795",
        repository: "handy-computer/parakeet-unified-en-0.6b-gguf/resolve/7e948f21b7bdbac698d3318db9d350f1096f3b6c",
    },
    Spec {
        name: "ggml-base.bin",
        bytes: 147951465,
        hash: "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
        repository: WHISPER,
    },
    Spec {
        name: "ggml-small.bin",
        bytes: 487601967,
        hash: "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b",
        repository: WHISPER,
    },
    Spec {
        name: "diar_streaming_sortformer_4spk-v2.1-Q8_0.gguf",
        bytes: 139310336,
        hash: "a5dacdc650790266c7a362e54e6bf51952015487edaa606c4e11632bc32442a9",
        repository: "handy-computer/diar_streaming_sortformer_4spk-v2.1-gguf/resolve/60ebab3ef7cae9869be0abcde13360347e96ba03",
    },
];
fn valid(path: &Path, spec: &Spec) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    if file.metadata().map(|m| m.len()).ok() != Some(spec.bytes) {
        return false;
    }
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).is_ok() && format!("{:x}", hash.finalize()) == spec.hash
}

fn support() -> Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("HOME").context("Missing home directory")?)
            .join("Library/Application Support"),
    )
}

pub fn fixture(index: usize) -> Result<Session> {
    let spec = SPECS.get(index).context("Unknown model")?;
    let path = Path::new("target").join(spec.name);
    ensure!(valid(&path, spec), "Bad test fixture");
    Ok(Model::load(path)?.session()?)
}

// Waking on Fn must never trigger a download while audio buffers fill.
pub fn reload(index: usize) -> Result<Session> {
    let spec = &SPECS[index];
    for folder in ["Voxa/models", "hex/models"] {
        let path = support()?.join(folder).join(spec.name);
        if valid(&path, spec) {
            return Ok(Model::load(path)?.session()?);
        }
    }
    anyhow::bail!("Verify the speech model")
}

pub fn remove(index: usize) -> Result<()> {
    let local = support()?.join("Voxa/models").join(SPECS[index].name);
    match fs::remove_file(local) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

unsafe extern "C" {
    fn disk_available(folder: *const std::ffi::c_char) -> u64;
}

pub fn load(index: usize, install: bool, status: impl Fn(&'static str)) -> Result<(Session, bool)> {
    let (path, local) = weights(index, install, &status)?;
    status("Loading speech model");
    Ok((Model::load(path)?.session()?, local))
}

pub fn speakers(download: bool) -> Result<transcribe_cpp::DiarizeSession> {
    let path = if download {
        weights(3, false, &|_| {})?.0
    } else {
        available(3)?
    };
    Ok(Model::load(path)?.diarize_session()?)
}

pub fn available(index: usize) -> Result<PathBuf> {
    let spec = SPECS.get(index).context("Unknown model")?;
    let root = support()?;
    let mut paths = vec![
        root.join("Voxa/models").join(spec.name),
        root.join("hex/models").join(spec.name),
    ];
    if cfg!(debug_assertions) {
        paths.push(fixture_path(spec)?);
    }
    paths
        .into_iter()
        .find(|p| valid(p, spec))
        .context("Model unavailable. Set it up in Voxa first.")
}
fn fixture_path(spec: &Spec) -> Result<PathBuf> {
    Ok(std::env::current_exe()?
        .parent()
        .unwrap()
        .join("../../../../")
        .join(spec.name))
}

fn weights(index: usize, install: bool, status: &impl Fn(&'static str)) -> Result<(PathBuf, bool)> {
    let spec = &SPECS[index];
    let root = support()?;
    let local = root.join("Voxa/models").join(SPECS[index].name);
    let hex = root.join("hex/models").join(SPECS[index].name);
    status("Checking speech model");
    let path = if valid(&local, spec) {
        &local
    } else if !install && valid(&hex, spec) {
        &hex
    } else {
        fs::create_dir_all(local.parent().unwrap())?;
        let folder =
            std::ffi::CString::new(local.parent().unwrap().as_os_str().as_encoded_bytes())?;
        let available = unsafe { disk_available(folder.as_ptr()) };
        ensure!(
            available >= spec.bytes + 1024 * 1024 * 1024,
            "Insufficient disk space"
        );
        let tmp = local.with_extension(format!("{}.part", std::process::id()));
        let url = format!("https://huggingface.co/{}/{}", spec.repository, spec.name);
        // Local development builds can reuse verified test weights on first selection.
        let fixture = fixture_path(spec)?;
        let success = if cfg!(debug_assertions) && valid(&fixture, spec) {
            status("Installing verified model");
            fs::copy(&fixture, &tmp).is_ok()
        } else if install && valid(&hex, spec) {
            status("Copying speech model");
            fs::copy(&hex, &tmp).is_ok()
        } else {
            status("Downloading speech model");
            Command::new("/usr/bin/curl")
                .args([
                    "-q",
                    "-fsSL",
                    "--proto",
                    "=https",
                    "--retry",
                    "2",
                    "--max-time",
                    "1800",
                    "--max-filesize",
                    &spec.bytes.to_string(),
                    "-o",
                ])
                .arg(&tmp)
                .arg(url)
                .status()?
                .success()
        };
        if !success || !valid(&tmp, spec) {
            let _ = fs::remove_file(tmp);
            anyhow::bail!("Model download or checksum failed");
        }
        fs::rename(tmp, &local)?;
        &local
    };
    Ok((path.clone(), path == &local))
}

// Feed at most once per 120 ms of audio, flushing the tail immediately on release.
fn batches(
    frames: impl IntoIterator<Item = super::Frame>,
    mut feed: impl FnMut(&[f32]) -> Result<()>,
) -> Result<(usize, f32)> {
    let mut buffer = [0f32; 1920];
    let mut used = 0;
    let mut samples = 0;
    let mut peak = 0u16;
    for frame in frames {
        for &v in &frame.data[..frame.len] {
            peak = peak.max(v.unsigned_abs());
            buffer[used] = v as f32 / 32768.;
            used += 1;
            if used == buffer.len() {
                feed(&buffer)?;
                used = 0;
            }
        }
        samples += frame.len;
    }
    if used > 0 {
        feed(&buffer[..used])?;
    }
    Ok((samples, peak as f32 / 32768.))
}

fn check_capture(samples: usize, peak: f32) -> Result<()> {
    ensure!(samples > 0, "No mic audio · Check input");
    ensure!(samples >= 1600, "Hold Fn a little longer");
    ensure!(peak > 0., "Mic silent · Check input");
    Ok(())
}

// A bounded, slowly released gain for low-level speech. Never amplify a
// near-silent buffer on its own, and never clip on a sudden loud onset.
fn level_audio(pcm: &mut [f32], gain: &mut f32) {
    let peak = pcm.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let target = if peak < 0.0005 {
        1.
    } else {
        (0.08 / peak).clamp(1., 12.)
    };
    *gain = target.min(*gain * 1.8);
    for sample in pcm {
        *sample *= *gain;
    }
}

fn transcribe(
    session: &mut Session,
    options: &RunOptions,
    frames: impl IntoIterator<Item = super::Frame>,
    mut partial: impl FnMut(String),
) -> Result<String> {
    // Parakeet advertises vocabulary support only for offline runs.
    // Stream previews as usual and retain at most one segment for rescoring.
    let mut stream = session.stream(&RunOptions::default(), &StreamOptions::default())?;
    let mut audio = Vec::new();
    let mut gain = 1.;
    let mut leveled = [0.; 1920];
    let (samples, peak) = batches(frames, |pcm| {
        let block = &mut leveled[..pcm.len()];
        block.copy_from_slice(pcm);
        level_audio(block, &mut gain);
        if !options.vocabulary.is_empty() {
            audio.extend_from_slice(block);
        }
        let update = stream.feed(block)?;
        if update.committed_changed || update.tentative_changed || update.result_changed {
            partial(stream.text().full);
        }
        Ok(())
    })?;
    check_capture(samples, peak)?;
    // Flush decoder context after the real microphone tail.
    stream.feed(&[0.; 3200])?;
    stream.finalize()?;
    let text = stream.text().full.trim().to_owned();
    drop(stream);
    if !audio.is_empty()
        && !text.is_empty()
        && let Ok(result) = session.run(&audio, options)
        && !result.text.trim().is_empty()
    {
        return Ok(result.text.trim().to_owned());
    }
    if text.is_empty() && peak < 0.003 {
        anyhow::bail!("Mic very quiet · Raise input");
    }
    ensure!(!text.is_empty(), "No speech detected");
    Ok(text)
}

pub struct Speech {
    pub text: String,
    pub language: String,
}

pub fn recognize(
    session: &mut Session,
    index: usize,
    language: &str,
    frames: impl IntoIterator<Item = super::Frame>,
    partial: impl FnMut(String),
) -> Result<Speech> {
    decode(session, index, language, &[], frames, partial)
}

fn decode(
    session: &mut Session,
    index: usize,
    language: &str,
    terms: &[String],
    frames: impl IntoIterator<Item = super::Frame>,
    partial: impl FnMut(String),
) -> Result<Speech> {
    let mut options = RunOptions::default();
    if !terms.is_empty()
        && session
            .model()
            .supports(transcribe_cpp::Feature::Vocabulary)
    {
        options.vocabulary = terms.to_vec();
    }
    let caps = (index == CUSTOM)
        .then(|| session.model().capabilities())
        .transpose()?;
    let streaming = index == 0
        || caps.as_ref().is_some_and(|c| {
            c.supports_streaming && c.languages == ["en"] && session.model().arch() == "parakeet"
        });
    if streaming {
        return Ok(Speech {
            text: transcribe(session, &options, frames, partial)?,
            language: "en".into(),
        });
    }
    // Whisper is an offline decoder. Buffer only the bounded recording or file chunk.
    let mut samples = Vec::new();
    let mut gain = 1.;
    let (n, peak) = batches(frames, |block| {
        let start = samples.len();
        samples.extend_from_slice(block);
        level_audio(&mut samples[start..], &mut gain);
        Ok(())
    })?;
    check_capture(n, peak)?;
    ensure!(peak > 0.0005, "Mic very quiet · Raise input");
    let fixed = caps
        .filter(|c| c.languages.len() == 1)
        .and_then(|c| c.languages.into_iter().next());
    options.language = (!language.is_empty() && fixed.is_none()).then(|| language.to_owned());
    let result = session.run(&samples, &options).or_else(|e| {
        if options.vocabulary.is_empty() {
            return Err(e);
        }
        options.vocabulary.clear();
        session.run(&samples, &options)
    })?;
    let text = result.text.trim().to_owned();
    ensure!(!text.is_empty(), "No speech detected");
    Ok(Speech {
        text,
        language: fixed
            .or(options.language)
            .or(result.language)
            .unwrap_or_default(),
    })
}

pub fn smoke(path: &str) -> Result<()> {
    let (mut session, _) = load(0, false, |s| eprintln!("{s}"))?;
    let bytes = fs::read(path)?;
    ensure!(bytes.len() % 2 == 0, "Expected raw mono PCM16");
    let chunks = bytes.chunks(1280).map(|b| {
        let mut frame = super::Frame {
            data: [0; 640],
            len: b.len() / 2,
        };
        for (slot, pair) in frame.data.iter_mut().zip(b.as_chunks::<2>().0) {
            *slot = i16::from_le_bytes(*pair);
        }
        frame
    });
    println!(
        "{}",
        transcribe(&mut session, &RunOptions::default(), chunks, |s| {
            if std::env::var_os("VOXA_SMOKE_PREVIEW").is_some() {
                eprintln!("Preview: {s}");
            }
        })?
    );
    Ok(())
}

#[test]
fn batching_preserves_partial_frames_and_tail() {
    let frames = [3, 640, 640, 640, 2]
        .into_iter()
        .enumerate()
        .map(|(i, len)| super::Frame {
            data: [i as i16; 640],
            len,
        });
    let mut output = vec![];
    let (samples, peak) = batches(frames, |b| {
        output.push(b.to_vec());
        Ok(())
    })
    .unwrap();
    assert_eq!((samples, peak), (1925, 4. / 32768.));
    assert_eq!(output[0].len(), 1920);
    assert_eq!(output[1], [3., 3., 3., 4., 4.].map(|v| v / 32768.));
}

#[test]
fn quiet_speech_reaches_the_decoder() {
    assert!(check_capture(16000, 80. / 32768.).is_ok());
    assert!(check_capture(1920, 0.1).is_ok());
    assert!(check_capture(0, 0.).is_err());
    assert!(check_capture(640, 0.1).is_err());
    assert!(check_capture(16000, 0.).is_err());
}

#[test]
fn quiet_gain_is_bounded() {
    let mut gain = 1.;
    for _ in 0..10 {
        let mut quiet = [0.002, -0.001];
        level_audio(&mut quiet, &mut gain);
        assert!(quiet[0] > 0.002 && quiet[0] <= 0.0241);
    }
    let mut loud = [-1., 0.95];
    level_audio(&mut loud, &mut gain);
    assert_eq!(loud, [-1., 0.95]);
    let mut noise = [0.0001];
    level_audio(&mut noise, &mut gain);
    assert_eq!(noise, [0.0001]);
}

// Keep Parakeet streaming while limiting each decoder's audio context. Each
// frame belongs to exactly one chunk, including the frame closing a pause.
fn chunks(
    frames: impl IntoIterator<Item = super::Frame>,
    mut decode_chunk: impl FnMut(&mut dyn Iterator<Item = super::Frame>) -> Result<Speech>,
) -> Result<Speech> {
    let mut input = frames.into_iter().peekable();
    let mut result = Speech {
        text: String::new(),
        language: String::new(),
    };
    let mut empty_reason = None;
    while input.peek().is_some() {
        let mut samples = 0;
        let mut quiet = 0;
        let mut segment = std::iter::from_fn(|| {
            if samples >= 28 * 16000 || (samples >= 20 * 16000 && quiet >= 4800) {
                return None;
            }
            let frame = input.next()?;
            samples += frame.len;
            let energy = frame.data[..frame.len]
                .iter()
                .map(|s| s.unsigned_abs() as usize)
                .sum::<usize>();
            quiet = if energy <= frame.len * 80 {
                quiet + frame.len
            } else {
                0
            };
            Some(frame)
        });
        match decode_chunk(&mut segment) {
            Ok(speech) => {
                if result.text.is_empty() {
                    result.language = speech.language.clone();
                } else {
                    if result.language != speech.language {
                        result.language = "mixed".into();
                    }
                    if !matches!(result.language.as_str(), "ja" | "zh" | "th") {
                        result.text.push(' ');
                    }
                }
                result.text.push_str(speech.text.trim());
            }
            Err(e)
                if matches!(
                    e.to_string().as_str(),
                    "No speech detected"
                        | "Mic silent · Check input"
                        | "Mic very quiet · Raise input"
                        | "Hold Fn a little longer"
                ) =>
            {
                if empty_reason.is_none() {
                    empty_reason = Some(e);
                }
            }
            Err(e) => return Err(e),
        }
    }
    if result.text.is_empty() {
        return Err(empty_reason.unwrap_or_else(|| anyhow::anyhow!("No mic audio · Check input")));
    }
    Ok(result)
}

pub fn dictate(
    session: &mut Session,
    index: usize,
    language: &str,
    terms: &[String],
    frames: impl IntoIterator<Item = super::Frame>,
    mut partial: impl FnMut(String),
) -> Result<Speech> {
    chunks(frames, |part| {
        decode(session, index, language, terms, part, &mut partial)
    })
}

#[test]
fn ten_minutes_preserve_every_frame_across_pauses_and_continuous_speech() {
    for pauses in [true, false] {
        let mut next = 0;
        let frames = (0..15000).map(|n| {
            let mut data = [if pauses && n % 600 >= 565 { 0 } else { 2000 }; 640];
            data[0] = n;
            super::Frame { data, len: 640 }
        });
        let mut words = Vec::new();
        let result = chunks(frames, |part| {
            let start = next;
            for f in part {
                assert_eq!(f.data[0], next);
                next += 1;
            }
            assert!(next - start <= 700);
            if start == 0 {
                assert_eq!(next, if pauses { 573 } else { 700 });
            }
            words.push(format!("word{start}"));
            Ok(Speech {
                text: words.last().unwrap().clone(),
                language: "en".into(),
            })
        })
        .unwrap();
        assert_eq!(next, 15000);
        assert_eq!(result.text, words.join(" "));
    }
}

#[test]
#[ignore = "requires local speech models and synthetic PCM from tests/dictation.sh"]
fn local_dictation_fixture() {
    let data = fs::read("target/dictation.pcm").unwrap();
    let audio: Vec<i16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|s| i16::from_le_bytes(*s))
        .collect();
    let terms = vec!["Siobhan".to_owned(), "Kubernetes".to_owned()];
    for index in [CUSTOM, 1, 0] {
        let mut session = match index {
            CUSTOM => crate::custom_model::load(&available(0).unwrap()),
            0 => reload(0),
            _ => fixture(index),
        }
        .unwrap();

        assert!(
            session
                .model()
                .supports(transcribe_cpp::Feature::Vocabulary)
        );
        let named = fs::read("target/name.pcm").unwrap();
        let frames = named.chunks(1280).map(|bytes| {
            let mut data = [0; 640];
            for (slot, pair) in data.iter_mut().zip(bytes.as_chunks::<2>().0) {
                *slot = i16::from_le_bytes(*pair);
            }
            super::Frame {
                data,
                len: bytes.len() / 2,
            }
        });
        let name = dictate(&mut session, index, "en", &terms, frames, |_| {}).unwrap();
        eprintln!("saved name {index}: {}", name.text);
        assert!(name.text.contains("Siobhan") && name.text.to_lowercase().contains("lunch"));
        let count = if index == 0 { 30 } else { 1 };
        let frames = (0..if index == 0 {
            count * 500
        } else {
            audio.len().div_ceil(640)
        })
            .map(|i| {
                let mut data = [0; 640];
                let offset = (i % 500) * 640;
                if offset < audio.len() {
                    let n = 640.min(audio.len() - offset);
                    data[..n].copy_from_slice(&audio[offset..offset + n]);
                }
                super::Frame { data, len: 640 }
            });
        let output = dictate(&mut session, index, "en", &terms, frames, |_| {}).unwrap();

        let text = output.text.to_lowercase();
        assert_eq!(text.matches("fox").count(), count);
        assert_eq!(text.matches("lazy dog").count(), count);
        assert!(!text.contains("siobhan") && !text.contains("kubernetes"));
    }
}
