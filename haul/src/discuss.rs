//! スレッド型の会話の永続化。issue と pull request の両方で同じ仕組みを使う。
//!
//! トップレベルのコメント1件がスレッド（discussion）を開始し、返信がぶら下がる。
//! PR では diff の行を指してスレッドを開始できる（`Position`）。

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::agents;
use crate::model::StoreError;

/// 会話が付く対象。値はそれぞれのテーブルの行 ID。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Subject {
    Issue(i64),
    Pull(i64),
}

impl Subject {
    /// (discussions テーブルの列名, ID)
    pub(crate) fn key(self) -> (&'static str, i64) {
        match self {
            Subject::Issue(id) => ("issue_id", id),
            Subject::Pull(id) => ("pull_id", id),
        }
    }
}

/// diff のどちら側の行番号か。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    /// 変更前（削除された行）。
    Old,
    /// 変更後（追加された行、変更のない行）。
    New,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Old => "old",
            Side::New => "new",
        }
    }

    pub fn parse(s: &str) -> Option<Side> {
        match s {
            "old" => Some(Side::Old),
            "new" => Some(Side::New),
            _ => None,
        }
    }
}

/// スレッドが指す diff 上の行。
#[derive(Debug, Clone, PartialEq)]
pub struct Position {
    pub path: String,
    pub side: Side,
    pub line: u32,
    /// コメント時点の対象行と直前数行。各行の先頭1文字は diff の記号（' ' '+' '-'）。最終行が対象行。
    /// 範囲を指すときは、選ばれた行そのもの（直前の行は含めない）。
    pub context: String,
    /// 複数行を指すときの、範囲の最初の行。`side` / `line` は範囲の最後の行になる。
    pub start: Option<(Side, u32)>,
}

/// 指している行の言い方（「line 12」「lines 12–18」「removed lines 3–5」「lines -3 to +5」）。
pub fn lines_label(side: Side, line: u32, start: Option<(Side, u32)>) -> String {
    match start {
        None if side == Side::Old => format!("removed line {line}"),
        None => format!("line {line}"),
        Some((Side::Old, first)) if side == Side::Old => format!("removed lines {first}–{line}"),
        Some((Side::New, first)) if side == Side::New => format!("lines {first}–{line}"),
        Some((from, first)) => {
            let sign = |side| if side == Side::Old { '-' } else { '+' };
            format!("lines {}{first} to {}{line}", sign(from), sign(side))
        }
    }
}

#[derive(Debug, Clone)]
pub struct Note {
    pub id: i64,
    /// 書いた人の記録上の名前。本人なら設定の `user_name`、エージェントならアカウント名。
    pub author: String,
    pub body: String,
    pub system: bool,
    pub created_at: i64,
    pub edited: bool,
}

#[derive(Debug)]
pub struct Discussion {
    pub id: i64,
    pub resolved: bool,
    /// 解決した時刻。未解決なら `None`。
    pub resolved_at: Option<i64>,
    pub position: Option<Position>,
    /// あるコミットについてのスレッドなら、そのコミットの SHA。
    pub commit_sha: Option<String>,
    /// 作成順。先頭がスレッドの起点。
    pub notes: Vec<Note>,
}

impl Discussion {
    /// 「クローズした」などの自動記録だけのスレッドか。
    pub fn is_system(&self) -> bool {
        self.notes.first().is_some_and(|note| note.system)
    }
}

/// 本文やコメントの改行を LF に揃え、前後の空白を落とす（フォームは CRLF で送ってくる）。
pub fn clean_body(body: &str) -> String {
    body.replace("\r\n", "\n").trim().to_string()
}

/// 対象が open でなければ、コメントを追加できない理由を返す。
///
/// クローズ済みの issue / pull request には、スレッドも返信も追加させない（再オープンすれば追加できる）。
/// マージ済みの pull request は再オープンできないので、以後ずっと追加できない。
pub fn ensure_open(conn: &Connection, subject: Subject) -> Result<(), StoreError> {
    let (table, what, id) = match subject {
        Subject::Issue(id) => ("issues", "issue", id),
        Subject::Pull(id) => ("pulls", "review", id),
    };
    let state: Option<String> = conn
        .query_row(&format!("SELECT state FROM {table} WHERE id = ?1"), [id], |row| row.get(0))
        .optional()?;
    match state.as_deref() {
        Some("merged") => Err(StoreError::Invalid(
            "This review has been merged, so comments can no longer be added.".into(),
        )),
        Some(state) if state != "open" => {
            Err(StoreError::Invalid(format!("This {what} is closed. Reopen it to add comments.")))
        }
        // open。見つからない場合は、このあとの保存が外部キーの制約で失敗する。
        _ => Ok(()),
    }
}

/// スレッドが、どの issue / pull request に付いたものか。
pub fn subject_of_discussion(conn: &Connection, discussion_id: i64) -> rusqlite::Result<Option<Subject>> {
    let found: Option<(Option<i64>, Option<i64>)> = conn
        .query_row("SELECT issue_id, pull_id FROM discussions WHERE id = ?1", [discussion_id], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    Ok(found.and_then(|ids| match ids {
        (Some(issue), _) => Some(Subject::Issue(issue)),
        (None, Some(pull)) => Some(Subject::Pull(pull)),
        (None, None) => None,
    }))
}

fn clean_comment(body: &str) -> Result<String, StoreError> {
    let body = clean_body(body);
    if body.is_empty() {
        return Err(StoreError::Invalid("Comment must not be empty.".into()));
    }
    Ok(body)
}

fn position_from_row(row: &Row, first: usize) -> rusqlite::Result<Option<Position>> {
    let path: Option<String> = row.get(first)?;
    let side: Option<String> = row.get(first + 1)?;
    let line: Option<u32> = row.get(first + 2)?;
    let context: Option<String> = row.get(first + 3)?;
    let start_side: Option<String> = row.get("start_side")?;
    let start_line: Option<u32> = row.get("start_line")?;
    Ok(match (path, side.as_deref().and_then(Side::parse), line) {
        (Some(path), Some(side), Some(line)) => Some(Position {
            path,
            side,
            line,
            context: context.unwrap_or_default(),
            start: start_side.as_deref().and_then(Side::parse).zip(start_line),
        }),
        _ => None,
    })
}

/// 対象に付いた会話全体。スレッドは開始順、スレッド内は投稿順。
pub fn discussions(conn: &Connection, subject: Subject) -> rusqlite::Result<Vec<Discussion>> {
    let (column, id) = subject.key();
    let mut stmt = conn.prepare(&format!(
        "SELECT d.id, d.resolved_at, n.id, n.author, n.body, n.system, n.created_at, \
                n.edited_at IS NOT NULL, d.path, d.side, d.line, d.context, d.start_side, d.start_line, d.commit_sha \
           FROM discussions d JOIN notes n ON n.discussion_id = d.id \
          WHERE d.{column} = ?1 ORDER BY d.id, n.id"
    ))?;
    let mut rows = stmt.query([id])?;
    let mut out: Vec<Discussion> = Vec::new();
    while let Some(row) = rows.next()? {
        let discussion_id: i64 = row.get(0)?;
        if out.last().is_none_or(|last| last.id != discussion_id) {
            let resolved_at: Option<i64> = row.get(1)?;
            out.push(Discussion {
                id: discussion_id,
                resolved: resolved_at.is_some(),
                resolved_at,
                position: position_from_row(row, 8)?,
                commit_sha: row.get(14)?,
                notes: Vec::new(),
            });
        }
        let note = Note {
            id: row.get(2)?,
            author: row.get(3)?,
            body: row.get(4)?,
            system: row.get(5)?,
            created_at: row.get(6)?,
            edited: row.get(7)?,
        };
        out.last_mut().expect("just pushed").notes.push(note);
    }
    Ok(out)
}

/// スレッドとその起点のコメント（とエージェントへの依頼）を、まとめて保存する。
fn insert_discussion(
    conn: &Connection,
    subject: Subject,
    position: Option<&Position>,
    author: &str,
    body: &str,
    system: bool,
) -> Result<i64, StoreError> {
    insert_discussion_with(conn, subject, position, author, body, system, !system)
}

/// `mentions` が偽なら、本文のメンションからジョブを積まない。
fn insert_discussion_with(
    conn: &Connection,
    subject: Subject,
    position: Option<&Position>,
    author: &str,
    body: &str,
    system: bool,
    mentions: bool,
) -> Result<i64, StoreError> {
    let (column, id) = subject.key();
    in_savepoint(conn, || {
        conn.execute(
            &format!("INSERT INTO discussions ({column}, path, side, line, context, start_side, start_line) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"),
            params![
                id,
                position.map(|p| p.path.as_str()),
                position.map(|p| p.side.as_str()),
                position.map(|p| p.line),
                position.map(|p| p.context.as_str()),
                position.and_then(|p| p.start).map(|(side, _)| side.as_str()),
                position.and_then(|p| p.start).map(|(_, line)| line),
            ],
        )?;
        conn.execute(
            "INSERT INTO notes (discussion_id, author, body, system) VALUES (?1, ?2, ?3, ?4)",
            params![conn.last_insert_rowid(), author, body, system],
        )?;
        let note_id = conn.last_insert_rowid();
        // 本人のコメントでエージェントが呼ばれていれば、同じトランザクションの中でジョブを積む。
        // 積めない依頼（issue での `fix`）なら、コメントごと保存を取りやめる。
        if mentions {
            agents::enqueue_mentions(conn, note_id, body)?;
        }
        Ok(note_id)
    })
}

/// いくつかの書き込みを、全部できるか全部できないかのどちらかにする。
/// 呼び出し側が既にトランザクション中でも使えるよう、SAVEPOINT で囲む。
fn in_savepoint<T, E: From<rusqlite::Error>>(conn: &Connection, work: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    conn.execute_batch("SAVEPOINT discuss_write")?;
    match work() {
        Ok(value) => {
            conn.execute_batch("RELEASE discuss_write")?;
            Ok(value)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO discuss_write; RELEASE discuss_write");
            Err(e)
        }
    }
}

/// 新しいスレッドを開始し、起点となるコメントの ID を返す。
pub fn start_discussion(conn: &Connection, subject: Subject, author: &str, body: &str) -> Result<i64, StoreError> {
    ensure_open(conn, subject)?;
    let body = clean_comment(body)?;
    insert_discussion(conn, subject, None, author, &body, false)
}

/// diff の行を指すスレッドを開始する。
pub fn start_line_discussion(
    conn: &Connection,
    subject: Subject,
    author: &str,
    body: &str,
    position: &Position,
) -> Result<i64, StoreError> {
    ensure_open(conn, subject)?;
    let body = clean_comment(body)?;
    insert_discussion(conn, subject, Some(position), author, &body, false)
}

/// あるコミットについてのスレッドを開始する。コミット 1 つにつき 1 つまで。review でだけ使う。
/// そのコミットの画面と、Conversation の両方に出る。
pub fn start_commit_thread(conn: &Connection, subject: Subject, author: &str, body: &str, sha: &str) -> Result<i64, StoreError> {
    ensure_open(conn, subject)?;
    let body = clean_comment(body)?;
    let Subject::Pull(pull_id) = subject else {
        return Err(StoreError::Invalid("Only a review has commits to start a thread on.".into()));
    };
    let sha = sha.trim();
    if sha.is_empty() || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(StoreError::Invalid("That is not a commit.".into()));
    }
    let exists: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM discussions WHERE pull_id = ?1 AND commit_sha = ?2)",
        params![pull_id, sha],
        |row| row.get(0),
    )?;
    if exists {
        return Err(StoreError::Invalid("This commit already has a thread. Reply there.".into()));
    }
    in_savepoint(conn, || {
        let note_id = insert_discussion_with(conn, subject, None, author, &body, false, true)?;
        conn.execute(
            "UPDATE discussions SET commit_sha = ?2 WHERE id = (SELECT discussion_id FROM notes WHERE id = ?1)",
            params![note_id, sha],
        )?;
        Ok(note_id)
    })
}

/// 「クローズした」などの出来事を、会話の流れに自動記録として残す。
pub fn add_event(conn: &Connection, subject: Subject, author: &str, text: &str) -> rusqlite::Result<()> {
    match insert_discussion(conn, subject, None, author, text, true) {
        Ok(_) => Ok(()),
        Err(StoreError::Db(e)) => Err(e),
        // 自動記録ではメンションを調べないので、入力の問題として断られることは無い。
        Err(StoreError::Invalid(message)) => Err(rusqlite::Error::InvalidParameterName(message)),
    }
}

/// その対象に属し、返信・解決の対象になる（自動記録ではない）スレッドか。
fn is_user_discussion(conn: &Connection, subject: Subject, discussion_id: i64) -> rusqlite::Result<bool> {
    let (column, id) = subject.key();
    conn.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM discussions d WHERE d.id = ?2 AND d.{column} = ?1 \
                AND NOT EXISTS (SELECT 1 FROM notes n WHERE n.discussion_id = d.id AND n.system = 1))"
        ),
        [id, discussion_id],
        |row| row.get(0),
    )
}

/// リポジトリ内のスレッドが、どの issue / pull request に付いたものか。そのリポジトリに無ければ `None`。
pub fn subject_of(conn: &Connection, repo_id: i64, discussion_id: i64) -> rusqlite::Result<Option<Subject>> {
    let found: Option<(Option<i64>, Option<i64>)> = conn
        .query_row(
            "SELECT d.issue_id, d.pull_id FROM discussions d \
               LEFT JOIN issues i ON i.id = d.issue_id \
               LEFT JOIN pulls p ON p.id = d.pull_id \
              WHERE d.id = ?2 AND COALESCE(i.repo_id, p.repo_id) = ?1",
            [repo_id, discussion_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(found.and_then(|ids| match ids {
        (Some(issue), _) => Some(Subject::Issue(issue)),
        (None, Some(pull)) => Some(Subject::Pull(pull)),
        (None, None) => None,
    }))
}

/// スレッドに返信する。対象のスレッドがそこに無ければ `Ok(None)`。
pub fn reply(
    conn: &Connection,
    subject: Subject,
    discussion_id: i64,
    author: &str,
    body: &str,
) -> Result<Option<i64>, StoreError> {
    if !is_user_discussion(conn, subject, discussion_id)? {
        return Ok(None);
    }
    ensure_open(conn, subject)?;
    let body = clean_comment(body)?;
    let note_id = in_savepoint(conn, || -> Result<i64, StoreError> {
        conn.execute(
            "INSERT INTO notes (discussion_id, author, body) VALUES (?1, ?2, ?3)",
            params![discussion_id, author, body],
        )?;
        let note_id = conn.last_insert_rowid();
        agents::enqueue_mentions(conn, note_id, &body)?;
        Ok(note_id)
    })?;
    Ok(Some(note_id))
}

/// エージェントの返信をスレッドに付ける。本人の返信（[`reply`]）と違い、本文の中の
/// メンションでは誰も呼ばない（エージェント同士が呼び合って止まらなくなるのを防ぐ）。
pub fn reply_as_agent(conn: &Connection, discussion_id: i64, agent: &str, body: &str) -> Result<i64, StoreError> {
    // 処理している間にクローズされていたら、エージェントの返信も追加しない。
    if let Some(subject) = subject_of_discussion(conn, discussion_id)? {
        ensure_open(conn, subject)?;
    }
    let body = clean_comment(body)?;
    conn.execute(
        "INSERT INTO notes (discussion_id, author, body) VALUES (?1, ?2, ?3)",
        params![discussion_id, agent, body],
    )?;
    Ok(conn.last_insert_rowid())
}

/// スレッドを解決済み／未解決にする。対象が無ければ `false`。
pub fn set_resolved(conn: &Connection, subject: Subject, discussion_id: i64, resolved: bool) -> rusqlite::Result<bool> {
    if !is_user_discussion(conn, subject, discussion_id)? {
        return Ok(false);
    }
    conn.execute(
        "UPDATE discussions SET resolved_at = CASE WHEN ?2 THEN unixepoch() END WHERE id = ?1",
        params![discussion_id, resolved],
    )?;
    Ok(true)
}

/// 編集対象のコメント。その対象に属さないものや自動記録は `None`。
pub fn note(conn: &Connection, subject: Subject, note_id: i64) -> rusqlite::Result<Option<Note>> {
    let (column, id) = subject.key();
    conn.query_row(
        &format!(
            "SELECT n.id, n.author, n.body, n.system, n.created_at, n.edited_at IS NOT NULL \
               FROM notes n JOIN discussions d ON d.id = n.discussion_id \
              WHERE d.{column} = ?1 AND n.id = ?2 AND n.system = 0"
        ),
        [id, note_id],
        |row| {
            Ok(Note {
                id: row.get(0)?,
                author: row.get(1)?,
                body: row.get(2)?,
                system: row.get(3)?,
                created_at: row.get(4)?,
                edited: row.get(5)?,
            })
        },
    )
    .optional()
}

/// コメントが属するスレッド。無ければ `None`。
pub fn discussion_of_note(conn: &Connection, note_id: i64) -> rusqlite::Result<Option<i64>> {
    conn.query_row("SELECT discussion_id FROM notes WHERE id = ?1 AND system = 0", [note_id], |row| row.get(0))
        .optional()
}

/// コメントを消したときに、何が消えたか。
#[derive(Debug, PartialEq)]
pub enum Deleted {
    /// そのコメントだけ。
    Note,
    /// スレッドごと（最初のコメントを消すと、返信も一緒に消える）。
    Thread,
}

/// あるコメントが属するスレッドと、そのスレッドの最初のコメントかどうか、返信の数。
/// 対象（issue / review）に無いコメントや、自動記録は `None`。
pub fn note_place(conn: &Connection, subject: Subject, note_id: i64) -> rusqlite::Result<Option<(i64, bool, i64)>> {
    let (column, id) = subject.key();
    conn.query_row(
        &format!(
            "SELECT n.discussion_id, \
                    n.id = (SELECT MIN(id) FROM notes WHERE discussion_id = n.discussion_id), \
                    (SELECT COUNT(*) FROM notes WHERE discussion_id = n.discussion_id) - 1 \
               FROM notes n JOIN discussions d ON d.id = n.discussion_id \
              WHERE d.{column} = ?1 AND n.id = ?2 AND n.system = 0"
        ),
        [id, note_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
}

/// コメントを消す。取り消せない。スレッドの最初のコメントを消すと、返信ごとスレッドが消える。
/// 対象に無いコメントなら `None`。
///
/// そこから頼んだエージェントのジョブも一緒に消えるので、動いている最中のものや、承認待ちの提案が
/// あるうちは消させない。
pub fn delete_note(conn: &Connection, subject: Subject, note_id: i64) -> Result<Option<Deleted>, StoreError> {
    let Some((discussion_id, opener, _)) = note_place(conn, subject, note_id)? else {
        return Ok(None);
    };
    let doomed: Vec<i64> = if opener {
        conn.prepare("SELECT id FROM notes WHERE discussion_id = ?1")?
            .query_map([discussion_id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    } else {
        vec![note_id]
    };
    if let Some(reason) = agents::blocks_deletion(conn, &doomed)? {
        return Err(StoreError::Invalid(reason.to_string()));
    }
    if opener {
        conn.execute("DELETE FROM discussions WHERE id = ?1", [discussion_id])?;
        Ok(Some(Deleted::Thread))
    } else {
        conn.execute("DELETE FROM notes WHERE id = ?1", [note_id])?;
        Ok(Some(Deleted::Note))
    }
}

pub fn update_note(conn: &Connection, note_id: i64, body: &str) -> Result<(), StoreError> {
    let body = clean_comment(body)?;
    conn.execute(
        "UPDATE notes SET body = ?2, edited_at = unixepoch() WHERE id = ?1 AND body <> ?2",
        params![note_id, body],
    )?;
    Ok(())
}
