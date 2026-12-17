//! Task attachments: the image set on a task.
//!
//! This module owns every attachment rule — the limits, the per-element
//! validation, the atomic batch and the storage — so the UI, the browser
//! mock and any later agent path cannot drift apart. Images live as BLOBs
//! in the planner database; content is decided by magic bytes, never by the
//! supplied MIME string, and the sniffed MIME is what gets stored.
//!
//! The transaction boundary belongs to the caller: [`add_many`] and
//! [`delete`] join the caller's transaction when one is open (the API's
//! revision-bumping dispatch) and open one of their own otherwise, so a
//! rejected batch and a failed insert leave the same state either way.

use rusqlite::{Connection, OptionalExtension, params};

use crate::db::now_iso;
use crate::dto::AttachmentDto;
use crate::projects::{base64_encode, sniff_image_mime};

/// Maximum number of images one task holds.
pub const MAX_ATTACHMENTS_PER_TASK: i64 = 10;
/// Largest stored image, in bytes: one mebibyte.
pub const MAX_ATTACHMENT_BYTES: usize = 1024 * 1024;

/// Largest request body the array-carrying operations accept. Derived from
/// the storage limits so validation and the body cap cannot drift: a maximum
/// batch (ten 1 MiB images) inflated by base64's 4/3, rounded up to the next
/// power of two — 16 MiB, with room for the JSON envelope.
pub const MAX_ATTACHMENT_BODY_BYTES: usize = {
    let batch = MAX_ATTACHMENTS_PER_TASK as usize * MAX_ATTACHMENT_BYTES;
    let inflated = (batch * 4 + 2) / 3;
    inflated.next_power_of_two()
};

/// Raster MIME types an attachment accepts — narrower than the project
/// icon's set: no animated format has a reason to live on a task.
const ALLOWED_MIME_TYPES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];

/// One decoded attachment, ready for storage: the MIME sniffed from the
/// bytes (never the supplied one) and the content itself.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedAttachment {
    pub mime: String,
    pub data: Vec<u8>,
}

/// Validates one attachment data URL — `data:<declared>;base64,<payload>` —
/// against the shape, the decoded-size cap and the content allowlist. The
/// declared MIME is never consulted: the bytes decide, and the error text
/// names the rule the element broke without the request position (the
/// caller names the element).
pub fn validate_attachment(value: &str) -> Result<ValidatedAttachment, String> {
    let (header, payload) = value
        .split_once(',')
        .ok_or_else(|| "must be a data URL".to_string())?;
    if !(header.starts_with("data:") && header.ends_with(";base64")) {
        return Err("must be a base64 data URL".to_string());
    }
    if payload.is_empty() || payload.len() % 4 != 0 {
        return Err("is not valid base64".to_string());
    }
    let padding = payload
        .bytes()
        .rev()
        .take_while(|&byte| byte == b'=')
        .count();
    if padding > 2 {
        return Err("is not valid base64".to_string());
    }
    let body = &payload.as_bytes()[..payload.len() - padding];
    if !body
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
    {
        return Err("is not valid base64".to_string());
    }
    let decoded_len = payload.len() / 4 * 3 - padding;
    if decoded_len > MAX_ATTACHMENT_BYTES {
        return Err("is larger than 1 MiB".to_string());
    }
    let data = base64_decode(payload)?;
    let mime = sniff_image_mime(&data)
        .filter(|mime| ALLOWED_MIME_TYPES.contains(mime))
        .ok_or_else(|| "is not a supported image".to_string())?;
    Ok(ValidatedAttachment {
        mime: mime.to_string(),
        data,
    })
}

/// Validates a whole batch: every element first — the first offending
/// element is the error, naming its 1-based position in the request — then
/// the count against the images the task already holds. Nothing is stored
/// by this function; it only decides whether the batch may be.
pub fn validate_batch(
    images: &[String],
    existing: i64,
) -> Result<Vec<ValidatedAttachment>, String> {
    let mut validated = Vec::with_capacity(images.len());
    for (index, image) in images.iter().enumerate() {
        let item = validate_attachment(image)
            .map_err(|error| format!("image {} {error}", index + 1))?;
        validated.push(item);
    }
    if existing + validated.len() as i64 > MAX_ATTACHMENTS_PER_TASK {
        return Err(format!(
            "a task holds at most {MAX_ATTACHMENTS_PER_TASK} images"
        ));
    }
    Ok(validated)
}

/// Decodes a standard base64 payload whose shape the caller already
/// checked; padding in the middle is rejected.
fn base64_decode(payload: &str) -> Result<Vec<u8>, String> {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(payload.len() / 4 * 3);
    let mut accumulator: u32 = 0;
    let mut bits: u32 = 0;
    let mut past_padding = false;
    for byte in payload.bytes() {
        if byte == b'=' {
            past_padding = true;
            continue;
        }
        if past_padding {
            return Err("is not valid base64".to_string());
        }
        let value = ALPHABET
            .iter()
            .position(|&known| known == byte)
            .ok_or_else(|| "is not valid base64".to_string())?;
        accumulator = (accumulator << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((accumulator >> bits) as u8);
        }
    }
    Ok(out)
}

fn task_exists(conn: &Connection, task_id: i64) -> Result<bool, String> {
    conn.prepare("SELECT 1 FROM tasks WHERE id = ?1")
        .map_err(|e| e.to_string())?
        .exists(params![task_id])
        .map_err(|e| e.to_string())
}

fn count_for_task(conn: &Connection, task_id: i64) -> Result<i64, String> {
    conn.query_row(
        "SELECT COUNT(*) FROM task_attachments WHERE task_id = ?1",
        params![task_id],
        |row| row.get(0),
    )
    .map_err(|e| e.to_string())
}

/// The task's images in stored order: metadata only, never the bytes. A
/// task without images — or one that does not exist — lists as empty.
pub fn list_for_task(conn: &Connection, task_id: i64) -> Result<Vec<AttachmentDto>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, task_id, mime, byte_size, position, width, height
             FROM task_attachments WHERE task_id = ?1 ORDER BY position, id",
        )
        .map_err(|e| e.to_string())?;
    stmt.query_map(params![task_id], |row| {
        Ok(AttachmentDto {
            id: row.get(0)?,
            task_id: row.get(1)?,
            mime: row.get(2)?,
            byte_size: row.get(3)?,
            position: row.get(4)?,
            width: row.get(5)?,
            height: row.get(6)?,
        })
    })
    .map_err(|e| e.to_string())?
    .collect::<Result<Vec<_>, _>>()
    .map_err(|e| e.to_string())
}

/// One image's content as a data URL carrying its stored content type. The
/// read names both the task and the image: an image that belongs to another
/// task — or that no longer exists — is not found and returns nothing.
pub fn get(conn: &Connection, task_id: i64, attachment_id: i64) -> Result<String, String> {
    let row: Option<(String, Vec<u8>)> = conn
        .query_row(
            "SELECT mime, data FROM task_attachments WHERE task_id = ?1 AND id = ?2",
            params![task_id, attachment_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    match row {
        Some((mime, data)) => Ok(format!("data:{mime};base64,{}", base64_encode(&data))),
        None => Err(format!("attachment {attachment_id} not found")),
    }
}

/// Adds a batch of image data URLs to an existing task: every element is
/// validated first — the count against the task's current images included —
/// and only then are the rows inserted, in the caller's transaction when one
/// is open and in one of their own otherwise. The new images follow the
/// existing ones in the order they were sent. A rejected batch stores
/// nothing; a batch addressed to a task that does not exist stores nothing
/// and reports not-found.
pub fn add_many(
    conn: &Connection,
    task_id: i64,
    images: &[String],
) -> Result<Vec<AttachmentDto>, String> {
    if !task_exists(conn, task_id)? {
        return Err(format!("task {task_id} not found"));
    }
    let existing = count_for_task(conn, task_id)?;
    let validated = validate_batch(images, existing)?;
    if validated.is_empty() {
        return Ok(Vec::new());
    }
    // A caller that already opened a transaction (the revision-bumping
    // dispatch) owns the commit and the rollback; otherwise this call is
    // the whole unit of work.
    if !conn.is_autocommit() {
        return insert_batch(conn, task_id, existing, &validated);
    }
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let added = insert_batch(&tx, task_id, existing, &validated)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(added)
}

/// Inserts validated images at the positions after `existing`; the caller
/// owns the transaction boundary. Shared with [`tasks::add_task`], which
/// commits a new task and its images as one unit.
pub(crate) fn insert_batch(
    conn: &Connection,
    task_id: i64,
    existing: i64,
    validated: &[ValidatedAttachment],
) -> Result<Vec<AttachmentDto>, String> {
    let mut added = Vec::with_capacity(validated.len());
    for (offset, item) in validated.iter().enumerate() {
        let position = existing + offset as i64;
        conn.execute(
            "INSERT INTO task_attachments (task_id, position, mime, byte_size, data, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                task_id,
                position,
                item.mime,
                item.data.len() as i64,
                item.data.as_slice(),
                now_iso()
            ],
        )
        .map_err(|e| e.to_string())?;
        added.push(AttachmentDto {
            id: conn.last_insert_rowid(),
            task_id,
            mime: item.mime.clone(),
            byte_size: item.data.len() as i64,
            position,
            width: None,
            height: None,
        });
    }
    Ok(added)
}

/// Removes one image and closes the order gap: the remaining images keep
/// their relative order and renumber without a gap. An image that does not
/// belong to the named task, or that no longer exists, is not found.
pub fn delete(conn: &Connection, task_id: i64, attachment_id: i64) -> Result<(), String> {
    if !conn.is_autocommit() {
        return delete_in(conn, task_id, attachment_id);
    }
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    delete_in(&tx, task_id, attachment_id)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

fn delete_in(conn: &Connection, task_id: i64, attachment_id: i64) -> Result<(), String> {
    let position: Option<i64> = conn
        .query_row(
            "SELECT position FROM task_attachments WHERE id = ?1 AND task_id = ?2",
            params![attachment_id, task_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some(position) = position else {
        return Err(format!("attachment {attachment_id} not found"));
    };
    conn.execute(
        "DELETE FROM task_attachments WHERE id = ?1",
        params![attachment_id],
    )
    .map_err(|e| e.to_string())?;
    // Close the gap one position at a time, ascending: every target is
    // free when the row lands, so the unique constraint never sees a
    // collision mid-shift.
    let above: Vec<i64> = {
        let mut stmt = conn
            .prepare(
                "SELECT position FROM task_attachments
                 WHERE task_id = ?1 AND position > ?2 ORDER BY position",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_map(params![task_id, position], |row| row.get(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    for position in above {
        conn.execute(
            "UPDATE task_attachments SET position = position - 1
             WHERE task_id = ?1 AND position = ?2",
            params![task_id, position],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::add_project;
    use rusqlite::Connection;

    fn seeded_db(tag: &str) -> (Connection, i64) {
        let dir = crate::db::temp_dir(tag);
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::db::migrate(&conn).unwrap();
        let project = add_project(&conn, "Garden").unwrap();
        (conn, project.id)
    }

    fn new_task(conn: &Connection, project_id: i64, title: &str) -> i64 {
        crate::tasks::add_task(conn, project_id, "propose", title, "Notes", &[])
            .unwrap()
            .id
    }

    fn png_bytes() -> Vec<u8> {
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        data.extend_from_slice(&[0, 0, 0, 0]);
        data
    }

    fn jpeg_bytes() -> Vec<u8> {
        let mut data = b"\xFF\xD8\xFF\xE0".to_vec();
        data.extend_from_slice(&[1, 2, 3, 4]);
        data
    }

    fn webp_bytes() -> Vec<u8> {
        let mut data = b"RIFF".to_vec();
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(b"WEBP");
        data.extend_from_slice(&[5, 6]);
        data
    }

    fn gif_bytes() -> Vec<u8> {
        let mut data = b"GIF89a".to_vec();
        data.extend_from_slice(&[7, 8, 9]);
        data
    }

    fn bmp_bytes() -> Vec<u8> {
        let mut data = b"BM".to_vec();
        data.extend_from_slice(&[10, 11, 12]);
        data
    }

    fn data_url(bytes: &[u8], declared: &str) -> String {
        format!("data:{declared};base64,{}", base64_encode(bytes))
    }

    fn png_url() -> String {
        data_url(&png_bytes(), "image/png")
    }

    #[test]
    fn png_jpeg_and_webp_are_accepted() {
        for (bytes, mime) in [
            (png_bytes(), "image/png"),
            (jpeg_bytes(), "image/jpeg"),
            (webp_bytes(), "image/webp"),
        ] {
            let validated = validate_attachment(&data_url(&bytes, mime)).unwrap();
            assert_eq!(validated.mime, mime);
            assert_eq!(validated.data, bytes);
        }
    }

    #[test]
    fn gif_bmp_and_arbitrary_bytes_are_rejected() {
        // The extra icon formats exist for the project icon; attachments
        // have no reason to store them.
        for bytes in [gif_bytes(), bmp_bytes(), b"just text, not an image".to_vec()] {
            let error = validate_attachment(&data_url(&bytes, "image/png")).unwrap_err();
            assert_eq!(error, "is not a supported image");
        }
        // An empty payload never carries a format at all.
        assert!(validate_attachment("data:image/png;base64,").is_err());
    }

    #[test]
    fn the_size_boundary_is_accepted_and_one_byte_over_is_rejected() {
        // A PNG signature padded to exactly the cap, and one byte past it.
        let mut at_limit = png_bytes();
        at_limit.resize(MAX_ATTACHMENT_BYTES, 0);
        let validated = validate_attachment(&data_url(&at_limit, "image/png")).unwrap();
        assert_eq!(validated.data.len(), MAX_ATTACHMENT_BYTES);

        let mut over_limit = at_limit.clone();
        over_limit.push(0);
        let error = validate_attachment(&data_url(&over_limit, "image/png")).unwrap_err();
        assert_eq!(error, "is larger than 1 MiB");
    }

    #[test]
    fn the_data_url_shape_is_validated() {
        // A well-formed data URL passes.
        assert!(validate_attachment(&png_url()).is_ok());
        // A non-base64 payload is rejected.
        let error = validate_attachment("data:image/png;base64,@@@@").unwrap_err();
        assert_eq!(error, "is not valid base64");
        let error = validate_attachment("data:image/png;base64,AA").unwrap_err();
        assert_eq!(error, "is not valid base64");
        let error = validate_attachment("data:image/png,AA==").unwrap_err();
        assert_eq!(error, "must be a base64 data URL");
        let error = validate_attachment("not a data url").unwrap_err();
        assert_eq!(error, "must be a data URL");
    }

    #[test]
    fn the_declared_mime_never_decides() {
        // PNG bytes declared as another supported type: accepted, stored
        // as the sniffed image/png.
        let validated = validate_attachment(&data_url(&png_bytes(), "image/jpeg")).unwrap();
        assert_eq!(validated.mime, "image/png");
        // PNG bytes declared as a type the attachment does not accept:
        // still accepted — the content decides, and the content is PNG.
        let validated = validate_attachment(&data_url(&png_bytes(), "image/gif")).unwrap();
        assert_eq!(validated.mime, "image/png");
        // The reverse: GIF bytes declared as PNG are rejected — the bytes
        // are not a supported image, whatever the header claims.
        let error = validate_attachment(&data_url(&gif_bytes(), "image/png")).unwrap_err();
        assert_eq!(error, "is not a supported image");
    }

    #[test]
    fn an_oversized_payload_is_rejected_before_decoding() {
        let oversized = format!("data:image/png;base64,{}", "A".repeat(1_400_000));
        let error = validate_attachment(&oversized).unwrap_err();
        assert_eq!(error, "is larger than 1 MiB");
    }

    #[test]
    fn the_list_is_ordered_and_the_batch_follows_the_existing_images() {
        let (conn, project_id) = seeded_db("attachments-order");
        let task_id = new_task(&conn, project_id, "Water");

        let first = add_many(&conn, task_id, &[png_url(), png_url()]).unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(
            first.iter().map(|a| a.position).collect::<Vec<_>>(),
            [0, 1]
        );

        // A second batch follows the existing images in the order sent.
        let second = add_many(&conn, task_id, &[jpeg_url(), webp_url()]).unwrap();
        assert_eq!(
            second.iter().map(|a| a.position).collect::<Vec<_>>(),
            [2, 3]
        );

        let listed = list_for_task(&conn, task_id).unwrap();
        assert_eq!(listed.len(), 4);
        assert_eq!(
            listed
                .iter()
                .map(|a| (a.position, a.mime.as_str()))
                .collect::<Vec<_>>(),
            [
                (0, "image/png"),
                (1, "image/png"),
                (2, "image/jpeg"),
                (3, "image/webp"),
            ]
        );
        // Every entry carries the metadata and none carries content.
        assert!(listed.iter().all(|a| a.task_id == task_id));
        assert!(listed.iter().all(|a| a.width.is_none() && a.height.is_none()));
    }

    fn jpeg_url() -> String {
        data_url(&jpeg_bytes(), "image/jpeg")
    }

    fn webp_url() -> String {
        data_url(&webp_bytes(), "image/webp")
    }

    #[test]
    fn a_single_get_returns_the_stored_bytes_unchanged() {
        let (conn, project_id) = seeded_db("attachments-get");
        let task_id = new_task(&conn, project_id, "Water");
        let added = add_many(&conn, task_id, &[png_url()]).unwrap();

        let url = get(&conn, task_id, added[0].id).unwrap();
        assert_eq!(
            url,
            format!("data:image/png;base64,{}", base64_encode(&png_bytes()))
        );

        // The round trip is lossless: the stored content type matches the
        // bytes and the bytes equal what was sent.
        assert!(url.starts_with("data:image/png;base64,"));

        // An unknown attachment is not found.
        let error = get(&conn, task_id, 9999).unwrap_err();
        assert_eq!(error, "attachment 9999 not found");
    }

    #[test]
    fn a_cross_task_read_is_refused() {
        let (conn, project_id) = seeded_db("attachments-cross-task");
        let first = new_task(&conn, project_id, "Water");
        let second = new_task(&conn, project_id, "Mow");
        let added = add_many(&conn, first, &[png_url()]).unwrap();

        // The image of one task read through another task's identifier is
        // not found, and no content is returned.
        let error = get(&conn, second, added[0].id).unwrap_err();
        assert_eq!(error, format!("attachment {} not found", added[0].id));

        // Removal through the wrong task fails the same way and leaves the
        // image in place.
        let error = delete(&conn, second, added[0].id).unwrap_err();
        assert_eq!(error, format!("attachment {} not found", added[0].id));
        assert_eq!(list_for_task(&conn, first).unwrap().len(), 1);
    }

    #[test]
    fn removal_closes_the_order_gap() {
        let (conn, project_id) = seeded_db("attachments-delete");
        let task_id = new_task(&conn, project_id, "Water");
        let added = add_many(
            &conn,
            task_id,
            &[png_url(), jpeg_url(), webp_url(), png_url()],
        )
        .unwrap();

        // The second of four images is removed.
        delete(&conn, task_id, added[1].id).unwrap();
        let listed = list_for_task(&conn, task_id).unwrap();
        assert_eq!(listed.len(), 3);
        // The remaining images keep their relative order and renumber
        // without a gap.
        assert_eq!(
            listed
                .iter()
                .map(|a| (a.position, a.id))
                .collect::<Vec<_>>(),
            [(0, added[0].id), (1, added[2].id), (2, added[3].id)]
        );

        // Removing the same image again is not found.
        let error = delete(&conn, task_id, added[1].id).unwrap_err();
        assert_eq!(error, format!("attachment {} not found", added[1].id));
    }

    #[test]
    fn a_rejected_element_leaves_the_tasks_set_unchanged() {
        let (conn, project_id) = seeded_db("attachments-atomic");
        let task_id = new_task(&conn, project_id, "Water");
        add_many(&conn, task_id, &[png_url()]).unwrap();

        // The fourth of five images is unsupported: the batch stores
        // nothing and names the element.
        let batch = [
            png_url(),
            jpeg_url(),
            webp_url(),
            data_url(&gif_bytes(), "image/png"),
            png_url(),
        ];
        let error = add_many(&conn, task_id, &batch).unwrap_err();
        assert_eq!(error, "image 4 is not a supported image");
        assert_eq!(list_for_task(&conn, task_id).unwrap().len(), 1);

        // The third image oversized: the error names image 3 and the 1 MiB
        // limit, and the set is still untouched.
        let mut over = png_bytes();
        over.resize(MAX_ATTACHMENT_BYTES + 1, 0);
        let batch = [png_url(), png_url(), data_url(&over, "image/png")];
        let error = add_many(&conn, task_id, &batch).unwrap_err();
        assert_eq!(error, "image 3 is larger than 1 MiB");
        assert_eq!(list_for_task(&conn, task_id).unwrap().len(), 1);
    }

    #[test]
    fn a_batch_to_an_unknown_task_stores_nothing() {
        let (conn, project_id) = seeded_db("attachments-unknown-task");
        let error = add_many(&conn, 9999, &[png_url()]).unwrap_err();
        assert_eq!(error, "task 9999 not found");
        // Nothing was stored anywhere.
        let stored: i64 = conn
            .query_row("SELECT COUNT(*) FROM task_attachments", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(stored, 0);
        let _ = project_id;
    }

    #[test]
    fn the_eleventh_image_is_rejected_with_the_cap_error() {
        let (conn, project_id) = seeded_db("attachments-cap");
        let task_id = new_task(&conn, project_id, "Water");
        // Ten images: two batches of five, at the cap.
        let full = vec![png_url(); 5];
        add_many(&conn, task_id, &full).unwrap();
        add_many(&conn, task_id, &full).unwrap();
        assert_eq!(list_for_task(&conn, task_id).unwrap().len(), 10);

        // The eleventh is rejected and the task still holds its ten.
        let error = add_many(&conn, task_id, &[png_url()]).unwrap_err();
        assert_eq!(error, "a task holds at most 10 images");
        assert_eq!(list_for_task(&conn, task_id).unwrap().len(), 10);

        // A batch that would take the task past the cap stores nothing.
        let error = add_many(&conn, task_id, &[png_url(), png_url()]).unwrap_err();
        assert_eq!(error, "a task holds at most 10 images");
        assert_eq!(list_for_task(&conn, task_id).unwrap().len(), 10);
    }

    #[test]
    fn deleting_a_task_removes_its_images() {
        let (conn, project_id) = seeded_db("attachments-cascade");
        let task_id = new_task(&conn, project_id, "Water");
        add_many(&conn, task_id, &[png_url(), jpeg_url()]).unwrap();

        crate::tasks::delete_task(&conn, task_id).unwrap();
        let stored: i64 = conn
            .query_row("SELECT COUNT(*) FROM task_attachments", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(stored, 0);
        // The image is unretrievable: not found, not merely empty.
        let error = get(&conn, task_id, 1).unwrap_err();
        assert!(error.contains("not found"), "unexpected error: {error}");
    }

    #[test]
    fn an_empty_batch_is_a_no_op() {
        let (conn, project_id) = seeded_db("attachments-empty");
        let task_id = new_task(&conn, project_id, "Water");
        let added = add_many(&conn, task_id, &[]).unwrap();
        assert!(added.is_empty());
        assert!(list_for_task(&conn, task_id).unwrap().is_empty());
    }
}