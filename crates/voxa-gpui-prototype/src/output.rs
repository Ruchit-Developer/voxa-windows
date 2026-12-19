//! Output and text preferences view for the GPUI dashboard prototype.
//!
//! Edits formatting options, saved vocabulary (dictionary and snippets), and
//! ordered workflow transformation settings. Preview runs locally through the
//! portable `voxa_core::workflow` contracts and never touches history, replay,
//! a microphone or a paste destination. Preferences persist as a versioned
//! document with atomic replacement and can be restored to defaults.

#![allow(dead_code)]

use crate::{
    a11y::{AccessibilityNode, AccessibleRole, AccessibleState},
    controls::{
        Button, ButtonVariant, Select, SelectOptionClick, TextField, TextFieldState, Toggle,
        ValidationMessage,
    },
    feedback::{NotificationCenter, ServiceFailure},
    theme::{StyledText, Theme},
};
use gpui::{
    App, Context, FocusHandle, KeyDownEvent, Keystroke, Render, SharedString, Window, div,
    prelude::*, px,
};
use std::{
    cell::RefCell,
    fs,
    io::Write,
    path::PathBuf,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};
use voxa_core::{
    AppError,
    workflow::{
        MAX_FORMAT_CHARS, MAX_INSTRUCTIONS_UTF16, MAX_RULES_CHARS, MAX_SCRIPT_BYTES, OutputMode,
        Rule, Step, StyleFormatter, TransformBackend, TransformError, Workflow, apply_workflow,
        ordered_steps, parse_rules, rewrite, valid_template,
    },
};

pub const OUTPUT_PREFERENCES_SCHEMA_VERSION: u32 = 1;
const OUTPUT_PREFERENCES_FILENAME: &str = "output-preferences-v1.json";
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Formatting and text processing options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputPreferences {
    pub default_mode: OutputMode,
    pub spoken_formatting: bool,
    pub sound_alike: bool,
    pub local_model: bool,
    pub voice_commands: bool,
    pub screen_terms: bool,
    pub nearby_text: bool,
    pub auto_learn: bool,
    pub dictionary: String,
    pub snippets: String,
    pub learned: String,
    pub workflow: SavedWorkflow,
}

impl Default for OutputPreferences {
    fn default() -> Self {
        Self {
            default_mode: OutputMode::Clean,
            spoken_formatting: false,
            sound_alike: false,
            local_model: false,
            voice_commands: false,
            screen_terms: false,
            nearby_text: false,
            auto_learn: false,
            dictionary: String::new(),
            snippets: String::new(),
            learned: String::new(),
            workflow: SavedWorkflow::default(),
        }
    }
}

impl OutputPreferences {
    pub fn validate(&self) -> Result<(), OutputValidationError> {
        parse_rules(&self.dictionary, true).map_err(|error| OutputValidationError::RuleSyntax {
            field: RuleField::Dictionary,
            line: error.line,
        })?;
        parse_rules(&self.snippets, false).map_err(|error| OutputValidationError::RuleSyntax {
            field: RuleField::Snippets,
            line: error.line,
        })?;
        parse_rules(&self.learned, false).map_err(|error| OutputValidationError::RuleSyntax {
            field: RuleField::Learned,
            line: error.line,
        })?;
        self.workflow.validate()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleField {
    Dictionary,
    Snippets,
    Learned,
    WorkflowRules,
}

impl RuleField {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dictionary => "Dictionary",
            Self::Snippets => "Snippets",
            Self::Learned => "Learned spellings",
            Self::WorkflowRules => "Workflow replacements",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputValidationError {
    RuleSyntax { field: RuleField, line: usize },
    InvalidTemplate,
    NameEmpty,
    NameTooLong,
    LimitedField { field: &'static str },
    ScriptEmptyEnabled,
    ScriptTooLarge,
    ScriptDisabled,
    StepOrder,
}

impl OutputValidationError {
    pub fn message(self) -> String {
        match self {
            Self::RuleSyntax { field, line } => {
                format!("Check {} replacement on line {line}.", field.label())
            }
            Self::InvalidTemplate => "Include {text} exactly once.".to_owned(),
            Self::NameEmpty => "Enter a workflow name.".to_owned(),
            Self::NameTooLong => "Enter a name up to 40 characters.".to_owned(),
            Self::LimitedField { field } => match field {
                "Instructions" => "Limit instructions to 600 characters.".to_owned(),
                "Rules" => "Limit replacements to 4,000 characters.".to_owned(),
                "Template" => "Limit the template to 1,000 characters.".to_owned(),
                _ => "Value exceeds its limit.".to_owned(),
            },
            Self::ScriptEmptyEnabled => "Enter a script before enabling TypeScript.".to_owned(),
            Self::ScriptTooLarge => "Enter a script of up to 8 KiB.".to_owned(),
            Self::ScriptDisabled => {
                "Open TypeScript in the workflow editor to enable a trusted script.".to_owned()
            }
            Self::StepOrder => "Steps must be a valid ordered list.".to_owned(),
        }
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::RuleSyntax { .. } => "output_rule_syntax",
            Self::InvalidTemplate => "output_invalid_template",
            Self::NameEmpty | Self::NameTooLong => "output_invalid_name",
            Self::LimitedField { .. } => "output_limit_exceeded",
            Self::ScriptEmptyEnabled | Self::ScriptTooLarge | Self::ScriptDisabled => {
                "output_script_invalid"
            }
            Self::StepOrder => "output_invalid_steps",
        }
    }
}

/// One editable ordered workflow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedWorkflow {
    pub name: String,
    pub base: OutputMode,
    pub steps: Vec<Step>,
    pub disabled: Vec<Step>,
    pub instructions: String,
    pub rules: String,
    pub format: String,
    pub script: String,
    pub script_enabled: bool,
}

impl Default for SavedWorkflow {
    fn default() -> Self {
        Self {
            name: "Default".to_owned(),
            base: OutputMode::Clean,
            steps: Step::DEFAULT_ORDER.to_vec(),
            disabled: vec![Step::Apple, Step::TypeScript],
            instructions: String::new(),
            rules: String::new(),
            format: "{text}".to_owned(),
            script: String::new(),
            script_enabled: false,
        }
    }
}

impl SavedWorkflow {
    pub fn validate(&self) -> Result<(), OutputValidationError> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(OutputValidationError::NameEmpty);
        }
        if name.chars().count() > 40 {
            return Err(OutputValidationError::NameTooLong);
        }
        if self.instructions.chars().count() > MAX_INSTRUCTIONS_UTF16 {
            return Err(OutputValidationError::LimitedField {
                field: "Instructions",
            });
        }
        if self.rules.chars().count() > MAX_RULES_CHARS {
            return Err(OutputValidationError::LimitedField { field: "Rules" });
        }
        if self.format.chars().count() > MAX_FORMAT_CHARS {
            return Err(OutputValidationError::LimitedField { field: "Template" });
        }
        parse_rules(&self.rules, false).map_err(|error| OutputValidationError::RuleSyntax {
            field: RuleField::WorkflowRules,
            line: error.line,
        })?;
        if !valid_template(&self.format) {
            return Err(OutputValidationError::InvalidTemplate);
        }
        if self.script.len() > MAX_SCRIPT_BYTES {
            return Err(OutputValidationError::ScriptTooLarge);
        }
        if self.script_enabled && self.script.trim().is_empty() {
            return Err(OutputValidationError::ScriptEmptyEnabled);
        }
        Ok(())
    }

    pub fn enabled(&self, step: Step) -> bool {
        if step == Step::TypeScript && !self.script_enabled {
            return false;
        }
        !self.disabled.contains(&step)
    }

    pub fn set_enabled(&mut self, step: Step, enabled: bool) {
        if step == Step::TypeScript && !self.script_enabled && enabled {
            return;
        }
        if enabled {
            self.disabled.retain(|candidate| *candidate != step);
        } else if !self.disabled.contains(&step) {
            self.disabled.push(step);
        }
    }

    pub fn move_step(&mut self, index: usize, delta: isize) -> bool {
        let Some(target) = index.checked_add_signed(delta) else {
            return false;
        };
        if index >= self.steps.len() || target >= self.steps.len() {
            return false;
        }
        self.steps.swap(index, target);
        true
    }

    pub fn ordered(&self) -> Vec<Step> {
        ordered_steps(
            &self
                .steps
                .iter()
                .map(|step| step.key().to_owned())
                .collect::<Vec<_>>(),
        )
    }

    pub fn to_workflow(&self) -> Workflow {
        Workflow {
            base: self.base,
            steps: self
                .steps
                .iter()
                .map(|step| step.key().to_owned())
                .collect(),
            disabled: self
                .disabled
                .iter()
                .map(|step| step.key().to_owned())
                .collect(),
            instructions: self.instructions.trim().to_owned(),
            rules: self.rules.clone(),
            format: self.format.clone(),
            script: self.script.clone(),
            script_enabled: self.script_enabled,
        }
    }
}

/// Step labels matching the legacy output editor.
pub fn step_title(step: Step) -> &'static str {
    match step {
        Step::Apple => "Apple Intelligence instructions",
        Step::Dictionary => "Dictionary",
        Step::Rules => "Workflow replacements",
        Step::Style => "Base style",
        Step::Template => "Template",
        Step::TypeScript => "TypeScript",
    }
}

pub fn mode_hint(mode: OutputMode) -> &'static str {
    match mode {
        OutputMode::Clean => "Standard punctuation and local cleanup.",
        OutputMode::Literal => "Keep spoken wording and apply the manual dictionary.",
        OutputMode::Developer => "Recognize technical terms and preserve commands.",
        OutputMode::Casual => "Drop the final period for chat messages.",
        OutputMode::Professional => "Expand common contractions and use a formal greeting.",
        OutputMode::Notes => "Say “next item” between bullet points.",
        OutputMode::Prompt => "Try “please create … context … constraints … output format …”.",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadOutcome {
    Loaded(OutputPreferences),
    NotFound(OutputPreferences),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputStoreError {
    IoRead,
    IoWrite,
    InvalidFormat,
    UnsupportedVersion,
    UnsafePath,
    Validation(OutputValidationError),
}

impl OutputStoreError {
    pub fn to_service_failure(&self) -> ServiceFailure {
        match self {
            Self::IoRead => ServiceFailure::OperationFailed {
                code: "output_preferences_read_failed",
                title: "Could not load output preferences",
                message: "Voxa loaded default output preferences instead.",
                retry: None,
            },
            Self::IoWrite => ServiceFailure::OperationFailed {
                code: "output_preferences_write_failed",
                title: "Could not save output preferences",
                message: "Your previous output preferences remain on disk. Check folder permissions and try again.",
                retry: None,
            },
            Self::InvalidFormat => ServiceFailure::OperationFailed {
                code: "output_preferences_invalid_format",
                title: "Saved output preferences are unreadable",
                message: "Voxa loaded defaults without overwriting the existing file.",
                retry: None,
            },
            Self::UnsupportedVersion => ServiceFailure::OperationFailed {
                code: "output_preferences_unsupported_version",
                title: "Unsupported output preferences version",
                message: "The saved file was written by a newer version. Loaded defaults without overwriting it.",
                retry: None,
            },
            Self::UnsafePath => ServiceFailure::OperationFailed {
                code: "output_preferences_unsafe_path",
                title: "Output preferences location rejected",
                message: "Refusing to read or write output preferences through an unsafe path.",
                retry: None,
            },
            Self::Validation(error) => ServiceFailure::OperationFailed {
                code: error.code(),
                title: "Invalid output preference",
                message: match error {
                    OutputValidationError::RuleSyntax { .. } => {
                        "Check the replacement syntax and try again."
                    }
                    OutputValidationError::InvalidTemplate => "Include {text} exactly once.",
                    OutputValidationError::NameEmpty => "Enter a workflow name.",
                    OutputValidationError::NameTooLong => "Enter a name up to 40 characters.",
                    OutputValidationError::LimitedField { .. } => {
                        "A workflow field exceeds its character limit."
                    }
                    OutputValidationError::ScriptEmptyEnabled => {
                        "Enter a script before enabling TypeScript."
                    }
                    OutputValidationError::ScriptTooLarge => "Enter a script of up to 8 KiB.",
                    OutputValidationError::ScriptDisabled => {
                        "Open TypeScript in the workflow editor to enable a trusted script."
                    }
                    OutputValidationError::StepOrder => "Choose a valid step order.",
                },
                retry: None,
            },
        }
    }
}

#[derive(Clone)]
enum StoreBackend {
    File(PathBuf),
    Memory(Rc<RefCell<Option<OutputPreferences>>>),
}

#[derive(Clone)]
pub struct OutputPreferencesStore {
    backend: StoreBackend,
}

impl OutputPreferencesStore {
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self {
            backend: StoreBackend::File(path.into()),
        }
    }

    pub fn memory() -> Self {
        Self {
            backend: StoreBackend::Memory(Rc::new(RefCell::new(None))),
        }
    }

    pub fn default_user_store() -> Option<Self> {
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        if !home.is_absolute() {
            return None;
        }
        Some(Self::file(
            home.join("Library/Application Support/Voxa/settings")
                .join(OUTPUT_PREFERENCES_FILENAME),
        ))
    }

    pub fn load(&self) -> Result<LoadOutcome, OutputStoreError> {
        match &self.backend {
            StoreBackend::Memory(cell) => Ok(match cell.borrow().clone() {
                Some(prefs) => LoadOutcome::Loaded(prefs),
                None => LoadOutcome::NotFound(OutputPreferences::default()),
            }),
            StoreBackend::File(path) => {
                if !path.is_absolute() {
                    return Err(OutputStoreError::UnsafePath);
                }
                match fs::symlink_metadata(path) {
                    Ok(metadata) => {
                        if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                            return Err(OutputStoreError::UnsafePath);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(LoadOutcome::NotFound(OutputPreferences::default()));
                    }
                    Err(_) => return Err(OutputStoreError::IoRead),
                }
                let contents = fs::read_to_string(path).map_err(|_| OutputStoreError::IoRead)?;
                let prefs = parse_output_preferences(&contents)?;
                prefs.validate().map_err(OutputStoreError::Validation)?;
                Ok(LoadOutcome::Loaded(prefs))
            }
        }
    }

    pub fn save(&self, prefs: &OutputPreferences) -> Result<(), OutputStoreError> {
        prefs.validate().map_err(OutputStoreError::Validation)?;
        match &self.backend {
            StoreBackend::Memory(cell) => {
                *cell.borrow_mut() = Some(prefs.clone());
                Ok(())
            }
            StoreBackend::File(path) => {
                if !path.is_absolute() {
                    return Err(OutputStoreError::UnsafePath);
                }
                let Some(parent) = path.parent() else {
                    return Err(OutputStoreError::UnsafePath);
                };
                fs::DirBuilder::new()
                    .recursive(true)
                    .create(parent)
                    .map_err(|_| OutputStoreError::IoWrite)?;
                if let Ok(metadata) = fs::symlink_metadata(path)
                    && (metadata.file_type().is_symlink() || !metadata.file_type().is_file())
                {
                    return Err(OutputStoreError::UnsafePath);
                }
                let payload = serialize_output_preferences(prefs);
                let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
                let temp = parent.join(format!(
                    ".{OUTPUT_PREFERENCES_FILENAME}.{}.{seq}.tmp",
                    std::process::id()
                ));
                let result = (|| {
                    let mut file =
                        fs::File::create(&temp).map_err(|_| OutputStoreError::IoWrite)?;
                    file.write_all(payload.as_bytes())
                        .map_err(|_| OutputStoreError::IoWrite)?;
                    file.sync_all().map_err(|_| OutputStoreError::IoWrite)?;
                    drop(file);
                    fs::rename(&temp, path).map_err(|_| OutputStoreError::IoWrite)?;
                    Ok(())
                })();
                if result.is_err() {
                    let _ = fs::remove_file(&temp);
                }
                result
            }
        }
    }
}

fn escape_field(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 8);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

fn unescape_field(value: &str) -> Option<String> {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            _ => return None,
        }
    }
    Some(out)
}

/// Serialize preferences as a strict versioned line document. Strings are
/// escaped so newlines, tabs and backslashes round-trip without ambiguity.
pub fn serialize_output_preferences(prefs: &OutputPreferences) -> String {
    let workflow = &prefs.workflow;
    let steps: Vec<&str> = workflow.steps.iter().map(|step| step.key()).collect();
    let disabled: Vec<&str> = workflow.disabled.iter().map(|step| step.key()).collect();
    let mut out = String::new();
    out.push_str(&format!("version={OUTPUT_PREFERENCES_SCHEMA_VERSION}\n"));
    out.push_str(&format!("default_mode={}\n", prefs.default_mode.name()));
    out.push_str(&format!("spoken_formatting={}\n", prefs.spoken_formatting));
    out.push_str(&format!("sound_alike={}\n", prefs.sound_alike));
    out.push_str(&format!("local_model={}\n", prefs.local_model));
    out.push_str(&format!("voice_commands={}\n", prefs.voice_commands));
    out.push_str(&format!("screen_terms={}\n", prefs.screen_terms));
    out.push_str(&format!("nearby_text={}\n", prefs.nearby_text));
    out.push_str(&format!("auto_learn={}\n", prefs.auto_learn));
    out.push_str(&format!("dictionary={}\n", escape_field(&prefs.dictionary)));
    out.push_str(&format!("snippets={}\n", escape_field(&prefs.snippets)));
    out.push_str(&format!("learned={}\n", escape_field(&prefs.learned)));
    out.push_str(&format!("workflow_name={}\n", escape_field(&workflow.name)));
    out.push_str(&format!("workflow_base={}\n", workflow.base.name()));
    out.push_str(&format!("workflow_steps={}\n", steps.join(",")));
    out.push_str(&format!("workflow_disabled={}\n", disabled.join(",")));
    out.push_str(&format!(
        "workflow_instructions={}\n",
        escape_field(&workflow.instructions)
    ));
    out.push_str(&format!(
        "workflow_rules={}\n",
        escape_field(&workflow.rules)
    ));
    out.push_str(&format!(
        "workflow_format={}\n",
        escape_field(&workflow.format)
    ));
    out.push_str(&format!(
        "workflow_script={}\n",
        escape_field(&workflow.script)
    ));
    out.push_str(&format!(
        "workflow_script_enabled={}\n",
        workflow.script_enabled
    ));
    out
}

fn parse_mode(name: &str) -> Option<OutputMode> {
    OutputMode::ALL
        .into_iter()
        .find(|mode| mode.name().eq_ignore_ascii_case(name))
}

fn parse_bool(value: &str) -> Option<bool> {
    match value {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

pub fn parse_output_preferences(input: &str) -> Result<OutputPreferences, OutputStoreError> {
    let mut prefs = OutputPreferences::default();
    let mut version = None;
    let mut seen_workflow = false;
    for line in input.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(OutputStoreError::InvalidFormat);
        };
        match key {
            "version" => {
                version = value.parse::<u32>().ok();
            }
            "default_mode" => {
                prefs.default_mode = parse_mode(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "spoken_formatting" => {
                prefs.spoken_formatting =
                    parse_bool(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "sound_alike" => {
                prefs.sound_alike = parse_bool(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "local_model" => {
                prefs.local_model = parse_bool(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "voice_commands" => {
                prefs.voice_commands = parse_bool(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "screen_terms" => {
                prefs.screen_terms = parse_bool(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "nearby_text" => {
                prefs.nearby_text = parse_bool(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "auto_learn" => {
                prefs.auto_learn = parse_bool(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "dictionary" => {
                prefs.dictionary = unescape_field(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "snippets" => {
                prefs.snippets = unescape_field(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "learned" => {
                prefs.learned = unescape_field(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "workflow_name" => {
                seen_workflow = true;
                prefs.workflow.name =
                    unescape_field(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "workflow_base" => {
                prefs.workflow.base = parse_mode(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "workflow_steps" => {
                let mut steps = Vec::new();
                for raw in value
                    .split(',')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                {
                    let step = Step::from_key(raw).ok_or(OutputStoreError::InvalidFormat)?;
                    if steps.contains(&step) {
                        return Err(OutputStoreError::InvalidFormat);
                    }
                    steps.push(step);
                }
                prefs.workflow.steps = steps;
            }
            "workflow_disabled" => {
                let mut disabled = Vec::new();
                for raw in value
                    .split(',')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                {
                    let step = Step::from_key(raw).ok_or(OutputStoreError::InvalidFormat)?;
                    if !disabled.contains(&step) {
                        disabled.push(step);
                    }
                }
                prefs.workflow.disabled = disabled;
            }
            "workflow_instructions" => {
                prefs.workflow.instructions =
                    unescape_field(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "workflow_rules" => {
                prefs.workflow.rules =
                    unescape_field(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "workflow_format" => {
                prefs.workflow.format =
                    unescape_field(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "workflow_script" => {
                prefs.workflow.script =
                    unescape_field(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            "workflow_script_enabled" => {
                prefs.workflow.script_enabled =
                    parse_bool(value).ok_or(OutputStoreError::InvalidFormat)?;
            }
            _ => {
                // Forward-compatible unknown scalar keys are ignored.
            }
        }
    }
    match version {
        Some(v) if v == OUTPUT_PREFERENCES_SCHEMA_VERSION => {}
        Some(_) => return Err(OutputStoreError::UnsupportedVersion),
        None => return Err(OutputStoreError::InvalidFormat),
    }
    if !seen_workflow {
        return Err(OutputStoreError::InvalidFormat);
    }
    prefs.validate().map_err(OutputStoreError::Validation)?;
    Ok(prefs)
}

/// Multiline text state used for vocabulary rules and workflow text.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TextAreaState {
    value: String,
    cursor: usize,
}

impl std::fmt::Debug for TextAreaState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TextAreaState")
            .field("value", &"<redacted>")
            .field("cursor", &self.cursor)
            .finish()
    }
}

impl TextAreaState {
    pub fn new(value: impl Into<String>) -> Self {
        let value = value.into();
        let cursor = value.len();
        Self { value, cursor }
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn set_value(&mut self, value: impl Into<String>) {
        self.value = value.into();
        self.cursor = self.value.len();
    }

    fn previous_boundary(&self, index: usize) -> usize {
        self.value[..index]
            .char_indices()
            .next_back()
            .map_or(0, |(offset, _)| offset)
    }

    fn next_boundary(&self, index: usize) -> usize {
        self.value[index..]
            .char_indices()
            .nth(1)
            .map_or(self.value.len(), |(offset, _)| index + offset)
    }

    fn insert(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.value.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    pub fn apply_key(&mut self, keystroke: &Keystroke) -> bool {
        let modifiers = &keystroke.modifiers;
        if modifiers.platform || modifiers.control || modifiers.function {
            return false;
        }
        match keystroke.key.as_str() {
            "backspace" => {
                if self.cursor > 0 {
                    let previous = self.previous_boundary(self.cursor);
                    self.value.drain(previous..self.cursor);
                    self.cursor = previous;
                }
                true
            }
            "delete" => {
                if self.cursor < self.value.len() {
                    let next = self.next_boundary(self.cursor);
                    self.value.drain(self.cursor..next);
                }
                true
            }
            "left" => {
                self.cursor = self.previous_boundary(self.cursor);
                true
            }
            "right" => {
                self.cursor = self.next_boundary(self.cursor);
                true
            }
            "home" => {
                self.cursor = 0;
                true
            }
            "end" => {
                self.cursor = self.value.len();
                true
            }
            "enter" => {
                self.insert("\n");
                true
            }
            "space" => {
                self.insert(keystroke.key_char.as_deref().unwrap_or(" "));
                true
            }
            _ => {
                let Some(character) = keystroke.key_char.as_deref() else {
                    return false;
                };
                if character.chars().any(char::is_control) {
                    return false;
                }
                self.insert(character);
                true
            }
        }
    }
}

/// Deterministic local style backend used for side-effect-free preview. It
/// preserves multilingual text and whitespace; optional AI and script steps
/// report unavailable so the previous text is kept.
pub struct PreviewBackend {
    pub script_unavailable: bool,
}

impl StyleFormatter for PreviewBackend {
    fn style(&mut self, text: &str, _mode: OutputMode) -> Result<String, AppError> {
        Ok(text.to_owned())
    }
}

impl TransformBackend for PreviewBackend {
    fn rewrite(&mut self, _text: &str, _instructions: &str) -> Result<String, TransformError> {
        Err(TransformError::Unavailable)
    }

    fn script(&mut self, _source: &str, _text: &str) -> Result<String, TransformError> {
        if self.script_unavailable {
            Err(TransformError::Unavailable)
        } else {
            Err(TransformError::Failed)
        }
    }
}

/// Result of a side-effect-free preview run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewOutcome {
    pub text: String,
    pub note: &'static str,
    pub report_bits: i32,
}

pub fn run_active_preview(prefs: &OutputPreferences, source: &str) -> PreviewOutcome {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return PreviewOutcome {
            text: String::new(),
            note: "Enter 1–4,000 characters.",
            report_bits: 0,
        };
    }
    if source.chars().count() > 4000 {
        return PreviewOutcome {
            text: String::new(),
            note: "Enter 1–4,000 characters.",
            report_bits: 0,
        };
    }
    let snippets = parse_rules(&prefs.snippets, false).unwrap_or_default();
    if let Some(expanded) = snippet_exact(source, &snippets) {
        return PreviewOutcome {
            text: expanded,
            note: "Exact snippet.",
            report_bits: 0,
        };
    }
    let dictionary = parse_rules(&prefs.dictionary, true).unwrap_or_default();
    let learned = parse_rules(&prefs.learned, true).unwrap_or_default();
    let mut combined = dictionary;
    for rule in learned {
        if !combined
            .iter()
            .any(|existing| existing.key.eq_ignore_ascii_case(&rule.key))
        {
            combined.push(rule);
        }
    }
    let flow = prefs.workflow.to_workflow();
    let mode = prefs.workflow.base;
    let mut backend = PreviewBackend {
        script_unavailable: true,
    };
    let (text, report) = apply_workflow(source, mode, &flow, &combined, false, &mut backend);
    let note = if report.script.is_some() {
        "Script unavailable. Kept input."
    } else if report.rewrite.is_some() {
        "AI skipped. Showing local rules."
    } else {
        "Preview updated locally."
    };
    PreviewOutcome {
        text,
        note,
        report_bits: report.bits(),
    }
}

fn snippet_exact(source: &str, snippets: &[Rule]) -> Option<String> {
    // Reuse portable rewrite semantics: an exact phrase snippet expands even
    // with trailing sentence punctuation.
    let expanded = rewrite(source, &[], snippets);
    (expanded != source).then_some(expanded)
}

type PreferencesListener = Rc<dyn Fn(&OutputPreferences, &mut Window, &mut App)>;

/// GPUI view for Output and text preferences.
pub struct OutputPreferencesView {
    theme: Theme,
    store: OutputPreferencesStore,
    preferences: OutputPreferences,
    default_mode_open: bool,
    base_mode_open: bool,
    dictionary: TextAreaState,
    snippets: TextAreaState,
    learned: TextAreaState,
    workflow_name: TextFieldState,
    instructions: TextAreaState,
    workflow_rules: TextAreaState,
    template: TextAreaState,
    script: TextAreaState,
    script_enabled: bool,
    preview_input: TextAreaState,
    preview_output: String,
    preview_note: Option<&'static str>,
    validation_error: Option<OutputValidationError>,
    status_note: Option<&'static str>,
    notifications: NotificationCenter,
    on_preferences_change: Option<PreferencesListener>,
    mode_focus: FocusHandle,
    dictionary_focus: FocusHandle,
    snippets_focus: FocusHandle,
    learned_focus: FocusHandle,
    name_focus: FocusHandle,
    instructions_focus: FocusHandle,
    rules_focus: FocusHandle,
    template_focus: FocusHandle,
    script_focus: FocusHandle,
    preview_input_focus: FocusHandle,
    preview_run_focus: FocusHandle,
    save_focus: FocusHandle,
    reset_focus: FocusHandle,
    step_focuses: Vec<(FocusHandle, FocusHandle, FocusHandle)>,
    last_focus: FocusHandle,
    _focus_subscriptions: Vec<gpui::Subscription>,
}

impl OutputPreferencesView {
    pub fn new(
        store: OutputPreferencesStore,
        theme: Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut notifications = NotificationCenter::default();
        let (preferences, status_note) = match store.load() {
            Ok(LoadOutcome::Loaded(loaded)) => (loaded, Some("Loaded saved output preferences.")),
            Ok(LoadOutcome::NotFound(defaults)) => (defaults, None),
            Err(error) => {
                notifications.push_failure(error.to_service_failure());
                (OutputPreferences::default(), None)
            }
        };
        let default_mode_open = false;
        let base_mode_open = false;
        let dictionary = TextAreaState::new(preferences.dictionary.clone());
        let snippets = TextAreaState::new(preferences.snippets.clone());
        let learned = TextAreaState::new(preferences.learned.clone());
        let workflow_name = TextFieldState::new(preferences.workflow.name.clone());
        let instructions = TextAreaState::new(preferences.workflow.instructions.clone());
        let workflow_rules = TextAreaState::new(preferences.workflow.rules.clone());
        let template = TextAreaState::new(preferences.workflow.format.clone());
        let script = TextAreaState::new(preferences.workflow.script.clone());
        let script_enabled = preferences.workflow.script_enabled;
        let preview_input =
            TextAreaState::new("hey I’m running late can you move the call to three");
        let preview_output = String::new();
        let preview_note = None;
        let validation_error = None;
        let mode_focus = cx.focus_handle().tab_stop(true);
        let dictionary_focus = cx.focus_handle().tab_stop(true);
        let snippets_focus = cx.focus_handle().tab_stop(true);
        let learned_focus = cx.focus_handle().tab_stop(false);
        let name_focus = cx.focus_handle().tab_stop(true);
        let instructions_focus = cx.focus_handle().tab_stop(true);
        let rules_focus = cx.focus_handle().tab_stop(true);
        let template_focus = cx.focus_handle().tab_stop(true);
        let script_focus = cx.focus_handle().tab_stop(true);
        let preview_input_focus = cx.focus_handle().tab_stop(true);
        let preview_run_focus = cx.focus_handle().tab_stop(true);
        let save_focus = cx.focus_handle().tab_stop(true);
        let reset_focus = cx.focus_handle().tab_stop(true);
        let step_focuses = (0..6)
            .map(|_| {
                (
                    cx.focus_handle().tab_stop(true),
                    cx.focus_handle().tab_stop(true),
                    cx.focus_handle().tab_stop(true),
                )
            })
            .collect();
        let last_focus = mode_focus.clone();
        let mut _subscriptions = Vec::new();
        let tracked = [
            mode_focus.clone(),
            dictionary_focus.clone(),
            snippets_focus.clone(),
            learned_focus.clone(),
            name_focus.clone(),
            instructions_focus.clone(),
            rules_focus.clone(),
            template_focus.clone(),
            script_focus.clone(),
            preview_input_focus.clone(),
            preview_run_focus.clone(),
            save_focus.clone(),
            reset_focus.clone(),
        ];
        for handle in tracked {
            let remembered = handle.clone();
            _subscriptions.push(cx.on_focus(&handle, window, move |this: &mut Self, _, _| {
                this.last_focus = remembered.clone();
            }));
        }
        Self {
            theme,
            store,
            preferences,
            default_mode_open,
            base_mode_open,
            dictionary,
            snippets,
            learned,
            workflow_name,
            instructions,
            workflow_rules,
            template,
            script,
            script_enabled,
            preview_input,
            preview_output,
            preview_note,
            validation_error,
            status_note,
            notifications,
            on_preferences_change: None,
            mode_focus,
            dictionary_focus,
            snippets_focus,
            learned_focus,
            name_focus,
            instructions_focus,
            rules_focus,
            template_focus,
            script_focus,
            preview_input_focus,
            preview_run_focus,
            save_focus,
            reset_focus,
            step_focuses,
            last_focus,
            _focus_subscriptions: _subscriptions,
        }
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    pub fn set_on_preferences_change(
        &mut self,
        listener: impl Fn(&OutputPreferences, &mut Window, &mut App) + 'static,
    ) {
        self.on_preferences_change = Some(Rc::new(listener));
    }

    pub fn preferences(&self) -> &OutputPreferences {
        &self.preferences
    }

    pub fn preview_output(&self) -> &str {
        &self.preview_output
    }

    pub fn dictionary_text(&self) -> &str {
        self.dictionary.value()
    }

    pub fn template_text(&self) -> &str {
        self.template.value()
    }

    pub fn validation_message(&self) -> Option<String> {
        self.validation_error.map(OutputValidationError::message)
    }

    pub fn active_preferences(&self) -> OutputPreferences {
        self.collect_candidate()
    }

    #[cfg(test)]
    pub fn set_dictionary_for_test(&mut self, value: &str) {
        self.dictionary.set_value(value);
    }

    #[cfg(test)]
    pub fn set_preview_input_for_test(&mut self, value: &str) {
        self.preview_input.set_value(value);
    }

    #[cfg(test)]
    pub fn save_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save(window, cx);
    }

    #[cfg(test)]
    pub fn notifications(&self) -> &NotificationCenter {
        &self.notifications
    }

    #[cfg(test)]
    pub fn validation_error(&self) -> Option<OutputValidationError> {
        self.validation_error
    }

    pub fn focus_initial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.last_focus.focus(window);
        cx.notify();
    }

    pub fn dismiss_active(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.default_mode_open || self.base_mode_open {
            self.default_mode_open = false;
            self.base_mode_open = false;
            self.last_focus.focus(window);
            cx.notify();
            return true;
        }
        if self.notifications.dismiss_topmost().is_some() {
            cx.notify();
            return true;
        }
        false
    }

    fn collect_candidate(&self) -> OutputPreferences {
        let mut candidate = self.preferences.clone();
        candidate.dictionary = self.dictionary.value().to_owned();
        candidate.snippets = self.snippets.value().to_owned();
        candidate.learned = self.learned.value().to_owned();
        candidate.workflow.name = self.workflow_name.value().trim().to_owned();
        candidate.workflow.instructions = self.instructions.value().to_owned();
        candidate.workflow.rules = self.workflow_rules.value().to_owned();
        candidate.workflow.format = self.template.value().to_owned();
        candidate.workflow.script = self.script.value().to_owned();
        candidate.workflow.script_enabled = self.script_enabled;
        candidate
    }

    fn persist_candidate(
        &mut self,
        candidate: OutputPreferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match candidate.validate() {
            Ok(()) => {}
            Err(error) => {
                self.validation_error = Some(error);
                cx.notify();
                return false;
            }
        }
        match self.store.save(&candidate) {
            Ok(()) => {
                self.preferences = candidate;
                self.validation_error = None;
                self.status_note = Some("Saved.");
                if let Some(listener) = self.on_preferences_change.clone() {
                    listener(&self.preferences, window, cx);
                }
                cx.notify();
                true
            }
            Err(error) => {
                self.notifications.push_failure(error.to_service_failure());
                cx.notify();
                false
            }
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let candidate = self.collect_candidate();
        self.persist_candidate(candidate, window, cx);
    }

    fn reset_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let defaults = OutputPreferences::default();
        match self.store.save(&defaults) {
            Ok(()) => {
                self.apply_preferences(&defaults);
                self.validation_error = None;
                self.status_note = Some("Defaults restored.");
                self.preview_output.clear();
                self.preview_note = None;
                if let Some(listener) = self.on_preferences_change.clone() {
                    listener(&self.preferences, window, cx);
                }
            }
            Err(error) => {
                self.notifications.push_failure(error.to_service_failure());
            }
        }
        cx.notify();
    }

    fn apply_preferences(&mut self, preferences: &OutputPreferences) {
        self.preferences = preferences.clone();
        self.dictionary.set_value(preferences.dictionary.clone());
        self.snippets.set_value(preferences.snippets.clone());
        self.learned.set_value(preferences.learned.clone());
        self.workflow_name
            .set_value(preferences.workflow.name.clone());
        self.instructions
            .set_value(preferences.workflow.instructions.clone());
        self.workflow_rules
            .set_value(preferences.workflow.rules.clone());
        self.template.set_value(preferences.workflow.format.clone());
        self.script.set_value(preferences.workflow.script.clone());
        self.script_enabled = preferences.workflow.script_enabled;
    }

    fn set_formatting_flag(
        &mut self,
        update: impl FnOnce(&mut OutputPreferences),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut candidate = self.collect_candidate();
        update(&mut candidate);
        self.persist_candidate(candidate, window, cx);
    }

    fn set_default_mode(&mut self, mode: OutputMode, window: &mut Window, cx: &mut Context<Self>) {
        self.default_mode_open = false;
        let mut candidate = self.collect_candidate();
        candidate.default_mode = mode;
        candidate.workflow.base = mode;
        self.persist_candidate(candidate, window, cx);
    }

    fn set_base_mode(&mut self, mode: OutputMode, window: &mut Window, cx: &mut Context<Self>) {
        self.base_mode_open = false;
        let mut candidate = self.collect_candidate();
        candidate.workflow.base = mode;
        self.persist_candidate(candidate, window, cx);
    }

    fn move_step(
        &mut self,
        index: usize,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut candidate = self.collect_candidate();
        if candidate.workflow.move_step(index, delta) {
            self.persist_candidate(candidate, window, cx);
        }
    }

    fn toggle_step(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(step) = self.preferences.workflow.steps.get(index).copied() else {
            return;
        };
        if step == Step::TypeScript && !self.script_enabled {
            self.validation_error = Some(OutputValidationError::ScriptDisabled);
            cx.notify();
            return;
        }
        let mut candidate = self.collect_candidate();
        let next = !candidate.workflow.enabled(step);
        candidate.workflow.set_enabled(step, next);
        self.persist_candidate(candidate, window, cx);
    }

    fn run_preview(&mut self, cx: &mut Context<Self>) {
        let candidate = self.collect_candidate();
        if let Err(error) = candidate.validate() {
            self.validation_error = Some(error);
            self.preview_output.clear();
            self.preview_note = Some("Fix validation errors before previewing.");
            cx.notify();
            return;
        }
        self.preferences = candidate;
        self.validation_error = None;
        let outcome = run_active_preview(&self.preferences, self.preview_input.value());
        self.preview_output = outcome.text;
        self.preview_note = Some(outcome.note);
        cx.notify();
    }

    pub fn accessible_nodes(&self) -> Vec<AccessibilityNode> {
        let mut nodes = Vec::new();
        for item in self.notifications.items() {
            let id = format!("output-notification-{}", item.id().get());
            nodes.push(
                AccessibilityNode::new(id, AccessibleRole::Alert, item.title())
                    .description(item.message()),
            );
        }
        nodes.push(
            AccessibilityNode::new(
                "output-default-mode",
                AccessibleRole::ComboBox,
                "Default writing mode",
            )
            .description(self.preferences.default_mode.name())
            .state(AccessibleState {
                focusable: true,
                expanded: Some(self.default_mode_open),
                ..Default::default()
            })
            .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new(
                "output-workflow-name",
                AccessibleRole::TextField,
                "Workflow name",
            )
            .state(AccessibleState {
                focusable: true,
                ..Default::default()
            })
            .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new(
                "output-base-mode",
                AccessibleRole::ComboBox,
                "Workflow writing mode",
            )
            .description(self.preferences.workflow.base.name())
            .state(AccessibleState {
                focusable: true,
                expanded: Some(self.base_mode_open),
                ..Default::default()
            })
            .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new("output-dictionary", AccessibleRole::TextField, "Dictionary")
                .description("Words and replacements, one per line")
                .state(AccessibleState {
                    focusable: true,
                    ..Default::default()
                })
                .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new(
                "output-snippets",
                AccessableRoleAlias::text_field(),
                "Snippets",
            )
            .description("Snippet trigger => replacement")
            .state(AccessibleState {
                focusable: true,
                ..Default::default()
            })
            .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new(
                "output-instructions",
                AccessibleRole::TextField,
                "Instructions",
            )
            .state(AccessibleState {
                focusable: true,
                ..Default::default()
            })
            .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new(
                "output-rules",
                AccessibleRole::TextField,
                "Workflow replacements",
            )
            .state(AccessibleState {
                focusable: true,
                ..Default::default()
            })
            .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new("output-template", AccessibleRole::TextField, "Template")
                .state(AccessibleState {
                    focusable: true,
                    ..Default::default()
                })
                .tab_stop(true),
        );
        for (index, step) in self.preferences.workflow.steps.iter().enumerate() {
            let title = step_title(*step);
            nodes.push(
                AccessibilityNode::new(
                    format!("output-step-{index}"),
                    AccessibleRole::Switch,
                    title,
                )
                .state(AccessibleState {
                    focusable: true,
                    checked: Some(self.preferences.workflow.enabled(*step)),
                    ..Default::default()
                })
                .tab_stop(true),
            );
            nodes.push(
                AccessibilityNode::new(
                    format!("output-step-{index}-up"),
                    AccessibleRole::Button,
                    format!("Move {title} up"),
                )
                .state(AccessibleState {
                    focusable: index > 0,
                    disabled: index == 0,
                    ..Default::default()
                })
                .tab_stop(index > 0),
            );
            nodes.push(
                AccessibilityNode::new(
                    format!("output-step-{index}-down"),
                    AccessibleRole::Button,
                    format!("Move {title} down"),
                )
                .state(AccessibleState {
                    focusable: index + 1 < self.preferences.workflow.steps.len(),
                    disabled: index + 1 >= self.preferences.workflow.steps.len(),
                    ..Default::default()
                })
                .tab_stop(index + 1 < self.preferences.workflow.steps.len()),
            );
        }
        nodes.push(
            AccessibilityNode::new(
                "output-script",
                AccessibleRole::TextField,
                "TypeScript script",
            )
            .state(AccessibleState {
                focusable: true,
                ..Default::default()
            })
            .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new(
                "output-preview-input",
                AccessibleRole::TextField,
                "Sample dictation",
            )
            .state(AccessibleState {
                focusable: true,
                ..Default::default()
            })
            .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new("output-preview-run", AccessibleRole::Button, "Test output")
                .state(AccessibleState {
                    focusable: true,
                    ..Default::default()
                })
                .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new("output-preview-result", AccessibleRole::Status, "Result")
                .description(self.preview_note.unwrap_or("Run Test output to preview.")),
        );
        if let Some(error) = self.validation_error {
            nodes.push(
                AccessibilityNode::new("output-validation", AccessibleRole::Alert, error.message())
                    .description(error.code()),
            );
        }
        nodes.push(
            AccessibilityNode::new("output-save", AccessibleRole::Button, "Save changes")
                .state(AccessibleState {
                    focusable: true,
                    ..Default::default()
                })
                .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new("output-reset", AccessibleRole::Button, "Use defaults")
                .state(AccessibleState {
                    focusable: true,
                    ..Default::default()
                })
                .tab_stop(true),
        );
        nodes
    }
}

// Small helper to avoid repeating the role literal in the accessibility list.
struct AccessableRoleAlias;
impl AccessableRoleAlias {
    const fn text_field() -> AccessibleRole {
        AccessibleRole::TextField
    }
}

fn section_card(theme: Theme, id: &'static str, title: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .flex_col()
        .gap(px(theme.spacing.sm))
        .p(px(theme.spacing.md))
        .rounded(px(theme.radii.panel))
        .border_1()
        .border_color(theme.palette.border)
        .bg(theme.palette.surface)
        .child(
            div()
                .text_token(theme.typography.heading)
                .text_color(theme.palette.text_primary)
                .child(title),
        )
}

fn mode_labels() -> Vec<SharedString> {
    OutputMode::ALL
        .iter()
        .map(|mode| SharedString::new_static(mode.name()))
        .collect()
}

fn mode_index(mode: OutputMode) -> usize {
    OutputMode::ALL
        .iter()
        .position(|candidate| *candidate == mode)
        .unwrap_or(0)
}

fn mode_from_index(index: usize) -> Option<OutputMode> {
    OutputMode::ALL.get(index).copied()
}

fn text_area_element(
    theme: Theme,
    id: SharedString,
    state: TextAreaState,
    focus: FocusHandle,
    disabled: bool,
    height: f32,
    on_change: impl Fn(&TextAreaState, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let selector_id = id.clone();
    let focus_for_click = focus.clone();
    let focus_for_track = focus.clone();
    let current = state.clone();
    let on_change = Rc::new(on_change);
    let value = state.value();
    div()
        .id(id.clone())
        .debug_selector(move || selector_id.to_string())
        .when(!disabled, move |element| {
            element.track_focus(&focus_for_track)
        })
        .tab_stop(!disabled)
        .min_h(px(height))
        .w_full()
        .p(px(theme.spacing.sm))
        .rounded(px(theme.radii.control))
        .border_1()
        .border_color(theme.palette.border)
        .bg(theme.palette.surface)
        .when(disabled, |element| element.opacity(0.65))
        .when(!disabled, |element| {
            element
                .cursor_text()
                .focus(move |style| {
                    style
                        .border_color(theme.palette.border_focus)
                        .shadow(theme.focus_ring_shadows())
                })
                .on_mouse_down(gpui::MouseButton::Left, move |_, window, _| {
                    focus_for_click.focus(window);
                })
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    let mut next = current.clone();
                    let handled = next.apply_key(&event.keystroke);
                    if handled {
                        cx.stop_propagation();
                    }
                    if handled && next != current {
                        on_change(&next, window, cx);
                    }
                })
        })
        .child(
            div()
                .text_token(theme.typography.small)
                .text_color(if value.is_empty() {
                    theme.palette.text_secondary
                } else {
                    theme.palette.text_primary
                })
                .whitespace_normal()
                .child(if value.is_empty() {
                    " ".to_owned()
                } else {
                    value.to_owned()
                }),
        )
}

impl Render for OutputPreferencesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let prefs = self.preferences.clone();
        let notifications: Vec<_> = self.notifications.items().to_vec();
        let validation_error = self.validation_error;
        let default_mode_open = self.default_mode_open;
        let base_mode_open = self.base_mode_open;
        let dictionary_state = self.dictionary.clone();
        let snippets_state = self.snippets.clone();
        let instructions_state = self.instructions.clone();
        let rules_state = self.workflow_rules.clone();
        let template_state = self.template.clone();
        let script_state = self.script.clone();
        let preview_state = self.preview_input.clone();
        let preview_output = self.preview_output.clone();
        let preview_note = self.preview_note;
        let status_note = self.status_note;
        let script_enabled = self.script_enabled;

        let default_mode_select =
            Select::new(theme, "output-default-mode", self.mode_focus.clone())
                .label("Default writing mode")
                .options(mode_labels())
                .selected(Some(mode_index(prefs.default_mode)))
                .expanded(default_mode_open)
                .on_toggle(cx.listener(|this, _, _, cx| {
                    this.default_mode_open = !this.default_mode_open;
                    this.base_mode_open = false;
                    cx.notify();
                }))
                .on_select(cx.listener(|this, click: &SelectOptionClick, window, cx| {
                    if let Some(mode) = mode_from_index(click.index) {
                        this.set_default_mode(mode, window, cx);
                    }
                }));

        let base_mode_select = Select::new(theme, "output-base-mode", self.default_mode_focus())
            .label("Workflow writing mode")
            .options(mode_labels())
            .selected(Some(mode_index(prefs.workflow.base)))
            .expanded(base_mode_open)
            .on_toggle(cx.listener(|this, _, _, cx| {
                this.base_mode_open = !this.base_mode_open;
                this.default_mode_open = false;
                cx.notify();
            }))
            .on_select(cx.listener(|this, click: &SelectOptionClick, window, cx| {
                if let Some(mode) = mode_from_index(click.index) {
                    this.set_base_mode(mode, window, cx);
                }
            }));

        let name_input = TextField::new(
            theme,
            "output-workflow-name",
            self.workflow_name.clone(),
            self.name_focus.clone(),
        )
        .label("Workflow name")
        .on_change(cx.listener(|this, next: &TextFieldState, _, cx| {
            this.workflow_name = next.clone();
            cx.notify();
        }));

        let dictionary_area = text_area_element(
            theme,
            SharedString::new_static("output-dictionary"),
            dictionary_state,
            self.dictionary_focus.clone(),
            false,
            64.0,
            cx.listener(|this, next: &TextAreaState, _, cx| {
                this.dictionary = next.clone();
                cx.notify();
            }),
        );
        let snippets_area = text_area_element(
            theme,
            SharedString::new_static("output-snippets"),
            snippets_state,
            self.snippets_focus.clone(),
            false,
            54.0,
            cx.listener(|this, next: &TextAreaState, _, cx| {
                this.snippets = next.clone();
                cx.notify();
            }),
        );
        let instructions_area = text_area_element(
            theme,
            SharedString::new_static("output-instructions"),
            instructions_state,
            self.instructions_focus.clone(),
            false,
            54.0,
            cx.listener(|this, next: &TextAreaState, _, cx| {
                this.instructions = next.clone();
                cx.notify();
            }),
        );
        let rules_area = text_area_element(
            theme,
            SharedString::new_static("output-rules"),
            rules_state,
            self.rules_focus.clone(),
            false,
            54.0,
            cx.listener(|this, next: &TextAreaState, _, cx| {
                this.workflow_rules = next.clone();
                cx.notify();
            }),
        );
        let template_area = text_area_element(
            theme,
            SharedString::new_static("output-template"),
            template_state,
            self.template_focus.clone(),
            false,
            44.0,
            cx.listener(|this, next: &TextAreaState, _, cx| {
                this.template = next.clone();
                cx.notify();
            }),
        );
        let script_area = text_area_element(
            theme,
            SharedString::new_static("output-script"),
            script_state,
            self.script_focus.clone(),
            false,
            54.0,
            cx.listener(|this, next: &TextAreaState, _, cx| {
                this.script = next.clone();
                cx.notify();
            }),
        );
        let preview_area = text_area_element(
            theme,
            SharedString::new_static("output-preview-input"),
            preview_state,
            self.preview_input_focus.clone(),
            false,
            54.0,
            cx.listener(|this, next: &TextAreaState, _, cx| {
                this.preview_input = next.clone();
                cx.notify();
            }),
        );

        let mut formatting_card =
            section_card(theme, "output-formatting-card", "Formatting & text")
                .child(default_mode_select)
                .child(ValidationMessage::hint(
                    theme,
                    "output-mode-hint",
                    mode_hint(prefs.default_mode),
                ));
        for (id, label, checked, setter) in [
            (
                "output-spoken-formatting",
                "Convert spoken punctuation, symbols and formatting",
                prefs.spoken_formatting,
                0u8,
            ),
            (
                "output-sound-alike",
                "Match similar-sounding names in my dictionary",
                prefs.sound_alike,
                1,
            ),
            (
                "output-local-model",
                "Also refine punctuation with Apple Intelligence",
                prefs.local_model,
                2,
            ),
            (
                "output-voice-commands",
                "Enable editing and learning in all modes except Literal",
                prefs.voice_commands,
                3,
            ),
            (
                "output-screen-terms",
                "Use visible identifiers in Developer mode",
                prefs.screen_terms,
                4,
            ),
            (
                "output-nearby-text",
                "Adapt Clean mode to the sentence around the cursor",
                prefs.nearby_text,
                5,
            ),
            (
                "output-auto-learn",
                "Learn spelling changes after paste",
                prefs.auto_learn,
                6,
            ),
        ] {
            let focus = cx.focus_handle().tab_stop(true);
            formatting_card =
                formatting_card.child(Toggle::new(theme, id, label, checked, focus).on_click(
                    cx.listener(move |this, _, window, cx| {
                        this.set_formatting_flag(
                            |candidate| match setter {
                                0 => candidate.spoken_formatting = !candidate.spoken_formatting,
                                1 => candidate.sound_alike = !candidate.sound_alike,
                                2 => candidate.local_model = !candidate.local_model,
                                3 => candidate.voice_commands = !candidate.voice_commands,
                                4 => candidate.screen_terms = !candidate.screen_terms,
                                5 => candidate.nearby_text = !candidate.nearby_text,
                                _ => candidate.auto_learn = !candidate.auto_learn,
                            },
                            window,
                            cx,
                        );
                    }),
                ));
        }

        let vocabulary_card = section_card(theme, "output-vocabulary-card", "Vocabulary")
            .child(
                div()
                    .text_token(theme.typography.label)
                    .text_color(theme.palette.text_primary)
                    .child("Dictionary • one word or replacement per line"),
            )
            .child(dictionary_area)
            .child(
                div()
                    .text_token(theme.typography.label)
                    .text_color(theme.palette.text_primary)
                    .child("Snippets • trigger => replacement; use \\n for line breaks"),
            )
            .child(snippets_area)
            .child(
                div()
                    .text_token(theme.typography.caption)
                    .text_color(theme.palette.text_secondary)
                    .whitespace_normal()
                    .child("Dictionary entries come before learned spellings. Matching ignores case and prefers longer phrases."),
            );

        let steps = prefs.workflow.steps.clone();
        let step_rows = steps.iter().enumerate().map(|(index, step)| {
            let title = step_title(*step);
            let enabled = prefs.workflow.enabled(*step);
            let (toggle_focus, up_focus, down_focus) =
                self.step_focuses.get(index).cloned().unwrap_or_else(|| {
                    (
                        self.last_focus.clone(),
                        self.last_focus.clone(),
                        self.last_focus.clone(),
                    )
                });
            let can_up = index > 0;
            let can_down = index + 1 < steps.len();
            let disabled = *step == Step::TypeScript && !script_enabled;
            div()
                .id(SharedString::from(format!("output-step-row-{index}")))
                .debug_selector({
                    let id = format!("output-step-row-{index}");
                    move || id.clone()
                })
                .flex()
                .items_center()
                .gap(px(theme.spacing.sm))
                .child(
                    Toggle::new(
                        theme,
                        format!("output-step-{index}"),
                        title,
                        enabled,
                        toggle_focus,
                    )
                    .disabled(disabled)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_step(index, window, cx);
                    })),
                )
                .child(
                    Button::new(theme, format!("output-step-{index}-up"), "↑", up_focus)
                        .variant(ButtonVariant::Secondary)
                        .compact(true)
                        .disabled(!can_up)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.move_step(index, -1, window, cx);
                        })),
                )
                .child(
                    Button::new(theme, format!("output-step-{index}-down"), "↓", down_focus)
                        .variant(ButtonVariant::Secondary)
                        .compact(true)
                        .disabled(!can_down)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.move_step(index, 1, window, cx);
                        })),
                )
        });

        let workflow_card = section_card(theme, "output-workflow-card", "Ordered workflow")
            .child(name_input)
            .child(base_mode_select)
            .child(
                div()
                    .text_token(theme.typography.small)
                    .text_color(theme.palette.text_secondary)
                    .whitespace_normal()
                    .child("Steps run from top to bottom after speech cleanup. Uncheck a step to skip it."),
            )
            .children(step_rows)
            .child(
                div()
                    .text_token(theme.typography.label)
                    .text_color(theme.palette.text_primary)
                    .child("Apple Intelligence instructions • optional"),
            )
            .child(instructions_area)
            .child(
                div()
                    .text_token(theme.typography.label)
                    .text_color(theme.palette.text_primary)
                    .child("Replacements • one per line, e.g. team => Design team"),
            )
            .child(rules_area)
            .child(
                div()
                    .text_token(theme.typography.label)
                    .text_color(theme.palette.text_primary)
                    .child("Template • place {text} where the dictation should go"),
            )
            .child(template_area)
            .child(
                Toggle::new(
                    theme,
                    "output-script-enabled",
                    "Enable this script for this workflow",
                    script_enabled,
                    self.script_focus.clone(),
                )
                .accessible_description("Only enable code you trust. Requires local Node 26+."),
            )
            .child(
                div()
                    .text_token(theme.typography.label)
                    .text_color(theme.palette.text_primary)
                    .child("TypeScript transform"),
            )
            .child(script_area)
            .child(ValidationMessage::hint(
                theme,
                "output-script-hint",
                "Return text within 150 ms. On failure the next step gets the original input. Voxa grants no file, network or process access.",
            ));

        let preview_card = section_card(theme, "output-preview-card", "Test output")
            .child(
                div()
                    .text_token(theme.typography.label)
                    .text_color(theme.palette.text_primary)
                    .child("Sample dictation"),
            )
            .child(preview_area)
            .child(
                div().flex().flex_wrap().items_center().gap(px(theme.spacing.sm)).child(
                    Button::new(
                        theme,
                        "output-preview-run",
                        "Test output",
                        self.preview_run_focus.clone(),
                    )
                    .variant(ButtonVariant::Primary)
                    .compact(true)
                    .on_click(cx.listener(|this, _, _, cx| this.run_preview(cx))),
                ),
            )
            .child(
                div()
                    .id("output-preview-result")
                    .debug_selector(|| "output-preview-result".to_owned())
                    .text_token(theme.typography.small)
                    .text_color(theme.palette.text_primary)
                    .whitespace_normal()
                    .child(if preview_output.is_empty() {
                        "Run Test output to preview.".to_owned()
                    } else {
                        preview_output
                    }),
            )
            .when_some(preview_note, |card, note| {
                card.child(ValidationMessage::hint(theme, "output-preview-note", note))
            })
            .child(ValidationMessage::hint(
                theme,
                "output-preview-privacy",
                "Runs locally without editor context, voice actions or pasting. Samples stay out of history and replay.",
            ));

        let save_button = Button::new(
            theme,
            "output-save",
            "Save changes",
            self.save_focus.clone(),
        )
        .variant(ButtonVariant::Primary)
        .compact(true)
        .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)));
        let reset_button = Button::new(
            theme,
            "output-reset",
            "Use defaults",
            self.reset_focus.clone(),
        )
        .variant(ButtonVariant::Secondary)
        .compact(true)
        .on_click(cx.listener(|this, _, window, cx| this.reset_defaults(window, cx)));

        div()
            .id("voxa-output-view")
            .debug_selector(|| "voxa-output-view".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .gap(px(theme.spacing.md))
            .overflow_y_scroll()
            .children(notifications.into_iter().map(|item| {
                let id = item.id();
                let banner_id = format!("output-notification-{}", id.get());
                crate::feedback::NotificationBanner::new(theme, banner_id, item).on_dismiss(
                    cx.listener(move |this, _, _, cx| {
                        this.notifications.dismiss(id);
                        cx.notify();
                    }),
                )
            }))
            .when_some(validation_error, |root, error| {
                root.child(ValidationMessage::error(
                    theme,
                    "output-validation",
                    error.message(),
                ))
            })
            .when_some(status_note, |root, note| {
                root.child(
                    div()
                        .id("output-status-note")
                        .debug_selector(|| "output-status-note".to_owned())
                        .text_token(theme.typography.caption)
                        .text_color(theme.palette.text_secondary)
                        .child(note),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(theme.spacing.sm))
                    .child(save_button)
                    .child(reset_button),
            )
            .child(formatting_card)
            .child(vocabulary_card)
            .child(workflow_card)
            .child(preview_card)
    }
}

impl OutputPreferencesView {
    fn default_mode_focus(&self) -> FocusHandle {
        self.mode_focus.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::AppOwner;
    use gpui::{
        Bounds, Point, Size, TestAppContext, VisualTestContext, WindowBounds, WindowOptions,
    };

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "voxa-output-test-{label}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn open_output_view(
        cx: &mut TestAppContext,
        store: OutputPreferencesStore,
    ) -> (
        AppOwner,
        gpui::Entity<OutputPreferencesView>,
        VisualTestContext,
    ) {
        let (owner, _bridge) = AppOwner::create();
        let bounds = Bounds::new(Point::default(), Size::new(px(740.), px(3200.)));
        let handle = cx
            .update(|cx| {
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    |window, cx| {
                        let theme = Theme::for_window(window);
                        cx.new(|cx| OutputPreferencesView::new(store, theme, window, cx))
                    },
                )
            })
            .expect("output window opens");
        let view = handle.root(cx).expect("output view root");
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.run_until_parked();
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        (owner, view, visual)
    }

    #[gpui::test]
    fn edits_formatting_and_vocabulary_and_persists_across_restart(cx: &mut TestAppContext) {
        let dir = TempDir::new("persist");
        let path = dir.0.join("output-preferences-v1.txt");
        let (_owner, view, mut visual) = open_output_view(cx, OutputPreferencesStore::file(&path));
        visual.update(|window, cx| {
            let view = view.read(cx);
            let nodes = view.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("voxa-output-view").is_some());
        // Toggle spoken formatting through the UI.
        let spoken = visual
            .debug_bounds("output-spoken-formatting")
            .unwrap()
            .center();
        visual.simulate_click(spoken, Default::default());
        visual.update(|window, cx| {
            assert!(view.read(cx).preferences().spoken_formatting);
            let _ = window.draw(cx);
        });
        // Edit the dictionary with multilingual text through the text area.
        let dict = visual.debug_bounds("output-dictionary").unwrap().center();
        visual.simulate_click(dict, Default::default());
        visual.simulate_keystrokes("a");
        visual.update(|window, cx| {
            assert!(view.read(cx).dictionary.value().contains('a'));
            let _ = window.draw(cx);
        });
        // Save explicitly and reopen the store in a brand-new view.
        let save = visual.debug_bounds("output-save").unwrap().center();
        visual.simulate_click(save, Default::default());
        visual.update(|window, cx| {
            assert_eq!(view.read(cx).validation_error(), None);
            let _ = window.draw(cx);
        });
        drop(view);
        let (_owner2, view2, mut visual2) =
            open_output_view(cx, OutputPreferencesStore::file(&path));
        visual2.update(|window, cx| {
            let prefs = view2.read(cx).preferences().clone();
            assert!(prefs.spoken_formatting);
            assert!(prefs.dictionary.contains('a'));
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn preview_preserves_multilingual_text_and_ordered_transformations(cx: &mut TestAppContext) {
        let dir = TempDir::new("preview");
        let path = dir.0.join("output-preferences-v1.txt");
        let seed = OutputPreferences {
            dictionary: "café => coffee\nनमस्ते => नमस्कार".to_owned(),
            workflow: SavedWorkflow {
                base: OutputMode::Clean,
                steps: vec![Step::Dictionary, Step::Rules, Step::Template],
                disabled: vec![Step::Apple, Step::Style, Step::TypeScript],
                rules: "hello => bonjour".to_owned(),
                format: "Update\n{text}".to_owned(),
                ..SavedWorkflow::default()
            },
            ..Default::default()
        };
        OutputPreferencesStore::file(&path).save(&seed).unwrap();
        let (_owner, view, mut visual) = open_output_view(cx, OutputPreferencesStore::file(&path));
        // Enter multilingual input through the preview text area.
        let input = visual
            .debug_bounds("output-preview-input")
            .unwrap()
            .center();
        visual.simulate_click(input, Default::default());
        visual.simulate_keystrokes("cmd-a");
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        // Set preview input deterministically via the public state for multilingual
        // text (ime simulation of CJK/Devanagari is not keyboard-layout-stable).
        visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.preview_input = TextAreaState::new("café hello\nनमस्ते straße");
                cx.notify();
            });
        });
        let run = visual.debug_bounds("output-preview-run").unwrap().center();
        visual.simulate_click(run, Default::default());
        visual.update(|window, cx| {
            let output = view.read(cx).preview_output();
            assert!(output.contains("Update\n"));
            assert!(output.contains("coffee bonjour"));
            assert!(output.contains("नमस्कार straße"));
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn ordered_step_reorder_toggle_validation_and_default_restoration(cx: &mut TestAppContext) {
        let dir = TempDir::new("steps");
        let path = dir.0.join("output-preferences-v1.txt");
        let (_owner, view, mut visual) = open_output_view(cx, OutputPreferencesStore::file(&path));
        // Move Template up out of its default position and verify order changes.
        let move_up = visual.debug_bounds("output-step-4-up").unwrap().center();
        visual.simulate_click(move_up, Default::default());
        visual.update(|window, cx| {
            let steps = view.read(cx).preferences().workflow.steps.clone();
            assert_eq!(steps[3], Step::Template);
            assert_eq!(steps[4], Step::Style);
            let _ = window.draw(cx);
        });
        // Toggle a step off through the UI.
        let toggle = visual.debug_bounds("output-step-3").unwrap().center();
        visual.simulate_click(toggle, Default::default());
        visual.update(|window, cx| {
            assert!(!view.read(cx).preferences().workflow.enabled(Step::Template));
            let _ = window.draw(cx);
        });
        // Enter invalid template and confirm validation blocks save.
        visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.template = TextAreaState::new("missing placeholder");
                cx.notify();
            });
        });
        let save = visual.debug_bounds("output-save").unwrap().center();
        visual.simulate_click(save, Default::default());
        visual.update(|window, cx| {
            assert_eq!(
                view.read(cx).validation_error(),
                Some(OutputValidationError::InvalidTemplate)
            );
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("output-validation").is_some());
        // Restore defaults resets all edited fields, workflows and validation.
        let reset = visual.debug_bounds("output-reset").unwrap().center();
        visual.simulate_click(reset, Default::default());
        visual.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(view.preferences(), &OutputPreferences::default());
            assert_eq!(view.template.value(), "{text}");
            assert!(view.validation_error().is_none());
            let _ = window.draw(cx);
        });
        assert_eq!(
            OutputPreferencesStore::file(&path).load(),
            Ok(LoadOutcome::Loaded(OutputPreferences::default()))
        );
    }

    #[test]
    fn store_round_trip_escapes_multilingual_text_and_rejects_invalid_documents() {
        let prefs = OutputPreferences {
            default_mode: OutputMode::Professional,
            spoken_formatting: true,
            sound_alike: true,
            dictionary: "café => coffee\nनमस्ते => नमस्कार\nstraße => Straße".to_owned(),
            snippets: "sign off => Best,\\nAlex".to_owned(),
            learned: "Sarah => SARA".to_owned(),
            workflow: SavedWorkflow {
                name: "Formal".to_owned(),
                base: OutputMode::Professional,
                steps: vec![Step::Template, Step::Rules, Step::Dictionary],
                disabled: vec![Step::Apple],
                instructions: "Keep it concise\nUse 2 lines".to_owned(),
                rules: "hello => bonjour".to_owned(),
                format: "Update\n{text}".to_owned(),
                script: "function transform(text: string): string { return text }".to_owned(),
                script_enabled: true,
            },
            ..Default::default()
        };
        let serialized = serialize_output_preferences(&prefs);
        assert_eq!(parse_output_preferences(&serialized), Ok(prefs.clone()));
        let dir = TempDir::new("store");
        let path = dir.0.join("output-preferences-v1.txt");
        OutputPreferencesStore::file(&path).save(&prefs).unwrap();
        assert_eq!(
            OutputPreferencesStore::file(&path).load(),
            Ok(LoadOutcome::Loaded(prefs))
        );
        // Corrupt and future-version documents fail closed without overwriting.
        fs::write(&path, "version=99\n").unwrap();
        assert_eq!(
            OutputPreferencesStore::file(&path).load(),
            Err(OutputStoreError::UnsupportedVersion)
        );
        assert!(fs::read_to_string(&path).unwrap().contains("version=99"));
        fs::write(&path, "not valid").unwrap();
        assert_eq!(
            OutputPreferencesStore::file(&path).load(),
            Err(OutputStoreError::InvalidFormat)
        );
        // Invalid rule syntax is rejected at save and load.
        let invalid = OutputPreferences {
            dictionary: "empty => ".to_owned(),
            ..Default::default()
        };
        assert!(matches!(
            OutputPreferencesStore::file(&path).save(&invalid),
            Err(OutputStoreError::Validation(
                OutputValidationError::RuleSyntax { .. }
            ))
        ));
    }

    #[gpui::test]
    fn output_view_renders_in_both_appearances(cx: &mut TestAppContext) {
        let dir = TempDir::new("themes");
        let path = dir.0.join("output-preferences-v1.txt");
        let (_owner, view, mut visual) = open_output_view(cx, OutputPreferencesStore::file(&path));
        for appearance in [
            crate::theme::ThemeAppearance::Light,
            crate::theme::ThemeAppearance::Dark,
        ] {
            visual.update(|window, cx| {
                view.update(cx, |view, cx| {
                    view.set_theme(Theme::from_appearance(appearance), cx);
                });
                let _ = window.draw(cx);
            });
            assert!(visual.debug_bounds("voxa-output-view").is_some());
            assert!(visual.debug_bounds("output-formatting-card").is_some());
            assert!(visual.debug_bounds("output-vocabulary-card").is_some());
            assert!(visual.debug_bounds("output-workflow-card").is_some());
            assert!(visual.debug_bounds("output-preview-card").is_some());
        }
    }
}
