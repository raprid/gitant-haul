//! ワーカー（gitant-worker）の登録と、リポジトリへの割り当て。
//!
//! ワーカーは DB を開かない。サーバーに登録され、トークンで名乗って、HTTP で仕事を取りに来る。
//! どのリポジトリの依頼も、任せるワーカーは 1 台に決まる: リポジトリで選んだもの、無ければいちばん近い
//! 上のグループで選んだもの、それも無ければ既定のワーカー。

use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::model::StoreError;
use crate::timefmt;

/// これより長く何も言ってこないワーカーは、止まっているとみなす。
/// （仕事を待つ要求は、長くても 1 分ごとに来る。）
pub const SILENT_AFTER_SECS: i64 = 150;

#[derive(Debug, Clone, PartialEq)]
pub struct Worker {
    pub id: i64,
    pub name: String,
    pub is_default: bool,
    pub version: Option<String>,
    pub hostname: Option<String>,
    pub os: Option<String>,
    /// 同時に動かすジョブの数（ワーカーが報告した値）。
    pub jobs_limit: usize,
    /// ワーカーが報告した CLI の状態（JSON）。
    pub status: Option<String>,
    pub started_at: Option<i64>,
    pub last_seen_at: Option<i64>,
    pub created_at: i64,
}

impl Worker {
    /// いま接続しているとみなせるか。
    pub fn online(&self, now: i64) -> bool {
        self.last_seen_at.is_some_and(|seen| now - seen < SILENT_AFTER_SECS)
    }
}

const COLUMNS: &str = "id, name, is_default, version, hostname, os, jobs_limit, status, started_at, last_seen_at, created_at";

fn from_row(row: &rusqlite::Row) -> rusqlite::Result<Worker> {
    Ok(Worker {
        id: row.get(0)?,
        name: row.get(1)?,
        is_default: row.get(2)?,
        version: row.get(3)?,
        hostname: row.get(4)?,
        os: row.get(5)?,
        jobs_limit: row.get::<_, i64>(6)?.max(1) as usize,
        status: row.get(7)?,
        started_at: row.get(8)?,
        last_seen_at: row.get(9)?,
        created_at: row.get(10)?,
    })
}

pub fn list(conn: &Connection) -> rusqlite::Result<Vec<Worker>> {
    conn.prepare(&format!("SELECT {COLUMNS} FROM workers ORDER BY name"))?.query_map([], from_row)?.collect()
}

pub fn get(conn: &Connection, id: i64) -> rusqlite::Result<Option<Worker>> {
    conn.query_row(&format!("SELECT {COLUMNS} FROM workers WHERE id = ?1"), [id], from_row).optional()
}

pub fn by_name(conn: &Connection, name: &str) -> rusqlite::Result<Option<Worker>> {
    conn.query_row(&format!("SELECT {COLUMNS} FROM workers WHERE name = ?1"), [name], from_row).optional()
}

/// トークンから、その持ち主のワーカーを探す。
pub fn by_token(conn: &Connection, token: &str) -> rusqlite::Result<Option<Worker>> {
    conn.query_row(&format!("SELECT {COLUMNS} FROM workers WHERE token_hash = ?1"), [hash(token)], from_row).optional()
}

/// 既定のワーカー。1 台も登録されていなければ `None`。
pub fn default(conn: &Connection) -> rusqlite::Result<Option<Worker>> {
    conn.query_row(&format!("SELECT {COLUMNS} FROM workers WHERE is_default = 1"), [], from_row).optional()
}

/// トークンのハッシュ（DB に置く形）。
pub fn hash(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 新しいトークン。`prefix` は、何のトークンかを見分けるための頭（`gtw` はワーカー、`gtj` はジョブ）。
pub fn new_token(prefix: &str) -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("could not get random bytes: {e}"))?;
    Ok(format!("{prefix}_{}", bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>()))
}

pub const MAX_NAME: usize = 40;

fn valid_name(name: &str) -> Result<(), StoreError> {
    let fits = !name.is_empty()
        && name.len() <= MAX_NAME
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && name.starts_with(|c: char| c.is_ascii_alphanumeric());
    if fits {
        Ok(())
    } else {
        Err(StoreError::Invalid(format!(
            "A worker's name is 1 to {MAX_NAME} letters, digits, `-`, `_` or `.`, and starts with a letter or a digit."
        )))
    }
}

/// ワーカーを登録して、そのトークンを返す。トークンは、ここでしか分からない（DB にはハッシュだけを置く）。
/// 最初の 1 台は、既定のワーカーになる。
pub fn add(conn: &Connection, name: &str) -> Result<(Worker, String), StoreError> {
    let name = name.trim();
    valid_name(name)?;
    if by_name(conn, name)?.is_some() {
        return Err(StoreError::Invalid(format!("There is already a worker called `{name}`.")));
    }
    let token = new_token("gtw").map_err(StoreError::Invalid)?;
    let first = default(conn)?.is_none();
    conn.execute("INSERT INTO workers (name, token_hash, is_default) VALUES (?1, ?2, ?3)", (name, hash(&token), first))?;
    let worker = get(conn, conn.last_insert_rowid())?.expect("just inserted");
    Ok((worker, token))
}

/// トークンを作り直す。前のトークンは使えなくなる。
pub fn renew_token(conn: &Connection, id: i64) -> Result<String, StoreError> {
    let token = new_token("gtw").map_err(StoreError::Invalid)?;
    conn.execute("UPDATE workers SET token_hash = ?2 WHERE id = ?1", (id, hash(&token)))?;
    Ok(token)
}

/// 既定のワーカーを替える。
pub fn set_default(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("UPDATE workers SET is_default = 0 WHERE is_default = 1", [])?;
    tx.execute("UPDATE workers SET is_default = 1 WHERE id = ?1", [id])?;
    tx.commit()
}

/// そのワーカーを名指しで選んでいるグループとリポジトリのパス。
pub fn chosen_by(conn: &Connection, id: i64) -> rusqlite::Result<(Vec<String>, Vec<String>)> {
    let paths = |sql: &str| -> rusqlite::Result<Vec<String>> { conn.prepare(sql)?.query_map([id], |row| row.get(0))?.collect() };
    Ok((
        paths("SELECT full_path FROM groups WHERE worker_id = ?1 ORDER BY full_path")?,
        paths("SELECT full_path FROM repositories WHERE worker_id = ?1 ORDER BY full_path")?,
    ))
}

/// ワーカーを削除する。
///
/// グループやリポジトリで選ばれているワーカーと、既定のワーカーは、そのままでは消せない（依頼を任せる先が
/// 無いリポジトリを作らないため）。`replacement` があれば、そこへ付け替えてから消す。ほかにワーカーが
/// 無く、どこでも名指しされていなければ、最後の 1 台として消せる。
pub fn remove(conn: &Connection, id: i64, replacement: Option<i64>) -> Result<(), StoreError> {
    let Some(worker) = get(conn, id)? else {
        return Ok(());
    };
    let (groups, repos) = chosen_by(conn, id)?;
    let others: i64 = conn.query_row("SELECT COUNT(*) FROM workers WHERE id <> ?1", [id], |row| row.get(0))?;
    let needs_replacement = !groups.is_empty() || !repos.is_empty() || (worker.is_default && others > 0);
    let tx = conn.unchecked_transaction()?;
    if needs_replacement {
        let target = match replacement {
            Some(target) if target != id && get(conn, target)?.is_some() => target,
            _ => {
                let mut why = Vec::new();
                if worker.is_default {
                    why.push("it is the default worker".to_string());
                }
                if !groups.is_empty() || !repos.is_empty() {
                    why.push(format!("{} group(s) and {} repositor{} are set to it", groups.len(), repos.len(), if repos.len() == 1 { "y" } else { "ies" }));
                }
                return Err(StoreError::Invalid(format!(
                    "`{}` cannot be removed as it is: {}. Choose the worker that takes its place.",
                    worker.name,
                    why.join(", and ")
                )));
            }
        };
        tx.execute("UPDATE groups SET worker_id = ?2 WHERE worker_id = ?1", (id, target))?;
        tx.execute("UPDATE repositories SET worker_id = ?2 WHERE worker_id = ?1", (id, target))?;
        if worker.is_default {
            tx.execute("UPDATE workers SET is_default = 0 WHERE id = ?1", [id])?;
            tx.execute("UPDATE workers SET is_default = 1 WHERE id = ?1", [target])?;
        }
    }
    // 渡してあった依頼は、もう返ってこない。
    let gone = format!("The worker `{}` was removed while it was working on this.", worker.name);
    tx.execute(
        "UPDATE agent_jobs SET state = 'error', error = ?2, finished_at = unixepoch(), token_hash = NULL \
          WHERE worker_id = ?1 AND state = 'running'",
        (id, &gone),
    )?;
    tx.execute(
        "UPDATE setup_jobs SET state = 'error', error = ?2, finished_at = unixepoch(), token_hash = NULL \
          WHERE worker_id = ?1 AND state = 'running'",
        (id, &gone),
    )?;
    tx.execute("DELETE FROM workers WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(())
}

/// ワーカーが起動を知らせてきた。
pub fn hello(conn: &Connection, id: i64, version: &str, hostname: &str, os: &str, jobs_limit: usize, status: Option<&str>) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE workers SET version = ?2, hostname = ?3, os = ?4, jobs_limit = ?5, status = COALESCE(?6, status), \
                started_at = unixepoch(), last_seen_at = unixepoch() WHERE id = ?1",
        (id, version, hostname, os, jobs_limit.max(1) as i64, status),
    )?;
    Ok(())
}

/// ワーカーが何か言ってきた。
pub fn seen(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute("UPDATE workers SET last_seen_at = unixepoch() WHERE id = ?1", [id])?;
    Ok(())
}

/// ワーカーが、止まると知らせてきた。すぐに「接続していない」扱いにする。
pub fn left(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute("UPDATE workers SET last_seen_at = unixepoch() - ?2 WHERE id = ?1", (id, SILENT_AFTER_SECS))?;
    Ok(())
}

/// ワーカーが CLI の状態を報告してきた。
pub fn set_status(conn: &Connection, id: i64, status: &str) -> rusqlite::Result<()> {
    conn.execute("UPDATE workers SET status = ?2, last_seen_at = unixepoch() WHERE id = ?1", (id, status))?;
    Ok(())
}

/// 任せるワーカーが、どこで決まったか。
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// そのリポジトリ（グループ）自身の設定。
    Own,
    /// 上のグループの設定。
    Group(String),
    /// 既定のワーカー。
    Default,
}

impl Source {
    /// 画面に出す説明。自分の設定なら空。
    pub fn label(&self) -> String {
        match self {
            Source::Own => String::new(),
            Source::Group(path) => format!("from the group {path}"),
            Source::Default => "the default worker".to_string(),
        }
    }
}

/// グループから上へたどって、最初に見つかった設定。無ければ既定のワーカー。
fn inherited(conn: &Connection, mut group: Option<i64>, own: bool) -> rusqlite::Result<Option<(Worker, Source)>> {
    let mut first = own;
    while let Some(id) = group {
        let (worker, parent, path): (Option<i64>, Option<i64>, String) =
            conn.query_row("SELECT worker_id, parent_id, full_path FROM groups WHERE id = ?1", [id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        if let Some(worker) = worker.map(|worker| get(conn, worker)).transpose()?.flatten() {
            return Ok(Some((worker, if first { Source::Own } else { Source::Group(path) })));
        }
        first = false;
        group = parent;
    }
    Ok(default(conn)?.map(|worker| (worker, Source::Default)))
}

/// リポジトリの依頼を任せるワーカー。ワーカーが 1 台も無ければ `None`。
pub fn of_repo(conn: &Connection, repo_id: i64) -> rusqlite::Result<Option<(Worker, Source)>> {
    let found: Option<(Option<i64>, i64)> =
        conn.query_row("SELECT worker_id, group_id FROM repositories WHERE id = ?1", [repo_id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    let Some((own, group)) = found else {
        return Ok(None);
    };
    if let Some(worker) = own.map(|worker| get(conn, worker)).transpose()?.flatten() {
        return Ok(Some((worker, Source::Own)));
    }
    inherited(conn, Some(group), false)
}

/// グループの依頼（グループの issue）を任せるワーカー。
pub fn of_group(conn: &Connection, group_id: i64) -> rusqlite::Result<Option<(Worker, Source)>> {
    inherited(conn, Some(group_id), true)
}

/// リポジトリ自身の設定（引き継ぎではないもの）。
pub fn own_of_repo(conn: &Connection, repo_id: i64) -> rusqlite::Result<Option<i64>> {
    conn.query_row("SELECT worker_id FROM repositories WHERE id = ?1", [repo_id], |row| row.get(0)).optional().map(Option::flatten)
}

pub fn own_of_group(conn: &Connection, group_id: i64) -> rusqlite::Result<Option<i64>> {
    conn.query_row("SELECT worker_id FROM groups WHERE id = ?1", [group_id], |row| row.get(0)).optional().map(Option::flatten)
}

/// リポジトリで、任せるワーカーを選ぶ。`None` なら、上から引き継ぐ。
pub fn choose_for_repo(conn: &Connection, repo_id: i64, worker: Option<i64>) -> rusqlite::Result<()> {
    conn.execute("UPDATE repositories SET worker_id = ?2 WHERE id = ?1", (repo_id, worker))?;
    Ok(())
}

pub fn choose_for_group(conn: &Connection, group_id: i64, worker: Option<i64>) -> rusqlite::Result<()> {
    conn.execute("UPDATE groups SET worker_id = ?2 WHERE id = ?1", (group_id, worker))?;
    Ok(())
}

/// そのワーカーに任されている（引き継ぎも含めて、そこに決まる）リポジトリのパス。
pub fn repos_of(conn: &Connection, id: i64) -> rusqlite::Result<Vec<String>> {
    let mut found = Vec::new();
    for repo in crate::model::all_repos(conn)? {
        if of_repo(conn, repo.id)?.is_some_and(|(worker, _)| worker.id == id) {
            found.push(repo.full_path);
        }
    }
    Ok(found)
}

/// このワーカーで `agent` に使わせるモデルの系統。決めていなければ `None`（エージェントの既定: [`crate::models::default_family`]）。
pub fn model_of(conn: &Connection, id: i64, agent: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT family FROM worker_models WHERE worker_id = ?1 AND agent = ?2", params![id, agent], |row| row.get(0))
        .optional()
}

/// このワーカーで `agent` に使わせるモデルを決める。`None` か空なら、元々の既定に戻す。
/// そのエージェントに無い系統は断る。
pub fn set_model(conn: &Connection, id: i64, agent: &str, family: Option<&str>) -> Result<(), StoreError> {
    let family = family.map(str::trim).filter(|family| !family.is_empty());
    match family {
        None => {
            conn.execute("DELETE FROM worker_models WHERE worker_id = ?1 AND agent = ?2", params![id, agent])?;
        }
        Some(family) => {
            let Some(known) = crate::models::families(agent).iter().find(|known| known.eq_ignore_ascii_case(family)) else {
                return Err(StoreError::Invalid(format!("'{family}' is not a model of {agent}.")));
            };
            conn.execute(
                "INSERT INTO worker_models (worker_id, agent, family) VALUES (?1, ?2, ?3) \
                 ON CONFLICT (worker_id, agent) DO UPDATE SET family = excluded.family",
                params![id, agent, known],
            )?;
        }
    }
    Ok(())
}

/// いまの時刻（テストで差し替えないので、そのまま）。
pub fn now() -> i64 {
    timefmt::now()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> Connection {
        let conn = crate::db::open_in_memory();
        conn.execute_batch(
            "INSERT INTO groups (id, slug, full_path, name) VALUES (1, 'acme', 'acme', 'acme');
             INSERT INTO groups (id, parent_id, slug, full_path, name) VALUES (2, 1, 'tools', 'acme/tools', 'tools');
             INSERT INTO repositories (id, group_id, slug, full_path, default_branch) VALUES (1, 1, 'cli', 'acme/cli', 'main');
             INSERT INTO repositories (id, group_id, slug, full_path, default_branch) VALUES (2, 2, 'api', 'acme/tools/api', 'main');",
        )
        .unwrap();
        conn
    }

    #[test]
    fn a_worker_has_its_own_model_for_each_agent() {
        let conn = setup();
        let (mac, _) = add(&conn, "mac").unwrap();
        let (other, _) = add(&conn, "box").unwrap();
        assert_eq!(model_of(&conn, mac.id, "claude").unwrap(), None);
        set_model(&conn, mac.id, "claude", Some(" Sonnet ")).unwrap();
        set_model(&conn, mac.id, "codex", Some("luna")).unwrap();
        assert_eq!(model_of(&conn, mac.id, "claude").unwrap().as_deref(), Some("sonnet"));
        assert_eq!(model_of(&conn, mac.id, "codex").unwrap().as_deref(), Some("luna"));
        // ほかのワーカーには及ばない。
        assert_eq!(model_of(&conn, other.id, "claude").unwrap(), None);
        // そのエージェントに無い系統は断り、いまの設定はそのまま。
        assert!(matches!(set_model(&conn, mac.id, "claude", Some("luna")), Err(StoreError::Invalid(message)) if message.contains("not a model of claude")));
        assert_eq!(model_of(&conn, mac.id, "claude").unwrap().as_deref(), Some("sonnet"));
        set_model(&conn, mac.id, "claude", Some("haiku")).unwrap();
        assert_eq!(model_of(&conn, mac.id, "claude").unwrap().as_deref(), Some("haiku"));
        // 空にすると、元々の既定に戻る。
        set_model(&conn, mac.id, "claude", Some("")).unwrap();
        assert_eq!(model_of(&conn, mac.id, "claude").unwrap(), None);
        // ワーカーを消すと、設定も消える。
        remove(&conn, other.id, None).unwrap();
        remove(&conn, mac.id, None).unwrap();
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM worker_models", [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn every_repository_is_handled_by_exactly_one_worker() {
        let conn = setup();
        // ワーカーが無ければ、任せる先も無い。
        assert_eq!(of_repo(&conn, 1).unwrap(), None);
        let (first, token) = add(&conn, "mac").unwrap();
        assert!(first.is_default && token.starts_with("gtw_"));
        let (second, _) = add(&conn, "box").unwrap();
        assert!(!second.is_default);
        // 何も選んでいなければ、既定のワーカー。
        assert_eq!(of_repo(&conn, 2).unwrap().unwrap(), (first.clone(), Source::Default));
        // グループで選ぶと、その下のリポジトリが引き継ぐ。上のグループより、近いグループが勝つ。
        choose_for_group(&conn, 1, Some(second.id)).unwrap();
        assert_eq!(of_repo(&conn, 1).unwrap().unwrap().1, Source::Group("acme".to_string()));
        assert_eq!(of_repo(&conn, 2).unwrap().unwrap().0.id, second.id);
        choose_for_group(&conn, 2, Some(first.id)).unwrap();
        assert_eq!(of_repo(&conn, 2).unwrap().unwrap(), (get(&conn, first.id).unwrap().unwrap(), Source::Group("acme/tools".to_string())));
        assert_eq!(of_group(&conn, 2).unwrap().unwrap().1, Source::Own);
        // リポジトリで選ぶと、それが勝つ。
        choose_for_repo(&conn, 2, Some(second.id)).unwrap();
        assert_eq!(of_repo(&conn, 2).unwrap().unwrap().1, Source::Own);
        assert_eq!(repos_of(&conn, second.id).unwrap(), ["acme/cli", "acme/tools/api"]);
    }

    #[test]
    fn a_token_names_its_worker_and_only_the_hash_is_kept() {
        let conn = setup();
        let (worker, token) = add(&conn, "mac").unwrap();
        assert_eq!(by_token(&conn, &token).unwrap().unwrap().id, worker.id);
        assert_eq!(by_token(&conn, "gtw_wrong").unwrap(), None);
        let stored: String = conn.query_row("SELECT token_hash FROM workers", [], |row| row.get(0)).unwrap();
        assert!(!stored.contains(&token) && stored.len() == 64);
        // 作り直すと、前のトークンは使えない。
        let renewed = renew_token(&conn, worker.id).unwrap();
        assert_eq!(by_token(&conn, &token).unwrap(), None);
        assert_eq!(by_token(&conn, &renewed).unwrap().unwrap().id, worker.id);
        assert!(matches!(add(&conn, "mac"), Err(StoreError::Invalid(_))));
        assert!(matches!(add(&conn, "has space"), Err(StoreError::Invalid(_))));
    }

    #[test]
    fn a_worker_in_use_is_removed_only_with_a_replacement() {
        let conn = setup();
        let (first, _) = add(&conn, "mac").unwrap();
        let (second, _) = add(&conn, "box").unwrap();
        choose_for_repo(&conn, 1, Some(second.id)).unwrap();
        // 選ばれているワーカーと、既定のワーカーは、付け替え先が要る。
        assert!(matches!(remove(&conn, second.id, None), Err(StoreError::Invalid(_))));
        assert!(matches!(remove(&conn, first.id, None), Err(StoreError::Invalid(_))));
        remove(&conn, first.id, Some(second.id)).unwrap();
        assert!(default(&conn).unwrap().unwrap().id == second.id);
        // 最後の 1 台は、どこでも名指しされていなければ消せる。
        assert!(matches!(remove(&conn, second.id, None), Err(StoreError::Invalid(_))));
        choose_for_repo(&conn, 1, None).unwrap();
        remove(&conn, second.id, None).unwrap();
        assert_eq!(list(&conn).unwrap(), []);
    }

    #[test]
    fn a_worker_that_keeps_quiet_counts_as_stopped() {
        let conn = setup();
        let (worker, _) = add(&conn, "mac").unwrap();
        assert!(!worker.online(now()));
        hello(&conn, worker.id, "0.1.0", "host", "linux", 3, Some("{}")).unwrap();
        let worker = get(&conn, worker.id).unwrap().unwrap();
        assert!(worker.online(now()) && worker.jobs_limit == 3);
        assert!(!worker.online(now() + SILENT_AFTER_SECS + 1));
    }
}
