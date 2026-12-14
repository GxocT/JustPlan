use chrono::{Duration, Local};
use rusqlite::Connection;

use crate::dto::{DayColumnDto, WeekTaskDto, WeekViewDto};

/// Seven ISO day-columns starting at local today. No task carries a date in
/// the MVP, so every `todo` task attaches to the today column.
pub fn get_week_view(conn: &Connection) -> Result<WeekViewDto, String> {
    let today = Local::now().date_naive();
    let mut days: Vec<DayColumnDto> = (0..7)
        .map(|offset| DayColumnDto {
            date: (today + Duration::days(offset))
                .format("%Y-%m-%d")
                .to_string(),
            tasks: Vec::new(),
        })
        .collect();

    let mut stmt = conn
        .prepare(
            "SELECT t.id, t.project_id, t.title
             FROM tasks t JOIN projects p ON p.id = t.project_id
             WHERE t.status = 'todo'
             ORDER BY p.id, t.position, t.id",
        )
        .map_err(|e| e.to_string())?;
    let tasks = stmt
        .query_map([], |row| {
            Ok(WeekTaskDto {
                id: row.get(0)?,
                project_id: row.get(1)?,
                title: row.get(2)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    days[0].tasks = tasks;
    Ok(WeekViewDto { days })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::add_project;
    use crate::tasks::add_task;
    use chrono::{Duration, Local};
    use rusqlite::Connection;

    #[test]
    fn window_covers_today_through_plus_six_days() {
        let dir = crate::db::temp_dir("week-window");
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::db::migrate(&conn).unwrap();

        let view = get_week_view(&conn).unwrap();
        assert_eq!(view.days.len(), 7);
        let today = Local::now().date_naive();
        let expected: Vec<String> = (0..7)
            .map(|offset| {
                (today + Duration::days(offset))
                    .format("%Y-%m-%d")
                    .to_string()
            })
            .collect();
        let actual: Vec<String> = view.days.iter().map(|d| d.date.clone()).collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn only_todo_tasks_from_every_project_attach_to_today() {
        let dir = crate::db::temp_dir("week-todo");
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::db::migrate(&conn).unwrap();

        let a = add_project(&conn, "Garden").unwrap();
        let b = add_project(&conn, "Home Renovation").unwrap();
        add_task(&conn, a.id, "todo", "Water plants", "Morning routine", &[]).unwrap();
        add_task(&conn, a.id, "backlog", "Buy seeds", "Garden store", &[]).unwrap();
        add_task(&conn, a.id, "in_progress", "Dig beds", "Two rows", &[]).unwrap();
        add_task(&conn, a.id, "done", "Plan layout", "Signed off", &[]).unwrap();
        add_task(&conn, b.id, "todo", "Paint walls", "Living room", &[]).unwrap();

        let view = get_week_view(&conn).unwrap();
        let titles: Vec<&str> = view.days[0]
            .tasks
            .iter()
            .map(|t| t.title.as_str())
            .collect();
        assert_eq!(titles, ["Water plants", "Paint walls"]);
        assert!(view.days[1..].iter().all(|d| d.tasks.is_empty()));
    }
}
