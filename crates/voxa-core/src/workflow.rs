//! Portable output workflow, transformation ordering, vocabulary and formatting
//! contracts. Desktop adapters supply OS-specific style, Apple Intelligence and
//! trusted script execution through [`TransformBackend`]. Ordering, toggles,
//! precedence, limits and fallback rules live here so all clients behave alike.

use crate::AppError;
use regex::Regex;
use std::sync::LazyLock;

/// Dictation output modes. Numeric values match the stored legacy values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum OutputMode {
    #[default]
    Clean = 0,
    Literal = 1,
    Developer = 2,
    Casual = 3,
    Professional = 4,
    Notes = 5,
    Prompt = 6,
}

impl OutputMode {
    pub const ALL: [Self; 7] = [
        Self::Clean,
        Self::Literal,
        Self::Developer,
        Self::Casual,
        Self::Professional,
        Self::Notes,
        Self::Prompt,
    ];

    pub fn from_stored(value: i64) -> Option<Self> {
        match value {
            0 => Some(Self::Clean),
            1 => Some(Self::Literal),
            2 => Some(Self::Developer),
            3 => Some(Self::Casual),
            4 => Some(Self::Professional),
            5 => Some(Self::Notes),
            6 => Some(Self::Prompt),
            _ => None,
        }
    }

    /// Unknown or stale stored values fall back to Clean, matching the picker.
    pub fn from_stored_or_clean(value: i64) -> Self {
        Self::from_stored(value).unwrap_or(Self::Clean)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Clean => "Clean",
            Self::Literal => "Literal",
            Self::Developer => "Developer",
            Self::Casual => "Casual",
            Self::Professional => "Professional",
            Self::Notes => "Notes",
            Self::Prompt => "Prompt",
        }
    }
}

/// One ordered output transformation. Unknown stored identifiers are ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Step {
    Apple,
    Dictionary,
    Rules,
    Style,
    Template,
    TypeScript,
}

impl Step {
    pub const DEFAULT_ORDER: [Self; 6] = [
        Self::Apple,
        Self::Dictionary,
        Self::Rules,
        Self::Style,
        Self::Template,
        Self::TypeScript,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Apple => "apple",
            Self::Dictionary => "dictionary",
            Self::Rules => "rules",
            Self::Style => "style",
            Self::Template => "template",
            Self::TypeScript => "typescript",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::DEFAULT_ORDER
            .into_iter()
            .find(|step| step.key() == key)
    }
}

/// Normalize a stored step order. Keep configured relative order, drop
/// duplicates and unknown identifiers, then append missing default steps once
/// at the end without rewriting the stored representation.
pub fn ordered_steps(stored: &[String]) -> Vec<Step> {
    let mut order = Vec::with_capacity(Step::DEFAULT_ORDER.len());
    for key in stored {
        if let Some(step) = Step::from_key(key)
            && !order.contains(&step)
        {
            order.push(step);
        }
    }
    for step in Step::DEFAULT_ORDER {
        if !order.contains(&step) {
            order.push(step);
        }
    }
    order
}

/// Stored workflow selection. `steps` keeps configured order and `disabled`
/// keeps toggles. A missing order resolves to the legacy pipeline order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Workflow {
    pub base: OutputMode,
    pub steps: Vec<String>,
    pub disabled: Vec<String>,
    pub instructions: String,
    pub rules: String,
    pub format: String,
    pub script: String,
    pub script_enabled: bool,
}

impl Workflow {
    pub fn ordered(&self) -> Vec<Step> {
        ordered_steps(&self.steps)
    }

    pub fn enabled(&self, step: Step) -> bool {
        if step == Step::TypeScript && !self.script_enabled {
            return false;
        }
        !self.disabled.iter().any(|key| key == step.key())
    }

    pub fn valid_template(&self) -> bool {
        valid_template(&self.format)
    }
}

/// A template must include exactly one `{text}` placeholder.
pub fn valid_template(format: &str) -> bool {
    format.matches("{text}").count() == 1
}

/// One literal rule. Dictionary entries may omit `=>` and expand to
/// themselves. Snippet and workflow rules require an explicit replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleError {
    /// One-based line number in the source text.
    pub line: usize,
}

/// Parse literal rules, reject empty values and duplicate case-insensitive
/// keys, and sort longest key first so matching prefers the longest phrase.
pub fn parse_rules(source: &str, dictionary: bool) -> Result<Vec<Rule>, RuleError> {
    let mut rules: Vec<Rule> = Vec::new();
    for (index, raw) in source.split('\n').enumerate() {
        let line_number = index + 1;
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let (key, value) = match line.split_once("=>") {
            Some((key, value)) => (key.trim(), value.trim()),
            None if dictionary => (line, line),
            None => return Err(RuleError { line: line_number }),
        };
        if key.is_empty() || value.is_empty() {
            return Err(RuleError { line: line_number });
        }
        let folded = fold(key);
        if rules.iter().any(|rule| fold(&rule.key) == folded) {
            return Err(RuleError { line: line_number });
        }
        rules.push(Rule {
            key: key.to_owned(),
            value: value.to_owned(),
        });
    }
    rules.sort_by_key(|rule| std::cmp::Reverse(rule.key.encode_utf16().count()));
    Ok(rules)
}

/// Apply single-pass literal replacements. Matches are case-insensitive at
/// whole-word boundaries and prefer the longest rule. Replacements never
/// trigger further rules. An exact phrase snippet takes priority and ignores
/// trailing sentence punctuation.
pub fn rewrite(text: &str, rules: &[Rule], snippets: &[Rule]) -> String {
    if let Some(expanded) = expand_snippet(text, snippets) {
        return expanded;
    }
    if rules.is_empty() {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let (folded, folded_offsets) = fold_with_offsets(&chars);
    let mut matches: Vec<(usize, usize, &str)> = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let folded_index = folded_offsets[index].0;
        let mut chosen = None;
        for rule in rules {
            let key_folded = fold(&rule.key);
            if key_folded.is_empty() || !folded[folded_index..].starts_with(&key_folded) {
                continue;
            }
            let folded_end = folded_index + key_folded.len();
            let end = folded_offsets
                .iter()
                .position(|&(offset, _)| offset == folded_end)
                .map(|position| folded_offsets[position].1);
            let Some(end) = end else {
                continue;
            };
            let before_ok = index == 0 || !is_word(chars[index - 1]);
            let after_ok = end == chars.len() || !is_word(chars[end]);
            if before_ok && after_ok {
                chosen = Some((index, end, rule.value.as_str()));
                break;
            }
        }
        if let Some((start, end, value)) = chosen {
            matches.push((start, end, value));
            index = end;
        } else {
            index += 1;
        }
    }
    if matches.is_empty() {
        return text.to_owned();
    }
    let mut result = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, value) in matches {
        result.extend(chars[cursor..start].iter());
        result.push_str(value);
        cursor = end;
    }
    result.extend(chars[cursor..].iter());
    result
}

fn expand_snippet(text: &str, snippets: &[Rule]) -> Option<String> {
    if snippets.is_empty() {
        return None;
    }
    let phrase: Vec<char> = text.trim().chars().collect();
    let (folded, offsets) = fold_with_offsets(&phrase);
    let trailing = ['.', '!', '?', ' '];
    for pair in snippets {
        let folded_key = fold(&pair.key);
        if folded_key.is_empty() || !folded.starts_with(&folded_key) {
            continue;
        }
        let Some(end) = offsets
            .iter()
            .find(|&&(offset, _)| offset == folded_key.len())
            .map(|&(_, index)| index)
        else {
            continue;
        };
        let rest: String = phrase[end..].iter().collect();
        if rest.trim_end_matches(trailing).is_empty() {
            return Some(pair.value.replace("\\n", "\n"));
        }
    }
    None
}

/// Fold text and retain a map from each folded byte offset to the original
/// character index, so ß -> ss expansions keep match spans on char boundaries.
fn fold_with_offsets(chars: &[char]) -> (String, Vec<(usize, usize)>) {
    let mut folded = String::new();
    let mut offsets = Vec::with_capacity(chars.len() + 1);
    for (index, &c) in chars.iter().enumerate() {
        offsets.push((folded.len(), index));
        folded.push_str(&fold(&c.to_string()));
    }
    offsets.push((folded.len(), chars.len()));
    (folded, offsets)
}

/// Collect saved destination spellings for recognition. Dictionary entries come
/// before learned entries. Exact duplicates are removed, each term is limited
/// to 64 UTF-16 units, control characters are rejected and the total is capped
/// at 64 terms.
pub fn vocabulary(dictionary: &str, learned: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    for source in [dictionary, learned] {
        let Ok(rules) = parse_rules(source, true) else {
            continue;
        };
        for rule in rules {
            let term = rule.value;
            if term.is_empty() || term.encode_utf16().count() > 64 {
                continue;
            }
            if term.chars().any(char::is_control) {
                continue;
            }
            if terms.contains(&term) {
                continue;
            }
            terms.push(term);
            if terms.len() == 64 {
                break;
            }
        }
        if terms.len() == 64 {
            break;
        }
    }
    terms
}

/// Mode-specific formatting hook for a desktop adapter.
pub trait StyleFormatter {
    fn style(&mut self, text: &str, mode: OutputMode) -> Result<String, AppError>;
}

/// Optional rewrite and script failures. Callers preserve the previous text
/// on every error and continue with the next enabled step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransformError {
    Unavailable,
    TimedOut,
    Failed,
}

/// Optional rewrite, script and formatter providers implemented by a worker.
pub trait TransformBackend: StyleFormatter {
    /// Optional on-device instruction rewrite. Unavailable, timed out or
    /// invalid output reports an error so the caller preserves the text.
    fn rewrite(&mut self, text: &str, instructions: &str) -> Result<String, TransformError>;
    /// Execute a trusted script with bounded input. Implementations enforce
    /// process isolation and the documented execution deadline.
    fn script(&mut self, source: &str, text: &str) -> Result<String, TransformError>;
}

/// Outcome of an optional transformation step. The next step receives the
/// unchanged input on every non-applied outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStatus {
    Applied,
    Skipped,
    Unavailable,
    Failed,
    TimedOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    pub workflow_done: bool,
    pub rewrite: Option<StepStatus>,
    pub script: Option<StepStatus>,
}

impl Report {
    /// Compatibility bit flags used by the desktop worker protocol.
    pub fn bits(self) -> i32 {
        let mut bits = if self.workflow_done { 1 } else { 0 };
        bits |= match self.rewrite {
            Some(StepStatus::Applied) => 2,
            Some(StepStatus::Skipped) => 4,
            _ => 0,
        };
        bits |= match self.script {
            Some(StepStatus::Applied) => 8,
            Some(StepStatus::Unavailable) => 16,
            Some(StepStatus::Failed) => 32,
            Some(StepStatus::TimedOut) => 64,
            _ => 0,
        };
        bits
    }
}

pub const MAX_INSTRUCTIONS_UTF16: usize = 600;
pub const MAX_INSTRUCTION_TEXT_UTF16: usize = 1000;
pub const MAX_SCRIPT_BYTES: usize = 8192;
pub const MAX_SCRIPT_TEXT_BYTES: usize = 65536;
pub const MAX_RULES_CHARS: usize = 4000;
pub const MAX_FORMAT_CHARS: usize = 1000;

/// Run configured workflow steps in order. Literal mode keeps all manual
/// dictionary rules and skips generated formatting, AI and scripts. A
/// `technical` transcript bypasses the optional generative rewrite. Disabled
/// steps are never run and unknown or duplicate identifiers are inert.
pub fn apply_workflow(
    text: &str,
    mode: OutputMode,
    flow: &Workflow,
    dictionary: &[Rule],
    technical: bool,
    backend: &mut impl TransformBackend,
) -> (String, Report) {
    let mut report = Report::default();
    if mode == OutputMode::Literal {
        let out = rewrite(text, dictionary, &[]);
        report.workflow_done = !out.is_empty();
        return (out, report);
    }
    let mut out = text.to_owned();
    for step in flow.ordered() {
        if !flow.enabled(step) {
            continue;
        }
        match step {
            Step::Apple => {
                if technical || flow.instructions.is_empty() {
                    continue;
                }
                if flow.instructions.encode_utf16().count() > MAX_INSTRUCTIONS_UTF16
                    || out.encode_utf16().count() > MAX_INSTRUCTION_TEXT_UTF16
                {
                    report.rewrite = Some(StepStatus::Skipped);
                    continue;
                }
                match backend.rewrite(&out, &flow.instructions) {
                    Ok(next) if valid_rewrite(&out, &next) => {
                        out = next;
                        report.rewrite = Some(StepStatus::Applied);
                    }
                    Ok(_) => report.rewrite = Some(StepStatus::Skipped),
                    Err(TransformError::Unavailable) => {
                        report.rewrite = Some(StepStatus::Unavailable);
                    }
                    Err(TransformError::TimedOut | TransformError::Failed) => {
                        report.rewrite = Some(StepStatus::Skipped);
                    }
                }
            }
            Step::Dictionary => out = rewrite(&out, dictionary, &[]),
            Step::Rules => {
                let rules = parse_rules(&flow.rules, false).unwrap_or_default();
                out = rewrite(&out, &rules, &[]);
            }
            Step::Style => {
                if let Ok(next) = backend.style(&out, mode)
                    && !next.trim().is_empty()
                {
                    out = next;
                }
            }
            Step::Template => {
                if valid_template(&flow.format) && flow.format.chars().count() <= MAX_FORMAT_CHARS {
                    out = flow.format.replace("{text}", &out);
                }
            }
            Step::TypeScript => {
                if flow.script.trim().is_empty() || flow.script.len() > MAX_SCRIPT_BYTES {
                    report.script = Some(StepStatus::Failed);
                    continue;
                }
                if out.len() > MAX_SCRIPT_TEXT_BYTES {
                    report.script = Some(StepStatus::Failed);
                    continue;
                }
                match backend.script(&flow.script, &out) {
                    Ok(next) if valid_script(&next) => {
                        out = next;
                        report.script = Some(StepStatus::Applied);
                    }
                    Ok(_) => report.script = Some(StepStatus::Failed),
                    Err(TransformError::Unavailable) => {
                        report.script = Some(StepStatus::Unavailable);
                    }
                    Err(TransformError::TimedOut) => report.script = Some(StepStatus::TimedOut),
                    Err(TransformError::Failed) => report.script = Some(StepStatus::Failed),
                }
            }
        }
    }
    report.workflow_done = !out.is_empty();
    (out, report)
}

fn valid_rewrite(input: &str, output: &str) -> bool {
    !output.trim().is_empty()
        && output.encode_utf16().count() <= (input.encode_utf16().count() * 3 + 80).min(2000)
        && !output.chars().any(|c| c.is_control() && c != '\n')
        && !output.to_lowercase().starts_with("i'm sorry")
        && !output.to_lowercase().starts_with("here is the")
        && numeric_tokens(input).eq(numeric_tokens(output))
}

fn valid_script(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= MAX_SCRIPT_TEXT_BYTES && !text.contains('\0')
}

// Keep the token grammar aligned with numbers(_:) in src/Cleanup.swift.
// Separators inside a number require a following digit, so sentence
// punctuation can change without allowing a change in value or sign.
pub(crate) fn numeric_tokens(text: &str) -> impl Iterator<Item = &str> {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:[+−-]?[₹$£€]?|[₹$£€][+−-])[.,]?\d+(?:[.,:]\d+)*%?")
            .expect("valid numeric token pattern")
    });
    NUMBER.find_iter(text).map(|token| token.as_str())
}

/// Unicode case folding needed for the literal rule semantics. German sharp
/// s expands to `ss`, matching the existing case-insensitive behavior.
fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            'ß' | 'ẞ' => out.push_str("ss"),
            _ => out.extend(c.to_lowercase()),
        }
    }
    out
}

fn is_word(c: char) -> bool {
    // Match the Unicode \w boundaries used by src/preferences.h, including
    // combining marks, connector punctuation and join controls.
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\w").expect("valid word class"));
    WORD.is_match(c.encode_utf8(&mut [0; 4]))
}
