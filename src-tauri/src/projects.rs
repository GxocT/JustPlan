use rand::Rng;
use rusqlite::{params, Connection};
use unicode_segmentation::UnicodeSegmentation;

use crate::db::now_iso;
use crate::dto::ProjectDto;

/// Number of palette entries the frontend maps `color_index` onto.
pub const PALETTE_LEN: i64 = 12;

/// Validates a project name: after trimming, at least two grapheme clusters
/// of any kind are required (so combined emoji count as one character each).
fn validate_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.graphemes(true).count() < 2 {
        return Err("project name needs at least two characters".to_string());
    }
    Ok(trimmed.to_string())
}

/// Chip label rule: the uppercase first letter of each of the first two words
/// that have one (non-letters skipped); if that yields fewer than two letters,
/// the first two Unicode letters of the whole name; if the name has no two
/// letters at all, its first two grapheme clusters.
pub fn chip_label(name: &str) -> String {
    let trimmed = name.trim();

    let mut letters: Vec<char> = Vec::new();
    for word in trimmed.split_whitespace() {
        if let Some(c) = word.chars().find(|c| c.is_alphabetic()) {
            letters.push(c);
            if letters.len() == 2 {
                break;
            }
        }
    }
    if letters.len() < 2 {
        letters = trimmed.chars().filter(|c| c.is_alphabetic()).take(2).collect();
    }
    if letters.len() >= 2 {
        return letters.iter().flat_map(|c| c.to_uppercase()).collect();
    }
    trimmed.graphemes(true).take(2).collect()
}

fn project_row(conn: &Connection, id: i64) -> Result<ProjectDto, String> {
    conn.query_row(
        "SELECT id, name, color_index FROM projects WHERE id = ?1",
        params![id],
        |row| {
            let id: i64 = row.get(0)?;
            let name: String = row.get(1)?;
            let color_index: i64 = row.get(2)?;
            Ok(ProjectDto {
                label: chip_label(&name),
                id,
                name,
                color_index,
            })
        },
    )
    .map_err(|e| format!("project {id} not found: {e}"))
}

pub fn add_project(conn: &Connection, name: &str) -> Result<ProjectDto, String> {
    let name = validate_name(name)?;
    let color_index: i64 = rand::rng().random_range(0..PALETTE_LEN);
    conn.execute(
        "INSERT INTO projects (name, color_index, created_at) VALUES (?1, ?2, ?3)",
        params![name, color_index, now_iso()],
    )
    .map_err(|e| e.to_string())?;
    project_row(conn, conn.last_insert_rowid())
}

pub fn rename_project(conn: &Connection, id: i64, name: &str) -> Result<ProjectDto, String> {
    let name = validate_name(name)?;
    let changed = conn
        .execute(
            "UPDATE projects SET name = ?1 WHERE id = ?2",
            params![name, id],
        )
        .map_err(|e| e.to_string())?;
    if changed == 0 {
        return Err(format!("project {id} not found"));
    }
    project_row(conn, id)
}

pub fn list_projects(conn: &Connection) -> Result<Vec<ProjectDto>, String> {
    let mut stmt = conn
        .prepare("SELECT id, name, color_index FROM projects ORDER BY id")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            let id: i64 = row.get(0)?;
            let name: String = row.get(1)?;
            let color_index: i64 = row.get(2)?;
            Ok(ProjectDto {
                label: chip_label(&name),
                id,
                name,
                color_index,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}

/// Plain delete: the FK `ON DELETE CASCADE` plus `PRAGMA foreign_keys=ON`
/// remove the project's tasks, no app-code cleanup.
pub fn delete_project(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("DELETE FROM projects WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn seeded_db(tag: &str) -> Connection {
        let dir = crate::db::temp_dir(tag);
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::db::migrate(&conn).unwrap();
        conn
    }

    #[test]
    fn create_rename_delete_round_trip() {
        let conn = seeded_db("projects-roundtrip");
        let created = add_project(&conn, "  Garden  ").unwrap();
        assert_eq!(created.name, "Garden");
        assert_eq!(created.label, "GA");
        assert!((0..PALETTE_LEN).contains(&created.color_index));

        let renamed = rename_project(&conn, created.id, "Home Renovation").unwrap();
        assert_eq!(renamed.name, "Home Renovation");
        assert_eq!(renamed.label, "HR");
        assert_eq!(renamed.color_index, created.color_index);

        let listed = list_projects(&conn).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].label, "HR");

        delete_project(&conn, created.id).unwrap();
        assert!(list_projects(&conn).unwrap().is_empty());
    }

    #[test]
    fn names_with_fewer_than_two_graphemes_are_rejected() {
        let conn = seeded_db("projects-reject");
        for bad in ["", "   ", "A", "👍"] {
            assert!(add_project(&conn, bad).is_err(), "accepted {bad:?}");
            assert!(rename_project(&conn, 1, bad).is_err(), "renamed to {bad:?}");
        }
        assert!(list_projects(&conn).unwrap().is_empty());
    }

    #[test]
    fn digit_and_emoji_names_are_accepted() {
        let conn = seeded_db("projects-accept");
        assert!(add_project(&conn, "3D").is_ok());
        // A ZWJ/skin-tone sequence counts as one grapheme, "👍🔥" as two.
        assert!(add_project(&conn, "👍🔥").is_ok());
        assert_eq!(list_projects(&conn).unwrap().len(), 2);
    }

    #[test]
    fn chip_label_examples() {
        assert_eq!(chip_label("Garden"), "GA");
        assert_eq!(chip_label("Home Renovation"), "HR");
        assert_eq!(chip_label("Time Planner Application"), "TP");
        assert_eq!(chip_label("3D print"), "DP");
        assert_eq!(chip_label("👍🔥"), "👍🔥");
    }

    #[test]
    fn rename_changes_the_label_but_not_the_color_index() {
        let conn = seeded_db("projects-color-stable");
        let created = add_project(&conn, "Garden").unwrap();
        let renamed = rename_project(&conn, created.id, "Home Renovation").unwrap();
        assert_eq!(renamed.label, "HR");
        assert_eq!(renamed.color_index, created.color_index);
    }

    #[test]
    fn deleting_a_project_cascades_to_its_tasks() {
        let conn = seeded_db("projects-cascade");
        let project = add_project(&conn, "Garden").unwrap();
        crate::tasks::add_task(&conn, project.id, "todo", "Water plants", "Morning routine").unwrap();
        crate::tasks::add_task(&conn, project.id, "done", "Buy soil", "Garden store").unwrap();

        delete_project(&conn, project.id).unwrap();

        let task_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))
            .unwrap();
        let project_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0))
            .unwrap();
        assert_eq!(task_rows, 0);
        assert_eq!(project_rows, 0);
    }
}
