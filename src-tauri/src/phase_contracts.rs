//! The shared phase contract templates (design D1): the same JSON file the
//! frontend imports is embedded here, so the manual PLAY path and automatic
//! continuation render byte-identical prompts from one source of truth.

use std::collections::HashMap;
use std::sync::OnceLock;

use justplan_protocol::TaskDto;

/// The five contract templates, keyed by the stored status key.
fn contracts() -> &'static HashMap<String, String> {
    static CONTRACTS: OnceLock<HashMap<String, String>> = OnceLock::new();
    CONTRACTS.get_or_init(|| {
        serde_json::from_str(include_str!("../../src/phaseContracts.json"))
            .expect("src/phaseContracts.json must be a status-to-template JSON object")
    })
}

/// The raw contract template of one status, or `None` when the status carries
/// no phase contract.
pub(crate) fn contract(status: &str) -> Option<&'static str> {
    contracts().get(status).map(String::as_str)
}

/// Known placeholder keys; bracketed text outside this set stays literal.
const PLACEHOLDERS: [&str; 6] = [
    "[task_id]",
    "[project_id]",
    "[title]",
    "[description]",
    "[status]",
    "[project_name]",
];

fn placeholder_value(key: &str, task: &TaskDto, project_name: &str) -> String {
    match key {
        "[task_id]" => task.id.to_string(),
        "[project_id]" => task.project_id.to_string(),
        "[title]" => task.title.clone(),
        "[description]" => task.description.clone().unwrap_or_default(),
        "[status]" => task.status.clone(),
        "[project_name]" => project_name.to_string(),
        _ => unreachable!("not a known placeholder"),
    }
}

/// Renders one template with the same single-pass placeholder rule as the
/// frontend `renderAgentPrompt`: every known key is replaced with the task's
/// or project's field value, a missing description becomes an empty string,
/// `[status]` is the stored status key, and unknown bracketed text is copied
/// literally. Replacement values are never rescanned.
fn render_template(template: &str, task: &TaskDto, project_name: &str) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open..];
        if let Some(key) = PLACEHOLDERS
            .iter()
            .find(|key| after.starts_with(**key))
        {
            out.push_str(&placeholder_value(key, task, project_name));
            rest = &after[key.len()..];
        } else {
            out.push('[');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Renders the phase contract of `status` for the task and project, or `None`
/// when the status carries no contract.
pub(crate) fn render(
    status: &str,
    task: &TaskDto,
    project_name: &str,
) -> Option<String> {
    contract(status).map(|template| render_template(template, task, project_name))
}

/// The fixed forward phase map: each phase status resolves the next status a
/// successful run continues into. `archive -> done` resolves `done`, which has
/// no contract, so it dispatches nothing.
pub(crate) fn forward_target(status: &str) -> Option<&'static str> {
    match status {
        "explore" => Some("propose"),
        "propose" => Some("apply"),
        "apply" => Some("verify"),
        "verify" => Some("archive"),
        "archive" => Some("done"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task() -> TaskDto {
        TaskDto {
            id: 12,
            project_id: 7,
            title: "Water plants".to_string(),
            description: Some("Morning routine".to_string()),
            status: "propose".to_string(),
            position: 0,
        }
    }

    #[test]
    fn the_contract_keys_are_the_five_phase_statuses() {
        let mut keys: Vec<&str> = contracts().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["apply", "archive", "explore", "propose", "verify"]);
    }

    #[test]
    fn render_substitutes_every_known_placeholder_from_task_and_project() {
        let rendered = render("propose", &task(), "Garden").unwrap();
        assert!(rendered.starts_with(
            "You are working on JustPlan task 12 in project Garden.\nTitle: Water plants\nDescription: Morning routine\nCurrent board status: propose\n"
        ));
        assert!(rendered.contains("Phase job: complete the change's remaining planning artifacts"));
        assert!(rendered.ends_with("- Move the card to `apply` as the last board action."));
        assert!(!rendered.contains("[task_id]"));
        assert!(!rendered.contains("[project_name]"));
        assert!(!rendered.contains("[title]"));
        assert!(!rendered.contains("[description]"));
        assert!(!rendered.contains("[status]"));
    }

    #[test]
    fn render_uses_the_stored_status_key_not_a_label() {
        let mut task = task();
        task.status = "verify".to_string();
        let rendered = render("verify", &task, "Garden").unwrap();
        assert!(rendered.contains("Current board status: verify\n"));
        assert!(rendered.contains(
            "On verification failure, move the card back to `apply` and stop."
        ));
    }

    #[test]
    fn a_missing_description_becomes_an_empty_string() {
        let mut task = task();
        task.description = None;
        let rendered = render("explore", &task, "Garden").unwrap();
        assert!(rendered.contains("\nDescription: \nCurrent board status: propose\n"));
    }

    #[test]
    fn unknown_bracketed_text_stays_literal() {
        let mut task = task();
        task.title = "Keep [custom] and [status] literally".to_string();
        let rendered = render("apply", &task, "Garden").unwrap();
        assert!(rendered.contains("Title: Keep [custom] and [status] literally\n"));
        // The known placeholder in the title is not rescanned into the status.
        assert!(rendered.contains("Current board status: propose\n"));
    }

    #[test]
    fn replacement_values_are_never_rescanned() {
        let mut task = task();
        task.title = "[description]".to_string();
        task.description = Some("[title]".to_string());
        let rendered = render("verify", &task, "[status]").unwrap();
        assert!(rendered.contains("in project [status].\nTitle: [description]\nDescription: [title]\nCurrent board status: propose\n"));
    }

    #[test]
    fn unknown_status_has_no_contract_but_known_statuses_render() {
        assert!(render("done", &task(), "Garden").is_none());
        assert!(render("backlog", &task(), "Garden").is_none());
        for status in ["explore", "propose", "apply", "verify", "archive"] {
            assert!(render(status, &task(), "Garden").is_some(), "{status}");
        }
    }

    #[test]
    fn the_forward_target_map_is_strictly_forward() {
        assert_eq!(forward_target("explore"), Some("propose"));
        assert_eq!(forward_target("propose"), Some("apply"));
        assert_eq!(forward_target("apply"), Some("verify"));
        assert_eq!(forward_target("verify"), Some("archive"));
        assert_eq!(forward_target("archive"), Some("done"));
        assert_eq!(forward_target("done"), None);
        assert_eq!(forward_target("backlog"), None);
        assert_eq!(forward_target("custom"), None);
        // `done` carries no contract, so archive ends the flow.
        assert!(contract("done").is_none());
        assert!(contract("propose").is_some());
    }
}
