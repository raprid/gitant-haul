//! Issue の永続化。会話（スレッド）は `discuss` モジュールが扱う。

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::discuss::{self, Subject, clean_body};
use crate::model::StoreError;

pub const MAX_TITLE: usize = 255;

/// issue の持ち主。番号は、持ち主ごとに振る。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    Repo(i64),
    /// グループの issue。対象のリポジトリとブランチは、[`targets`] で読む。
    Group(i64),
}

impl Owner {
    /// (持ち主を入れる列, ID)
    fn key(self) -> (&'static str, i64) {
        match self {
            Owner::Repo(id) => ("repo_id", id),
            Owner::Group(id) => ("group_id", id),
        }
    }
}

/// グループの issue が対象にするリポジトリの1つ。
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub repo_id: i64,
    pub repo_path: String,
    pub default_branch: String,
    /// そこで見るブランチ。`None` なら既定ブランチ。
    pub branch: Option<String>,
}

impl Target {
    /// 実際に見るブランチの名前。
    pub fn branch_name(&self) -> &str {
        self.branch.as_deref().unwrap_or(&self.default_branch)
    }
}

/// issue の目的。その issue で何を決めるのか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// 実装の調査: コードから、いまどうなっているか、どう変えられるかを調べる。
    Investigation,
    /// 要件の定義: 何を作るのかを決める。
    Requirements,
}

impl Purpose {
    pub const ALL: [Purpose; 2] = [Purpose::Investigation, Purpose::Requirements];

    /// DB と API での名前。
    pub fn as_str(self) -> &'static str {
        match self {
            Purpose::Investigation => "investigation",
            Purpose::Requirements => "requirements",
        }
    }

    /// 画面に出す名前。
    pub fn label(self) -> &'static str {
        match self {
            Purpose::Investigation => "Investigation",
            Purpose::Requirements => "Requirements",
        }
    }

    pub fn parse(name: &str) -> Option<Purpose> {
        Purpose::ALL.into_iter().find(|purpose| purpose.as_str() == name.trim())
    }

    /// 入力された名前を読む。空なら「決めない」。知らない名前は断る。
    pub fn checked(name: &str) -> Result<Option<Purpose>, StoreError> {
        match name.trim() {
            "" => Ok(None),
            name => Purpose::parse(name)
                .map(Some)
                .ok_or_else(|| StoreError::Invalid(format!("Unknown purpose '{name}': use investigation or requirements."))),
        }
    }

    /// エージェントへの質問文の、最初に置く一文。
    pub fn prompt_line(self) -> &'static str {
        match self {
            Purpose::Investigation => "The purpose of this issue is implementation investigation: working out from the code how things work now and how a change could be implemented.",
            Purpose::Requirements => "The purpose of this issue is requirements definition: working out what should be built and why, before deciding how to implement it.",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Issue {
    pub id: i64,
    pub owner: Owner,
    pub number: i64,
    pub title: String,
    pub body: String,
    pub open: bool,
    pub created_at: i64,
    /// 対応するブランチ。エージェントはここを調べる。`None` なら既定ブランチ。グループの issue では使わない。
    pub branch: Option<String>,
    /// 目的。決めていなければ `None`。
    pub purpose: Option<Purpose>,
}

/// 一覧用。コメント数（自動記録を除く）を添える。
#[derive(Debug)]
pub struct IssueRow {
    pub issue: Issue,
    pub comments: i64,
    /// 最後に動きのあった時刻（編集、状態の変更、コメント）。
    pub updated_at: i64,
}

const ISSUE_COLUMNS: &str = "i.id, i.number, i.title, i.body, i.author, i.state, i.created_at, i.branch, i.repo_id, i.group_id, i.purpose";
/// [`ISSUE_COLUMNS`] の列の数（続けて読む列の位置）。
const ISSUE_WIDTH: usize = 11;

fn issue_from_row(row: &Row) -> rusqlite::Result<Issue> {
    Ok(Issue {
        id: row.get(0)?,
        number: row.get(1)?,
        title: row.get(2)?,
        body: row.get(3)?,
        open: row.get::<_, String>(5)? == "open",
        created_at: row.get(6)?,
        branch: row.get(7)?,
        owner: match row.get::<_, Option<i64>>(8)? {
            Some(repo) => Owner::Repo(repo),
            None => Owner::Group(row.get(9)?),
        },
        purpose: row.get::<_, Option<String>>(10)?.as_deref().and_then(Purpose::parse),
    })
}

pub fn clean_title(title: &str) -> Result<&str, StoreError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(StoreError::Invalid("Title must not be empty.".into()));
    }
    if title.chars().count() > MAX_TITLE {
        return Err(StoreError::Invalid(format!("Title must be at most {MAX_TITLE} characters.")));
    }
    Ok(title)
}

/// Issue を作り、リポジトリ内の番号を返す。
pub fn create_issue(
    conn: &Connection,
    repo_id: i64,
    title: &str,
    body: &str,
    author: &str,
) -> Result<i64, StoreError> {
    create_for(conn, Owner::Repo(repo_id), title, body, author)
}

/// 持ち主の中で次の番号を振って issue を作り、その番号を返す。
pub fn create_for(conn: &Connection, owner: Owner, title: &str, body: &str, author: &str) -> Result<i64, StoreError> {
    let title = clean_title(title)?;
    let (column, id) = owner.key();
    // 採番と挿入を1文で行う（番号の重複は UNIQUE 制約でも防がれる）。
    conn.execute(
        &format!(
            "INSERT INTO issues ({column}, number, title, body, author) \
             SELECT ?1, COALESCE(MAX(number), 0) + 1, ?2, ?3, ?4 FROM issues WHERE {column} = ?1"
        ),
        params![id, title, clean_body(body), author],
    )?;
    Ok(conn.query_row(
        "SELECT number FROM issues WHERE id = ?1",
        [conn.last_insert_rowid()],
        |row| row.get(0),
    )?)
}

pub fn issue(conn: &Connection, repo_id: i64, number: i64) -> rusqlite::Result<Option<Issue>> {
    issue_of(conn, Owner::Repo(repo_id), number)
}

pub fn issue_of(conn: &Connection, owner: Owner, number: i64) -> rusqlite::Result<Option<Issue>> {
    let (column, id) = owner.key();
    conn.query_row(
        &format!("SELECT {ISSUE_COLUMNS} FROM issues i WHERE i.{column} = ?1 AND i.number = ?2"),
        [id, number],
        issue_from_row,
    )
    .optional()
}

/// ID から。
pub fn issue_by_id(conn: &Connection, id: i64) -> rusqlite::Result<Option<Issue>> {
    conn.query_row(&format!("SELECT {ISSUE_COLUMNS} FROM issues i WHERE i.id = ?1"), [id], issue_from_row).optional()
}

// ---- グループの issue が対象にするリポジトリ ----

/// グループの issue が対象にするリポジトリを、パスの順に。リポジトリの issue では空。
pub fn targets(conn: &Connection, issue_id: i64) -> rusqlite::Result<Vec<Target>> {
    conn.prepare(
        "SELECT r.id, r.full_path, r.default_branch, t.branch FROM issue_targets t \
           JOIN repositories r ON r.id = t.repo_id WHERE t.issue_id = ?1 ORDER BY r.full_path",
    )?
    .query_map([issue_id], |row| {
        Ok(Target { repo_id: row.get(0)?, repo_path: row.get(1)?, default_branch: row.get(2)?, branch: row.get(3)? })
    })?
    .collect()
}

/// グループの issue が対象にするリポジトリを、渡したものに置き換える。`(リポジトリの ID, ブランチ)` で、
/// ブランチが `None` か空なら、そのリポジトリの既定ブランチ。ここに無いリポジトリは、対象外になる。
///
/// グループの配下に無いリポジトリは断る。ブランチが実在するかは、ここでは見ない。
pub fn set_targets(conn: &Connection, issue: &Issue, wanted: &[(i64, Option<String>)]) -> Result<(), StoreError> {
    let Owner::Group(group_id) = issue.owner else {
        return Err(StoreError::Invalid("Only an issue of a group has repositories to choose.".to_string()));
    };
    let tx = conn.unchecked_transaction()?;
    let group_path: String = tx.query_row("SELECT full_path FROM groups WHERE id = ?1", [group_id], |row| row.get(0))?;
    let before = targets(&tx, issue.id)?;
    tx.execute("DELETE FROM issue_targets WHERE issue_id = ?1", [issue.id])?;
    for (repo_id, branch) in wanted {
        let path: Option<String> =
            tx.query_row("SELECT full_path FROM repositories WHERE id = ?1", [repo_id], |row| row.get(0)).optional()?;
        if !path.is_some_and(|path| path.strip_prefix(&group_path).is_some_and(|rest| rest.starts_with('/'))) {
            return Err(StoreError::Invalid(format!("A repository chosen for this issue is not in {group_path}.")));
        }
        let branch = branch.as_deref().map(str::trim).filter(|name| !name.is_empty());
        tx.execute(
            "INSERT OR REPLACE INTO issue_targets (issue_id, repo_id, branch) VALUES (?1, ?2, ?3)",
            params![issue.id, repo_id, branch],
        )?;
    }
    if targets(&tx, issue.id)? != before {
        tx.execute("UPDATE issues SET updated_at = unixepoch() WHERE id = ?1", [issue.id])?;
    }
    tx.commit()?;
    Ok(())
}

/// あるリポジトリを対象にしている、グループの issue。新しい順。`(issue の行, グループのパス)`。
pub fn issues_targeting(conn: &Connection, repo_id: i64, open: bool) -> rusqlite::Result<Vec<(IssueRow, String)>> {
    conn.prepare(&format!(
        "SELECT {ISSUE_COLUMNS}, {COMMENTS}, {UPDATED}, g.full_path \
           FROM issue_targets t JOIN issues i ON i.id = t.issue_id JOIN groups g ON g.id = i.group_id \
          WHERE t.repo_id = ?1 AND i.state = ?2 ORDER BY i.created_at DESC, i.id DESC"
    ))?
    .query_map(params![repo_id, if open { "open" } else { "closed" }], |row| {
        Ok((
            IssueRow { issue: issue_from_row(row)?, comments: row.get(ISSUE_WIDTH)?, updated_at: row.get(ISSUE_WIDTH + 1)? },
            row.get(ISSUE_WIDTH + 2)?,
        ))
    })?
    .collect()
}

/// あるリポジトリを対象にしている、グループの issue の数。(open, closed)
pub fn count_targeting(conn: &Connection, repo_id: i64) -> rusqlite::Result<(i64, i64)> {
    conn.query_row(
        "SELECT COUNT(*) FILTER (WHERE i.state = 'open'), COUNT(*) FILTER (WHERE i.state = 'closed') \
           FROM issue_targets t JOIN issues i ON i.id = t.issue_id WHERE t.repo_id = ?1",
        [repo_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

/// 一覧に添える、コメントの数（自動記録を除く）。
const COMMENTS: &str = "(SELECT COUNT(*) FROM notes n JOIN discussions d ON d.id = n.discussion_id \
                          WHERE d.issue_id = i.id AND n.system = 0)";
/// 一覧に添える、最後に動きのあった時刻。
const UPDATED: &str = "MAX(i.updated_at, COALESCE((SELECT MAX(n.created_at) FROM notes n \
                          JOIN discussions d ON d.id = n.discussion_id WHERE d.issue_id = i.id), 0))";

/// 新しい順。
pub fn list_issues(conn: &Connection, repo_id: i64, open: bool) -> rusqlite::Result<Vec<IssueRow>> {
    list_of(conn, Owner::Repo(repo_id), open)
}

/// 持ち主の issue を、新しい順に。
pub fn list_of(conn: &Connection, owner: Owner, open: bool) -> rusqlite::Result<Vec<IssueRow>> {
    let (column, id) = owner.key();
    conn.prepare(&format!(
        "SELECT {ISSUE_COLUMNS}, {COMMENTS}, {UPDATED} \
           FROM issues i WHERE i.{column} = ?1 AND i.state = ?2 ORDER BY i.number DESC"
    ))?
    .query_map(params![id, if open { "open" } else { "closed" }], |row| {
        Ok(IssueRow {
            issue: issue_from_row(row)?,
            comments: row.get(ISSUE_WIDTH)?,
            updated_at: row.get(ISSUE_WIDTH + 1)?,
        })
    })?
    .collect()
}

/// (open の件数, closed の件数)
pub fn count_of(conn: &Connection, owner: Owner) -> rusqlite::Result<(i64, i64)> {
    let (column, id) = owner.key();
    conn.query_row(
        &format!(
            "SELECT COUNT(*) FILTER (WHERE state = 'open'), COUNT(*) FILTER (WHERE state = 'closed') \
               FROM issues WHERE {column} = ?1"
        ),
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

pub fn update_issue(conn: &Connection, id: i64, title: &str, body: &str) -> Result<(), StoreError> {
    let title = clean_title(title)?;
    conn.execute(
        "UPDATE issues SET title = ?2, body = ?3, updated_at = unixepoch() WHERE id = ?1",
        params![id, title, clean_body(body)],
    )?;
    Ok(())
}

/// 対応するブランチを決める。`None` か空なら、既定ブランチに戻す。
///
/// ブランチが実在するかは、ここでは見ない（git を読める呼び出し側が確かめる）。
pub fn set_issue_branch(conn: &Connection, id: i64, branch: Option<&str>) -> rusqlite::Result<()> {
    let branch = branch.map(str::trim).filter(|name| !name.is_empty());
    conn.execute(
        "UPDATE issues SET branch = ?2, updated_at = unixepoch() WHERE id = ?1 AND branch IS NOT ?2",
        params![id, branch],
    )?;
    Ok(())
}

/// 目的を決める。`None` なら、決めていない状態に戻す。
pub fn set_issue_purpose(conn: &Connection, id: i64, purpose: Option<Purpose>) -> rusqlite::Result<()> {
    let purpose = purpose.map(Purpose::as_str);
    conn.execute(
        "UPDATE issues SET purpose = ?2, updated_at = unixepoch() WHERE id = ?1 AND purpose IS NOT ?2",
        params![id, purpose],
    )?;
    Ok(())
}

/// issue を消す。スレッド、コメント、エージェントへの依頼も一緒に消える（元に戻せない）。
///
/// エージェントがその issue の依頼を処理している間（処理待ちを含む）は、消さずに `Invalid` を返す。
/// 途中で消すと、エージェントは書き込む先を失い、走らせた分が無駄になる。
pub fn delete_issue(conn: &Connection, issue: &Issue) -> Result<(), StoreError> {
    let tx = conn.unchecked_transaction()?;
    let busy: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM agent_jobs j JOIN notes n ON n.id = j.note_id \
                          JOIN discussions d ON d.id = n.discussion_id \
                         WHERE d.issue_id = ?1 AND j.state IN ('queued', 'running'))",
        [issue.id],
        |row| row.get(0),
    )?;
    if busy {
        return Err(StoreError::Invalid(
            "An agent is still working on this issue. Wait until it is done, then delete the issue.".to_string(),
        ));
    }
    tx.execute("DELETE FROM issues WHERE id = ?1", [issue.id])?;
    tx.commit()?;
    Ok(())
}

/// クローズ／再オープンし、その事実を会話に自動記録として残す。状態が変わらなければ何もしない。
pub fn set_issue_open(conn: &Connection, issue: &Issue, open: bool, author: &str) -> rusqlite::Result<()> {
    if issue.open == open {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE issues SET state = ?2, updated_at = unixepoch(), \
                closed_at = CASE WHEN ?2 = 'closed' THEN unixepoch() END WHERE id = ?1",
        params![issue.id, if open { "open" } else { "closed" }],
    )?;
    let text = if open { "reopened this issue" } else { "closed this issue" };
    discuss::add_event(&tx, Subject::Issue(issue.id), author, text)?;
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discuss::{Discussion, discussions, note, reply, set_resolved, start_discussion, update_note};
    use crate::db::open_in_memory;
    use crate::model;

    /// グループ1つとリポジトリ2つを用意し、リポジトリの ID を返す。
    fn setup(conn: &Connection) -> (i64, i64) {
        model::create_group(conn, None, "acme", "", "").unwrap();
        let group = model::group_by_path(conn, "acme").unwrap().unwrap();
        model::create_repo(conn, &group, "one", "", "main").unwrap();
        model::create_repo(conn, &group, "two", "", "main").unwrap();
        let id = |path| model::repo_by_path(conn, path).unwrap().unwrap().id;
        (id("acme/one"), id("acme/two"))
    }

    #[test]
    fn an_issue_has_a_purpose_once_one_is_chosen() {
        let conn = open_in_memory();
        let (repo, _) = setup(&conn);
        let number = create_issue(&conn, repo, "Title", "", "me").unwrap();
        let read = || issue(&conn, repo, number).unwrap().unwrap();
        assert_eq!(read().purpose, None);
        set_issue_purpose(&conn, read().id, Some(Purpose::Requirements)).unwrap();
        assert_eq!(read().purpose, Some(Purpose::Requirements));
        assert_eq!(list_issues(&conn, repo, true).unwrap()[0].issue.purpose, Some(Purpose::Requirements));
        set_issue_purpose(&conn, read().id, None).unwrap();
        assert_eq!(read().purpose, None);

        assert_eq!(Purpose::checked(" investigation ").unwrap(), Some(Purpose::Investigation));
        assert_eq!(Purpose::checked("").unwrap(), None);
        assert!(invalid(Purpose::checked("bug")).contains("Unknown purpose 'bug'"));
        for purpose in Purpose::ALL {
            assert_eq!(Purpose::parse(purpose.as_str()), Some(purpose));
        }
    }

    fn invalid<T: std::fmt::Debug>(result: Result<T, StoreError>) -> String {
        match result {
            Err(StoreError::Invalid(message)) => message,
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn deleting_an_issue_takes_everything_of_it_along() {
        let conn = crate::db::open_in_memory();
        crate::model::create_group(&conn, None, "acme", "", "").unwrap();
        let group = crate::model::group_by_path(&conn, "acme").unwrap().unwrap();
        crate::model::create_repo(&conn, &group, "cli", "", "main").unwrap();
        let repo = crate::model::repo_by_path(&conn, "acme/cli").unwrap().unwrap();
        crate::users::create(&conn, "claude", "", "ai").unwrap();
        let number = create_issue(&conn, repo.id, "Gone", "", "me").unwrap();
        let kept = create_issue(&conn, repo.id, "Kept", "", "me").unwrap();
        let gone = issue(&conn, repo.id, number).unwrap().unwrap();
        let subject = crate::discuss::Subject::Issue(gone.id);
        crate::discuss::start_discussion(&conn, subject, "me", "@claude これはどう？").unwrap();

        // エージェントが処理している間は、消せない。
        assert!(matches!(delete_issue(&conn, &gone), Err(StoreError::Invalid(_))));
        let job = crate::agents::claim_next(&conn).unwrap().unwrap();
        crate::agents::complete(&conn, &job, "こうです。").unwrap();
        delete_issue(&conn, &gone).unwrap();

        assert!(issue(&conn, repo.id, number).unwrap().is_none());
        assert!(issue(&conn, repo.id, kept).unwrap().is_some());
        let left = |table: &str| -> i64 { conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0)).unwrap() };
        assert_eq!((left("discussions"), left("notes"), left("agent_jobs")), (0, 0, 0));
    }

    #[test]
    fn a_group_issue_names_repositories_under_the_group() {
        let conn = open_in_memory();
        let (one, two) = setup(&conn);
        let group = model::group_by_path(&conn, "acme").unwrap().unwrap();
        model::create_group(&conn, Some(&group), "tools", "", "").unwrap();
        let sub = model::group_by_path(&conn, "acme/tools").unwrap().unwrap();
        model::create_repo(&conn, &sub, "deep", "", "main").unwrap();
        let deep = model::repo_by_path(&conn, "acme/tools/deep").unwrap().unwrap().id;
        model::create_group(&conn, None, "other", "", "").unwrap();
        let other = model::group_by_path(&conn, "other").unwrap().unwrap();
        model::create_repo(&conn, &other, "far", "", "main").unwrap();
        let far = model::repo_by_path(&conn, "other/far").unwrap().unwrap().id;
        // サブグループの中のリポジトリも、配下に数える。
        let under: Vec<String> = model::repos_under(&conn, "acme").unwrap().into_iter().map(|repo| repo.full_path).collect();
        assert_eq!(under, ["acme/one", "acme/tools/deep", "acme/two"]);

        // 番号は、グループごと。リポジトリの issue の番号とは別。
        create_issue(&conn, one, "in a repository", "", "me").unwrap();
        let number = create_for(&conn, Owner::Group(group.id), "Across", "", "me").unwrap();
        assert_eq!(number, 1);
        let issue = issue_of(&conn, Owner::Group(group.id), number).unwrap().unwrap();
        assert!(targets(&conn, issue.id).unwrap().is_empty());
        assert_eq!(issue_by_id(&conn, issue.id).unwrap().unwrap().owner, Owner::Group(group.id));

        set_targets(&conn, &issue, &[(one, Some("rel".to_string())), (deep, None)]).unwrap();
        let chosen = targets(&conn, issue.id).unwrap();
        let shown: Vec<(&str, &str)> = chosen.iter().map(|t| (t.repo_path.as_str(), t.branch_name())).collect();
        assert_eq!(shown, [("acme/one", "rel"), ("acme/tools/deep", "main")]);
        // 置き換える（`two` を足して、`one` を外す）。
        set_targets(&conn, &issue, &[(two, None), (deep, Some(" ".to_string()))]).unwrap();
        let paths: Vec<String> = targets(&conn, issue.id).unwrap().into_iter().map(|t| t.repo_path).collect();
        assert_eq!(paths, ["acme/tools/deep", "acme/two"]);
        // グループの外のリポジトリは選べず、選んであったものもそのまま。
        assert!(invalid(set_targets(&conn, &issue, &[(far, None)])).contains("not in acme"));
        assert_eq!(targets(&conn, issue.id).unwrap().len(), 2);

        // 対象のリポジトリの側からも、見つけられる。
        let seen = issues_targeting(&conn, two, true).unwrap();
        assert_eq!((seen.len(), seen[0].0.issue.title.as_str(), seen[0].1.as_str()), (1, "Across", "acme"));
        assert!(issues_targeting(&conn, one, true).unwrap().is_empty());
        assert_eq!((count_targeting(&conn, two).unwrap(), count_of(&conn, Owner::Group(group.id)).unwrap()), ((1, 0), (1, 0)));
        assert_eq!(model::repo_by_path(&conn, "acme/two").unwrap().unwrap().open_issues, 1);
        assert_eq!(model::group_by_path(&conn, "acme").unwrap().unwrap().open_issues, 1);
        // リポジトリの issue の一覧と数には、混ざらない。
        assert_eq!((list_issues(&conn, one, true).unwrap().len(), count_of(&conn, Owner::Repo(two)).unwrap()), (1, (0, 0)));
        // issue を消すと、対象の指定も消える。
        delete_issue(&conn, &issue).unwrap();
        assert!(issues_targeting(&conn, two, true).unwrap().is_empty());
    }

    #[test]
    fn numbers_are_per_repository() {
        let conn = open_in_memory();
        let (one, two) = setup(&conn);
        assert_eq!(create_issue(&conn, one, "a", "", "me").unwrap(), 1);
        assert_eq!(create_issue(&conn, one, "b", "", "me").unwrap(), 2);
        assert_eq!(create_issue(&conn, two, "c", "", "me").unwrap(), 1);

        assert_eq!(issue(&conn, one, 2).unwrap().unwrap().title, "b");
        assert_eq!(issue(&conn, two, 1).unwrap().unwrap().title, "c");
        assert!(issue(&conn, two, 2).unwrap().is_none());
    }

    #[test]
    fn titles_and_bodies_are_cleaned() {
        let conn = open_in_memory();
        let (repo, _) = setup(&conn);
        assert!(invalid(create_issue(&conn, repo, "   ", "", "me")).contains("Title"));
        assert!(invalid(create_issue(&conn, repo, &"x".repeat(256), "", "me")).contains("255"));
        // 文字数で数える（バイト数ではない）。
        create_issue(&conn, repo, &"あ".repeat(255), "", "me").unwrap();

        let number = create_issue(&conn, repo, "  title  ", "line1\r\nline2\r\n", "me").unwrap();
        let created = issue(&conn, repo, number).unwrap().unwrap();
        assert_eq!((created.title.as_str(), created.body.as_str()), ("title", "line1\nline2"));
        assert!(created.open);
    }

    #[test]
    fn an_issue_can_name_a_branch_and_go_back_to_the_default() {
        let conn = open_in_memory();
        let (repo, _) = setup(&conn);
        create_issue(&conn, repo, "a", "", "me").unwrap();
        let get = || issue(&conn, repo, 1).unwrap().unwrap();
        assert_eq!(get().branch, None);

        set_issue_branch(&conn, get().id, Some(" feat/x ")).unwrap();
        assert_eq!(get().branch.as_deref(), Some("feat/x"));
        assert_eq!(list_issues(&conn, repo, true).unwrap()[0].issue.branch.as_deref(), Some("feat/x"));
        set_issue_branch(&conn, get().id, Some("origin/main")).unwrap();
        assert_eq!(get().branch.as_deref(), Some("origin/main"));
        set_issue_branch(&conn, get().id, Some("")).unwrap();
        assert_eq!(get().branch, None);
    }

    #[test]
    fn closing_and_reopening_leave_a_record() {
        let conn = open_in_memory();
        let (repo, _) = setup(&conn);
        create_issue(&conn, repo, "a", "", "me").unwrap();
        let get = || issue(&conn, repo, 1).unwrap().unwrap();

        set_issue_open(&conn, &get(), false, "me").unwrap();
        assert!(!get().open);
        // 同じ状態への変更は記録を増やさない。
        set_issue_open(&conn, &get(), false, "me").unwrap();
        set_issue_open(&conn, &get(), true, "me").unwrap();
        assert!(get().open);

        let threads = discussions(&conn, Subject::Issue(get().id)).unwrap();
        let bodies: Vec<_> = threads.iter().map(|t| t.notes[0].body.as_str()).collect();
        assert_eq!(bodies, ["closed this issue", "reopened this issue"]);
        assert!(threads.iter().all(Discussion::is_system));

        assert_eq!(count_of(&conn, Owner::Repo(repo)).unwrap(), (1, 0));
        assert_eq!(list_issues(&conn, repo, true).unwrap().len(), 1);
        assert_eq!(list_issues(&conn, repo, false).unwrap().len(), 0);
    }

    #[test]
    fn threads_hold_replies_in_order() {
        let conn = open_in_memory();
        let (repo, _) = setup(&conn);
        create_issue(&conn, repo, "a", "", "me").unwrap();
        let id = issue(&conn, repo, 1).unwrap().unwrap().id;

        let first = start_discussion(&conn, Subject::Issue(id), "me", "thread one").unwrap();
        start_discussion(&conn, Subject::Issue(id), "me", "thread two").unwrap();
        let threads = discussions(&conn, Subject::Issue(id)).unwrap();
        let one = threads[0].id;
        reply(&conn, Subject::Issue(id), one, "me", "reply a").unwrap().unwrap();
        reply(&conn, Subject::Issue(id), one, "me", " reply b\r\n").unwrap().unwrap();

        let threads = discussions(&conn, Subject::Issue(id)).unwrap();
        assert_eq!(threads.len(), 2);
        let bodies: Vec<_> = threads[0].notes.iter().map(|n| n.body.as_str()).collect();
        assert_eq!(bodies, ["thread one", "reply a", "reply b"]);
        assert_eq!(threads[0].notes[0].id, first);
        assert_eq!(threads[1].notes.len(), 1);
        assert!(!threads[0].is_system());

        assert!(invalid(start_discussion(&conn, Subject::Issue(id), "me", " \r\n ")).contains("Comment"));
        assert!(invalid(reply(&conn, Subject::Issue(id), one, "me", "")).contains("Comment"));
        // 一覧のコメント数は自動記録を含まない。
        set_issue_open(&conn, &issue(&conn, repo, 1).unwrap().unwrap(), false, "me").unwrap();
        assert_eq!(list_issues(&conn, repo, false).unwrap()[0].comments, 4);
    }

    #[test]
    fn threads_resolve_and_unresolve() {
        let conn = open_in_memory();
        let (repo, _) = setup(&conn);
        create_issue(&conn, repo, "a", "", "me").unwrap();
        let id = issue(&conn, repo, 1).unwrap().unwrap().id;
        start_discussion(&conn, Subject::Issue(id), "me", "x").unwrap();
        let thread = discussions(&conn, Subject::Issue(id)).unwrap()[0].id;

        assert!(set_resolved(&conn, Subject::Issue(id), thread, true).unwrap());
        assert!(discussions(&conn, Subject::Issue(id)).unwrap()[0].resolved);
        assert!(set_resolved(&conn, Subject::Issue(id), thread, false).unwrap());
        assert!(!discussions(&conn, Subject::Issue(id)).unwrap()[0].resolved);
    }

    #[test]
    fn threads_cannot_be_reached_through_another_issue() {
        let conn = open_in_memory();
        let (repo, _) = setup(&conn);
        create_issue(&conn, repo, "a", "", "me").unwrap();
        create_issue(&conn, repo, "b", "", "me").unwrap();
        let a = issue(&conn, repo, 1).unwrap().unwrap();
        let b = issue(&conn, repo, 2).unwrap().unwrap();
        let note_id = start_discussion(&conn, Subject::Issue(a.id), "me", "x").unwrap();
        let thread = discussions(&conn, Subject::Issue(a.id)).unwrap()[0].id;

        assert!(reply(&conn, Subject::Issue(b.id), thread, "me", "sneaky").unwrap().is_none());
        assert!(!set_resolved(&conn, Subject::Issue(b.id), thread, true).unwrap());
        assert!(note(&conn, Subject::Issue(b.id), note_id).unwrap().is_none());
        assert!(note(&conn, Subject::Issue(a.id), note_id).unwrap().is_some());
    }

    #[test]
    fn system_records_cannot_be_replied_to_resolved_or_edited() {
        let conn = open_in_memory();
        let (repo, _) = setup(&conn);
        create_issue(&conn, repo, "a", "", "me").unwrap();
        let a = issue(&conn, repo, 1).unwrap().unwrap();
        set_issue_open(&conn, &a, false, "me").unwrap();
        let record = &discussions(&conn, Subject::Issue(a.id)).unwrap()[0];

        assert!(reply(&conn, Subject::Issue(a.id), record.id, "me", "x").unwrap().is_none());
        assert!(!set_resolved(&conn, Subject::Issue(a.id), record.id, true).unwrap());
        assert!(note(&conn, Subject::Issue(a.id), record.notes[0].id).unwrap().is_none());
    }

    #[test]
    fn editing_marks_notes_as_edited_only_when_changed() {
        let conn = open_in_memory();
        let (repo, _) = setup(&conn);
        create_issue(&conn, repo, "a", "old body", "me").unwrap();
        let a = issue(&conn, repo, 1).unwrap().unwrap();
        let note_id = start_discussion(&conn, Subject::Issue(a.id), "me", "first").unwrap();

        update_note(&conn, note_id, "first").unwrap();
        assert!(!note(&conn, Subject::Issue(a.id), note_id).unwrap().unwrap().edited);
        update_note(&conn, note_id, "second").unwrap();
        let edited = note(&conn, Subject::Issue(a.id), note_id).unwrap().unwrap();
        assert_eq!((edited.body.as_str(), edited.edited), ("second", true));
        assert!(invalid(update_note(&conn, note_id, "  ")).contains("Comment"));

        update_issue(&conn, a.id, "new title", "new body").unwrap();
        let a = issue(&conn, repo, 1).unwrap().unwrap();
        assert_eq!((a.title.as_str(), a.body.as_str()), ("new title", "new body"));
        assert!(invalid(update_issue(&conn, a.id, "", "x")).contains("Title"));
    }

    #[test]
    fn deleting_a_repository_removes_its_issues_and_threads() {
        let conn = open_in_memory();
        let (repo, other) = setup(&conn);
        create_issue(&conn, repo, "a", "", "me").unwrap();
        create_issue(&conn, other, "keep", "", "me").unwrap();
        let a = issue(&conn, repo, 1).unwrap().unwrap();
        start_discussion(&conn, Subject::Issue(a.id), "me", "x").unwrap();

        model::delete_repo(&conn, repo).unwrap();
        let count = |table| -> i64 {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!((count("issues"), count("discussions"), count("notes")), (1, 0, 0));
    }

    #[test]
    fn threads_know_which_issue_they_belong_to() {
        let conn = open_in_memory();
        crate::model::create_group(&conn, None, "acme", "", "").unwrap();
        let group = crate::model::group_by_path(&conn, "acme").unwrap().unwrap();
        crate::model::create_repo(&conn, &group, "one", "", "main").unwrap();
        crate::model::create_repo(&conn, &group, "two", "", "main").unwrap();
        let one = crate::model::repo_by_path(&conn, "acme/one").unwrap().unwrap().id;
        let two = crate::model::repo_by_path(&conn, "acme/two").unwrap().unwrap().id;

        let number = create_issue(&conn, one, "Issue", "", "ant").unwrap();
        let issue_id = issue(&conn, one, number).unwrap().unwrap().id;
        discuss::start_discussion(&conn, Subject::Issue(issue_id), "ant", "hello").unwrap();
        let thread = discuss::discussions(&conn, Subject::Issue(issue_id)).unwrap()[0].id;

        assert_eq!(discuss::subject_of(&conn, one, thread).unwrap(), Some(Subject::Issue(issue_id)));
        // 別のリポジトリからは届かない。
        assert_eq!(discuss::subject_of(&conn, two, thread).unwrap(), None);
        assert_eq!(discuss::subject_of(&conn, one, thread + 100).unwrap(), None);
    }
}
