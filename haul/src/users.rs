//! 投稿者として使えるアカウント（AI エージェントなど、本人以外の書き手）。
//!
//! gitant を使う本人は設定ファイルで決まり、ここには入らない。認証は無い。

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::model::StoreError;

const MAX_NAME: usize = 39;
const MAX_DISPLAY_NAME: usize = 100;

#[derive(Debug, Clone, PartialEq)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub display_name: String,
    /// "ai" / "human"
    pub kind: String,
    pub created_at: i64,
}

const COLUMNS: &str = "id, name, display_name, kind, created_at";

fn from_row(row: &Row) -> rusqlite::Result<User> {
    Ok(User {
        id: row.get(0)?,
        name: row.get(1)?,
        display_name: row.get(2)?,
        kind: row.get(3)?,
        created_at: row.get(4)?,
    })
}

/// 識別子として使える名前か。小文字の英数字と `-` `_`、先頭は英数字。
fn validate_name(name: &str) -> Result<(), StoreError> {
    let invalid = |message: &str| Err(StoreError::Invalid(message.to_string()));
    if name.is_empty() || name.len() > MAX_NAME {
        return invalid("User name must be 1–39 characters.");
    }
    let first = name.as_bytes()[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return invalid("User name must start with a lowercase letter or digit.");
    }
    if !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')) {
        return invalid("User name may only contain lowercase letters, digits, '-' and '_'.");
    }
    Ok(())
}

/// アカウントを作る。表示名が空なら、名前の先頭を大文字にしたものにする（`claude` → `Claude`）。
pub fn create(conn: &Connection, name: &str, display_name: &str, kind: &str) -> Result<User, StoreError> {
    let name = name.trim();
    validate_name(name)?;
    if !matches!(kind, "ai" | "human") {
        return Err(StoreError::Invalid(format!("Unknown kind '{kind}': use ai or human.")));
    }
    let display_name = match display_name.trim() {
        "" => {
            let mut chars = name.chars();
            chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
        }
        given => given.to_string(),
    };
    if display_name.chars().count() > MAX_DISPLAY_NAME {
        return Err(StoreError::Invalid(format!("Display name must be at most {MAX_DISPLAY_NAME} characters.")));
    }
    if get(conn, name)?.is_some() {
        return Err(StoreError::Invalid(format!("The user '{name}' already exists.")));
    }
    conn.execute(
        "INSERT INTO users (name, display_name, kind) VALUES (?1, ?2, ?3)",
        params![name, display_name, kind],
    )?;
    Ok(get(conn, name)?.expect("just inserted"))
}

pub fn get(conn: &Connection, name: &str) -> rusqlite::Result<Option<User>> {
    conn.query_row(&format!("SELECT {COLUMNS} FROM users WHERE name = ?1"), [name], from_row)
        .optional()
}

/// 名前順。
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<User>> {
    conn.prepare(&format!("SELECT {COLUMNS} FROM users ORDER BY name"))?
        .query_map([], from_row)?
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;

    fn invalid(result: Result<User, StoreError>) -> String {
        match result {
            Err(StoreError::Invalid(message)) => message,
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn creates_and_lists_users() {
        let conn = open_in_memory();
        let claude = create(&conn, "claude", "", "ai").unwrap();
        assert_eq!((claude.name.as_str(), claude.display_name.as_str(), claude.kind.as_str()), ("claude", "Claude", "ai"));
        create(&conn, " codex ", "OpenAI Codex", "ai").unwrap();
        create(&conn, "alice", "", "human").unwrap();

        let names: Vec<_> = list(&conn).unwrap().into_iter().map(|u| (u.name, u.display_name, u.kind)).collect();
        assert_eq!(
            names,
            [
                ("alice".to_string(), "Alice".to_string(), "human".to_string()),
                ("claude".to_string(), "Claude".to_string(), "ai".to_string()),
                ("codex".to_string(), "OpenAI Codex".to_string(), "ai".to_string()),
            ]
        );
        assert_eq!(get(&conn, "codex").unwrap().unwrap().display_name, "OpenAI Codex");
        assert_eq!(get(&conn, "nobody").unwrap(), None);
    }

    #[test]
    fn rejects_duplicates_and_bad_input() {
        let conn = open_in_memory();
        create(&conn, "claude", "", "ai").unwrap();
        assert!(invalid(create(&conn, "claude", "Other", "ai")).contains("already exists"));
        for bad in ["", "Claude", "-claude", "cl aude", "claude!", "クロード", &"a".repeat(40)] {
            assert!(create(&conn, bad, "", "ai").is_err(), "{bad}");
        }
        assert!(invalid(create(&conn, "robot", "", "bot")).contains("Unknown kind"));
        assert!(create(&conn, "long", &"x".repeat(101), "ai").is_err());
    }
}
