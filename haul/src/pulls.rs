//! Pull request の永続化。git 側の操作（差分、マージ）は呼び出し側が行い、ここは記録だけを扱う。

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::discuss::{self, Subject, clean_body};
use crate::model::StoreError;
use crate::tracker::clean_title;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PullState {
    Open,
    Merged,
    Closed,
}

impl PullState {
    pub fn as_str(self) -> &'static str {
        match self {
            PullState::Open => "open",
            PullState::Merged => "merged",
            PullState::Closed => "closed",
        }
    }

    pub fn parse(s: &str) -> Option<PullState> {
        match s {
            "open" => Some(PullState::Open),
            "merged" => Some(PullState::Merged),
            "closed" => Some(PullState::Closed),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PullState::Open => "Open",
            PullState::Merged => "Merged",
            PullState::Closed => "Closed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Pull {
    pub id: i64,
    pub number: i64,
    pub title: String,
    pub body: String,
    pub source: String,
    pub target: String,
    pub state: PullState,
    /// マージ／クローズ時点の範囲。open の間は `None`。
    pub base_sha: Option<String>,
    pub head_sha: Option<String>,
    pub merge_sha: Option<String>,
    pub created_at: i64,
}

/// 取り込み元（origin）のブランチの名前か。レビューでは `origin/<ブランチ>` と書く。
pub fn is_origin(branch: &str) -> bool {
    branch.starts_with("origin/")
}

impl Pull {
    /// レビュー専用か。origin のブランチは取り込み元の写しで、ここからは書き換えられないので、
    /// どちらかが origin のブランチなら gitant ではマージしない（マージは取り込み元でする）。
    pub fn review_only(&self) -> bool {
        is_origin(&self.source) || is_origin(&self.target)
    }
}

/// open のレビューについて、いま見えている範囲を覚えておく。
///
/// origin のブランチは取り込み元で消えることがある（マージ後の削除など）。消えたあとも何を
/// レビューしていたかを表示でき、取り込み元でマージされたことを判定できるようにする。
pub fn remember_range(conn: &Connection, id: i64, base_sha: &str, head_sha: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE pulls SET base_sha = ?2, head_sha = ?3 WHERE id = ?1 AND state = 'open'",
        params![id, base_sha, head_sha],
    )?;
    Ok(())
}

#[derive(Debug)]
pub struct PullRow {
    pub pull: Pull,
    pub comments: i64,
    /// 最後に動きのあった時刻（編集、状態の変更、コメント）。
    pub updated_at: i64,
}

#[derive(Debug, Default, PartialEq)]
pub struct PullCounts {
    pub open: i64,
    pub merged: i64,
    pub closed: i64,
}

const COLUMNS: &str = "p.id, p.number, p.title, p.body, p.author, p.source_branch, p.target_branch, \
                       p.state, p.base_sha, p.head_sha, p.merge_sha, p.created_at";

fn from_row(row: &Row) -> rusqlite::Result<Pull> {
    Ok(Pull {
        id: row.get(0)?,
        number: row.get(1)?,
        title: row.get(2)?,
        body: row.get(3)?,
        source: row.get(5)?,
        target: row.get(6)?,
        state: PullState::parse(&row.get::<_, String>(7)?).unwrap_or(PullState::Closed),
        base_sha: row.get(8)?,
        head_sha: row.get(9)?,
        merge_sha: row.get(10)?,
        created_at: row.get(11)?,
    })
}

/// 同じブランチの組み合わせで open の PR が既にあれば、その番号。
pub fn open_pull_for(conn: &Connection, repo_id: i64, source: &str, target: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT number FROM pulls WHERE repo_id = ?1 AND state = 'open' \
            AND source_branch = ?2 AND target_branch = ?3",
        params![repo_id, source, target],
        |row| row.get(0),
    )
    .optional()
}

/// PR を作り、リポジトリ内の番号を返す。ブランチの存在や差分の有無は呼び出し側が確かめること。
pub fn create(
    conn: &Connection,
    repo_id: i64,
    title: &str,
    body: &str,
    author: &str,
    source: &str,
    target: &str,
) -> Result<i64, StoreError> {
    let title = clean_title(title)?;
    if source == target {
        return Err(StoreError::Invalid("Source and target branch must be different.".into()));
    }
    if let Some(number) = open_pull_for(conn, repo_id, source, target)? {
        return Err(StoreError::Invalid(format!(
            "An open review for these branches already exists: !{number}."
        )));
    }
    conn.execute(
        "INSERT INTO pulls (repo_id, number, title, body, author, source_branch, target_branch) \
         SELECT ?1, COALESCE(MAX(number), 0) + 1, ?2, ?3, ?4, ?5, ?6 FROM pulls WHERE repo_id = ?1",
        params![repo_id, title, clean_body(body), author, source, target],
    )?;
    Ok(conn.query_row(
        "SELECT number FROM pulls WHERE id = ?1",
        [conn.last_insert_rowid()],
        |row| row.get(0),
    )?)
}

pub fn get(conn: &Connection, repo_id: i64, number: i64) -> rusqlite::Result<Option<Pull>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM pulls p WHERE p.repo_id = ?1 AND p.number = ?2"),
        [repo_id, number],
        from_row,
    )
    .optional()
}

/// 新しい順。
pub fn list(conn: &Connection, repo_id: i64, state: PullState) -> rusqlite::Result<Vec<PullRow>> {
    conn.prepare(&format!(
        "SELECT {COLUMNS}, \
                (SELECT COUNT(*) FROM notes n JOIN discussions d ON d.id = n.discussion_id \
                  WHERE d.pull_id = p.id AND n.system = 0), \
                MAX(p.updated_at, COALESCE((SELECT MAX(n.created_at) FROM notes n \
                  JOIN discussions d ON d.id = n.discussion_id WHERE d.pull_id = p.id), 0)) \
           FROM pulls p WHERE p.repo_id = ?1 AND p.state = ?2 ORDER BY p.number DESC"
    ))?
    .query_map(params![repo_id, state.as_str()], |row| {
        Ok(PullRow {
            pull: from_row(row)?,
            comments: row.get(12)?,
            updated_at: row.get(13)?,
        })
    })?
    .collect()
}

pub fn counts(conn: &Connection, repo_id: i64) -> rusqlite::Result<PullCounts> {
    conn.query_row(
        "SELECT COUNT(*) FILTER (WHERE state = 'open'), COUNT(*) FILTER (WHERE state = 'merged'), \
                COUNT(*) FILTER (WHERE state = 'closed') FROM pulls WHERE repo_id = ?1",
        [repo_id],
        |row| {
            Ok(PullCounts {
                open: row.get(0)?,
                merged: row.get(1)?,
                closed: row.get(2)?,
            })
        },
    )
}

pub fn update(conn: &Connection, id: i64, title: &str, body: &str) -> Result<(), StoreError> {
    let title = clean_title(title)?;
    conn.execute(
        "UPDATE pulls SET title = ?2, body = ?3, updated_at = unixepoch() WHERE id = ?1",
        params![id, title, clean_body(body)],
    )?;
    Ok(())
}

/// open の PR を、マージせずにクローズする。その時点の範囲（分かれば）を記録する。
pub fn close(conn: &Connection, pull: &Pull, author: &str, range: Option<(&str, &str)>) -> rusqlite::Result<()> {
    if pull.state != PullState::Open {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE pulls SET state = 'closed', base_sha = ?2, head_sha = ?3, \
                closed_at = unixepoch(), updated_at = unixepoch() WHERE id = ?1",
        params![pull.id, range.map(|r| r.0), range.map(|r| r.1)],
    )?;
    discuss::add_event(&tx, Subject::Pull(pull.id), author, "closed this review")?;
    tx.commit()
}

/// クローズした PR を open に戻す。以後の差分は再びブランチから求める。
pub fn reopen(conn: &Connection, pull: &Pull, author: &str) -> Result<(), StoreError> {
    if pull.state != PullState::Closed {
        return Ok(());
    }
    // クローズ中に同じブランチで別の PR が作られていたら、open が二重になってしまう。
    let repo_id: i64 = conn.query_row("SELECT repo_id FROM pulls WHERE id = ?1", [pull.id], |row| row.get(0))?;
    if let Some(number) = open_pull_for(conn, repo_id, &pull.source, &pull.target)? {
        return Err(StoreError::Invalid(format!(
            "Another open review for these branches exists: !{number}."
        )));
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE pulls SET state = 'open', base_sha = NULL, head_sha = NULL, \
                closed_at = NULL, updated_at = unixepoch() WHERE id = ?1",
        [pull.id],
    )?;
    discuss::add_event(&tx, Subject::Pull(pull.id), author, "reopened this review")?;
    tx.commit()?;
    Ok(())
}

/// マージ済みとして記録する。`how` は自動記録に残す文言（"merged with a merge commit" など）。
pub fn mark_merged(
    conn: &Connection,
    pull: &Pull,
    author: &str,
    how: &str,
    base_sha: &str,
    head_sha: &str,
    merge_sha: &str,
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE pulls SET state = 'merged', base_sha = ?2, head_sha = ?3, merge_sha = NULLIF(?4, ''), \
                closed_at = unixepoch(), updated_at = unixepoch() WHERE id = ?1 AND state = 'open'",
        params![pull.id, base_sha, head_sha, merge_sha],
    )?;
    discuss::add_event(&tx, Subject::Pull(pull.id), author, how)?;
    tx.commit()
}

// ---- コミットごとのレビューの進み具合 ----

/// コミットのレビューの進み具合。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Progress {
    NotReviewed,
    Reviewing,
    Reviewed,
}

impl Progress {
    /// フォームや DB で使う名前。
    pub fn as_str(self) -> &'static str {
        match self {
            Progress::NotReviewed => "none",
            Progress::Reviewing => "reviewing",
            Progress::Reviewed => "reviewed",
        }
    }

    pub fn parse(name: &str) -> Option<Progress> {
        [Progress::NotReviewed, Progress::Reviewing, Progress::Reviewed].into_iter().find(|state| state.as_str() == name)
    }

    /// 画面に出す名前。
    pub fn label(self) -> &'static str {
        match self {
            Progress::NotReviewed => "Not reviewed",
            Progress::Reviewing => "Reviewing",
            Progress::Reviewed => "Reviewed",
        }
    }
}

/// review のコミットごとの進み具合と、最後に変えた時刻。載っていないコミットは未レビュー。
pub fn commit_progress(conn: &Connection, pull_id: i64) -> rusqlite::Result<std::collections::HashMap<String, (Progress, i64)>> {
    conn.prepare("SELECT sha, state, updated_at FROM commit_reviews WHERE pull_id = ?1")?
        .query_map([pull_id], |row| {
            let state = Progress::parse(&row.get::<_, String>(1)?).unwrap_or(Progress::NotReviewed);
            Ok((row.get::<_, String>(0)?, (state, row.get::<_, i64>(2)?)))
        })?
        .collect()
}

/// コミットの進み具合を変える。未レビューに戻すときは、行を消す。
pub fn set_commit_progress(conn: &Connection, pull_id: i64, sha: &str, state: Progress) -> rusqlite::Result<()> {
    if state == Progress::NotReviewed {
        conn.execute("DELETE FROM commit_reviews WHERE pull_id = ?1 AND sha = ?2", params![pull_id, sha])?;
    } else {
        conn.execute(
            "INSERT INTO commit_reviews (pull_id, sha, state) VALUES (?1, ?2, ?3) \
             ON CONFLICT (pull_id, sha) DO UPDATE SET state = ?3, updated_at = unixepoch()",
            params![pull_id, sha, state.as_str()],
        )?;
    }
    Ok(())
}

/// review にもう無いコミット（rebase などで作り直されたもの）の進み具合を消す。`shas` は、いまの
/// review のコミットの全部。
pub fn keep_commit_progress(conn: &Connection, pull_id: i64, shas: &[&str]) -> rusqlite::Result<()> {
    let known = commit_progress(conn, pull_id)?;
    for sha in known.keys().filter(|sha| !shas.contains(&sha.as_str())) {
        conn.execute("DELETE FROM commit_reviews WHERE pull_id = ?1 AND sha = ?2", params![pull_id, sha])?;
    }
    Ok(())
}

/// レビューを終えたコミットの数。
pub fn commits_reviewed(conn: &Connection, pull_id: i64) -> rusqlite::Result<usize> {
    let count: i64 =
        conn.query_row("SELECT COUNT(*) FROM commit_reviews WHERE pull_id = ?1 AND state = 'reviewed'", [pull_id], |row| row.get(0))?;
    Ok(count.max(0) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;
    use crate::discuss::{Position, Side};
    use crate::model;

    fn setup(conn: &Connection) -> i64 {
        model::create_group(conn, None, "acme", "", "").unwrap();
        let group = model::group_by_path(conn, "acme").unwrap().unwrap();
        model::create_repo(conn, &group, "one", "", "main").unwrap();
        model::repo_by_path(conn, "acme/one").unwrap().unwrap().id
    }

    #[test]
    fn each_commit_of_a_review_has_its_own_progress() {
        let conn = open_in_memory();
        let repo = setup(&conn);
        let number = create(&conn, repo, "Change", "", "ant", "topic", "main").unwrap();
        let pull = get(&conn, repo, number).unwrap().unwrap().id;

        assert!(commit_progress(&conn, pull).unwrap().is_empty());
        set_commit_progress(&conn, pull, "aaa", Progress::Reviewing).unwrap();
        set_commit_progress(&conn, pull, "bbb", Progress::Reviewed).unwrap();
        assert_eq!(commits_reviewed(&conn, pull).unwrap(), 1);
        set_commit_progress(&conn, pull, "aaa", Progress::Reviewed).unwrap();
        let states = commit_progress(&conn, pull).unwrap();
        assert_eq!((states["aaa"].0, states["bbb"].0), (Progress::Reviewed, Progress::Reviewed));
        assert_eq!(commits_reviewed(&conn, pull).unwrap(), 2);
        // 未レビューに戻すと、行が消える。
        set_commit_progress(&conn, pull, "bbb", Progress::NotReviewed).unwrap();
        assert_eq!(commit_progress(&conn, pull).unwrap().len(), 1);
        assert_eq!(Progress::parse("reviewing"), Some(Progress::Reviewing));
        assert_eq!(Progress::parse("done"), None);

        // rebase で作り直されたコミットの進み具合は手放し、残ったコミットのものは保つ。
        set_commit_progress(&conn, pull, "ccc", Progress::Reviewing).unwrap();
        keep_commit_progress(&conn, pull, &["aaa", "ddd"]).unwrap();
        let states = commit_progress(&conn, pull).unwrap();
        assert_eq!(states.keys().collect::<Vec<_>>(), ["aaa"]);
        assert_eq!(commits_reviewed(&conn, pull).unwrap(), 1);
    }

    fn invalid<T: std::fmt::Debug>(result: Result<T, StoreError>) -> String {
        match result {
            Err(StoreError::Invalid(message)) => message,
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn creation_rules() {
        let conn = open_in_memory();
        let repo = setup(&conn);
        assert_eq!(create(&conn, repo, "a", "", "me", "feature", "main").unwrap(), 1);
        assert_eq!(create(&conn, repo, "b", "", "me", "other", "main").unwrap(), 2);

        assert!(invalid(create(&conn, repo, "c", "", "me", "feature", "main")).contains("!1"));
        assert!(invalid(create(&conn, repo, "c", "", "me", "main", "main")).contains("different"));
        assert!(invalid(create(&conn, repo, " ", "", "me", "x", "main")).contains("Title"));
        // 同じ source でも target が違えば別の PR。
        assert_eq!(create(&conn, repo, "d", "", "me", "feature", "release").unwrap(), 3);

        let pull = get(&conn, repo, 1).unwrap().unwrap();
        assert_eq!((pull.source.as_str(), pull.target.as_str(), pull.state), ("feature", "main", PullState::Open));
        assert!(get(&conn, repo, 9).unwrap().is_none());
    }

    #[test]
    fn issue_and_pull_numbers_are_independent() {
        let conn = open_in_memory();
        let repo = setup(&conn);
        assert_eq!(crate::tracker::create_issue(&conn, repo, "i", "", "me").unwrap(), 1);
        assert_eq!(create(&conn, repo, "p", "", "me", "feature", "main").unwrap(), 1);
    }

    #[test]
    fn close_reopen_and_merge() {
        let conn = open_in_memory();
        let repo = setup(&conn);
        create(&conn, repo, "a", "", "me", "feature", "main").unwrap();
        let load = || get(&conn, repo, 1).unwrap().unwrap();

        close(&conn, &load(), "me", Some(("base1", "head1"))).unwrap();
        let closed = load();
        assert_eq!(closed.state, PullState::Closed);
        assert_eq!((closed.base_sha.as_deref(), closed.head_sha.as_deref()), (Some("base1"), Some("head1")));
        assert_eq!(counts(&conn, repo).unwrap(), PullCounts { open: 0, merged: 0, closed: 1 });

        // クローズ中は同じブランチで新しい PR を作れるが、そうすると元の PR は再オープンできない。
        create(&conn, repo, "again", "", "me", "feature", "main").unwrap();
        assert!(invalid(reopen(&conn, &load(), "me")).contains("!2"));
        close(&conn, &get(&conn, repo, 2).unwrap().unwrap(), "me", None).unwrap();

        reopen(&conn, &load(), "me").unwrap();
        let reopened = load();
        assert_eq!((reopened.state, reopened.base_sha), (PullState::Open, None));

        mark_merged(&conn, &load(), "me", "merged with a merge commit", "base2", "head2", "merge2").unwrap();
        let merged = load();
        assert_eq!(merged.state, PullState::Merged);
        assert_eq!(merged.merge_sha.as_deref(), Some("merge2"));
        // マージ済みはクローズも再オープンもできない（何も起きない）。
        close(&conn, &merged, "me", None).unwrap();
        reopen(&conn, &merged, "me").unwrap();
        assert_eq!(load().state, PullState::Merged);

        let events: Vec<_> = discuss::discussions(&conn, Subject::Pull(merged.id))
            .unwrap()
            .into_iter()
            .map(|d| d.notes[0].body.clone())
            .collect();
        assert_eq!(
            events,
            ["closed this review", "reopened this review", "merged with a merge commit"]
        );
        assert_eq!(list(&conn, repo, PullState::Merged).unwrap().len(), 1);
        assert_eq!(list(&conn, repo, PullState::Open).unwrap().len(), 0);
    }

    #[test]
    fn line_threads_keep_their_position() {
        let conn = open_in_memory();
        let repo = setup(&conn);
        create(&conn, repo, "a", "", "me", "feature", "main").unwrap();
        let pull = get(&conn, repo, 1).unwrap().unwrap();
        let subject = Subject::Pull(pull.id);
        let position = Position {
            path: "src/lib.rs".into(),
            side: Side::New,
            line: 12,
            context: " fn a() {\n-    old();\n+    new();".into(),
            start: None,
        };

        discuss::start_line_discussion(&conn, subject, "me", "why?", &position).unwrap();
        discuss::start_discussion(&conn, subject, "me", "general").unwrap();
        let threads = discuss::discussions(&conn, subject).unwrap();
        assert_eq!(threads[0].position.as_ref(), Some(&position));
        // 文脈の最終行が対象行（先頭の1文字は diff の記号）。
        assert!(threads[0].position.as_ref().unwrap().context.ends_with("+    new();"));
        assert_eq!(threads[1].position, None);
        assert_eq!(list(&conn, repo, PullState::Open).unwrap()[0].comments, 2);
    }

    #[test]
    fn a_thread_on_several_lines_keeps_where_the_range_starts() {
        let conn = open_in_memory();
        let repo = setup(&conn);
        create(&conn, repo, "a", "", "me", "feature", "main").unwrap();
        let subject = Subject::Pull(get(&conn, repo, 1).unwrap().unwrap().id);
        let position = Position {
            path: "src/lib.rs".into(),
            side: Side::New,
            line: 12,
            context: "-    old();\n+    new();".into(),
            start: Some((Side::Old, 11)),
        };
        discuss::start_line_discussion(&conn, subject, "me", "why?", &position).unwrap();
        assert_eq!(discuss::discussions(&conn, subject).unwrap()[0].position.as_ref(), Some(&position));

        assert_eq!(discuss::lines_label(Side::New, 12, None), "line 12");
        assert_eq!(discuss::lines_label(Side::Old, 12, None), "removed line 12");
        assert_eq!(discuss::lines_label(Side::New, 12, Some((Side::New, 9))), "lines 9–12");
        assert_eq!(discuss::lines_label(Side::Old, 12, Some((Side::Old, 9))), "removed lines 9–12");
        assert_eq!(discuss::lines_label(Side::New, 12, Some((Side::Old, 11))), "lines -11 to +12");
    }

    #[test]
    fn issue_and_pull_threads_do_not_mix() {
        let conn = open_in_memory();
        let repo = setup(&conn);
        crate::tracker::create_issue(&conn, repo, "i", "", "me").unwrap();
        create(&conn, repo, "p", "", "me", "feature", "main").unwrap();
        // issue も PR も行 ID は 1 になるが、会話は別々。
        let issue = Subject::Issue(1);
        let pull = Subject::Pull(1);
        let note_id = discuss::start_discussion(&conn, issue, "me", "on the issue").unwrap();
        let thread = discuss::discussions(&conn, issue).unwrap()[0].id;

        assert!(discuss::discussions(&conn, pull).unwrap().is_empty());
        assert!(discuss::reply(&conn, pull, thread, "me", "x").unwrap().is_none());
        assert!(!discuss::set_resolved(&conn, pull, thread, true).unwrap());
        assert!(discuss::note(&conn, pull, note_id).unwrap().is_none());
    }

    #[test]
    fn deleting_a_repository_removes_pulls_and_their_threads() {
        let conn = open_in_memory();
        let repo = setup(&conn);
        create(&conn, repo, "p", "", "me", "feature", "main").unwrap();
        discuss::start_discussion(&conn, Subject::Pull(1), "me", "x").unwrap();
        model::delete_repo(&conn, repo).unwrap();
        let count = |table| -> i64 {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!((count("pulls"), count("discussions"), count("notes")), (0, 0, 0));
    }
}
