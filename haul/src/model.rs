//! グループとリポジトリの永続化。ここは DB だけを扱い、ディスク上の bare リポジトリは `git` モジュールが扱う。

use rusqlite::{Connection, OptionalExtension, Row, params};

#[derive(Debug, Clone)]
pub struct Group {
    pub id: i64,
    pub full_path: String,
    pub name: String,
    pub description: String,
    /// 直下のサブグループとリポジトリの数。一覧に出すので、行と一緒に読む。
    pub subgroup_count: i64,
    pub repo_count: i64,
    /// このグループに立てた、開いている issue の数。
    pub open_issues: i64,
}

#[derive(Debug, Clone)]
pub struct Repo {
    pub id: i64,
    pub slug: String,
    pub full_path: String,
    pub description: String,
    pub default_branch: String,
    /// 取り込み元（GitHub など）の URL。無ければ空。
    pub upstream_url: String,
    /// open の issue と pull request の数。どの画面でもメニューに出すので、行と一緒に読む。
    pub open_issues: i64,
    pub open_pulls: i64,
}

/// アバターの色の種類（CSS の `.hue0`〜）。
const HUES: u32 = 8;

/// パスから決まる色番号。同じグループやリポジトリはいつも同じ色になる。
pub fn hue_of(path: &str) -> u32 {
    path.bytes().fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u32)) % HUES
}

pub fn initial_of(label: &str) -> String {
    label.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".to_string())
}

impl Group {
    pub fn hue(&self) -> u32 {
        hue_of(&self.full_path)
    }

    /// アバターに出す1文字。
    pub fn initial(&self) -> String {
        initial_of(&self.name)
    }
}

impl Repo {
    pub fn hue(&self) -> u32 {
        hue_of(&self.full_path)
    }

    pub fn initial(&self) -> String {
        initial_of(&self.slug)
    }
}

#[derive(Debug)]
pub enum StoreError {
    /// 入力の問題。メッセージはそのままフォームに表示する。
    Invalid(String),
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Db(e)
    }
}

const GROUP_COLUMNS: &str = "id, full_path, name, description, \
    (SELECT COUNT(*) FROM groups c WHERE c.parent_id = groups.id), \
    (SELECT COUNT(*) FROM repositories r WHERE r.group_id = groups.id), \
    (SELECT COUNT(*) FROM issues WHERE group_id = groups.id AND state = 'open')";
const REPO_COLUMNS: &str = "id, slug, full_path, description, default_branch, \
    (SELECT COUNT(*) FROM issues WHERE repo_id = repositories.id AND state = 'open') \
      + (SELECT COUNT(*) FROM issue_targets t JOIN issues i ON i.id = t.issue_id \
          WHERE t.repo_id = repositories.id AND i.state = 'open'), \
    (SELECT COUNT(*) FROM pulls WHERE repo_id = repositories.id AND state = 'open'), \
    upstream_url";

fn group_from_row(row: &Row) -> rusqlite::Result<Group> {
    Ok(Group {
        id: row.get(0)?,
        full_path: row.get(1)?,
        name: row.get(2)?,
        description: row.get(3)?,
        subgroup_count: row.get(4)?,
        repo_count: row.get(5)?,
        open_issues: row.get(6)?,
    })
}

fn repo_from_row(row: &Row) -> rusqlite::Result<Repo> {
    Ok(Repo {
        id: row.get(0)?,
        slug: row.get(1)?,
        full_path: row.get(2)?,
        description: row.get(3)?,
        default_branch: row.get(4)?,
        open_issues: row.get(5)?,
        open_pulls: row.get(6)?,
        upstream_url: row.get(7)?,
    })
}

/// URL とディレクトリ名の1セグメントとして安全な名前か。
///
/// 小文字に限定するのは、macOS の大文字小文字を区別しないファイルシステムで
/// `Acme` と `acme` が同じディレクトリに衝突するのを防ぐため。
pub fn validate_slug(slug: &str) -> Result<(), String> {
    if slug.is_empty() || slug.len() > 64 {
        return Err("Path must be 1–64 characters.".into());
    }
    let first = slug.as_bytes()[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err("Path must start with a lowercase letter or digit.".into());
    }
    let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.');
    if !slug.bytes().all(allowed) {
        return Err("Path may only contain lowercase letters, digits, '_', '-' and '.'.".into());
    }
    // `/favicon.ico` はサーバー自身が使う。
    if slug == "favicon.ico" {
        return Err("'favicon.ico' is reserved.".into());
    }
    if slug.ends_with(".git") || slug.ends_with('.') || slug.contains("..") {
        return Err("Path must not end with '.git' or '.', or contain '..'.".into());
    }
    Ok(())
}

/// `a/b/c` 形式で、全セグメントが有効な slug か。
pub fn is_valid_path(path: &str) -> bool {
    !path.is_empty() && path.split('/').all(|segment| validate_slug(segment).is_ok())
}

pub fn group_by_path(conn: &Connection, path: &str) -> rusqlite::Result<Option<Group>> {
    conn.query_row(
        &format!("SELECT {GROUP_COLUMNS} FROM groups WHERE full_path = ?1"),
        [path],
        group_from_row,
    )
    .optional()
}

pub fn repo_by_path(conn: &Connection, path: &str) -> rusqlite::Result<Option<Repo>> {
    conn.query_row(
        &format!("SELECT {REPO_COLUMNS} FROM repositories WHERE full_path = ?1"),
        [path],
        repo_from_row,
    )
    .optional()
}

pub fn repo_by_id(conn: &Connection, id: i64) -> rusqlite::Result<Option<Repo>> {
    conn.query_row(
        &format!("SELECT {REPO_COLUMNS} FROM repositories WHERE id = ?1"),
        [id],
        repo_from_row,
    )
    .optional()
}

/// すべてのリポジトリ。パス順。
pub fn all_repos(conn: &Connection) -> rusqlite::Result<Vec<Repo>> {
    conn.prepare(&format!("SELECT {REPO_COLUMNS} FROM repositories ORDER BY full_path"))?
        .query_map([], repo_from_row)?
        .collect()
}

pub fn top_groups(conn: &Connection) -> rusqlite::Result<Vec<Group>> {
    conn.prepare(&format!(
        "SELECT {GROUP_COLUMNS} FROM groups WHERE parent_id IS NULL ORDER BY full_path"
    ))?
    .query_map([], group_from_row)?
    .collect()
}

pub fn subgroups(conn: &Connection, group_id: i64) -> rusqlite::Result<Vec<Group>> {
    conn.prepare(&format!(
        "SELECT {GROUP_COLUMNS} FROM groups WHERE parent_id = ?1 ORDER BY full_path"
    ))?
    .query_map([group_id], group_from_row)?
    .collect()
}

/// グループの配下にあるリポジトリを、サブグループの中のものも含めて全部。パスの順。
pub fn repos_under(conn: &Connection, group_path: &str) -> rusqlite::Result<Vec<Repo>> {
    // LIKE は `_` を任意の1文字と読むので、前方一致は substr で比べる。
    conn.prepare(&format!(
        "SELECT {REPO_COLUMNS} FROM repositories \
          WHERE substr(full_path, 1, length(?1) + 1) = ?1 || '/' ORDER BY full_path"
    ))?
    .query_map([group_path], repo_from_row)?
    .collect()
}

pub fn repos_in(conn: &Connection, group_id: i64) -> rusqlite::Result<Vec<Repo>> {
    conn.prepare(&format!(
        "SELECT {REPO_COLUMNS} FROM repositories WHERE group_id = ?1 ORDER BY full_path"
    ))?
    .query_map([group_id], repo_from_row)?
    .collect()
}

/// グループとリポジトリは同じパス空間を共有するので、両方を調べる。
fn path_taken(conn: &Connection, path: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM groups WHERE full_path = ?1) \
             OR EXISTS (SELECT 1 FROM repositories WHERE full_path = ?1)",
        [path],
        |row| row.get(0),
    )
}

fn claim_path(conn: &Connection, parent: Option<&str>, slug: &str) -> Result<String, StoreError> {
    validate_slug(slug).map_err(StoreError::Invalid)?;
    let full_path = match parent {
        Some(parent) => format!("{parent}/{slug}"),
        None => slug.to_string(),
    };
    if path_taken(conn, &full_path)? {
        return Err(StoreError::Invalid(format!("'{full_path}' is already taken.")));
    }
    Ok(full_path)
}

/// グループを作り、その full_path を返す。`parent` が `None` ならトップレベル。
pub fn create_group(
    conn: &Connection,
    parent: Option<&Group>,
    slug: &str,
    name: &str,
    description: &str,
) -> Result<String, StoreError> {
    let full_path = claim_path(conn, parent.map(|g| g.full_path.as_str()), slug)?;
    let name = if name.trim().is_empty() { slug } else { name.trim() };
    conn.execute(
        "INSERT INTO groups (parent_id, slug, full_path, name, description) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![parent.map(|g| g.id), slug, full_path, name, description.trim()],
    )?;
    Ok(full_path)
}

/// リポジトリの行を作り、その full_path を返す。bare リポジトリの作成は呼び出し側が行う。
pub fn create_repo(
    conn: &Connection,
    group: &Group,
    slug: &str,
    description: &str,
    default_branch: &str,
) -> Result<String, StoreError> {
    let full_path = claim_path(conn, Some(&group.full_path), slug)?;
    conn.execute(
        "INSERT INTO repositories (group_id, slug, full_path, description, default_branch) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![group.id, slug, full_path, description.trim(), default_branch],
    )?;
    Ok(full_path)
}

pub fn update_group(conn: &Connection, id: i64, name: &str, description: &str) -> Result<(), StoreError> {
    if name.trim().is_empty() {
        return Err(StoreError::Invalid("Name must not be empty.".into()));
    }
    conn.execute(
        "UPDATE groups SET name = ?2, description = ?3 WHERE id = ?1",
        params![id, name.trim(), description.trim()],
    )?;
    Ok(())
}

pub fn update_repo(conn: &Connection, id: i64, description: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE repositories SET description = ?2 WHERE id = ?1",
        params![id, description.trim()],
    )?;
    Ok(())
}

pub fn set_default_branch(conn: &Connection, id: i64, branch: &str) -> rusqlite::Result<()> {
    conn.execute("UPDATE repositories SET default_branch = ?2 WHERE id = ?1", params![id, branch])?;
    Ok(())
}

/// 取り込み元の URL を決める。空にすると、取り込み元が無い状態に戻る。
pub fn set_upstream(conn: &Connection, id: i64, url: &str) -> rusqlite::Result<()> {
    conn.execute("UPDATE repositories SET upstream_url = ?2 WHERE id = ?1", params![id, url.trim()])?;
    Ok(())
}

/// 空のグループだけ削除できる。
pub fn delete_group(conn: &Connection, id: i64) -> Result<(), StoreError> {
    let has_children: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM groups WHERE parent_id = ?1) \
             OR EXISTS (SELECT 1 FROM repositories WHERE group_id = ?1)",
        [id],
        |row| row.get(0),
    )?;
    if has_children {
        return Err(StoreError::Invalid(
            "This group still contains subgroups or repositories. Delete them first.".into(),
        ));
    }
    conn.execute("DELETE FROM groups WHERE id = ?1", [id])?;
    Ok(())
}

pub fn delete_repo(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM repositories WHERE id = ?1", [id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;

    fn invalid<T: std::fmt::Debug>(result: Result<T, StoreError>) -> String {
        match result {
            Err(StoreError::Invalid(message)) => message,
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn slug_rules() {
        for ok in ["a", "acme", "my-repo", "v1.2", "a_b", "0day"] {
            assert!(validate_slug(ok).is_ok(), "{ok}");
        }
        for bad in [
            "", "-", "-x", ".hidden", "Acme", "a b", "a/b", "repo.git", "x.", "a..b", "日本語", "%2e", "favicon.ico",
        ] {
            assert!(validate_slug(bad).is_err(), "{bad}");
        }
        assert!(validate_slug(&"a".repeat(64)).is_ok());
        assert!(validate_slug(&"a".repeat(65)).is_err());
    }

    #[test]
    fn path_rules() {
        assert!(is_valid_path("acme/tools/cli"));
        assert!(!is_valid_path(""));
        assert!(!is_valid_path("acme//cli"));
        assert!(!is_valid_path("acme/../etc"));
        assert!(!is_valid_path("acme/-/edit"));
    }

    #[test]
    fn nested_groups_and_repos() {
        let conn = open_in_memory();
        assert_eq!(create_group(&conn, None, "acme", "", "").unwrap(), "acme");
        let acme = group_by_path(&conn, "acme").unwrap().unwrap();
        assert_eq!(acme.name, "acme", "name defaults to the slug");

        assert_eq!(create_group(&conn, Some(&acme), "tools", "Tools", "").unwrap(), "acme/tools");
        let tools = group_by_path(&conn, "acme/tools").unwrap().unwrap();
        assert_eq!(create_repo(&conn, &tools, "cli", " a cli ", "main").unwrap(), "acme/tools/cli");

        let repo = repo_by_path(&conn, "acme/tools/cli").unwrap().unwrap();
        assert_eq!(repo.description, "a cli");
        assert_eq!(top_groups(&conn).unwrap().len(), 1);
        assert_eq!(subgroups(&conn, acme.id).unwrap().len(), 1);
        assert_eq!(repos_in(&conn, tools.id).unwrap().len(), 1);
        assert!(group_by_path(&conn, "acme/tools/cli").unwrap().is_none());
    }

    #[test]
    fn groups_and_repos_share_one_path_space() {
        let conn = open_in_memory();
        create_group(&conn, None, "acme", "", "").unwrap();
        let acme = group_by_path(&conn, "acme").unwrap().unwrap();
        create_repo(&conn, &acme, "thing", "", "main").unwrap();

        assert!(invalid(create_group(&conn, None, "acme", "", "")).contains("already taken"));
        assert!(invalid(create_group(&conn, Some(&acme), "thing", "", "")).contains("already taken"));
        assert!(invalid(create_repo(&conn, &acme, "thing", "", "main")).contains("already taken"));
        assert!(invalid(create_repo(&conn, &acme, "Bad Name", "", "main")).contains("lowercase"));
    }

    #[test]
    fn only_empty_groups_can_be_deleted() {
        let conn = open_in_memory();
        create_group(&conn, None, "acme", "", "").unwrap();
        let acme = group_by_path(&conn, "acme").unwrap().unwrap();
        create_repo(&conn, &acme, "thing", "", "main").unwrap();
        let repo = repo_by_path(&conn, "acme/thing").unwrap().unwrap();

        assert!(invalid(delete_group(&conn, acme.id)).contains("still contains"));
        delete_repo(&conn, repo.id).unwrap();
        delete_group(&conn, acme.id).unwrap();
        assert!(group_by_path(&conn, "acme").unwrap().is_none());
    }

    #[test]
    fn updates() {
        let conn = open_in_memory();
        create_group(&conn, None, "acme", "", "").unwrap();
        let acme = group_by_path(&conn, "acme").unwrap().unwrap();
        assert!(invalid(update_group(&conn, acme.id, "  ", "")).contains("Name"));
        update_group(&conn, acme.id, "Acme Inc", "hello").unwrap();
        let acme = group_by_path(&conn, "acme").unwrap().unwrap();
        assert_eq!((acme.name.as_str(), acme.description.as_str()), ("Acme Inc", "hello"));
    }

    #[test]
    fn repositories_carry_their_open_counts() {
        let conn = open_in_memory();
        create_group(&conn, None, "acme", "", "").unwrap();
        let group = group_by_path(&conn, "acme").unwrap().unwrap();
        create_repo(&conn, &group, "cli", "", "main").unwrap();
        let repo = repo_by_path(&conn, "acme/cli").unwrap().unwrap();
        assert_eq!((repo.open_issues, repo.open_pulls), (0, 0));

        let first = crate::tracker::create_issue(&conn, repo.id, "One", "", "ant").unwrap();
        crate::tracker::create_issue(&conn, repo.id, "Two", "", "ant").unwrap();
        let issue = crate::tracker::issue(&conn, repo.id, first).unwrap().unwrap();
        crate::tracker::set_issue_open(&conn, &issue, false, "ant").unwrap();
        crate::pulls::create(&conn, repo.id, "Change", "", "ant", "topic", "main").unwrap();

        let repo = repo_by_path(&conn, "acme/cli").unwrap().unwrap();
        assert_eq!((repo.open_issues, repo.open_pulls), (1, 1));
        assert_eq!(repos_in(&conn, group.id).unwrap()[0].open_issues, 1);

        create_group(&conn, Some(&group), "tools", "", "").unwrap();
        let group = group_by_path(&conn, "acme").unwrap().unwrap();
        assert_eq!((group.subgroup_count, group.repo_count), (1, 1));
    }

    #[test]
    fn avatars_are_stable_and_use_the_first_letter() {
        assert_eq!(initial_of("todo-cli"), "T");
        assert_eq!(initial_of("_private"), "P");
        assert_eq!(initial_of("期限"), "期");
        assert_eq!(initial_of("--"), "?");
        assert_eq!(hue_of("acme/cli"), hue_of("acme/cli"));
        assert!(hue_of("acme/cli") < HUES);
    }
}
