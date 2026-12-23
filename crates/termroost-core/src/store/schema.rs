//! Database schema and migrations, tracked with `PRAGMA user_version`.

use rusqlite::Connection;

const MIGRATIONS: &[&str] = &[
    // 1: initial schema
    r#"
    CREATE TABLE projects (
        id            INTEGER PRIMARY KEY,
        name          TEXT NOT NULL,
        working_dir   TEXT NOT NULL,
        shell         TEXT,
        sort_order    INTEGER NOT NULL DEFAULT 0,
        active_tab_id INTEGER,
        created_at    INTEGER NOT NULL
    );
    CREATE TABLE tabs (
        id              INTEGER PRIMARY KEY,
        project_id      INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        title           TEXT NOT NULL,
        working_dir     TEXT,
        layout          TEXT NOT NULL,
        focused_pane_id INTEGER,
        sort_order      INTEGER NOT NULL DEFAULT 0,
        created_at      INTEGER NOT NULL
    );
    CREATE INDEX tabs_project ON tabs(project_id);
    CREATE TABLE panes (
        id             INTEGER PRIMARY KEY,
        tab_id         INTEGER NOT NULL REFERENCES tabs(id) ON DELETE CASCADE,
        resume_command TEXT,
        agent_kind     TEXT,
        agent_session  TEXT,
        agent_args     TEXT,
        created_at     INTEGER NOT NULL
    );
    CREATE INDEX panes_tab ON panes(tab_id);
    CREATE TABLE pane_scrollback (
        pane_id  INTEGER PRIMARY KEY REFERENCES panes(id) ON DELETE CASCADE,
        data     BLOB NOT NULL,
        saved_at INTEGER NOT NULL
    );
    CREATE TABLE tasks (
        id           INTEGER PRIMARY KEY,
        project_id   INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        tab_id       INTEGER REFERENCES tabs(id) ON DELETE SET NULL,
        title        TEXT NOT NULL,
        notes        TEXT NOT NULL DEFAULT '',
        done         INTEGER NOT NULL DEFAULT 0,
        sort_order   INTEGER NOT NULL DEFAULT 0,
        created_at   INTEGER NOT NULL,
        completed_at INTEGER
    );
    CREATE INDEX tasks_project ON tasks(project_id);
    CREATE INDEX tasks_tab ON tasks(tab_id);
    CREATE TABLE kv (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    "#,
    // 2: the directory each terminal's shell was last in
    "ALTER TABLE panes ADD COLUMN cwd TEXT;",
    // 3: project groups
    r#"
    CREATE TABLE project_groups (
        id         INTEGER PRIMARY KEY,
        name       TEXT NOT NULL,
        collapsed  INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL
    );
    ALTER TABLE projects ADD COLUMN group_id INTEGER REFERENCES project_groups(id) ON DELETE SET NULL;
    "#,
    // 4: terminals that keep running when TerminalRooster quits
    "ALTER TABLE panes ADD COLUMN keep_running INTEGER NOT NULL DEFAULT 0;",
    // 5: notes
    r#"
    CREATE TABLE notes (
        id         INTEGER PRIMARY KEY,
        title      TEXT NOT NULL,
        body       TEXT NOT NULL DEFAULT '',
        sort_order INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL
    );
    "#,
    // 6: notes belong to a project. NULL for the notes kept so far, and for
    // those older versions add, which know of no project: see `adopt_notes`.
    r#"
    ALTER TABLE notes ADD COLUMN project_id INTEGER REFERENCES projects(id) ON DELETE CASCADE;
    CREATE INDEX notes_project ON notes(project_id);
    "#,
    // 7: archived projects. NULL for the others; older versions, which don't
    // know of it, list archived projects like the others.
    "ALTER TABLE projects ADD COLUMN archived_at INTEGER;",
    // 8: projects on remote hosts. NULL for those on this computer.
    "ALTER TABLE projects ADD COLUMN host TEXT;",
    // 9: terminals that run a command (JSON of `run::RunSpec`). NULL for the
    // others; older versions start a shell in them.
    "ALTER TABLE panes ADD COLUMN run TEXT;",
    // 10: the commands projects keep
    r#"
    CREATE TABLE run_commands (
        id         INTEGER PRIMARY KEY,
        project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        name       TEXT NOT NULL,
        line       TEXT NOT NULL,
        folder     TEXT,
        sort_order INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL
    );
    CREATE INDEX run_commands_project ON run_commands(project_id);
    "#,
    // 11: agents whose terminal asks for an API key before they start. Older
    // versions start them without one.
    "ALTER TABLE panes ADD COLUMN agent_asks_key INTEGER NOT NULL DEFAULT 0;",
    // 12: the session that key is for. Versions before 11 put another agent
    // in a pane without a word about the key, which isn't for that one then.
    // NULL where version 11 recorded the agent.
    r#"
    ALTER TABLE panes ADD COLUMN agent_key_session TEXT;
    UPDATE panes SET agent_key_session = agent_session WHERE agent_asks_key <> 0;
    "#,
    // 13: terminals that show what sub-agents do (JSON of `follow::Follow`).
    // NULL for the others; older versions start a shell in them.
    "ALTER TABLE panes ADD COLUMN follow TEXT;",
    // 14: connections to SSH hosts. The hosts of projects made before get
    // theirs as the state is loaded (`adopt_hosts` in the crate's root).
    r#"
    CREATE TABLE connections (
        id         INTEGER PRIMARY KEY,
        name       TEXT NOT NULL DEFAULT '',
        host       TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    "#,
];

/// Gives notes of no project to the selected project, else the first. They
/// were kept while notes were global, or added since by an older version.
/// With no project they wait for one.
pub fn adopt_notes(conn: &Connection) -> rusqlite::Result<()> {
    let adopted = conn.execute(
        "UPDATE notes SET project_id = (
           SELECT id FROM projects
           ORDER BY id = (SELECT CAST(value AS INTEGER) FROM kv WHERE key = 'selected_project') DESC, sort_order, id
           LIMIT 1
         )
         WHERE project_id IS NULL AND EXISTS (SELECT 1 FROM projects)",
        [],
    )?;
    if adopted > 0 {
        tracing::info!(adopted, "notes of no project given to one");
    }
    Ok(())
}

/// Applies connection pragmas used by every connection.
pub fn configure(conn: &Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(())
}

/// Brings the schema up to date.
pub fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current.max(0) as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
        tracing::info!("applied database migration {}", i + 1);
    }
    Ok(())
}

pub fn version() -> usize {
    MIGRATIONS.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panes_of_a_version_1_database_get_no_directory() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, working_dir, created_at) VALUES (1, 'p', '/p', 0);
             INSERT INTO tabs (id, project_id, title, layout, created_at) VALUES (2, 1, 't', '{}', 0);
             INSERT INTO panes (id, tab_id, created_at) VALUES (3, 2, 0);",
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        let cwd: Option<String> = conn.query_row("SELECT cwd FROM panes WHERE id = 3", [], |r| r.get(0)).unwrap();
        assert_eq!(cwd, None);
        let v: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(v as usize, version());
    }

    /// How a version 5 database saves a note, which an older version still
    /// does after the migration.
    const OLD_UPSERT_NOTE: &str = "INSERT INTO notes (id, title, body, sort_order, created_at)
        VALUES (?1, 'Note', ?2, 0, 0)
        ON CONFLICT(id) DO UPDATE SET title = excluded.title, body = excluded.body, sort_order = excluded.sort_order";

    /// A version 5 database with three notes kept for no project, after
    /// `setup`, brought up to date.
    fn migrated_with_notes(setup: &str) -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        configure(&conn).unwrap();
        for sql in &MIGRATIONS[..5] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 5).unwrap();
        conn.execute_batch(setup).unwrap();
        for (id, body) in [(20, "kept"), (21, ""), (22, "x")] {
            conn.execute(OLD_UPSERT_NOTE, rusqlite::params![id, body]).unwrap();
        }
        migrate(&mut conn).unwrap();
        conn
    }

    /// The project of each note, once those of no project are adopted.
    fn adopted(conn: &Connection) -> Vec<(i64, Option<i64>)> {
        adopt_notes(conn).unwrap();
        let mut stmt = conn.prepare("SELECT id, project_id FROM notes ORDER BY id").unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    }

    const PROJECTS: &str = "INSERT INTO projects (id, name, working_dir, sort_order, created_at) VALUES
                              (1, 'b', '/b', 1, 0), (2, 'a', '/a', 0, 0), (3, 'c', '/c', 2, 0);";

    #[test]
    fn notes_of_no_project_go_to_the_selected_one() {
        let selected = format!("{PROJECTS} INSERT INTO kv (key, value) VALUES ('selected_project', '3');");
        assert_eq!(adopted(&migrated_with_notes(&selected)), [(20, Some(3)), (21, Some(3)), (22, Some(3))]);
        let first = [(20, Some(2)), (21, Some(2)), (22, Some(2))];
        assert_eq!(adopted(&migrated_with_notes(PROJECTS)), first, "none selected: the first");
        let gone = format!("{PROJECTS} INSERT INTO kv (key, value) VALUES ('selected_project', '9');");
        assert_eq!(adopted(&migrated_with_notes(&gone)), first, "selected one is gone: the first");
        let none = migrated_with_notes("");
        assert_eq!(adopted(&none), [(20, None), (21, None), (22, None)], "kept until there is a project");
        none.execute_batch(PROJECTS).unwrap();
        assert_eq!(adopted(&none), first);
    }

    #[test]
    fn an_older_version_still_saves_notes() {
        let conn = migrated_with_notes(PROJECTS);
        adopted(&conn);
        conn.execute(OLD_UPSERT_NOTE, rusqlite::params![20, "edited"]).unwrap();
        conn.execute(OLD_UPSERT_NOTE, rusqlite::params![23, "new"]).unwrap();
        let body: String = conn.query_row("SELECT body FROM notes WHERE id = 20", [], |r| r.get(0)).unwrap();
        assert_eq!(body, "edited");
        assert_eq!(adopted(&conn), [(20, Some(2)), (21, Some(2)), (22, Some(2)), (23, Some(2))]);
    }
}
