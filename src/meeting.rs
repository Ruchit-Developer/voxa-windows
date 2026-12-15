// One continuous diarization stream per meeting, including across ASR windows.
use super::{Frame, engine, import};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{collections::HashSet, ffi::CString, sync::mpsc::Receiver};
use transcribe_cpp::{
    DiarizeExtension, DiarizeOptions, Session, SortformerDiarizeOptions, SortformerPreset,
    SpeakerSegment,
};

pub enum Input {
    File(CString),
    Live(Receiver<Frame>),
}
#[derive(Serialize, Debug)]
pub struct Turn {
    pub start_ms: usize,
    pub speaker: Option<usize>,
    pub text: String,
}
#[derive(Serialize)]
pub struct Report {
    pub turns: Vec<Turn>,
    pub summary: String,
    pub seconds: f64,
}

pub fn summarize(text: &str) -> String {
    let mut seen = HashSet::new();
    let mut groups: [Vec<&str>; 3] = Default::default();
    let bytes = text.as_bytes();
    let ends = text
        .match_indices(['.', '?', '!', '\n', '。', '।'])
        .filter_map(|(i, mark)| {
            // A period between digits belongs to the number, not the sentence.
            if mark == "."
                && i > 0
                && bytes[i - 1].is_ascii_digit()
                && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
            {
                return None;
            }
            Some(i + mark.len())
        })
        .chain(std::iter::once(text.len()));
    let mut start = 0;
    for end in ends {
        let s = text[start..end].trim();
        start = end;
        let lower = s.to_lowercase();
        if s.chars().count() < 4 || !seen.insert(lower.clone()) {
            continue;
        }
        let kind = if [
            "we agreed",
            "we decided",
            "decision",
            "approved",
            "we chose",
            "we will go with",
        ]
        .iter()
        .any(|p| lower.contains(p))
        {
            1
        } else if [
            "action item",
            "i will ",
            "i'll ",
            "i’ll ",
            "we need to",
            "follow up",
            "next step",
            "please ",
            " by friday",
            "assigned to",
        ]
        .iter()
        .any(|p| lower.contains(p))
        {
            2
        } else {
            0
        };
        groups[kind].push(s);
    }
    let mut lines = Vec::new();
    for (i, group) in groups.iter().enumerate() {
        if group.is_empty() {
            continue;
        }
        lines.push(["Highlights", "Decisions", "Follow-ups"][i].to_owned());
        let n = group.len().min(if i == 0 { 4 } else { 8 });
        for j in 0..n {
            let sentence = group[j * (group.len() - 1) / (n - 1).max(1)];
            let mut item = sentence.chars().take(320).collect::<String>();
            if item.len() < sentence.len() {
                item.push('…')
            }
            lines.push(format!("• {item}"));
        }
    }
    if lines.is_empty() {
        text.chars().take(320).collect()
    } else {
        lines.join("\n")
    }
}

fn frame_iter(pcm: &[i16]) -> impl Iterator<Item = Frame> {
    pcm.chunks(640).map(|part| {
        let mut frame = Frame {
            data: [0; 640],
            len: part.len(),
        };
        frame.data[..part.len()].copy_from_slice(part);
        frame
    })
}

#[derive(Debug, PartialEq)]
struct Cut {
    len: usize,
    speaker: Option<usize>,
    // Relative to the start of this buffer, in samples.
    onset: Option<usize>,
}

// Use changes of speaker for turn boundaries. Cap uninterrupted speech at
// 20 seconds and prefer a quiet point, keeping the tail for the next pass.
fn cut(
    pcm: &[i16],
    offset: usize,
    end: usize,
    segments: &[SpeakerSegment],
    final_block: bool,
) -> Option<Cut> {
    let max = end.saturating_sub(offset).min(pcm.len());
    if max == 0 {
        return None;
    }
    let mut spans: Vec<_> = segments
        .iter()
        .filter_map(|s| {
            let a = (s.t0_ms.max(0) as usize * 16).saturating_sub(offset);
            let b = if s.t1_ms < 0 {
                max
            } else {
                (s.t1_ms as usize * 16).saturating_sub(offset).min(max)
            };
            (b.saturating_sub(a) >= 1600).then_some((a, b, s.speaker_id as usize + 1))
        })
        .collect();
    spans.sort_unstable();
    let mut boundary = max;
    if let Some(&(start, mut last, id)) = spans.first() {
        for &(a, b, next) in &spans[1..] {
            if next != id && a >= start + 4800 && b > last {
                boundary = if a >= last { (a + last) / 2 } else { a };
                break;
            }
            last = last.max(b);
        }
        if boundary == max && max > last + 12000 {
            boundary = last + 6000
        }
    }
    if boundary > 320000 {
        let quiet = pcm[240000..320000]
            .chunks_exact(800)
            .enumerate()
            .min_by_key(|(_, chunk)| chunk.iter().map(|v| v.unsigned_abs() as u64).sum::<u64>())
            .unwrap()
            .0;
        boundary = 240000 + quiet * 800 + 400;
    } else if boundary == max && !final_block {
        return None;
    }
    let speaker = spans
        .iter()
        .filter(|(a, _, _)| *a < boundary)
        .max_by_key(|(a, b, _)| (*b).min(boundary).saturating_sub(*a))
        .map(|s| s.2);
    // The decoder needs the whole chunk, but a turn can start well after
    // the chunk boundary (initial silence, or a pause between speakers).
    let onset = speaker.and_then(|id| spans.iter().find(|s| s.2 == id).map(|s| s.0));
    Some(Cut {
        len: boundary,
        speaker,
        onset,
    })
}

pub fn run(
    input: Input,
    session: &mut Session,
    index: usize,
    language: &str,
    mut diarizer: Option<transcribe_cpp::DiarizeSession>,
    mut on_turn: impl FnMut(&Turn),
    cancelled: impl Fn() -> bool,
) -> Result<Report> {
    let mut reader = match &input {
        Input::File(path) => Some(import::Reader::open(path)?),
        _ => None,
    };
    let settings = DiarizeOptions {
        family: Some(DiarizeExtension::Sortformer(SortformerDiarizeOptions {
            preset: Some(SortformerPreset::LowLatency),
        })),
        ..Default::default()
    };
    let mut stream = diarizer.as_mut().map(|d| d.stream(&settings)).transpose()?;
    let mut pcm = Vec::new();
    let mut turns = Vec::new();
    let mut speakers = Vec::new();
    let mut offset = 0;
    let mut total = 0;
    let mut block = vec![0i16; 32000];
    loop {
        ensure!(!cancelled(), "Cancelled");
        let mut used = 0;
        if let Some(file) = reader.as_mut() {
            used = file.read(&mut block)?;
        } else if let Input::Live(rx) = &input {
            while used + 640 <= block.len() {
                let Ok(frame) = rx.recv() else { break };
                block[used..used + frame.len].copy_from_slice(&frame.data[..frame.len]);
                used += frame.len;
            }
        }
        let done = used == 0;
        pcm.extend_from_slice(&block[..used]);
        total += used;
        let (end, segments) = if let Some(d) = stream.as_mut() {
            let update = if done {
                d.flush()?
            } else {
                d.feed(
                    &block[..used]
                        .iter()
                        .map(|&x| x as f32 / 32768.)
                        .collect::<Vec<_>>(),
                )?
            };
            (
                if done {
                    total
                } else {
                    (update.processed_ms.max(0) as usize * 16).min(total)
                },
                update.segments,
            )
        } else {
            (total, Vec::new())
        };
        while let Some(Cut {
            len: n,
            speaker,
            onset,
        }) = cut(&pcm, offset, end, &segments, done)
        {
            ensure!(!cancelled(), "Cancelled");
            if n >= 1600
                && let Some(active) = pcm[..n].iter().position(|v| v.unsigned_abs() > 20)
            {
                match engine::recognize(session, index, language, frame_iter(&pcm[..n]), |_| {}) {
                    Ok(speech) => {
                        let speaker = speaker.map(|id| {
                            if !speakers.contains(&id) {
                                speakers.push(id);
                            }
                            speakers.iter().position(|s| *s == id).unwrap() + 1
                        });
                        let turn = Turn {
                            start_ms: (offset + onset.unwrap_or(active)) / 16,
                            speaker,
                            text: speech.text,
                        };
                        on_turn(&turn);
                        turns.push(turn);
                    }
                    Err(e) if e.to_string() == "No speech detected" => {}
                    Err(e) => return Err(e),
                }
            }
            pcm.drain(..n);
            offset += n;
        }
        if done {
            break;
        }
        ensure!(pcm.len() <= 16000 * 90, "Speaker processing stalled");
    }
    ensure!(!turns.is_empty(), "No speech detected");
    let text = turns
        .iter()
        .map(|t| t.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Report {
        turns,
        summary: summarize(&text),
        seconds: total as f64 / 16000.,
    })
}

#[test]
fn boundaries_and_summary() {
    let pcm = vec![1; 80000];
    let a = SpeakerSegment {
        speaker_id: 0,
        t0_ms: 0,
        t1_ms: 2000,
        ..Default::default()
    };
    let b = SpeakerSegment {
        speaker_id: 1,
        t0_ms: 2200,
        t1_ms: 4700,
        ..Default::default()
    };
    let segments = [b, a];
    let first = cut(&pcm, 0, 80000, &segments, true).unwrap();
    assert_eq!(
        (first.len, first.speaker, first.onset),
        (33600, Some(1), Some(0))
    );
    let next = cut(&pcm[first.len..], first.len, 80000, &segments, true).unwrap();
    assert_eq!((next.speaker, next.onset), (Some(2), Some(1600)));
    let summary = summarize("Planning. Planning. We decided to wait. I'll call tomorrow.");
    assert_eq!(summary.matches("Planning").count(), 1);
    assert!(summary.contains("Decisions") && summary.contains("Follow-ups"));
    assert_eq!(
        summarize("We approved $2.50. I will pay €12.75"),
        "Decisions\n• We approved $2.50.\nFollow-ups\n• I will pay €12.75"
    );
}

// Reuse the synthetic fixture generated by tests/meeting.sh to exercise the
// channel used by the microphone without asking for device permissions.
#[cfg(test)]
#[test]
fn live_meeting_fixture() -> Result<()> {
    if std::env::var_os("VOXA_TEST_LIVE_MEETING").is_none() {
        return Ok(());
    }
    let mut audio = import::Reader::open(c"target/meeting-test/meeting.wav")?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1500);
    loop {
        let mut frame = Frame {
            data: [0; 640],
            len: 0,
        };
        frame.len = audio.read(&mut frame.data)?;
        if frame.len == 0 {
            break;
        }
        tx.try_send(frame).unwrap();
    }
    drop(tx);
    let mut session = engine::reload(0)?;
    let diarizer =
        transcribe_cpp::Model::load("target/diar_streaming_sortformer_4spk-v2.1-Q8_0.gguf")?
            .diarize_session()?;
    let mut speakers = vec![];
    let report = run(
        Input::Live(rx),
        &mut session,
        0,
        "en",
        Some(diarizer),
        |turn| speakers.push(turn.speaker),
        || false,
    )?;
    assert_eq!(speakers, [Some(1), Some(2), Some(1), Some(2)]);
    assert!(report.summary.contains("Decisions") && report.summary.contains("Follow-ups"));
    Ok(())
}
