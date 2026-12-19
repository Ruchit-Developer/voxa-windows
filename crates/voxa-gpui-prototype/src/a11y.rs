//! Explicit accessibility metadata for GPUI controls and landmarks.
//!
//! GPUI 0.2.2 does not expose a native platform accessibility tree
//! (`NSAccessibility`, UI Automation or AT-SPI). Keeping names, roles,
//! descriptions and live states on every control makes keyboard focus and
//! accessible naming testable today and provides a direct contract for a future
//! platform accessibility bridge.
//!
//! Privacy: accessible names and descriptions must come from static labels,
//! placeholders or validation messages—never from raw user input, transcripts
//! or clipboard text.

use gpui::SharedString;

/// Semantic role of a control or landmark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessibleRole {
    Navigation,
    Main,
    Region,
    Tab,
    Button,
    TextField,
    Switch,
    ComboBox,
    Option,
    Alert,
    Status,
}

/// Interactive and live state exposed for a control.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccessibleState {
    pub focusable: bool,
    pub disabled: bool,
    pub busy: bool,
    pub invalid: bool,
    pub checked: Option<bool>,
    pub expanded: Option<bool>,
    pub selected: Option<bool>,
}

/// Structured accessibility description for one GPUI element.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessibilityNode {
    pub id: SharedString,
    pub role: AccessibleRole,
    pub name: SharedString,
    pub description: Option<SharedString>,
    pub state: AccessibleState,
    pub tab_stop: bool,
}

impl AccessibilityNode {
    pub fn new(
        id: impl Into<SharedString>,
        role: AccessibleRole,
        name: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            role,
            name: name.into(),
            description: None,
            state: AccessibleState::default(),
            tab_stop: false,
        }
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        let description = description.into();
        if !description.trim().is_empty() {
            self.description = Some(description);
        }
        self
    }

    pub fn state(mut self, state: AccessibleState) -> Self {
        self.state = state;
        self
    }

    pub fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.tab_stop = tab_stop;
        self
    }
}

/// Resolve a non-empty accessible name from an explicit override or fallbacks.
pub fn resolve_name(
    override_name: Option<&SharedString>,
    primary: Option<&SharedString>,
    fallback: &SharedString,
) -> SharedString {
    for candidate in [override_name, primary, Some(fallback)]
        .into_iter()
        .flatten()
    {
        if !candidate.trim().is_empty() {
            return candidate.clone();
        }
    }
    fallback.clone()
}

/// Validate structural accessibility invariants on a flat snapshot of nodes.
#[cfg(test)]
pub fn validate_nodes(nodes: &[AccessibilityNode]) -> Result<(), Vec<String>> {
    use std::collections::HashSet;

    let mut errors = Vec::new();
    let mut seen_ids = HashSet::new();
    for node in nodes {
        if node.id.trim().is_empty() {
            errors.push("node has empty id".to_owned());
        } else if !seen_ids.insert(node.id.as_ref()) {
            errors.push(format!("duplicate accessibility id '{}'", node.id));
        }
        if node.name.trim().is_empty() {
            errors.push(format!("node '{}' has empty accessible name", node.id));
        }
        if (node.state.disabled || node.state.busy) && (node.tab_stop || node.state.focusable) {
            errors.push(format!(
                "inactive node '{}' must not be focusable or a tab stop",
                node.id
            ));
        }
        if node.tab_stop && !node.state.focusable {
            errors.push(format!(
                "tab stop '{}' must also be marked focusable",
                node.id
            ));
        }
        match node.role {
            AccessibleRole::Switch if node.state.checked.is_none() => {
                errors.push(format!("switch '{}' missing checked state", node.id));
            }
            AccessibleRole::ComboBox if node.state.expanded.is_none() => {
                errors.push(format!("combobox '{}' missing expanded state", node.id));
            }
            AccessibleRole::Tab if node.state.selected.is_none() => {
                errors.push(format!("tab '{}' missing selected state", node.id));
            }
            _ => {}
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_name_prefers_explicit_override_and_skips_blank_labels() {
        let blank = SharedString::new_static("   ");
        let label = SharedString::new_static("Display name");
        let override_name = SharedString::new_static("Custom accessible name");
        let fallback = SharedString::new_static("field-id");

        assert_eq!(
            resolve_name(Some(&override_name), Some(&label), &fallback),
            override_name
        );
        assert_eq!(resolve_name(Some(&blank), Some(&label), &fallback), label);
        assert_eq!(resolve_name(None, Some(&blank), &fallback), fallback);
    }

    #[test]
    fn validate_nodes_catches_missing_names_duplicates_and_inactive_tab_stops() {
        let valid = vec![
            AccessibilityNode::new("nav", AccessibleRole::Navigation, "Sections"),
            AccessibilityNode::new("tab-home", AccessibleRole::Tab, "Home")
                .description("⌘1")
                .state(AccessibleState {
                    focusable: true,
                    selected: Some(true),
                    ..Default::default()
                })
                .tab_stop(true),
            AccessibilityNode::new("btn-save", AccessibleRole::Button, "Save")
                .state(AccessibleState {
                    focusable: true,
                    ..Default::default()
                })
                .tab_stop(true),
            AccessibilityNode::new("btn-delete", AccessibleRole::Button, "Delete").state(
                AccessibleState {
                    disabled: true,
                    ..Default::default()
                },
            ),
        ];
        assert_eq!(validate_nodes(&valid), Ok(()));

        let invalid = vec![
            AccessibilityNode::new("dup", AccessibleRole::Button, "   ").tab_stop(true),
            AccessibilityNode::new("dup", AccessibleRole::Switch, "Toggle")
                .state(AccessibleState {
                    disabled: true,
                    focusable: true,
                    ..Default::default()
                })
                .tab_stop(true),
        ];
        let errors = validate_nodes(&invalid).unwrap_err();
        assert!(errors.iter().any(|e| e.contains("empty accessible name")));
        assert!(errors.iter().any(|e| e.contains("duplicate")));
        assert!(errors.iter().any(|e| e.contains("inactive node")));
        assert!(errors.iter().any(|e| e.contains("missing checked state")));
    }
}
