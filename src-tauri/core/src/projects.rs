use std::fs;
use std::path::Path;

use rand::Rng;
use rusqlite::{Connection, params};
use unicode_segmentation::UnicodeSegmentation;

use crate::db::now_iso;
use crate::dto::ProjectDto;

/// Number of palette entries the frontend maps `color_index` onto.
pub const PALETTE_LEN: i64 = 16;

/// Largest source image the picker reads from disk.
const MAX_SOURCE_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
/// Largest image data URL accepted for storage (the frontend downscales first).
const MAX_ICON_IMAGE_BYTES: usize = 512 * 1024;

/// Raster MIME types the picker and the stored image accept.
const IMAGE_MIME_TYPES: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
    "image/bmp",
];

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
        letters = trimmed
            .chars()
            .filter(|c| c.is_alphabetic())
            .take(2)
            .collect();
    }
    if letters.len() >= 2 {
        return letters.iter().flat_map(|c| c.to_uppercase()).collect();
    }
    trimmed.graphemes(true).take(2).collect()
}

/// Accepts a raster image data URL: `data:image/<type>;base64,<payload>` with a
/// supported MIME type, a well-formed base64 payload and a decoded size cap.
fn validate_image_data_url(value: &str) -> Result<(), String> {
    let (header, payload) = value
        .split_once(',')
        .ok_or_else(|| "image must be a data URL".to_string())?;
    let mime = header
        .strip_prefix("data:")
        .and_then(|rest| rest.strip_suffix(";base64"))
        .ok_or_else(|| "image must be a base64 data URL".to_string())?;
    if !IMAGE_MIME_TYPES.contains(&mime) {
        return Err(format!("unsupported image type {mime}"));
    }
    if payload.is_empty() || payload.len() % 4 != 0 {
        return Err("image payload is not valid base64".to_string());
    }
    let padding = if payload.ends_with("==") {
        2
    } else if payload.ends_with('=') {
        1
    } else {
        0
    };
    let body = &payload.as_bytes()[..payload.len() - padding];
    if !body
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
    {
        return Err("image payload is not valid base64".to_string());
    }
    let decoded_len = payload.len() / 4 * 3 - padding;
    if decoded_len > MAX_ICON_IMAGE_BYTES {
        return Err("image is larger than 512 KiB".to_string());
    }
    Ok(())
}

/// Identifies a raster image by its magic bytes; the extension is not trusted.
/// Shared with the attachment rules, which narrow the accepted set.
pub(crate) fn sniff_image_mime(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.starts_with(b"\xFF\xD8\xFF") {
        Some("image/jpeg")
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if data.starts_with(b"BM") {
        Some("image/bmp")
    } else {
        None
    }
}

pub(crate) fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let bits = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(bits >> 18) as usize & 0x3F] as char);
        out.push(ALPHABET[(bits >> 12) as usize & 0x3F] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(bits >> 6) as usize & 0x3F] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[bits as usize & 0x3F] as char
        } else {
            '='
        });
    }
    out
}

/// Reads a local raster image for the project icon picker and returns it as a
/// data URL. Persists nothing; the caller sends the downscaled result back.
pub fn read_project_image(path: &Path) -> Result<String, String> {
    let metadata =
        fs::metadata(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    if !metadata.is_file() {
        return Err("the chosen path is not a file".to_string());
    }
    if metadata.len() > MAX_SOURCE_IMAGE_BYTES {
        return Err("image is larger than 8 MiB".to_string());
    }
    let data = fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let mime = sniff_image_mime(&data).ok_or("unsupported image format")?;
    Ok(format!("data:{mime};base64,{}", base64_encode(&data)))
}

fn project_row(conn: &Connection, id: i64) -> Result<ProjectDto, String> {
    conn.query_row(
        "SELECT id, name, color_index, icon_image, workdir FROM projects WHERE id = ?1",
        params![id],
        |row| {
            let id: i64 = row.get(0)?;
            let name: String = row.get(1)?;
            let color_index: i64 = row.get(2)?;
            let icon_image: Option<String> = row.get(3)?;
            let workdir: Option<String> = row.get(4)?;
            Ok(ProjectDto {
                label: chip_label(&name),
                id,
                name,
                color_index,
                icon_image,
                workdir,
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

pub fn update_project(
    conn: &Connection,
    id: i64,
    name: &str,
    color_index: i64,
    icon_image: Option<&str>,
    workdir: Option<&str>,
) -> Result<ProjectDto, String> {
    let name = validate_name(name)?;
    if !(0..PALETTE_LEN).contains(&color_index) {
        return Err(format!("palette entry {color_index} is out of range"));
    }
    if let Some(icon) = icon_image {
        validate_image_data_url(icon)?;
    }
    // The working directory travels as given: blank counts as unset, and
    // existence is validated at dispatch time, not here — the editor may
    // point at a directory that does not exist yet.
    let workdir = workdir.map(str::trim).filter(|dir| !dir.is_empty());
    let changed = conn
        .execute(
            "UPDATE projects SET name = ?1, color_index = ?2, icon_image = ?3, workdir = ?4 WHERE id = ?5",
            params![name, color_index, icon_image, workdir, id],
        )
        .map_err(|e| e.to_string())?;
    if changed == 0 {
        return Err(format!("project {id} not found"));
    }
    project_row(conn, id)
}

/// Reads a single project row; used by callers that must confirm existence
/// before acting (the MCP delete tool pre-checks instead of deleting blindly).
pub fn get_project(conn: &Connection, id: i64) -> Result<ProjectDto, String> {
    project_row(conn, id)
}

pub fn list_projects(conn: &Connection) -> Result<Vec<ProjectDto>, String> {
    let mut stmt = conn
        .prepare("SELECT id, name, color_index, icon_image, workdir FROM projects ORDER BY id")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            let id: i64 = row.get(0)?;
            let name: String = row.get(1)?;
            let color_index: i64 = row.get(2)?;
            let icon_image: Option<String> = row.get(3)?;
            let workdir: Option<String> = row.get(4)?;
            Ok(ProjectDto {
                label: chip_label(&name),
                id,
                name,
                color_index,
                icon_image,
                workdir,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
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

        let renamed = update_project(
            &conn,
            created.id,
            "Home Renovation",
            created.color_index,
            None,
            None,
        )
        .unwrap();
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
            assert!(
                update_project(&conn, 1, bad, 0, None, None).is_err(),
                "renamed to {bad:?}"
            );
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
    fn update_changes_the_label_but_not_the_color_index() {
        let conn = seeded_db("projects-color-stable");
        let created = add_project(&conn, "Garden").unwrap();
        let renamed = update_project(
            &conn,
            created.id,
            "Home Renovation",
            created.color_index,
            None,
            None,
        )
        .unwrap();
        assert_eq!(renamed.label, "HR");
        assert_eq!(renamed.color_index, created.color_index);
    }

    #[test]
    fn deleting_a_project_cascades_to_its_tasks() {
        let conn = seeded_db("projects-cascade");
        let project = add_project(&conn, "Garden").unwrap();
        crate::tasks::add_task(&conn, project.id, "propose", "Water plants", "Morning routine", &[])
            .unwrap();
        crate::tasks::add_task(&conn, project.id, "done", "Buy soil", "Garden store", &[]).unwrap();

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

    #[test]
    fn read_project_image_returns_a_data_url_for_a_png() {
        let dir = crate::db::temp_dir("projects-image-read");
        let path = dir.join("icon.bin");
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        data.extend_from_slice(&[0, 0, 0, 0]);
        std::fs::write(&path, &data).unwrap();

        let url = read_project_image(&path).unwrap();
        assert!(url.starts_with("data:image/png;base64,"));
        assert!(!base64_encode(&data).is_empty());
    }

    #[test]
    fn read_project_image_rejects_oversized_files() {
        let dir = crate::db::temp_dir("projects-image-big");
        let path = dir.join("big.png");
        std::fs::write(&path, vec![0u8; MAX_SOURCE_IMAGE_BYTES as usize + 1]).unwrap();

        let error = read_project_image(&path).unwrap_err();
        assert!(error.contains("8 MiB"), "unexpected error: {error}");
    }

    #[test]
    fn read_project_image_rejects_unsupported_files() {
        let dir = crate::db::temp_dir("projects-image-unsupported");
        let path = dir.join("notes.png");
        std::fs::write(&path, b"just text, not an image").unwrap();

        let error = read_project_image(&path).unwrap_err();
        assert!(error.contains("unsupported"), "unexpected error: {error}");
    }

    #[test]
    fn update_project_accepts_palette_edges_and_a_valid_image() {
        let conn = seeded_db("projects-update-image");
        let project = add_project(&conn, "Garden").unwrap();
        let image = "data:image/png;base64,iVBORw0KGgo=";

        for index in [0, 15] {
            let updated =
                update_project(&conn, project.id, "Garden", index, Some(image), None).unwrap();
            assert_eq!(updated.color_index, index);
            assert_eq!(updated.icon_image.as_deref(), Some(image));
        }

        let cleared = update_project(&conn, project.id, "Garden", 0, None, None).unwrap();
        assert_eq!(cleared.icon_image, None);
    }

    #[test]
    fn update_project_sets_and_clears_the_working_directory() {
        let conn = seeded_db("projects-workdir");
        let project = add_project(&conn, "Garden").unwrap();
        assert_eq!(project.workdir, None);

        let set = update_project(&conn, project.id, "Garden", 0, None, Some("C:\\Projects\\Garden")).unwrap();
        assert_eq!(set.workdir.as_deref(), Some("C:\\Projects\\Garden"));

        // Blank counts as unset, like an absent value.
        let blanked = update_project(&conn, project.id, "Garden", 0, None, Some("   ")).unwrap();
        assert_eq!(blanked.workdir, None);

        let cleared = update_project(&conn, project.id, "Garden", 0, None, None).unwrap();
        assert_eq!(cleared.workdir, None);
    }

    #[test]
    fn update_project_rejects_out_of_range_palette_entries() {
        let conn = seeded_db("projects-update-palette");
        let project = add_project(&conn, "Garden").unwrap();

        for index in [-1, 16] {
            let error =
                update_project(&conn, project.id, "Garden", index, None, None).unwrap_err();
            assert!(error.contains("out of range"), "unexpected error: {error}");
        }
    }

    #[test]
    fn update_project_rejects_invalid_images_and_keeps_the_previous_state() {
        let conn = seeded_db("projects-update-invalid-image");
        let project = add_project(&conn, "Garden").unwrap();
        let valid = "data:image/png;base64,iVBORw0KGgo=";
        update_project(&conn, project.id, "Garden", 3, Some(valid), None).unwrap();

        let oversized = format!("data:image/png;base64,{}", "A".repeat(700_000));
        let cases = [
            "not a data url".to_string(),
            "data:image/svg+xml;base64,AAAA".to_string(),
            "data:image/png;base64,@@@@".to_string(),
            "data:image/png;base64,".to_string(),
            oversized,
        ];
        for image in cases {
            let error =
                update_project(&conn, project.id, "Garden", 3, Some(&image), None).unwrap_err();
            assert!(!error.is_empty());
            let stored = project_row(&conn, project.id).unwrap();
            assert_eq!(stored.icon_image.as_deref(), Some(valid));
            assert_eq!(stored.color_index, 3);
        }
    }
}
