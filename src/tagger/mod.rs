//! Hex CleanupTagger v3.1. Model protocol and pair features adapted from
//! anomalyco/hex v3.8.1, src/dictation/cleanup/v2/v3 (licenses/Hex-MIT.txt).
mod atoms;
mod bpe;
mod casing;
mod clock;
mod crf;
mod decode;
mod guard;
mod itn;
mod kebab;
mod post;
mod render;
mod safety;
mod short_terms;
mod sound_alike;
mod spoken_formatting;
mod spoken_symbols;

use decode::Action;
use guard::ProtectedTerms;
struct Logits {
    left: [f32; 64],
    right: [f32; 64],
    case: [f32; 4],
}

use anyhow::{Result, ensure};
use atoms::Atoms;
use serde::Deserialize;
use std::{
    ffi::{CString, c_char},
    fs,
    path::Path,
};

unsafe extern "C" {
    fn tagger_load(path: *const c_char) -> bool;
    fn tagger_predict(ids: *const i32, count: usize, rows: *mut f32) -> bool;
}

#[derive(Deserialize)]
struct Config {
    schema_version: usize,
    action_crf: crf::Crf<15>,
    punct_pair: Pair,
    decode_by_asr: Profiles,
    schema: serde_json::Value,
}
#[derive(Deserialize)]
struct Pair {
    weight: Vec<Vec<f32>>,
    bias: Vec<f32>,
}
#[derive(Deserialize)]
struct Profiles {
    parakeet: Thresholds,
}
#[derive(Deserialize)]
struct Thresholds {
    keep_bias: f64,
    min_span_prob: f64,
    min_case_edit_prob: f64,
    min_punct_edit_prob: f64,
    use_itn: bool,
    delete_openers: bool,
}

pub struct Tagger {
    bpe: bpe::Bpe,
    prefix: [i32; 2],
    config: Config,
}

// Layout matches tagger_predict. Each word uses the first subtoken's scores.
type Row = [f32; 158];
impl Tagger {
    pub fn load(dir: &Path) -> Result<Self> {
        let config: Config = serde_json::from_slice(&fs::read(dir.join("runtime.json"))?)?;
        ensure!(
            config.schema_version == 3
                && config.schema["heads"]["action"] == serde_json::json!(crf::ACTION_NAMES)
        );
        ensure!(
            config.punct_pair.bias.len() == 9
                && config.punct_pair.weight.len() == 9
                && config.punct_pair.weight.iter().all(|w| w.len() == 131)
        );
        config.action_crf.validate().map_err(anyhow::Error::msg)?;
        let bpe = bpe::Bpe::from_json(&fs::read_to_string(dir.join("tokenizer.json"))?)
            .map_err(anyhow::Error::msg)?;
        let prefix = [
            bpe.prefix_id("<asr:parakeet>")
                .map_err(anyhow::Error::msg)?,
            bpe.prefix_id("<style:prose>").map_err(anyhow::Error::msg)?,
        ];
        let path = CString::new(
            dir.join("CleanupTaggerV3.mlmodelc")
                .as_os_str()
                .as_encoded_bytes(),
        )?;
        ensure!(
            unsafe { tagger_load(path.as_ptr()) },
            "Core ML could not load cleanup model"
        );
        Ok(Self {
            bpe,
            prefix,
            config,
        })
    }

    fn infer(&self, text: &str, protected: &ProtectedTerms) -> Option<String> {
        let atoms = Atoms::new(text);
        let words: Vec<_> = atoms.items.iter().map(|a| a.core).collect();
        if words.is_empty() || words.iter().any(|w| w.len() > 480) {
            return None;
        }
        let mut rows: Vec<Row> = vec![[0.; 158]; words.len()];
        let mut context = vec![0; words.len()];
        for window in self
            .bpe
            .overlapping(&atoms.model_words(), 512, &self.prefix, 24)
        {
            let ids = window.input_ids;
            let mut scores = vec![[0f32; 158]; ids.len()];
            // The native bridge writes precisely 158 floats per input token.
            if !unsafe { tagger_predict(ids.as_ptr(), ids.len(), scores.as_mut_ptr().cast()) }
                || scores.iter().flatten().any(|x| !x.is_finite())
            {
                return None;
            }
            for (i, token) in window.words.zip(window.first) {
                let margin = token.min(ids.len() - token);
                if margin > context[i] {
                    rows[i] = scores[token];
                    context[i] = margin;
                }
            }
        }
        let params = &self.config.decode_by_asr.parakeet;
        let actions: Vec<[f32; 15]> = rows
            .iter()
            .map(|r| {
                let mut a: [f32; 15] = r[..15].try_into().unwrap();
                if !params.delete_openers {
                    a[1..3].fill(f32::NEG_INFINITY);
                } // Keep conversational openers.
                a
            })
            .collect();
        let spans: Vec<[f32; 11]> = rows.iter().map(|r| r[147..].try_into().unwrap()).collect();
        let spans = crf::span_crf().gated_bio(&spans, params.min_span_prob);
        let states = crf::action_crf(&self.config.action_crf, params.keep_bias)
            .gated(&actions, params.min_span_prob);
        let mut edits: Vec<_> = states.iter().copied().map(action).collect();
        let paired: Vec<_> = states.iter().map(|&s| s >= 11).collect();
        safety::enforce(&words, &mut edits, &paired, protected);
        if edits.iter().all(|a| a.is_delete()) {
            return Some(text.to_owned());
        }
        let logits: Vec<_> = rows
            .iter()
            .map(|r| Logits {
                left: r[15..79].try_into().unwrap(),
                right: r[79..143].try_into().unwrap(),
                case: r[143..147].try_into().unwrap(),
            })
            .collect();
        Some(render::render(
            &atoms,
            &logits,
            &edits,
            &spans,
            &self.config.punct_pair,
            params,
        ))
    }
}

fn action(state: usize) -> Action {
    match state {
        0 => Action::Keep,
        1 | 2 => Action::DeleteOpener,
        3..=6 => Action::DeleteFiller,
        7..=10 => Action::DeleteRestart,
        _ => Action::DeleteCorrection,
    }
}

mod formats;

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Options {
    pub vocabulary: Vec<String>,
    pub screen: Vec<String>,
    pub sound: bool,
    pub spoken: bool,
    pub developer: bool,
    pub workflow: String,
    pub has_instructions: bool,
}

// Each job owns its temporary vocabulary. Nothing here accesses AX or stores
// the words on disk, and only the transcript goes to the optional Apple pass.
pub fn process(model: Option<&Tagger>, text: &str, options: &Options) -> (String, bool) {
    let saved: Vec<_> = options.vocabulary.iter().map(String::as_str).collect();
    let terms: Vec<_> = saved
        .iter()
        .copied()
        .chain(options.screen.iter().map(String::as_str))
        .collect();
    let protected = ProtectedTerms::new(terms.iter().copied());
    let mut out = if options.spoken {
        spoken_formatting::apply(&spoken_symbols::apply(text, "en"))
    } else {
        text.to_owned()
    };
    if out.is_empty() {
        return (text.to_owned(), model.is_some());
    }
    let mut success = model.is_some();
    let compounds = post::CompoundVocabulary::new(terms.iter().copied());
    // Use exact surface matching for unsplit visible identifiers, including
    // underscores. User vocabulary wins if the spellings disagree.
    let mut identifiers = std::collections::HashMap::new();
    for term in options
        .screen
        .iter()
        .filter(|s| !saved.iter().any(|v| s.eq_ignore_ascii_case(v)))
    {
        identifiers.entry(term.to_ascii_lowercase()).or_insert(term);
    }
    out = out
        .split('\n')
        .map(|line| {
            if line.trim().is_empty() {
                return line.to_owned();
            }
            let line = formats::explicit(line);
            let mut rendered = match model.and_then(|m| m.infer(&line, &protected)) {
                Some(s) => s,
                None => {
                    success = false;
                    line
                }
            };
            rendered = post::normalize_mixed_dot_emails(&rendered);
            rendered = post::align_email_handles(&rendered);
            if options.developer {
                rendered = post::normalize_developer_tokens(&rendered);
            }
            rendered = compounds.join(&rendered);
            if !identifiers.is_empty() {
                rendered = rendered
                    .split(' ')
                    .map(|token| {
                        let core = token.trim_end_matches(['.', ',', '!', '?', ':', ';']);
                        if let Some(name) = identifiers.get(&core.to_ascii_lowercase()) {
                            format!("{name}{}", &token[core.len()..])
                        } else {
                            token.to_owned()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            if options.sound {
                rendered = sound_alike::apply(&saved, &rendered, "en");
            }
            formats::dates(&rendered)
        })
        .collect::<Vec<_>>()
        .join("\n");
    (out, success)
}

#[cfg(test)]
mod advanced_tests {
    use super::*;
    #[test]
    fn options_are_session_scoped_and_work_without_core_ml() {
        let options = Options {
            spoken: true,
            sound: true,
            workflow: String::new(),
            has_instructions: false,
            developer: true,
            vocabulary: vec!["Stacey".into()],
            screen: vec![
                "useState".into(),
                "PaymentController".into(),
                "user_id".into(),
            ],
        };
        let run = |s| process(None, s, &options).0;
        assert_eq!(
            run("hello comma how are you question mark"),
            "hello, how are you?"
        );
        assert_eq!(run("user underscore name"), "user_name");
        assert_eq!(run("first new paragraph next"), "first\n\nnext");
        assert_eq!(run("ask Stacy tomorrow"), "ask Stacey tomorrow");
        assert_eq!(
            run("check use state and payment controller and USER_ID"),
            "check useState and PaymentController and user_id"
        );
        assert_eq!(
            process(None, "ask Stacy about use state comma", &Options::default()).0,
            "ask Stacy about use state comma"
        );
    }
}
