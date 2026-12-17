use std::path::Path;

use rusqlite::{Connection, OptionalExtension};

/// 順番に適用するマイグレーション。適用済みの数は `PRAGMA user_version` に持つ。
/// 既存の要素は書き換えず、変更は必ず末尾に追加すること。
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_init.sql"),
    include_str!("../migrations/0002_issues.sql"),
    include_str!("../migrations/0003_pulls.sql"),
    include_str!("../migrations/0004_users.sql"),
    include_str!("../migrations/0005_agent_jobs.sql"),
    include_str!("../migrations/0006_agent_job_error.sql"),
    include_str!("../migrations/0007_agent_job_kind.sql"),
    include_str!("../migrations/0008_agent_proposals.sql"),
    include_str!("../migrations/0009_upstream.sql"),
    include_str!("../migrations/0010_agent_review.sql"),
    include_str!("../migrations/0011_agent_job_model.sql"),
    include_str!("../migrations/0012_scopes.sql"),
    include_str!("../migrations/0013_scope_threads.sql"),
    include_str!("../migrations/0014_scope_reviews.sql"),
    include_str!("../migrations/0015_issue_branch.sql"),
    include_str!("../migrations/0016_conclusions.sql"),
    include_str!("../migrations/0017_summaries.sql"),
    include_str!("../migrations/0018_job_pull.sql"),
    include_str!("../migrations/0019_dev_commands.sql"),
    include_str!("../migrations/0020_group_issues.sql"),
    include_str!("../migrations/0021_workers.sql"),
    include_str!("../migrations/0022_setups.sql"),
    include_str!("../migrations/0023_line_ranges.sql"),
    include_str!("../migrations/0024_scope_refit.sql"),
    include_str!("../migrations/0025_issue_purpose.sql"),
    include_str!("../migrations/0026_worker_models.sql"),
    include_str!("../migrations/0027_commit_reviews.sql"),
    include_str!("../migrations/0028_ask_only.sql"),
    include_str!("../migrations/0029_no_summaries.sql"),
    include_str!("../migrations/0030_all_threads.sql"),
    include_str!("../migrations/0031_all_branches.sql"),
];

/// 表を作り直すマイグレーションの先頭に書く印。外部キーを切った状態で流す。
const FOREIGN_KEYS_OFF: &str = "-- gitant:foreign_keys=off";

/// この版の gitant が扱えるスキーマの版（`PRAGMA user_version`）。
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// DB のスキーマの版。
pub fn schema_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
}

/// DB を開いて、スキーマを最新にする。スキーマを上げるのは、サーバー（`gitant serve`）だけ。
/// DB のほうが新しければ、開かずにエラーにする（古いプログラムで新しい DB を触らない）。
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    configure(&conn)?;
    let version = schema_version(&conn)?;
    if version > SCHEMA_VERSION {
        return Err(refused(format!(
            "the database is at schema version {version}, and this gitant only knows up to {SCHEMA_VERSION}. \
             Update gitant."
        )));
    }
    if version < SCHEMA_VERSION {
        migrate(&mut conn)?;
    }
    Ok(conn)
}

/// スキーマを上げずに開けなかった理由。
#[derive(Debug)]
pub enum NotCurrent {
    /// DB が古い（または、まだ無い）。サーバーを起動すれば、上がる。
    Older(i64),
    /// DB のほうが新しい。このプログラムを更新するまで、触ってはならない。
    Newer(i64),
    Db(rusqlite::Error),
}

impl std::fmt::Display for NotCurrent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotCurrent::Older(version) => write!(
                f,
                "the database is at schema version {version}, and this program expects {SCHEMA_VERSION}. \
                 Start (or update) gitant: `gitant serve` brings the database up to date."
            ),
            NotCurrent::Newer(version) => write!(
                f,
                "the database is at schema version {version}, and this program only knows up to {SCHEMA_VERSION}. \
                 Update this program."
            ),
            NotCurrent::Db(error) => write!(f, "{error}"),
        }
    }
}

/// DB を、スキーマを上げずに開く（サーバーが止まっていても使えるコマンド用）。スキーマがこの版と同じでなければ、開かない。
pub fn open_current(path: &Path) -> Result<Connection, NotCurrent> {
    if !path.exists() {
        return Err(NotCurrent::Older(0));
    }
    let conn = Connection::open(path).map_err(NotCurrent::Db)?;
    configure(&conn).map_err(NotCurrent::Db)?;
    match schema_version(&conn).map_err(NotCurrent::Db)? {
        version if version < SCHEMA_VERSION => Err(NotCurrent::Older(version)),
        version if version > SCHEMA_VERSION => Err(NotCurrent::Newer(version)),
        _ => Ok(conn),
    }
}

fn refused(message: String) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN), Some(message))
}

fn configure(conn: &Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    // ページキャッシュを約 2MB に抑える（負値は KiB 単位）。
    conn.pragma_update(None, "cache_size", -2048)?;
    // サーバーとは別のプロセス（エージェントのワーカー）も同じファイルを開く。
    // 相手が書き込み中なら、すぐ失敗せずに少し待つ。
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(())
}

fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    migrate_to(conn, MIGRATIONS.len())
}

/// 先頭から `upto` 個までを適用する（テストで、途中の版から上げるのに使う）。
fn migrate_to(conn: &mut Connection, upto: usize) -> rusqlite::Result<()> {
    let applied: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let applied = usize::try_from(applied).unwrap_or(0);
    for (index, sql) in MIGRATIONS.iter().enumerate().take(upto).skip(applied) {
        // 表を作り直すものは、外部キーを切って流す（切らないと、DROP で子の行が消える）。この設定は
        // トランザクションの中では変えられないので、外で切り替える。
        let rebuilds = sql.starts_with(FOREIGN_KEYS_OFF);
        if rebuilds {
            conn.pragma_update(None, "foreign_keys", false)?;
        }
        let applied = (|| {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            if rebuilds {
                // 作り直したあとに、指す先の無い行が残っていないこと。
                let broken: Option<String> =
                    tx.query_row("SELECT \"table\" FROM pragma_foreign_key_check LIMIT 1", [], |row| row.get(0)).optional()?;
                if let Some(table) = broken {
                    return Err(rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
                        Some(format!("migration {} left rows of '{table}' that point at nothing", index + 1)),
                    ));
                }
            }
            tx.pragma_update(None, "user_version", (index + 1) as i64)?;
            tx.commit()
        })();
        if rebuilds {
            conn.pragma_update(None, "foreign_keys", true)?;
        }
        applied?;
    }
    Ok(())
}

#[cfg(test)]
pub fn open_in_memory() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    migrate(&mut conn).unwrap();
    conn
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuilding_the_issues_table_keeps_what_hangs_off_it() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        migrate_to(&mut conn, 19).unwrap();
        conn.execute_batch(
            "INSERT INTO groups (id, slug, full_path, name) VALUES (1, 'acme', 'acme', 'acme');
             INSERT INTO repositories (id, group_id, slug, full_path, default_branch) VALUES (1, 1, 'cli', 'acme/cli', 'main');
             INSERT INTO issues (id, repo_id, number, title, author, branch) VALUES (7, 1, 3, 'Old', 'me', 'rel');
             INSERT INTO discussions (id, issue_id) VALUES (5, 7);
             INSERT INTO notes (discussion_id, author, body) VALUES (5, 'me', 'hello');
             INSERT INTO issue_summaries (issue_id, body, author, source) VALUES (7, 'S', 'me', 'edit');",
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
        assert_eq!(count("SELECT COUNT(*) FROM issues WHERE id = 7 AND repo_id = 1 AND number = 3 AND branch = 'rel' AND group_id IS NULL"), 1);
        assert_eq!(count("SELECT COUNT(*) FROM notes"), 1);
        // 外部キーは、元どおり効いている: issue を消すと、ぶら下がるものも消える。
        assert_eq!(count("PRAGMA foreign_keys"), 1);
        conn.execute("DELETE FROM issues WHERE id = 7", []).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM notes") + count("SELECT COUNT(*) FROM discussions"), 0);
        // グループの issue は、リポジトリを持たない。どちらも無いもの、両方あるものは作れない。
        conn.execute("INSERT INTO issues (group_id, number, title, author) VALUES (1, 1, 'G', 'me')", []).unwrap();
        assert!(conn.execute("INSERT INTO issues (number, title, author) VALUES (9, 'x', 'me')", []).is_err());
        assert!(conn.execute("INSERT INTO issues (repo_id, group_id, number, title, author) VALUES (1, 1, 9, 'x', 'me')", []).is_err());
    }

    #[test]
    fn a_command_opens_only_a_database_of_its_own_schema_version() {
        let path = std::env::temp_dir().join(format!("gitant-schema-test-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        // まだ無い DB は「古い」: サーバーが作るのを待つ。
        assert!(matches!(open_current(&path), Err(NotCurrent::Older(0))));
        {
            let mut conn = Connection::open(&path).unwrap();
            migrate_to(&mut conn, 19).unwrap();
        }
        assert!(matches!(open_current(&path), Err(NotCurrent::Older(19))));
        // サーバーが開くと、最新になる。
        drop(open(&path).unwrap());
        let conn = open_current(&path).unwrap();
        assert_eq!(schema_version(&conn).unwrap(), SCHEMA_VERSION);
        // 新しすぎる DB は、サーバーもコマンドも開かない。
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1).unwrap();
        drop(conn);
        assert!(matches!(open_current(&path), Err(NotCurrent::Newer(_))));
        assert!(open(&path).unwrap_err().to_string().contains("Update gitant"));
        for extension in ["db", "db-wal", "db-shm"] {
            let _ = std::fs::remove_file(path.with_extension(extension));
        }
    }

    #[test]
    fn migrations_apply_and_are_idempotent() {
        let mut conn = open_in_memory();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, MIGRATIONS.len() as i64);
        // 2回目は何もしない（テーブル重複エラーにならない）。
        migrate(&mut conn).unwrap();
    }

    #[test]
    fn subgroups_and_repositories_hang_off_groups() {
        let conn = open_in_memory();
        conn.execute(
            "INSERT INTO groups (slug, full_path, name) VALUES ('acme', 'acme', 'Acme')",
            [],
        )
        .unwrap();
        let parent = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO groups (parent_id, slug, full_path, name) VALUES (?1, 'tools', 'acme/tools', 'Tools')",
            [parent],
        )
        .unwrap();
        let child = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO repositories (group_id, slug, full_path) VALUES (?1, 'cli', 'acme/tools/cli')",
            [child],
        )
        .unwrap();

        // 子を持つグループは消せない。
        assert!(conn.execute("DELETE FROM groups WHERE id = ?1", [parent]).is_err());
        // 同じパスは重複できない。
        assert!(
            conn.execute(
                "INSERT INTO groups (slug, full_path, name) VALUES ('acme', 'acme', 'Dup')",
                [],
            )
            .is_err()
        );
    }
}
