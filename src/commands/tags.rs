use serde_json::{Value, json};

use crate::api::endpoints;
use crate::cli::{TagScope, TagsCommand};
use crate::commands::teams::text;
use crate::commands::with_spinner;
use crate::config::project_file::{TeamProject, resolve_team_project};
use crate::context::Context;
use crate::error::CliError;
use crate::output::json::{print_json, print_stdout};
use crate::output::prompt::{confirm, ensure_can_confirm};
use crate::output::style;
use crate::output::table::{Header, render};
use crate::tag_ref::match_tag_ids;
use crate::ticket_ref::announce_file_scope;

const MAX_NAME_CHARS: usize = 255;

pub fn run(ctx: &Context, command: TagsCommand) -> Result<(), CliError> {
    match command {
        TagsCommand::List { scope, table } => list(ctx, &scope, table),
        TagsCommand::Create { scope, name } => create(ctx, &scope, &name),
        TagsCommand::Update { tag, scope, name } => update(ctx, &scope, &tag, &name),
        TagsCommand::Delete { tag, scope, force } => delete(ctx, &scope, &tag, force),
    }
}

fn resolve_scope(ctx: &Context, scope: &TagScope) -> Result<TeamProject, CliError> {
    let resolved = resolve_team_project(
        scope.team.as_deref(),
        scope.project.as_deref(),
        &ctx.project_file_search(),
        &ctx.settings,
    )?
    .ok_or_else(|| {
        CliError::usage(
            "Team and project are required. Create .lazy-tracker.json or specify --team and --project options.",
        )
    })?;
    announce_file_scope(ctx, &resolved);
    Ok(resolved)
}

fn normalize_name(raw: &str) -> Result<&str, CliError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(CliError::usage("Tag name cannot be empty"));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(CliError::usage(format!(
            "Tag name cannot exceed {MAX_NAME_CHARS} characters"
        )));
    }
    Ok(name)
}

fn find_tag<'a>(tags: &'a [Value], input: &str) -> Result<&'a Value, CliError> {
    let id = match_tag_ids(tags, &[input.to_owned()])?.remove(0);
    Ok(tags
        .iter()
        .find(|t| t.get("id").and_then(Value::as_str) == Some(id.as_str()))
        .expect("match_tag_ids returns IDs taken from the list"))
}

// The backend answers a rename to a taken name with a bare 404, which reads
// as "tag not found", so the clash is caught before the PUT.
fn ensure_name_available(tags: &[Value], name: &str) -> Result<(), CliError> {
    if tags
        .iter()
        .any(|t| t.get("name").and_then(Value::as_str) == Some(name))
    {
        return Err(CliError::usage(format!(
            "A tag named \"{}\" already exists in this project.",
            style::strip_controls(name)
        )));
    }
    Ok(())
}

fn tag_table(tags: &[Value]) -> String {
    if tags.is_empty() {
        return "No tags found.".to_owned();
    }
    let rows: Vec<Vec<String>> = tags
        .iter()
        .map(|t| vec![text(t, "name"), text(t, "id")])
        .collect();
    render(&["Name", "ID"], &rows, Header::Plain)
}

fn list(ctx: &Context, scope: &TagScope, table: bool) -> Result<(), CliError> {
    let scope = resolve_scope(ctx, scope)?;
    let tags = with_spinner(ctx, "Fetching tags...", "Failed to fetch tags", || {
        endpoints::tags(ctx, &scope.team, &scope.project)
    })?;
    ctx.ui
        .succeed_spinner(&format!("Found {} tag(s)", tags.len()));

    if table {
        print_stdout(&tag_table(&tags), ctx.ui.color());
        return Ok(());
    }
    print_json(&json!({
        "team": scope.team,
        "project": scope.project,
        "count": tags.len(),
        "tags": tags,
    }));
    Ok(())
}

fn create(ctx: &Context, scope: &TagScope, name: &str) -> Result<(), CliError> {
    let name = normalize_name(name)?;
    let scope = resolve_scope(ctx, scope)?;
    let tag = with_spinner(ctx, "Creating tag...", "Failed to create tag", || {
        endpoints::create_tag(ctx, &scope.team, &scope.project, name)
    })?;
    ctx.ui.succeed_spinner("Tag created");

    print_json(&json!({
        "team": scope.team,
        "project": scope.project,
        "tag": tag,
    }));
    Ok(())
}

fn update(ctx: &Context, scope: &TagScope, input: &str, name: &str) -> Result<(), CliError> {
    let name = normalize_name(name)?;
    let scope = resolve_scope(ctx, scope)?;
    let tag = with_spinner(ctx, "Updating tag...", "Failed to update tag", || {
        let tags = endpoints::tags(ctx, &scope.team, &scope.project)?;
        let id = text(find_tag(&tags, input)?, "id");
        ensure_name_available(&tags, name)?;
        endpoints::update_tag(ctx, &scope.team, &scope.project, &id, name)
    })?;
    ctx.ui.succeed_spinner("Tag updated");

    print_json(&json!({
        "team": scope.team,
        "project": scope.project,
        "tag": tag,
    }));
    Ok(())
}

fn delete(ctx: &Context, scope: &TagScope, input: &str, force: bool) -> Result<(), CliError> {
    if !force {
        ensure_can_confirm(ctx.stdin_tty)?;
    }
    let scope = resolve_scope(ctx, scope)?;

    let (id, name) = with_spinner(ctx, "Looking up tag...", "Failed to find tag", || {
        let tags = endpoints::tags(ctx, &scope.team, &scope.project)?;
        let tag = find_tag(&tags, input)?;
        Ok((text(tag, "id"), text(tag, "name")))
    })?;
    ctx.ui
        .succeed_spinner(&format!("Found tag \"{}\"", style::strip_controls(&name)));

    if !force {
        let message = style::strip_controls(&format!(
            "Are you sure you want to delete tag \"{name}\"? It will be removed from every ticket in {}/{}.",
            scope.team, scope.project
        ));
        if !confirm(&ctx.ui, ctx.stdin_tty, &message)? {
            ctx.ui.line("Cancelled.");
            return Ok(());
        }
    }

    with_spinner(ctx, "Deleting tag...", "Failed to delete tag", || {
        endpoints::delete_tag(ctx, &scope.team, &scope.project, &id)
    })?;
    ctx.ui.succeed_spinner("Tag deleted");

    print_json(&json!({
        "team": scope.team,
        "project": scope.project,
        "deleted": true,
        "tagId": id,
        "name": name,
    }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags() -> Vec<Value> {
        vec![
            json!({"id": "id-bug", "name": "bug"}),
            json!({"id": "id-ui", "name": "frontend"}),
        ]
    }

    #[test]
    fn names_are_trimmed() {
        assert_eq!(normalize_name("  bug  ").unwrap(), "bug");
    }

    #[test]
    fn empty_or_blank_names_are_rejected() {
        for raw in ["", "   "] {
            assert_eq!(
                normalize_name(raw).unwrap_err().to_string(),
                "Tag name cannot be empty"
            );
        }
    }

    #[test]
    fn names_may_be_up_to_255_characters_counted_as_characters_not_bytes() {
        assert!(normalize_name(&"あ".repeat(255)).is_ok());
        assert_eq!(
            normalize_name(&"a".repeat(256)).unwrap_err().to_string(),
            "Tag name cannot exceed 255 characters"
        );
    }

    #[test]
    fn a_tag_is_found_by_its_name_or_else_by_its_id() {
        assert_eq!(find_tag(&tags(), "bug").unwrap()["id"], "id-bug");
        assert_eq!(find_tag(&tags(), "id-ui").unwrap()["name"], "frontend");
    }

    #[test]
    fn input_naming_one_tag_and_identifying_another_is_rejected() {
        let tags = vec![
            json!({"id": "id-a", "name": "a"}),
            json!({"id": "a", "name": "other"}),
        ];
        assert!(
            find_tag(&tags, "a")
                .unwrap_err()
                .to_string()
                .starts_with("Ambiguous tag: a")
        );
    }

    #[test]
    fn an_unknown_tag_is_rejected_with_the_available_names() {
        assert_eq!(
            find_tag(&tags(), "docs").unwrap_err().to_string(),
            "Unknown tag: docs. Available tags: bug, frontend"
        );
    }

    #[test]
    fn a_name_shared_by_several_tags_must_be_given_by_id() {
        let tags = vec![
            json!({"id": "id-1", "name": "dup"}),
            json!({"id": "id-2", "name": "dup"}),
        ];
        assert!(
            find_tag(&tags, "dup")
                .unwrap_err()
                .to_string()
                .contains("Specify the tag ID instead: id-1, id-2")
        );
        assert_eq!(find_tag(&tags, "id-2").unwrap()["id"], "id-2");
    }

    #[test]
    fn a_name_used_by_any_tag_is_not_available() {
        assert!(ensure_name_available(&tags(), "docs").is_ok());
        assert_eq!(
            ensure_name_available(&tags(), "frontend")
                .unwrap_err()
                .to_string(),
            "A tag named \"frontend\" already exists in this project."
        );
    }

    #[test]
    fn renaming_a_tag_to_its_current_name_is_rejected() {
        assert!(ensure_name_available(&tags(), "bug").is_err());
    }

    #[test]
    fn table_lists_name_and_id_or_says_there_are_none() {
        assert_eq!(tag_table(&[]), "No tags found.");
        let table = tag_table(&tags());
        assert!(table.starts_with("Name"));
        assert!(
            table
                .lines()
                .nth(2)
                .unwrap()
                .starts_with("bug       id-bug")
        );
    }
}
