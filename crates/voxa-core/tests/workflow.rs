use voxa_core::{
    AppError,
    workflow::{
        OutputMode, Report, Rule, Step, StepStatus, StyleFormatter, TransformBackend,
        TransformError, Workflow, apply_workflow, ordered_steps, parse_rules, rewrite,
        valid_template, vocabulary,
    },
};

#[derive(Default)]
struct Backend {
    styled: usize,
    rewritten: usize,
    scripts: usize,
    style_result: Option<String>,
    rewrite_result: Option<Result<String, TransformError>>,
    script_result: Option<Result<String, TransformError>>,
    script_delay: bool,
}

impl StyleFormatter for Backend {
    fn style(&mut self, text: &str, mode: OutputMode) -> Result<String, AppError> {
        self.styled += 1;
        Ok(self
            .style_result
            .clone()
            .unwrap_or_else(|| format!("[{}] {text}", mode.name())))
    }
}

impl TransformBackend for Backend {
    fn rewrite(&mut self, text: &str, instructions: &str) -> Result<String, TransformError> {
        self.rewritten += 1;
        match self.rewrite_result.clone() {
            Some(result) => result,
            None => Ok(format!("{instructions}:{text}")),
        }
    }
    fn script(&mut self, _: &str, text: &str) -> Result<String, TransformError> {
        self.scripts += 1;
        if self.script_delay {
            return Err(TransformError::Unavailable);
        }
        match self.script_result.clone() {
            Some(result) => result,
            None => Ok(text.to_uppercase()),
        }
    }
}

fn keys(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn base() -> Workflow {
    Workflow {
        base: OutputMode::Clean,
        steps: keys(&["dictionary", "rules", "style", "template"]),
        disabled: keys(&["apple", "typescript"]),
        rules: "blue => green".into(),
        format: "Update\n{text}".into(),
        ..Workflow::default()
    }
}

#[test]
fn default_order_and_normalization_match_existing_behavior() {
    assert_eq!(
        ordered_steps(&[]),
        [
            Step::Apple,
            Step::Dictionary,
            Step::Rules,
            Step::Style,
            Step::Template,
            Step::TypeScript
        ]
    );
    let stored = keys(&["rules", "unknown", "rules", "template"]);
    assert_eq!(
        ordered_steps(&stored),
        [
            Step::Rules,
            Step::Template,
            Step::Apple,
            Step::Dictionary,
            Step::Style,
            Step::TypeScript
        ]
    );
    let flow = Workflow {
        script_enabled: true,
        ..Workflow::default()
    };
    assert!(flow.enabled(Step::TypeScript));
    let flow = Workflow {
        script_enabled: true,
        disabled: keys(&["typescript", "style"]),
        ..flow
    };
    assert!(!flow.enabled(Step::TypeScript));
    assert!(!flow.enabled(Step::Style));
    assert!(flow.enabled(Step::Rules));
    let disabled_script = Workflow::default();
    assert!(!disabled_script.enabled(Step::TypeScript));
    assert!(valid_template("prefix {text}"));
    for bad in ["missing", "{text}{text}"] {
        assert!(!valid_template(bad));
    }
}

#[test]
fn configured_order_and_toggles_are_applied_to_multilingual_and_multiline_text() {
    let mut backend = Backend::default();
    let flow = base();
    let dictionary = parse_rules("blue => green", true).unwrap();
    let (out, report) = apply_workflow(
        "blue sky\nこんにちは",
        OutputMode::Clean,
        &flow,
        &dictionary,
        false,
        &mut backend,
    );
    assert_eq!(out, "Update\n[Clean] green sky\nこんにちは");
    assert_eq!(
        report,
        Report {
            workflow_done: true,
            rewrite: None,
            script: None
        }
    );
    assert_eq!(backend.styled, 1);
    assert_eq!(report.bits(), 1);

    let rules_first = Workflow {
        steps: keys(&["rules", "template"]),
        disabled: keys(&["apple", "dictionary", "style", "typescript"]),
        format: "blue {text}".into(),
        ..base()
    };
    let (out, _) = apply_workflow(
        "blue sky",
        OutputMode::Clean,
        &rules_first,
        &dictionary,
        false,
        &mut backend,
    );
    assert_eq!(out, "blue green sky");

    let template_first = Workflow {
        steps: keys(&["template", "rules"]),
        disabled: keys(&["apple", "dictionary", "style", "typescript"]),
        format: "blue {text}".into(),
        ..base()
    };
    let (out, _) = apply_workflow(
        "blue sky",
        OutputMode::Clean,
        &template_first,
        &dictionary,
        false,
        &mut backend,
    );
    assert_eq!(out, "green green sky");

    let rules_off = Workflow {
        disabled: keys(&["apple", "dictionary", "style", "typescript", "rules"]),
        format: "Tag: {text}".into(),
        ..base()
    };
    assert_eq!(
        apply_workflow(
            "blue sky",
            OutputMode::Clean,
            &rules_off,
            &[],
            false,
            &mut backend
        )
        .0,
        "Tag: blue sky"
    );

    let dictionary_off = Workflow {
        disabled: keys(&[
            "apple",
            "rules",
            "style",
            "template",
            "typescript",
            "dictionary",
        ]),
        ..base()
    };
    let dictionary = parse_rules("blue => green", true).unwrap();
    let (out, _) = apply_workflow(
        "blue sky",
        OutputMode::Clean,
        &dictionary_off,
        &dictionary,
        false,
        &mut backend,
    );
    assert_eq!(out, "blue sky");
}

#[test]
fn literal_mode_keeps_manual_dictionary_and_skips_generated_steps() {
    let mut backend = Backend::default();
    let flow = Workflow {
        base: OutputMode::Literal,
        instructions: "Be formal".into(),
        script_enabled: true,
        script: "function transform(text: string): string { return text }".into(),
        format: "Update\n{text}".into(),
        rules: "blue => green".into(),
        ..Workflow::default()
    };
    let dictionary = parse_rules("zo cheel => Xochitl", true).unwrap();
    let (out, report) = apply_workflow(
        "zo cheel and blue sky",
        OutputMode::Literal,
        &flow,
        &dictionary,
        false,
        &mut backend,
    );
    assert_eq!(out, "Xochitl and blue sky");
    assert_eq!(backend.styled + backend.rewritten + backend.scripts, 0);
    assert_eq!(
        report,
        Report {
            workflow_done: true,
            rewrite: None,
            script: None
        }
    );
}

#[test]
fn snippet_priority_longest_match_and_single_pass_semantics() {
    let snippets = parse_rules("my sign off => Best,\\nAlex", false).unwrap();
    assert_eq!(rewrite("My sign off.", &[], &snippets), "Best,\nAlex");
    assert_eq!(
        rewrite("Use my sign off.", &[], &snippets),
        "Use my sign off."
    );
    let rules = parse_rules("voice => sound\nvoice app => Voxa\nVoxa", true).unwrap();
    assert_eq!(
        rewrite("VOXA, voice app, voice, voicemail.", &rules, &snippets),
        "Voxa, Voxa, sound, voicemail."
    );
    let recursive = parse_rules("a => b\nb => c", true).unwrap();
    assert_eq!(rewrite("a b", &recursive, &[]), "b c");
    let unicode = parse_rules("straße => road", true).unwrap();
    assert_eq!(rewrite("STRASSE Straße", &unicode, &[]), "road road");
    let once = rewrite("one", &parse_rules("one => two", true).unwrap(), &[]);
    assert_eq!(
        rewrite(&once, &parse_rules("two => three", true).unwrap(), &[]),
        "three"
    );
    assert!(parse_rules("one\nOne => two", true).is_err());
    assert_eq!(parse_rules("one\nOne => two", true).unwrap_err().line, 2);
    assert_eq!(parse_rules("empty => ", false).unwrap_err().line, 1);
    assert!(parse_rules("trigger", false).is_err());
}

#[test]
fn vocabulary_limits_filtering_and_deduplication() {
    let max64 = "a".repeat(64);
    let over65 = "a".repeat(65);
    let dictionary = format!(
        "a => {max64}\nb => {over65}\nc => 😀{}\nd => Bad\tTerm\ne => Keep",
        "😀".repeat(31)
    );
    let terms = vocabulary(&dictionary, "");
    assert_eq!(terms.len(), 3);
    assert!(terms.contains(&max64));
    assert!(terms.contains(&"😀".repeat(32)));
    assert!(terms.contains(&"Keep".into()));
    assert!(!terms.contains(&over65));
    assert!(!terms.contains(&"😀".repeat(33)));
    assert!(!terms.contains(&"Bad\tTerm".into()));

    let terms = vocabulary(
        "a => Shared\nbb => Shared\nccc => FromDict",
        "d => Learned\nee => Shared\nfff => Learned",
    );
    assert_eq!(terms, ["FromDict", "Shared", "Learned"]);

    let mut many = String::new();
    for i in 0..70 {
        many.push_str(&format!("sample{i:02} => Term {i:02}\n"));
    }
    let terms = vocabulary(&many, "extra => Learned overflow");
    assert_eq!(terms.len(), 64);
    assert!(!terms.contains(&"Learned overflow".into()));
    assert!(terms.iter().all(|term| term.starts_with("Term ")));

    let mut filled = String::new();
    for i in 0..63 {
        filled.push_str(&format!("entry{i:02} => Valid {i:02}\n"));
    }
    filled.push_str("bad => Control\tTerm\n");
    let terms = vocabulary(&filled, "fill => Learned term");
    assert_eq!(terms.len(), 64);
    assert!(terms.contains(&"Learned term".into()));
    assert!(!terms.contains(&"Control\tTerm".into()));
}

#[test]
fn script_failure_disabled_steps_and_ai_fallback_preserve_previous_text() {
    let mut backend = Backend {
        rewrite_result: Some(Err(TransformError::Unavailable)),
        ..Backend::default()
    };
    let flow = Workflow {
        steps: keys(&["apple", "rules", "template", "typescript"]),
        instructions: "Keep it concise".into(),
        rules: "blue => green".into(),
        format: "prefix {text}".into(),
        script: "function transform(text: string): string { return text.toUpperCase() }".into(),
        script_enabled: true,
        ..Workflow::default()
    };
    let dictionary = parse_rules("blue => green", true).unwrap();
    let (out, report) = apply_workflow(
        "blue sky",
        OutputMode::Clean,
        &flow,
        &dictionary,
        false,
        &mut backend,
    );
    assert_eq!(out, "[Clean] PREFIX GREEN SKY");
    assert_eq!(report.rewrite, Some(StepStatus::Unavailable));
    assert_eq!(report.script, Some(StepStatus::Applied));
    assert_eq!(report.bits(), 1 | 8);
    assert_eq!(backend.rewritten, 1);
    assert_eq!(backend.scripts, 1);

    // Script failures leave the input for the next step unchanged.
    backend.script_result = Some(Err(TransformError::Failed));
    let before = flow.clone();
    let (out, report) = apply_workflow(
        "blue sky",
        OutputMode::Clean,
        &before,
        &dictionary,
        false,
        &mut backend,
    );
    assert_eq!(out, "[Clean] prefix green sky");
    assert_eq!(report.script, Some(StepStatus::Failed));

    backend.script_result = Some(Ok(" ".into()));
    let (out, report) = apply_workflow(
        "blue sky",
        OutputMode::Clean,
        &before,
        &dictionary,
        false,
        &mut backend,
    );
    assert_eq!(out, "[Clean] prefix green sky");
    assert_eq!(report.script, Some(StepStatus::Failed));

    backend.script_delay = true;
    let (out, report) = apply_workflow(
        "blue sky",
        OutputMode::Clean,
        &before,
        &dictionary,
        false,
        &mut backend,
    );
    assert_eq!(out, "[Clean] prefix green sky");
    assert_eq!(report.script, Some(StepStatus::Unavailable));

    backend.script_delay = false;
    backend.script_result = Some(Err(TransformError::TimedOut));
    let (out, report) = apply_workflow(
        "blue sky",
        OutputMode::Clean,
        &before,
        &dictionary,
        false,
        &mut backend,
    );
    assert_eq!(out, "[Clean] prefix green sky");
    assert_eq!(report.script, Some(StepStatus::TimedOut));
    assert_eq!(report.bits(), 1 | 64);

    let disabled = Workflow {
        script_enabled: false,
        ..before.clone()
    };
    let calls = backend.scripts;
    let (out, report) = apply_workflow(
        "blue sky",
        OutputMode::Clean,
        &disabled,
        &dictionary,
        false,
        &mut backend,
    );
    assert_eq!(out, "[Clean] prefix green sky");
    assert_eq!(backend.scripts, calls);
    assert_eq!(report.script, None);

    let skipped = Workflow {
        steps: keys(&["style"]),
        disabled: keys(&["apple", "dictionary", "rules", "template", "typescript"]),
        ..before.clone()
    };
    let (out, report) = apply_workflow(
        "blue sky",
        OutputMode::Clean,
        &skipped,
        &dictionary,
        false,
        &mut backend,
    );
    assert_eq!(out, "[Clean] blue sky");
    assert_eq!(report.script, None);
}

#[test]
fn technical_and_multiline_inputs_skip_generation_but_keep_manual_rules() {
    let mut backend = Backend::default();
    let flow = Workflow {
        instructions: "Make formal".into(),
        script_enabled: true,
        script: "function transform(text: string) { return text }".into(),
        ..base()
    };
    let dictionary = parse_rules("blue => green", true).unwrap();
    let (out, report) = apply_workflow(
        "blue\nworld",
        OutputMode::Clean,
        &flow,
        &dictionary,
        true,
        &mut backend,
    );
    assert_eq!(out, "Update\n[Clean] green\nworld");
    assert_eq!(backend.rewritten, 0);
    assert_eq!(report.rewrite, None);

    backend.style_result = Some("  ".into());
    let (out, _) = apply_workflow(
        "blue sky",
        OutputMode::Clean,
        &flow,
        &dictionary,
        true,
        &mut backend,
    );
    assert_eq!(out, "Update\ngreen sky");
}

#[test]
fn rewrite_guards_reject_numeric_changes_and_missing_models_keep_input() {
    let flow = Workflow {
        steps: keys(&["apple"]),
        disabled: keys(&["dictionary", "rules", "style", "template", "typescript"]),
        instructions: "Be concise".into(),
        ..Workflow::default()
    };
    let mut backend = Backend {
        rewrite_result: Some(Ok("The total is 12 items".into())),
        ..Backend::default()
    };
    let (out, report) = apply_workflow(
        "The total is 13 items",
        OutputMode::Clean,
        &flow,
        &[],
        false,
        &mut backend,
    );
    assert_eq!(out, "The total is 13 items");
    assert_eq!(report.rewrite, Some(StepStatus::Skipped));
    backend.rewrite_result = Some(Err(TransformError::Unavailable));
    let (out, report) = apply_workflow(
        "The total is 13 items",
        OutputMode::Clean,
        &flow,
        &[],
        false,
        &mut backend,
    );
    assert_eq!(out, "The total is 13 items");
    assert_eq!(report.rewrite, Some(StepStatus::Unavailable));
}

#[test]
fn parse_rules_preserves_dictionary_bare_terms_and_sorts_by_length() {
    let rules: Vec<Rule> = parse_rules("voice app => Voxa\nvoice => sound\nVoxa", true).unwrap();
    assert_eq!(
        rules.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
        ["voice app", "voice", "Voxa"]
    );
    assert_eq!(rules[2].value, "Voxa");
}

#[test]
fn multilingual_and_combining_text_preserves_configured_rules_and_script_steps() {
    let mut backend = Backend::default();
    let flow = Workflow {
        steps: keys(&["dictionary", "rules", "template", "typescript"]),
        disabled: keys(&["apple", "style"]),
        rules: "hola => bonjour".into(),
        format: "{text}".into(),
        script: "function transform(text: string): string { return text.toUpperCase() }".into(),
        script_enabled: true,
        ..Workflow::default()
    };
    let dictionary = parse_rules(
        "cómo estás => comment ça va\nनमस्ते => नमस्कार\nstraße => Straße",
        true,
    )
    .unwrap();
    let input = "cómo estás\nनमस्ते\nstraße\nhola e\u{301}";
    let (out, report) = apply_workflow(
        input,
        OutputMode::Clean,
        &flow,
        &dictionary,
        false,
        &mut backend,
    );
    assert!(out.contains("COMMENT ÇA VA"));
    assert!(out.contains("नमस्कार"));
    assert!(out.contains("STRASSE"));
    assert!(out.contains("BONJOUR E\u{301}"));
    assert_eq!(report.script, Some(StepStatus::Applied));
    assert_eq!(backend.scripts, 1);
}

#[test]
fn snippet_fallbacks_after_partial_fold_and_script_allows_tabs() {
    let snippets = parse_rules("s => short\nß => sharp", false).unwrap();
    assert_eq!(rewrite("ß", &[], &snippets), "sharp");
    let mut backend = Backend {
        script_result: Some(Ok("col1\tcol2\n".into())),
        ..Backend::default()
    };
    let flow = Workflow {
        steps: keys(&["typescript"]),
        disabled: keys(&["apple", "dictionary", "rules", "style", "template"]),
        script: "function transform(text: string): string { return text }".into(),
        script_enabled: true,
        ..Workflow::default()
    };
    let (out, report) = apply_workflow("sky", OutputMode::Clean, &flow, &[], false, &mut backend);
    assert_eq!(out, "col1\tcol2\n");
    assert_eq!(report.script, Some(StepStatus::Applied));
}

#[test]
fn numeric_guard_preserves_signed_unicode_values_and_ignores_sentence_punctuation() {
    let flow = Workflow {
        instructions: "Be concise".into(),
        disabled: keys(&["style"]),
        ..Workflow::default()
    };
    for (input, candidate, accepted) in [
        ("−5", "5", false),
        ("١٢", "٩٩", false),
        ("३ items", "items", false),
        ("cost −₹.50", "cost ₹.50", false),
        ("pay €−1,20", "pay €1,20", false),
        ("rate +.5%", "rate +5%", false),
        ("rate 7%", "rate 7", false),
        ("time 09:30", "time 09:31", false),
        ("2 and 3", "3 and 2", false),
        ("5", "5.", true),
        ("١٢.", "١٢", true),
        ("−5, then 2.", "−5 then 2!", true),
        ("Pay $−1,234.50", "Pay $−1,234.50.", true),
    ] {
        let mut backend = Backend {
            rewrite_result: Some(Ok(candidate.into())),
            ..Backend::default()
        };
        let (out, report) =
            apply_workflow(input, OutputMode::Clean, &flow, &[], false, &mut backend);
        let expected = if accepted {
            StepStatus::Applied
        } else {
            StepStatus::Skipped
        };
        assert_eq!(report.rewrite, Some(expected), "{input} -> {candidate}");
        assert_eq!(out, if accepted { candidate } else { input });
    }
}

#[test]
fn dictionary_boundaries_keep_marks_connectors_and_joiners_with_the_word() {
    let rules = parse_rules("cafe => shop\nक => letter", false).unwrap();
    for word in [
        "cafe\u{301}",
        "cafe\u{203f}bar",
        "cafe\u{200d}bar",
        "e\u{301}cafe",
        "कि",
    ] {
        assert_eq!(rewrite(word, &rules, &[]), word);
    }
    assert_eq!(rewrite("«cafe» — क!", &rules, &[]), "«shop» — letter!");
    let full = parse_rules("cafe\u{301} => shop", false).unwrap();
    assert_eq!(rewrite("cafe\u{301}.", &full, &[]), "shop.");
}
