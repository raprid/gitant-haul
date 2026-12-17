//! エージェント（AI のアカウント）への依頼。
//!
//! コメントの中の `@claude` のようなメンションを見つけて、ジョブとしてキューに積む。
//! 積まれたジョブはワーカーが1件ずつ取り出して処理し、結果をここに記録する。
//!
//! ジョブの状態は `queued` → `running` → `done` または `error` と進む。`error` のときは原因を記録する。
//!
//! エージェントにできるのは、質問に答えることだけ。コードを読んで答え、ファイルは変えない。選ぶのは、
//! 誰に聞くか（`@claude` か `@codex` か）だけで、メンションのあとに書いた文は全部が質問になる。

use std::collections::HashMap;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use rusqlite::{Connection, OptionalExtension, params};

use crate::discuss::{self, Subject};
use crate::model::StoreError;

/// あるコメントから積まれたジョブの、表示に要る部分。
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: i64,
    /// 呼ばれたアカウントの名前と表示名。
    pub agent: String,
    pub display_name: String,
    /// issue のほかのスレッドも全部渡す依頼か。
    pub all_threads: bool,
    /// issue のブランチのほかのブランチも読ませる依頼か。
    pub all_branches: bool,
    /// "queued" / "running" / "done" / "error"
    pub state: String,
    pub created_at: i64,
    /// `state` が "error" のときの原因。
    pub error: Option<String>,
}

/// 名前に使える文字（`users::validate_name` と同じ範囲）。
fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
}

/// 地の文1つから `@名前` を拾う。同じ名前は 1 度だけ。
fn scan(text: &str, found: &mut Vec<String>) {
    let mut previous: Option<char> = None;
    let mut chars = text.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        // `me@example.com` のような、英数字に続く `@` はメンションではない。
        // 日本語は語の間に空白を入れないので、「これ@claude」は拾う。
        let starts_here =
            c == '@' && !previous.is_some_and(|p| p.is_ascii_alphanumeric() || matches!(p, '_' | '.' | '-' | '+' | '@'));
        previous = Some(c);
        if !starts_here {
            continue;
        }
        let rest = &text[index + 1..];
        let length = rest.find(|c: char| !is_name_char(c)).unwrap_or(rest.len());
        if length == 0 {
            continue;
        }
        let name = rest[..length].to_ascii_lowercase();
        if !found.contains(&name) {
            found.push(name);
        }
        // 名前の分だけ読み飛ばす。
        while chars.peek().is_some_and(|(next, _)| *next <= index + length) {
            previous = chars.next().map(|(_, c)| c);
        }
    }
}

/// 本文（Markdown）の中のメンションを、出てきた順に重複なく返す。名前は小文字に揃える。
///
/// コードブロック、インラインコード、引用の中は対象にしない（コードの一部や、
/// 他人の発言を引いているだけのことがあるため）。該当するアカウントがあるかどうかは見ない。
pub fn mentions(body: &str) -> Vec<String> {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut found = Vec::new();
    // 地の文は強調記号などの位置で細切れのイベントになるので、つなげてから調べる。
    let mut text = String::new();
    let (mut in_code, mut quote_depth) = (false, 0usize);
    for event in Parser::new_ext(body, options) {
        match event {
            Event::Text(part) if !in_code && quote_depth == 0 => text.push_str(&part),
            Event::Text(_) => {}
            other => {
                scan(&text, &mut found);
                text.clear();
                match other {
                    Event::Start(Tag::CodeBlock(_)) => in_code = true,
                    Event::End(TagEnd::CodeBlock) => in_code = false,
                    Event::Start(Tag::BlockQuote(_)) => quote_depth += 1,
                    Event::End(TagEnd::BlockQuote(_)) => quote_depth = quote_depth.saturating_sub(1),
                    _ => {}
                }
            }
        }
    }
    scan(&text, &mut found);
    found
}

/// コメントの本文にメンションがあれば、呼ばれた AI のアカウントごとにジョブを積む。
/// 積んだ件数を返す。存在しない名前や、AI でないアカウントは黙って無視する。
///
/// コメントの保存と同じトランザクションの中で呼ぶこと（エラーならコメントごと取りやめる）。
pub fn enqueue_mentions(conn: &Connection, note_id: i64, body: &str) -> Result<usize, StoreError> {
    let mut queued = 0;
    for name in mentions(body) {
        let agent: Option<i64> = conn
            .query_row("SELECT id FROM users WHERE name = ?1 AND kind = 'ai'", [&name], |row| row.get(0))
            .optional()?;
        let Some(agent) = agent else {
            continue;
        };
        queued += conn.execute("INSERT OR IGNORE INTO agent_jobs (note_id, user_id) VALUES (?1, ?2)", params![note_id, agent])?;
    }
    Ok(queued)
}

/// グループの issue の、グループのパス。リポジトリの issue なら空。
pub fn group_path_of(conn: &Connection, issue_id: i64) -> rusqlite::Result<String> {
    let path: Option<String> = conn
        .query_row("SELECT g.full_path FROM issues i JOIN groups g ON g.id = i.group_id WHERE i.id = ?1", [issue_id], |row| row.get(0))
        .optional()?;
    Ok(path.unwrap_or_default())
}

/// issue の質問の頼み方（入力欄のチェックボックス）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AskOptions {
    /// その issue のほかのスレッドも全部渡す。
    pub all_threads: bool,
    /// その issue のブランチのほかのブランチも読ませる。
    pub all_branches: bool,
}

/// そのコメントから積まれた依頼に、頼み方を付ける。コメントを保存したのと同じ鍵の中で、続けて呼ぶこと
/// （ワーカーに渡る前に決める）。付けた件数を返す。
pub fn set_ask_options(conn: &Connection, note_id: i64, options: AskOptions) -> rusqlite::Result<usize> {
    if options == AskOptions::default() {
        return Ok(0);
    }
    conn.execute(
        "UPDATE agent_jobs SET all_threads = ?2, all_branches = ?3 WHERE note_id = ?1 AND state = 'queued'",
        params![note_id, options.all_threads, options.all_branches],
    )
}

/// 対象（issue / pull request）のコメントから積まれたジョブを、コメントの ID ごとにまとめて返す。
pub fn jobs_by_note(conn: &Connection, subject: Subject) -> rusqlite::Result<HashMap<i64, Vec<Job>>> {
    let (column, id) = subject.key();
    let mut stmt = conn.prepare(&format!(
        "SELECT j.note_id, j.id, u.name, u.display_name, j.state, j.created_at, j.error, j.all_threads, j.all_branches \
           FROM agent_jobs j \
           JOIN users u ON u.id = j.user_id \
           JOIN notes n ON n.id = j.note_id \
           JOIN discussions d ON d.id = n.discussion_id \
          WHERE d.{column} = ?1 ORDER BY j.id"
    ))?;
    let mut rows = stmt.query([id])?;
    let mut out: HashMap<i64, Vec<Job>> = HashMap::new();
    while let Some(row) = rows.next()? {
        out.entry(row.get(0)?).or_default().push(Job {
            id: row.get(1)?,
            agent: row.get(2)?,
            display_name: row.get(3)?,
            state: row.get(4)?,
            created_at: row.get(5)?,
            error: row.get(6)?,
            all_threads: row.get(7)?,
            all_branches: row.get(8)?,
        });
    }
    Ok(out)
}

// ---- ワーカーが使う部分 ----

/// ワーカーが取り出した、処理中のジョブ。
#[derive(Debug, Clone, PartialEq)]
pub struct Claimed {
    pub id: i64,
    /// きっかけのコメントと、それが属するスレッド。
    pub note_id: i64,
    pub discussion_id: i64,
    /// 呼ばれたアカウントの名前と表示名。
    pub agent: String,
    pub display_name: String,
    /// issue の質問で、その issue のほかのスレッドも全部渡すか。
    pub all_threads: bool,
    /// issue の質問で、その issue のブランチのほかのブランチも読ませるか。
    pub all_branches: bool,
}

/// いちばん古い `queued` のジョブを `running` にして返す。無ければ `None`。
///
/// テスト用。動かすときは、サーバーがそのワーカーのものを選んで（[`queued`]）、1件ずつ確保する（[`claim`]）。
#[cfg(test)]
pub fn claim_next(conn: &Connection) -> rusqlite::Result<Option<Claimed>> {
    let claimed: Option<i64> = conn
        .query_row(
            "UPDATE agent_jobs SET state = 'running', started_at = unixepoch() \
              WHERE id = (SELECT id FROM agent_jobs WHERE state = 'queued' ORDER BY id LIMIT 1) \
             RETURNING id",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match claimed {
        Some(id) => describe(conn, id),
        None => Ok(None),
    }
}

/// 指定したジョブが `queued` なら `running` にして返す。そうでなければ `None`
/// （既に誰かが取り出した、終わっている、存在しない）。
pub fn claim(conn: &Connection, id: i64) -> rusqlite::Result<Option<Claimed>> {
    let changed = conn.execute(
        "UPDATE agent_jobs SET state = 'running', started_at = unixepoch() WHERE id = ?1 AND state = 'queued'",
        [id],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    describe(conn, id)
}

/// 既に `running` になっているジョブを返す（サーバーが先に確保して、ワーカーに渡したもの）。
pub fn claimed(conn: &Connection, id: i64) -> rusqlite::Result<Option<Claimed>> {
    let running: bool =
        conn.query_row("SELECT EXISTS (SELECT 1 FROM agent_jobs WHERE id = ?1 AND state = 'running')", [id], |row| row.get(0))?;
    if running { describe(conn, id) } else { Ok(None) }
}

/// 処理待ちのジョブを、古い順に。質問は読むだけなので、いくつでも並んで動かせる。
pub fn queued(conn: &Connection) -> rusqlite::Result<Vec<i64>> {
    conn.prepare("SELECT id FROM agent_jobs WHERE state = 'queued' ORDER BY id")?.query_map([], |row| row.get(0))?.collect()
}

fn describe(conn: &Connection, id: i64) -> rusqlite::Result<Option<Claimed>> {
    conn.query_row(
        "SELECT j.id, j.note_id, n.discussion_id, u.name, u.display_name, j.all_threads, j.all_branches \
           FROM agent_jobs j JOIN notes n ON n.id = j.note_id JOIN users u ON u.id = j.user_id \
          WHERE j.id = ?1",
        [id],
        |row| {
            Ok(Claimed {
                id: row.get(0)?,
                note_id: row.get(1)?,
                discussion_id: row.get(2)?,
                agent: row.get(3)?,
                display_name: row.get(4)?,
                all_threads: row.get(5)?,
                all_branches: row.get(6)?,
            })
        },
    )
    .optional()
}

/// エージェントの回答をスレッドへの返信として保存し、ジョブを `done` にする。返信のコメント ID を返す。
/// 返信の保存とジョブの更新は、両方できるか両方できないかのどちらかになる。
pub fn complete(conn: &Connection, job: &Claimed, answer: &str) -> Result<i64, StoreError> {
    let tx = conn.unchecked_transaction()?;
    let reply = discuss::reply_as_agent(&tx, job.discussion_id, &job.agent, answer)?;
    tx.execute(
        "UPDATE agent_jobs SET state = 'done', finished_at = unixepoch(), reply_note_id = ?2, error = NULL \
          WHERE id = ?1 AND state = 'running'",
        params![job.id, reply],
    )?;
    tx.commit()?;
    Ok(reply)
}

/// これらのコメントを消せない理由。消してよければ `None`。
///
/// コメントを消すと、そこから積まれたジョブも一緒に消える。動いている最中のジョブが、答えを書く先を
/// 失うのを防ぐ。
pub fn blocks_deletion(conn: &Connection, note_ids: &[i64]) -> rusqlite::Result<Option<&'static str>> {
    let mut check = conn.prepare("SELECT MAX(state IN ('queued', 'running')) FROM agent_jobs WHERE note_id = ?1 OR reply_note_id = ?1")?;
    for id in note_ids {
        let working: Option<bool> = check.query_row([id], |row| row.get(0))?;
        if working == Some(true) {
            return Ok(Some("An agent is still working on a request made here. Wait until it has finished."));
        }
    }
    Ok(None)
}

/// 終わったジョブ（`done` / `error`）を `queued` に戻して、もう一度処理できるようにする。
/// 戻せたら `true`。処理待ちや実行中のもの、存在しないものは `false`。
pub fn requeue(conn: &Connection, job_id: i64) -> rusqlite::Result<bool> {
    requeue_where(conn, job_id, "j.state IN ('done', 'error')", None)
}

/// そのスレッドの、エラーで終わったジョブを `queued` に戻す（画面の「やり直す」）。戻せたら `true`。
/// 別のスレッドのジョブや、エラーでないものは `false`。
pub fn retry_failed(conn: &Connection, discussion_id: i64, job_id: i64) -> rusqlite::Result<bool> {
    requeue_where(conn, job_id, "j.state = 'error'", Some(discussion_id))
}

/// ジョブを `queued` に戻す。頼み直したことになるので、ジョブと、依頼を書いたコメントの時刻も、いまにする
/// （コメントの並び順は変わらない）。
fn requeue_where(conn: &Connection, job_id: i64, state: &str, discussion_id: Option<i64>) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let note: Option<i64> = tx
        .query_row(
            &format!(
                "SELECT j.note_id FROM agent_jobs j JOIN notes n ON n.id = j.note_id \
                  WHERE j.id = ?1 AND {state} AND (?2 IS NULL OR n.discussion_id = ?2)"
            ),
            params![job_id, discussion_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(note) = note else {
        return Ok(false);
    };
    tx.execute(
        "UPDATE agent_jobs SET state = 'queued', created_at = unixepoch(), started_at = NULL, finished_at = NULL, error = NULL \
          WHERE id = ?1",
        [job_id],
    )?;
    tx.execute("UPDATE notes SET created_at = unixepoch() WHERE id = ?1", [note])?;
    tx.commit()?;
    Ok(true)
}

/// 一覧に出す1行。
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub id: i64,
    pub agent: String,
    pub state: String,
    /// `demo/apps/todo-cli#3` や `demo/apps/todo-cli!1`
    pub subject: String,
    pub created_at: i64,
    pub error: Option<String>,
}

/// ジョブを新しい順に `limit` 件。
pub fn list(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<Listed>> {
    conn.prepare(
        "SELECT j.id, u.name, j.state, \
                COALESCE(ri.full_path || '#' || i.number, gi.full_path || '#' || i.number, rp.full_path || '!' || p.number, '?'), \
                j.created_at, j.error \
           FROM agent_jobs j \
           JOIN users u ON u.id = j.user_id \
           JOIN notes n ON n.id = j.note_id \
           JOIN discussions d ON d.id = n.discussion_id \
           LEFT JOIN issues i ON i.id = d.issue_id LEFT JOIN repositories ri ON ri.id = i.repo_id \
           LEFT JOIN groups gi ON gi.id = i.group_id \
           LEFT JOIN pulls p ON p.id = d.pull_id LEFT JOIN repositories rp ON rp.id = p.repo_id \
          ORDER BY j.id DESC LIMIT ?1",
    )?
    .query_map([limit as i64], |row| {
        Ok(Listed {
            id: row.get(0)?,
            agent: row.get(1)?,
            state: row.get(2)?,
            subject: row.get(3)?,
            created_at: row.get(4)?,
            error: row.get(5)?,
        })
    })?
    .collect()
}

/// スレッドの中のジョブを頼んだコメントの ID。そのスレッドのジョブでなければ `None`。
pub fn note_of_job(conn: &Connection, job_id: i64, discussion_id: i64) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT j.note_id FROM agent_jobs j JOIN notes n ON n.id = j.note_id WHERE j.id = ?1 AND n.discussion_id = ?2",
        [job_id, discussion_id],
        |row| row.get(0),
    )
    .optional()
}

/// 処理待ちのジョブと、実行中のジョブの数。
pub fn load(conn: &Connection) -> rusqlite::Result<(usize, usize)> {
    let (queued, running): (i64, i64) = conn.query_row(
        "SELECT COALESCE(SUM(state = 'queued'), 0), COALESCE(SUM(state = 'running'), 0) FROM agent_jobs",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok((queued.max(0) as usize, running.max(0) as usize))
}

/// ジョブを処理するのに要る、まわりの情報。
#[derive(Debug, Clone, PartialEq)]
pub struct Context {
    /// スレッドが付いている issue / pull request。
    pub subject: Subject,
    pub repo_id: i64,
    /// "Issue" / "Pull request"
    pub kind: &'static str,
    /// `#3` や `!1`
    pub reference: String,
    pub title: String,
    pub body: String,
    /// pull request のときの (source, target)。
    pub branches: Option<(String, String)>,
    /// issue に対応するブランチが決めてあれば、その名前。
    pub issue_branch: Option<String>,
    /// 差分の行に付いたスレッドなら、その場所とコメント時点のコード。
    pub position: Option<discuss::Position>,
    /// あるコミットについてのスレッドなら、そのコミットの SHA。
    pub commit: Option<String>,
    /// スレッドのコメントを古い順に、全部。(記録上の作者, 本文)
    pub notes: Vec<(String, String)>,
    /// グループの issue なら、そのグループと対象のリポジトリ。
    pub group: Option<GroupContext>,
}

/// グループの issue の依頼のまわり。`repo_id` と `issue_branch` には、この依頼が作業するリポジトリ
/// （[`GroupContext::chosen`]）のものが入る。
#[derive(Debug, Clone, PartialEq)]
pub struct GroupContext {
    pub path: String,
    /// 対象のリポジトリを、パスの順に。
    pub targets: Vec<crate::tracker::Target>,
    /// この依頼が作業するリポジトリの、`targets` の中の位置（先頭）。対象が無ければ `None`。
    pub chosen: Option<usize>,
}

/// ジョブのスレッドと、それが付いている issue / pull request を読む。
///
/// コメントは、読んだ時点のスレッド全体。会話の続き（前の回答を踏まえた質問、提案への承認）を
/// 扱えるよう、きっかけのコメントより後に付いたものも含める。
pub fn context(conn: &Connection, job: &Claimed) -> rusqlite::Result<Option<Context>> {
    let subject = conn
        .query_row(
            "SELECT issue_id, pull_id, path, side, line, context, commit_sha, start_side, start_line FROM discussions WHERE id = ?1",
            [job.discussion_id],
            |row| {
                let position = match (
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?.as_deref().and_then(discuss::Side::parse),
                    row.get::<_, Option<u32>>(4)?,
                ) {
                    (Some(path), Some(side), Some(line)) => Some(discuss::Position {
                        path,
                        side,
                        line,
                        context: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                        start: row.get::<_, Option<String>>(7)?.as_deref().and_then(discuss::Side::parse).zip(row.get::<_, Option<u32>>(8)?),
                    }),
                    _ => None,
                };
                Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?, position, row.get::<_, Option<String>>(6)?))
            },
        )
        .optional()?;
    let Some((issue_id, pull_id, position, commit)) = subject else {
        return Ok(None);
    };
    let notes = conn
        .prepare("SELECT author, body FROM notes WHERE discussion_id = ?1 AND system = 0 ORDER BY id")?
        .query_map([job.discussion_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
    let found = if let Some(id) = issue_id {
        let found = conn
            .query_row("SELECT repo_id, number, title, body, branch FROM issues WHERE id = ?1", [id], |row| {
                Ok(Context {
                    subject: Subject::Issue(id),
                    repo_id: row.get::<_, Option<i64>>(0)?.unwrap_or(0),
                    kind: "Issue",
                    reference: format!("#{}", row.get::<_, i64>(1)?),
                    title: row.get(2)?,
                    body: row.get(3)?,
                    branches: None,
                    issue_branch: row.get(4)?,
                    position: None,
                    commit: None,
                    notes: Vec::new(),
                    group: None,
                })
            })
            .optional()?;
        match found {
            Some(context) if context.repo_id == 0 => {
                // グループの issue: 作業するリポジトリを決めて、そのリポジトリの依頼として扱う。
                let path = group_path_of(conn, id)?;
                let targets = crate::tracker::targets(conn, id)?;
                let chosen = (!targets.is_empty()).then_some(0);
                let target = chosen.map(|at| &targets[at]);
                Some(Context {
                    repo_id: target.map_or(0, |target| target.repo_id),
                    issue_branch: target.and_then(|target| target.branch.clone()),
                    group: Some(GroupContext { path, targets, chosen }),
                    ..context
                })
            }
            other => other,
        }
    } else if let Some(id) = pull_id {
        conn.query_row(
            "SELECT repo_id, number, title, body, source_branch, target_branch FROM pulls WHERE id = ?1",
            [id],
            |row| {
                Ok(Context {
                    subject: Subject::Pull(id),
                    repo_id: row.get(0)?,
                    kind: "Review",
                    reference: format!("!{}", row.get::<_, i64>(1)?),
                    title: row.get(2)?,
                    body: row.get(3)?,
                    branches: Some((row.get(4)?, row.get(5)?)),
                    issue_branch: None,
                    position: None,
                    commit: None,
                    notes: Vec::new(),
                    group: None,
                })
            },
        )
        .optional()?
    } else {
        None
    };
    Ok(found.map(|context| Context { position, commit, notes, ..context }))
}

/// ジョブを `error` にして、原因を残す。スレッドには何も投稿しない。
pub fn fail(conn: &Connection, job_id: i64, error: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE agent_jobs SET state = 'error', finished_at = unixepoch(), error = ?2 \
          WHERE id = ?1 AND state = 'running'",
        params![job_id, error],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;
    use crate::{discuss, model, tracker, users};

    fn names(body: &str) -> Vec<String> {
        mentions(body)
    }

    #[test]
    fn what_follows_a_mention_is_the_question() {
        // 前はコマンドやモデルの名前として読んでいた言葉も、ただの質問文。
        for body in ["@claude fix これを直して", "@claude opus review", "@claude dev exec", "@claude threading", "@claude ask all"] {
            assert_eq!(names(body), ["claude"], "{body}");
        }
        let (conn, issue) = setup();
        discuss::start_discussion(&conn, issue, "ant", "@claude fix この誤字を直して").unwrap();
        let job = claim_next(&conn).unwrap().unwrap();
        let body: String = conn.query_row("SELECT body FROM notes WHERE id = ?1", [job.note_id], |row| row.get(0)).unwrap();
        assert_eq!(body, "@claude fix この誤字を直して");

        // issue の全スレッドを渡すか、ほかのブランチも読ませるかは、言葉ではなく、依頼に付ける印で決まる。
        assert!(!job.all_threads && !job.all_branches);
        let asked = discuss::start_discussion(&conn, issue, "ant", "@claude all-threads まとめると？ @codex も").unwrap();
        assert_eq!(set_ask_options(&conn, asked, AskOptions::default()).unwrap(), 0);
        assert_eq!(set_ask_options(&conn, asked, AskOptions { all_threads: true, all_branches: false }).unwrap(), 2);
        let first = claim_next(&conn).unwrap().unwrap();
        assert!(first.all_threads && !first.all_branches);
        // もう動き出した依頼は、変えない。
        assert_eq!(set_ask_options(&conn, asked, AskOptions { all_threads: true, all_branches: true }).unwrap(), 1);
        let second = claim_next(&conn).unwrap().unwrap();
        assert!(second.all_threads && second.all_branches);
        let shown: Vec<(bool, bool)> = jobs_by_note(&conn, issue).unwrap()[&asked].iter().map(|job| (job.all_threads, job.all_branches)).collect();
        assert_eq!(shown, [(true, false), (true, true)]);
    }

    #[test]
    fn finds_mentions_in_running_text() {
        assert_eq!(names("@claude what does this do?"), ["claude"]);
        assert_eq!(names("Could you check, @Claude?"), ["claude"]);
        assert_eq!(names("(@codex) and @claude, please."), ["codex", "claude"]);
        assert_eq!(names("@claude @claude again @CLAUDE"), ["claude"]);
        assert_eq!(names("- item for @codex\n- **@claude** in bold"), ["codex", "claude"]);
        assert_eq!(names("# @claude in a heading"), ["claude"]);
        assert_eq!(names("@review-bot_2 please"), ["review-bot_2"]);
    }

    #[test]
    fn japanese_text_needs_no_spaces_around_a_mention() {
        assert_eq!(names("これ@claudeお願いします"), ["claude"]);
        assert_eq!(names("@claude、確認してください。@codex。"), ["claude", "codex"]);
    }

    #[test]
    fn ignores_code_quotes_and_addresses() {
        assert!(names("use `@claude` to ask").is_empty());
        assert!(names("```\n@claude\n```").is_empty());
        assert!(names("    @claude indented code").is_empty());
        assert!(names("> @claude said this earlier").is_empty());
        assert!(names("> quoted\n> - @claude in a list").is_empty());
        assert!(names("mail me@claude.example or a.b@codex").is_empty());
        assert!(names("just an @ sign, and @@claude").is_empty());
        assert!(names("").is_empty());
        // 引用が終わったあとの地の文は、また対象になる。
        assert_eq!(names("> @codex earlier\n\n@claude what about now?"), ["claude"]);
    }

    fn setup() -> (Connection, Subject) {
        let conn = open_in_memory();
        model::create_group(&conn, None, "acme", "", "").unwrap();
        let group = model::group_by_path(&conn, "acme").unwrap().unwrap();
        model::create_repo(&conn, &group, "cli", "", "main").unwrap();
        let repo = model::repo_by_path(&conn, "acme/cli").unwrap().unwrap();
        let number = tracker::create_issue(&conn, repo.id, "Issue", "", "ant").unwrap();
        let issue = tracker::issue(&conn, repo.id, number).unwrap().unwrap();
        users::create(&conn, "claude", "", "ai").unwrap();
        users::create(&conn, "codex", "", "ai").unwrap();
        users::create(&conn, "alice", "", "human").unwrap();
        (conn, Subject::Issue(issue.id))
    }

    fn states(conn: &Connection, subject: Subject) -> Vec<(i64, String, String)> {
        let mut all: Vec<_> = jobs_by_note(conn, subject)
            .unwrap()
            .into_iter()
            .flat_map(|(note, jobs)| jobs.into_iter().map(move |job| (note, job.agent, job.state)))
            .collect();
        all.sort();
        all
    }

    #[test]
    fn comments_that_mention_an_agent_queue_a_job() {
        let (conn, subject) = setup();
        let first = discuss::start_discussion(&conn, subject, "ant", "@claude and @codex, thoughts?").unwrap();
        let thread = discuss::discussions(&conn, subject).unwrap()[0].id;
        let second = discuss::reply(&conn, subject, thread, "ant", "@claude one more thing").unwrap().unwrap();
        discuss::reply(&conn, subject, thread, "ant", "no mention here").unwrap();

        assert_eq!(
            states(&conn, subject),
            [
                (first, "claude".to_string(), "queued".to_string()),
                (first, "codex".to_string(), "queued".to_string()),
                (second, "claude".to_string(), "queued".to_string()),
            ]
        );
        let jobs = jobs_by_note(&conn, subject).unwrap();
        assert_eq!(jobs[&first][0].display_name, "Claude");
    }

    #[test]
    fn only_ai_accounts_that_exist_are_queued() {
        let (conn, subject) = setup();
        discuss::start_discussion(&conn, subject, "ant", "@alice @nobody @claude-2 hello").unwrap();
        assert!(states(&conn, subject).is_empty());
    }

    #[test]
    fn editing_a_comment_or_closing_does_not_queue_anything() {
        let (conn, subject) = setup();
        let note = discuss::start_discussion(&conn, subject, "ant", "plain").unwrap();
        discuss::update_note(&conn, note, "now with @claude").unwrap();
        discuss::add_event(&conn, subject, "ant", "mentioned @claude in an event").unwrap();
        assert!(states(&conn, subject).is_empty());
    }

    #[test]
    fn the_same_comment_never_queues_an_agent_twice() {
        let (conn, subject) = setup();
        let note = discuss::start_discussion(&conn, subject, "ant", "@claude").unwrap();
        assert_eq!(enqueue_mentions(&conn, note, "@claude @claude").ok(), Some(0));
        assert_eq!(states(&conn, subject).len(), 1);
    }

    #[test]
    fn jobs_go_away_with_their_comment() {
        let (conn, subject) = setup();
        discuss::start_discussion(&conn, subject, "ant", "@claude").unwrap();
        conn.execute("DELETE FROM notes", []).unwrap();
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM agent_jobs", [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn comments_can_be_deleted_unless_an_agent_still_depends_on_them() {
        use crate::discuss::Deleted;
        let (conn, subject) = setup();
        let notes = |conn: &Connection| -> i64 { conn.query_row("SELECT COUNT(*) FROM notes", [], |row| row.get(0)).unwrap() };

        // 返信だけを消す。スレッドは残る。
        let opener = discuss::start_discussion(&conn, subject, "ant", "First").unwrap();
        let thread = discuss::discussions(&conn, subject).unwrap()[0].id;
        let reply = discuss::reply(&conn, subject, thread, "ant", "Second").unwrap().unwrap();
        assert_eq!(discuss::note_place(&conn, subject, opener).unwrap(), Some((thread, true, 1)));
        assert_eq!(discuss::note_place(&conn, subject, reply).unwrap(), Some((thread, false, 1)));
        assert_eq!(discuss::delete_note(&conn, subject, reply).unwrap(), Some(Deleted::Note));
        assert_eq!((notes(&conn), discuss::discussions(&conn, subject).unwrap().len()), (1, 1));
        // 最初のコメントを消すと、返信ごとスレッドが消える。
        discuss::reply(&conn, subject, thread, "ant", "Again").unwrap().unwrap();
        assert_eq!(discuss::delete_note(&conn, subject, opener).unwrap(), Some(Deleted::Thread));
        assert_eq!((notes(&conn), discuss::discussions(&conn, subject).unwrap().len()), (0, 0));
        // 無いものは消せない。
        assert_eq!(discuss::delete_note(&conn, subject, opener).unwrap(), None);

        // エージェントが動いている間は、きっかけのコメントを消させない。終われば、回答ごと消せる。
        let asked = discuss::start_discussion(&conn, subject, "ant", "@claude これは？").unwrap();
        let refused = discuss::delete_note(&conn, subject, asked);
        assert!(matches!(&refused, Err(StoreError::Invalid(m)) if m.contains("still working")), "{refused:?}");
        let job = claim_next(&conn).unwrap().unwrap();
        assert!(discuss::delete_note(&conn, subject, asked).is_err());
        let answer = complete(&conn, &job, "Answer").unwrap();
        assert_eq!(discuss::delete_note(&conn, subject, answer).unwrap(), Some(Deleted::Note));
        assert_eq!(discuss::delete_note(&conn, subject, asked).unwrap(), Some(Deleted::Thread));
        let jobs: i64 = conn.query_row("SELECT COUNT(*) FROM agent_jobs", [], |row| row.get(0)).unwrap();
        assert_eq!(jobs, 0);
    }

    #[test]
    fn a_commit_has_one_thread_and_agents_are_told_which_commit_it_is() {
        let (conn, issue) = setup();
        let repo = model::repo_by_path(&conn, "acme/cli").unwrap().unwrap();
        let number = crate::pulls::create(&conn, repo.id, "Change", "", "ant", "topic", "main").unwrap();
        let pull = Subject::Pull(crate::pulls::get(&conn, repo.id, number).unwrap().unwrap().id);
        let (first, second) = ("1a2b3c4d5e6f", "ffeeddccbbaa");

        discuss::start_commit_thread(&conn, pull, "ant", "@claude このコミットの要点は？", first).unwrap();
        // コミット 1 つにつき 1 つまで。別のコミットには立てられる。
        let again = discuss::start_commit_thread(&conn, pull, "ant", "もう1つ", first);
        assert!(matches!(&again, Err(StoreError::Invalid(m)) if m.contains("already has a thread")), "{again:?}");
        discuss::start_commit_thread(&conn, pull, "ant", "別のコミット", second).unwrap();
        // コミットでないもの、issue には立てられない。
        assert!(discuss::start_commit_thread(&conn, pull, "ant", "名前なし", " ").is_err());
        assert!(discuss::start_commit_thread(&conn, pull, "ant", "SHA でない", "main").is_err());
        assert!(discuss::start_commit_thread(&conn, issue, "ant", "issue", first).is_err());

        let threads = discuss::discussions(&conn, pull).unwrap();
        let shas: Vec<Option<&str>> = threads.iter().map(|thread| thread.commit_sha.as_deref()).collect();
        assert_eq!(shas, [Some(first), Some(second)]);

        // メンションはふつうに積まれ、エージェントにはどのコミットのスレッドかが伝わる。
        let job = claim_next(&conn).unwrap().unwrap();
        let context = context(&conn, &job).unwrap().unwrap();
        assert_eq!((context.commit.as_deref(), context.reference.as_str()), (Some(first), "!1"));
    }

    fn job_row(conn: &Connection, id: i64) -> (String, Option<String>, Option<i64>, bool, bool) {
        conn.query_row(
            "SELECT state, error, reply_note_id, started_at IS NOT NULL, finished_at IS NOT NULL FROM agent_jobs WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .unwrap()
    }

    #[test]
    fn jobs_are_claimed_oldest_first_and_only_once() {
        let (conn, subject) = setup();
        let note = discuss::start_discussion(&conn, subject, "ant", "@codex then @claude").unwrap();
        let thread = discuss::discussions(&conn, subject).unwrap()[0].id;

        let first = claim_next(&conn).unwrap().unwrap();
        assert_eq!((first.agent.as_str(), first.display_name.as_str()), ("codex", "Codex"));
        assert_eq!((first.note_id, first.discussion_id), (note, thread));
        assert_eq!(job_row(&conn, first.id), ("running".to_string(), None, None, true, false));

        let second = claim_next(&conn).unwrap().unwrap();
        assert_eq!(second.agent, "claude");
        assert_ne!(second.id, first.id);
        assert_eq!(claim_next(&conn).unwrap(), None);
    }

    #[test]
    fn completing_a_job_posts_the_answer_as_the_agent() {
        let (conn, subject) = setup();
        discuss::start_discussion(&conn, subject, "ant", "@claude why?").unwrap();
        let job = claim_next(&conn).unwrap().unwrap();
        // 回答の中のメンションでは、誰も呼ばれない。
        let reply = complete(&conn, &job, "Because. Ask @codex too.\r\n").unwrap();

        assert_eq!(job_row(&conn, job.id), ("done".to_string(), None, Some(reply), true, true));
        let threads = discuss::discussions(&conn, subject).unwrap();
        let notes: Vec<_> = threads[0].notes.iter().map(|n| (n.author.as_str(), n.body.as_str())).collect();
        assert_eq!(notes, [("ant", "@claude why?"), ("claude", "Because. Ask @codex too.")]);
        assert_eq!(states(&conn, subject).len(), 1);
        assert_eq!(claim_next(&conn).unwrap(), None);
    }

    #[test]
    fn an_empty_answer_leaves_the_job_running_for_the_caller_to_fail() {
        let (conn, subject) = setup();
        discuss::start_discussion(&conn, subject, "ant", "@claude why?").unwrap();
        let job = claim_next(&conn).unwrap().unwrap();
        assert!(complete(&conn, &job, "   ").is_err());
        assert_eq!(job_row(&conn, job.id).0, "running");
        assert_eq!(discuss::discussions(&conn, subject).unwrap()[0].notes.len(), 1);

        fail(&conn, job.id, "The agent returned nothing.").unwrap();
        assert_eq!(
            job_row(&conn, job.id),
            ("error".to_string(), Some("The agent returned nothing.".to_string()), None, true, true)
        );
    }

    #[test]
    fn a_finished_job_is_not_overwritten() {
        let (conn, subject) = setup();
        discuss::start_discussion(&conn, subject, "ant", "@claude why?").unwrap();
        let job = claim_next(&conn).unwrap().unwrap();
        complete(&conn, &job, "Done.").unwrap();
        fail(&conn, job.id, "too late").unwrap();
        assert_eq!(job_row(&conn, job.id).0, "done");
    }

    #[test]
    fn a_named_job_can_be_claimed_once() {
        let (conn, subject) = setup();
        discuss::start_discussion(&conn, subject, "ant", "@claude and @codex").unwrap();
        let second: i64 = conn.query_row("SELECT MAX(id) FROM agent_jobs", [], |row| row.get(0)).unwrap();
        // 順番を飛ばして、指定したものだけを取り出せる。
        let job = claim(&conn, second).unwrap().unwrap();
        assert_eq!((job.id, job.agent.as_str()), (second, "codex"));
        assert_eq!(job_row(&conn, second).0, "running");
        assert_eq!(claim(&conn, second).unwrap(), None);
        assert_eq!(claim(&conn, 9999).unwrap(), None);
        assert_eq!(claim_next(&conn).unwrap().unwrap().agent, "claude");
    }

    #[test]
    fn finished_jobs_can_be_queued_again() {
        let (conn, subject) = setup();
        discuss::start_discussion(&conn, subject, "ant", "@claude and @codex").unwrap();
        let first = claim_next(&conn).unwrap().unwrap();
        // 実行中のものは戻せない。
        assert!(!requeue(&conn, first.id).unwrap());
        complete(&conn, &first, "Answer.").unwrap();
        assert_eq!(job_row(&conn, first.id).0, "done");

        let second = claim_next(&conn).unwrap().unwrap();
        fail(&conn, second.id, "boom").unwrap();
        // 原因は、コメントの下に出せるようジョブと一緒に読める。
        let shown = jobs_by_note(&conn, subject).unwrap().into_values().flatten().find(|job| job.id == second.id).unwrap();
        assert_eq!((shown.state.as_str(), shown.error.as_deref()), ("error", Some("boom")));
        assert!(requeue(&conn, second.id).unwrap());
        assert_eq!(job_row(&conn, second.id), ("queued".to_string(), None, None, false, false));
        assert!(requeue(&conn, first.id).unwrap());
        assert!(!requeue(&conn, 9999).unwrap());
        // 古いものから順に、また取り出される。
        assert_eq!(claim_next(&conn).unwrap().unwrap().id, first.id);
    }

    #[test]
    fn lists_jobs_newest_first_with_where_they_came_from() {
        let (conn, subject) = setup();
        discuss::start_discussion(&conn, subject, "ant", "@claude and @codex").unwrap();
        let first = claim_next(&conn).unwrap().unwrap();
        fail(&conn, first.id, "boom").unwrap();

        let listed = list(&conn, 10).unwrap();
        let rows: Vec<_> = listed.iter().map(|j| (j.agent.as_str(), j.state.as_str(), j.subject.as_str())).collect();
        assert_eq!(rows, [("codex", "queued", "acme/cli#1"), ("claude", "error", "acme/cli#1")]);
        assert_eq!(listed[1].error.as_deref(), Some("boom"));
        assert_eq!(list(&conn, 1).unwrap().len(), 1);
    }

    #[test]
    fn an_issue_with_a_branch_is_answered_from_that_branch() {
        let (conn, subject) = setup();
        let Subject::Issue(issue_id) = subject else { unreachable!() };
        discuss::start_discussion(&conn, subject, "ant", "@claude where is this handled?").unwrap();
        assert_eq!(queued(&conn).unwrap().len(), 1);
        crate::tracker::set_issue_branch(&conn, issue_id, Some("feat/x")).unwrap();
        let job = claim_next(&conn).unwrap().unwrap();
        let context = context(&conn, &job).unwrap().unwrap();
        assert_eq!((context.branches, context.issue_branch.as_deref()), (None, Some("feat/x")));
    }

    #[test]
    fn context_covers_the_whole_thread() {
        let (conn, subject) = setup();
        discuss::start_discussion(&conn, subject, "ant", "first thought").unwrap();
        let thread = discuss::discussions(&conn, subject).unwrap()[0].id;
        discuss::reply(&conn, subject, thread, "ant", "@claude what do you think?").unwrap();
        discuss::reply(&conn, subject, thread, "ant", "added after asking").unwrap();
        discuss::start_discussion(&conn, subject, "ant", "another thread").unwrap();

        let job = claim_next(&conn).unwrap().unwrap();
        let context = context(&conn, &job).unwrap().unwrap();
        assert_eq!((context.kind, context.reference.as_str(), context.title.as_str()), ("Issue", "#1", "Issue"));
        assert_eq!(context.branches, None);
        let bodies: Vec<&str> = context.notes.iter().map(|(_, body)| body.as_str()).collect();
        // きっかけのコメントより後に付いたものも含む。ほかのスレッドは含まない。
        assert_eq!(bodies, ["first thought", "@claude what do you think?", "added after asking"]);
    }

    #[test]
    fn context_of_a_line_thread_on_a_pull_request_has_the_place_and_branches() {
        let (conn, _) = setup();
        let repo = model::repo_by_path(&conn, "acme/cli").unwrap().unwrap();
        let number = crate::pulls::create(&conn, repo.id, "Change", "Body", "ant", "topic", "main").unwrap();
        let pull = crate::pulls::get(&conn, repo.id, number).unwrap().unwrap();
        let position = discuss::Position {
            path: "src/lib.rs".into(),
            side: discuss::Side::New,
            line: 12,
            context: " fn a() {\n+    new();".into(),
            start: None,
        };
        discuss::start_line_discussion(&conn, Subject::Pull(pull.id), "ant", "@codex is this right?", &position).unwrap();

        let job = claim_next(&conn).unwrap().unwrap();
        let context = context(&conn, &job).unwrap().unwrap();
        assert_eq!((context.kind, context.reference.as_str()), ("Review", "!1"));
        assert_eq!(context.branches, Some(("topic".to_string(), "main".to_string())));
        assert_eq!(context.position, Some(position));
        assert_eq!(context.repo_id, repo.id);
    }

    #[test]
    fn a_failed_job_can_be_retried_from_its_thread() {
        let (conn, issue) = setup();
        let note = discuss::start_discussion(&conn, issue, "ant", "@claude これはどう？").unwrap();
        let thread = discuss::discussion_of_note(&conn, note).unwrap().unwrap();
        let job = claim_next(&conn).unwrap().unwrap();
        // 動いている最中のものは、やり直せない。
        assert!(!retry_failed(&conn, thread, job.id).unwrap());
        fail(&conn, job.id, "timed out").unwrap();
        // 別のスレッドからは、やり直せない。
        assert!(!retry_failed(&conn, thread + 1, job.id).unwrap());
        // やり直すと、依頼を書いたコメントとジョブの時刻が、いまになる。
        conn.execute("UPDATE notes SET created_at = 1000 WHERE id = ?1", [note]).unwrap();
        conn.execute("UPDATE agent_jobs SET created_at = 1000 WHERE id = ?1", [job.id]).unwrap();
        assert!(retry_failed(&conn, thread, job.id).unwrap());
        let times: (i64, i64) = conn
            .query_row(
                "SELECT n.created_at, j.created_at FROM notes n JOIN agent_jobs j ON j.note_id = n.id WHERE n.id = ?1",
                [note],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(times.0 > 1000 && times.1 > 1000, "{times:?}");
        let again = claim_next(&conn).unwrap().unwrap();
        assert_eq!(again.id, job.id);
        // 終わったものは、やり直せない。
        complete(&conn, &again, "こうです。").unwrap();
        assert!(!retry_failed(&conn, thread, job.id).unwrap());
    }

    #[test]
    fn closed_issues_and_pull_requests_take_no_more_comments() {
        let (conn, subject) = setup();
        let Subject::Issue(issue_id) = subject else { unreachable!() };
        let repo = model::repo_by_path(&conn, "acme/cli").unwrap().unwrap();
        discuss::start_discussion(&conn, subject, "ant", "@claude before closing").unwrap();
        let thread = discuss::discussions(&conn, subject).unwrap()[0].id;
        let job = claim_next(&conn).unwrap().unwrap();

        let issue = tracker::issue(&conn, repo.id, 1).unwrap().unwrap();
        assert_eq!(issue.id, issue_id);
        tracker::set_issue_open(&conn, &issue, false, "ant").unwrap();
        let closed = |result: Result<_, StoreError>| matches!(result, Err(StoreError::Invalid(m)) if m.contains("is closed. Reopen it"));
        assert!(closed(discuss::start_discussion(&conn, subject, "ant", "after")));
        assert!(closed(discuss::reply(&conn, subject, thread, "ant", "after").map(|_| 0)));
        // 処理中だったエージェントの回答も、追加しない。
        assert!(closed(complete(&conn, &job, "Late answer.")));
        assert_eq!(discuss::discussions(&conn, subject).unwrap()[0].notes.len(), 1);
        // 既存のスレッドの解決や、コメントの編集はできる。
        assert!(discuss::set_resolved(&conn, subject, thread, true).unwrap());

        // 再オープンすれば、また追加できる。
        let issue = tracker::issue(&conn, repo.id, 1).unwrap().unwrap();
        tracker::set_issue_open(&conn, &issue, true, "ant").unwrap();
        discuss::reply(&conn, subject, thread, "ant", "after reopening").unwrap().unwrap();

        // マージ済みの pull request は、以後ずっと追加できない。
        let number = crate::pulls::create(&conn, repo.id, "Change", "", "ant", "topic", "main").unwrap();
        let pull = crate::pulls::get(&conn, repo.id, number).unwrap().unwrap();
        crate::pulls::mark_merged(&conn, &pull, "ant", "merged", "a", "b", "c").unwrap();
        let merged = discuss::start_discussion(&conn, Subject::Pull(pull.id), "ant", "after merge");
        assert!(matches!(merged, Err(StoreError::Invalid(m)) if m.contains("has been merged")));
    }
}
