//! リポジトリの環境づくり: ビルドやテストに要るものを、ワーカーのコンテナに入れるスクリプト。
//!
//! エージェントにリポジトリを読ませて、スクリプトを提案させる。利用者が中身を見て（直して）許可すると、
//! そのリポジトリを担当するワーカーのコンテナの中で流れる。許可したスクリプトは覚えておき、新しい
//! コンテナでは、そのリポジトリの最初の依頼の前に流し直す（イメージを更新すると、入れたものは消える）。
//!
//! スクリプトは、コンテナの中で、ネットワークに出られる状態で、root にもなれる形で動く。止められるのは
//! 許可の一手だけなので、許可していないものは決して流さない。

use rusqlite::{Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::model::{Repo, StoreError};

/// スクリプトの長さの上限。
pub const MAX_SCRIPT: usize = 64 * 1024;

/// 覚えておく出力の長さの上限（末尾を残す）。
pub const MAX_OUTPUT: usize = 48 * 1024;

/// 実行の制限時間。
pub const TIMEOUT_SECS: u64 = 30 * 60;

/// エージェントが提案して、まだ許可されていないスクリプト。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub script: String,
    /// 何を入れるのか、なぜ要るのかの説明。
    #[serde(default)]
    pub note: String,
    /// 提案したアカウントの名前。
    #[serde(default)]
    pub agent: String,
}

/// 提案か実行の依頼。
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: i64,
    pub repo_id: i64,
    /// "propose" / "run"
    pub kind: String,
    /// 提案を書くアカウントの名前と表示名（run では空）。
    pub agent: String,
    pub display_name: String,
    pub script: Option<String>,
    /// "queued" / "running" / "done" / "error"
    pub state: String,
    pub error: Option<String>,
    pub exit_code: Option<i64>,
    pub output: Option<String>,
    pub created_at: i64,
    pub finished_at: Option<i64>,
}

impl Job {
    pub fn pending(&self) -> bool {
        matches!(self.state.as_str(), "queued" | "running")
    }
}

const JOB: &str = "SELECT j.id, j.repo_id, j.kind, COALESCE(u.name, ''), COALESCE(u.display_name, ''), j.script, j.state, j.error, \
                          j.exit_code, j.output, j.created_at, j.finished_at \
                     FROM setup_jobs j LEFT JOIN users u ON u.id = j.user_id";

fn job_from_row(row: &Row) -> rusqlite::Result<Job> {
    Ok(Job {
        id: row.get(0)?,
        repo_id: row.get(1)?,
        kind: row.get(2)?,
        agent: row.get(3)?,
        display_name: row.get(4)?,
        script: row.get(5)?,
        state: row.get(6)?,
        error: row.get(7)?,
        exit_code: row.get(8)?,
        output: row.get(9)?,
        created_at: row.get(10)?,
        finished_at: row.get(11)?,
    })
}

pub fn job(conn: &Connection, id: i64) -> rusqlite::Result<Option<Job>> {
    conn.query_row(&format!("{JOB} WHERE j.id = ?1"), [id], job_from_row).optional()
}

/// そのリポジトリの、いちばん新しい依頼。
pub fn latest_job(conn: &Connection, repo_id: i64) -> rusqlite::Result<Option<Job>> {
    conn.query_row(&format!("{JOB} WHERE j.repo_id = ?1 ORDER BY j.id DESC LIMIT 1"), [repo_id], job_from_row).optional()
}

/// 許可してあるスクリプト。無ければ `None`。
pub fn script(conn: &Connection, repo_id: i64) -> rusqlite::Result<Option<String>> {
    let found: Option<Option<String>> = conn.query_row("SELECT setup_script FROM repositories WHERE id = ?1", [repo_id], |row| row.get(0)).optional()?;
    Ok(found.flatten().filter(|script| !script.trim().is_empty()))
}

/// まだ許可されていない提案。
pub fn proposal(conn: &Connection, repo_id: i64) -> rusqlite::Result<Option<Proposal>> {
    let found: Option<Option<String>> = conn.query_row("SELECT setup_proposal FROM repositories WHERE id = ?1", [repo_id], |row| row.get(0)).optional()?;
    Ok(found.flatten().and_then(|text| serde_json::from_str(&text).ok()))
}

fn busy(conn: &Connection, repo_id: i64) -> Result<(), StoreError> {
    match latest_job(conn, repo_id)?.filter(Job::pending) {
        Some(job) if job.kind == "run" => Err(StoreError::Invalid("The setup script of this repository is still running. Wait until it has finished.".to_string())),
        Some(_) => Err(StoreError::Invalid("A setup script is already being proposed for this repository. Wait until it has arrived.".to_string())),
        None => Ok(()),
    }
}

/// エージェントに、スクリプトの提案を頼む。`agent` は AI のアカウントの名前。
pub fn request_proposal(conn: &Connection, repo_id: i64, agent: &str) -> Result<i64, StoreError> {
    busy(conn, repo_id)?;
    let user: Option<i64> = conn.query_row("SELECT id FROM users WHERE name = ?1 AND kind = 'ai'", [agent], |row| row.get(0)).optional()?;
    let user = user.ok_or_else(|| StoreError::Invalid(format!("There is no agent called `{agent}`.")))?;
    conn.execute("INSERT INTO setup_jobs (repo_id, kind, user_id) VALUES (?1, 'propose', ?2)", (repo_id, user))?;
    Ok(conn.last_insert_rowid())
}

fn clean(script: &str) -> Result<String, StoreError> {
    let script = script.replace("\r\n", "\n");
    let script = script.trim();
    if script.is_empty() {
        return Err(StoreError::Invalid("The script is empty.".to_string()));
    }
    if script.len() > MAX_SCRIPT {
        return Err(StoreError::Invalid(format!("The script is too long (the limit is {} KB).", MAX_SCRIPT / 1024)));
    }
    Ok(format!("{script}\n"))
}

/// スクリプトを許可して、実行を頼む。許可したものは、そのリポジトリのスクリプトとして覚える（提案は片付く）。
pub fn approve_and_run(conn: &Connection, repo_id: i64, script: &str) -> Result<i64, StoreError> {
    busy(conn, repo_id)?;
    let script = clean(script)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute("UPDATE repositories SET setup_script = ?2, setup_proposal = NULL WHERE id = ?1", (repo_id, &script))?;
    tx.execute("INSERT INTO setup_jobs (repo_id, kind, script) VALUES (?1, 'run', ?2)", (repo_id, &script))?;
    let id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(id)
}

/// 提案を捨てる。許可してあるスクリプトは、そのまま。
pub fn discard_proposal(conn: &Connection, repo_id: i64) -> rusqlite::Result<()> {
    conn.execute("UPDATE repositories SET setup_proposal = NULL WHERE id = ?1", [repo_id])?;
    Ok(())
}

/// 許可してあるスクリプトを外す。これ以降、新しいコンテナで流し直さない（入れたものは、そのコンテナに残る）。
pub fn remove_script(conn: &Connection, repo_id: i64) -> Result<(), StoreError> {
    busy(conn, repo_id)?;
    conn.execute("UPDATE repositories SET setup_script = NULL WHERE id = ?1", [repo_id])?;
    Ok(())
}

/// 処理待ちの依頼を、古い順に。
pub fn queued(conn: &Connection) -> rusqlite::Result<Vec<i64>> {
    conn.prepare("SELECT id FROM setup_jobs WHERE state = 'queued' ORDER BY id")?.query_map([], |row| row.get(0))?.collect()
}

/// `queued` の依頼を `running` にする。もう `queued` でなければ `false`。
pub fn claim(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    let changed = conn.execute("UPDATE setup_jobs SET state = 'running', started_at = unixepoch() WHERE id = ?1 AND state = 'queued'", [id])?;
    Ok(changed == 1)
}

pub fn fail(conn: &Connection, id: i64, error: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE setup_jobs SET state = 'error', error = ?2, finished_at = unixepoch() WHERE id = ?1 AND state IN ('queued', 'running')",
        (id, error),
    )?;
    Ok(())
}

/// 出力の末尾を残す。
fn tail(output: &str) -> String {
    if output.len() <= MAX_OUTPUT {
        return output.to_string();
    }
    let mut start = output.len() - MAX_OUTPUT;
    while !output.is_char_boundary(start) {
        start += 1;
    }
    format!("(the beginning is left out)\n{}", &output[start..])
}

/// エージェントの回答（JSON）から、提案を読む。
pub fn parse_proposal(answer: &str, agent: &str) -> Option<Proposal> {
    let (start, end) = (answer.find('{')?, answer.rfind('}')?);
    let value: serde_json::Value = serde_json::from_str(answer.get(start..=end)?).ok()?;
    let text = |key: &str| value.get(key).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let script = text("script");
    (!script.is_empty() || !text("note").is_empty()).then(|| Proposal { script, note: text("note"), agent: agent.to_string() })
}

/// 提案を受け取って、依頼を `done` にする。提案は、許可を待つものとしてリポジトリに置く。
pub fn complete_proposal(conn: &Connection, job: &Job, answer: &str) -> Result<(), StoreError> {
    let proposal = parse_proposal(answer, &job.agent).ok_or_else(|| {
        StoreError::Invalid(format!("The agent did not answer with a script in the form that was asked for. It said:\n\n{}", answer.trim()))
    })?;
    let proposal = match clean(&proposal.script) {
        Ok(script) => Proposal { script, ..proposal },
        // 何も要らない、という答え。説明だけを見せる。
        Err(_) if proposal.script.is_empty() => proposal,
        Err(error) => return Err(error),
    };
    let tx = conn.unchecked_transaction()?;
    tx.execute("UPDATE repositories SET setup_proposal = ?2 WHERE id = ?1", (job.repo_id, serde_json::to_string(&proposal).unwrap_or_default()))?;
    tx.execute("UPDATE setup_jobs SET state = 'done', finished_at = unixepoch(), error = NULL WHERE id = ?1 AND state = 'running'", [job.id])?;
    tx.commit()?;
    Ok(())
}

/// 実行の結果を記録する。終了コードが 0 でなければ `error`。
pub fn complete_run(conn: &Connection, job: &Job, exit_code: Option<i64>, output: &str) -> rusqlite::Result<()> {
    let (state, error) = match exit_code {
        Some(0) => ("done", None),
        Some(code) => ("error", Some(format!("The script ended with exit code {code}."))),
        None => ("error", Some("The script did not finish.".to_string())),
    };
    conn.execute(
        "UPDATE setup_jobs SET state = ?2, error = ?3, exit_code = ?4, output = ?5, finished_at = unixepoch() WHERE id = ?1 AND state = 'running'",
        (job.id, state, error, exit_code, tail(output)),
    )?;
    Ok(())
}

/// スクリプトを提案させる質問文。
pub fn prompt(repo: &Repo, current: Option<&str>) -> String {
    let mut text = format!(
        "You prepare the environment that the repository `{path}` needs. Your working directory is a checkout of it, at \
         its default branch `{branch}`. You are inside a Docker container (Debian) that runs coding agents for this \
         repository: they will build it, run its tests and start it here, and so far the container only has git, curl, \
         Node.js with npm, and the GitHub CLI.\n\n\
         Read the repository (manifests, lock files, version files such as `.tool-versions` or `rust-toolchain`, CI \
         configuration, the README) and work out what has to be installed so that it can be built and tested: language \
         toolchains at the versions the project asks for, system packages, and the project's own dependencies when \
         fetching them once makes later work faster. You may run commands to look around (for example to see what is \
         already installed), but do not install or change anything yourself: you only write the script, and a person \
         decides whether it runs.\n\n\
         # The script\n\n\
         - It is run with `bash`, in a checkout of the repository, as the user `worker`, who may use `sudo` without a \
         password. Use `sudo apt-get update` and `sudo apt-get install -y --no-install-recommends ...` for system packages.\n\
         - Nobody can answer prompts: make every command non-interactive (`-y`, `DEBIAN_FRONTEND=noninteractive`).\n\
         - Start with `set -euo pipefail`. It must be safe to run again: it is run once more whenever the container is \
         replaced, and what is in the home directory (`/home/worker`) is still there then, while system packages are gone.\n\
         - Shell profiles are not read when the agents run. These directories are on their `PATH`: `~/.cargo/bin`, \
         `~/.local/bin`, `~/go/bin`, `/usr/local/go/bin`, `/usr/local/bin`. Put tools where they are found from there \
         (symlink into `~/.local/bin` when an installer puts them elsewhere).\n\
         - Install only what this repository needs. Prefer the official installer of a toolchain (rustup, for example) or \
         the distribution's package; say where each thing comes from in a comment.\n\
         - End by printing the versions of what you installed, so that the output shows it worked.\n\n",
        path = repo.full_path,
        branch = repo.default_branch,
    );
    if let Some(current) = current.filter(|script| !script.trim().is_empty()) {
        text.push_str("# Current script\n\nThis is the script in use now. Start from it, and keep what is still right.\n\n```bash\n");
        text.push_str(current.trim());
        text.push_str("\n```\n\n");
    }
    text.push_str(
        "# Output\n\n\
         Your final message must be one JSON object and nothing else (no text around it, no code fence), in this shape:\n\n\
         {\"note\": \"...\", \"script\": \"...\"}\n\n\
         - `note`: Markdown, short. What the script installs and why the repository needs it, what you were not sure \
         about, and anything the person should check before running it. Write it in the language the repository's \
         README is written in.\n\
         - `script`: the whole script. If nothing needs to be installed, make it an empty string and say so in the note.\n",
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> Connection {
        let conn = crate::db::open_in_memory();
        conn.execute_batch(
            "INSERT INTO groups (id, slug, full_path, name) VALUES (1, 'acme', 'acme', 'acme');
             INSERT INTO repositories (id, group_id, slug, full_path, default_branch) VALUES (1, 1, 'cli', 'acme/cli', 'main');",
        )
        .unwrap();
        crate::users::create(&conn, "claude", "Claude", "ai").unwrap();
        conn
    }

    #[test]
    fn a_script_runs_only_after_it_is_approved() {
        let conn = setup();
        assert_eq!((script(&conn, 1).unwrap(), proposal(&conn, 1).unwrap()), (None, None));
        // 提案を頼む。届くまで、同じリポジトリでは次を頼めない。
        let id = request_proposal(&conn, 1, "claude").unwrap();
        assert!(matches!(request_proposal(&conn, 1, "claude"), Err(StoreError::Invalid(_))));
        assert!(matches!(request_proposal(&conn, 1, "nobody"), Err(StoreError::Invalid(_))));
        assert!(claim(&conn, id).unwrap() && !claim(&conn, id).unwrap());
        let asked = job(&conn, id).unwrap().unwrap();
        // 前後に文が付いていても、JSON を拾う。
        complete_proposal(&conn, &asked, "Here:\n{\"note\": \"Rust が要ります。\", \"script\": \"set -euo pipefail\\r\\ncurl -sSf https://sh.rustup.rs | sh -s -- -y\"}").unwrap();
        let proposed = proposal(&conn, 1).unwrap().unwrap();
        assert_eq!((proposed.note.as_str(), proposed.agent.as_str()), ("Rust が要ります。", "claude"));
        assert_eq!(proposed.script, "set -euo pipefail\ncurl -sSf https://sh.rustup.rs | sh -s -- -y\n");
        // 提案は、まだ許可されたスクリプトではない。
        assert_eq!(script(&conn, 1).unwrap(), None);

        // 直して許可すると、それがスクリプトになり、実行の依頼が積まれる。
        let run = approve_and_run(&conn, 1, "set -euo pipefail\necho ok").unwrap();
        assert_eq!(script(&conn, 1).unwrap().as_deref(), Some("set -euo pipefail\necho ok\n"));
        assert_eq!(proposal(&conn, 1).unwrap(), None);
        assert!(matches!(approve_and_run(&conn, 1, "echo again"), Err(StoreError::Invalid(_))));
        assert!(claim(&conn, run).unwrap());
        let running = job(&conn, run).unwrap().unwrap();
        assert_eq!(running.script.as_deref(), Some("set -euo pipefail\necho ok\n"));
        complete_run(&conn, &running, Some(0), "ok\n").unwrap();
        let done = latest_job(&conn, 1).unwrap().unwrap();
        assert_eq!((done.state.as_str(), done.exit_code, done.output.as_deref()), ("done", Some(0), Some("ok\n")));

        // 失敗した実行は、出力と一緒に error になる。スクリプトは、許可されたまま残る。
        let again = approve_and_run(&conn, 1, "exit 3").unwrap();
        claim(&conn, again).unwrap();
        complete_run(&conn, &job(&conn, again).unwrap().unwrap(), Some(3), "boom").unwrap();
        let failed = latest_job(&conn, 1).unwrap().unwrap();
        assert_eq!((failed.state.as_str(), failed.error.as_deref()), ("error", Some("The script ended with exit code 3.")));
        remove_script(&conn, 1).unwrap();
        assert_eq!(script(&conn, 1).unwrap(), None);
    }

    #[test]
    fn an_answer_without_a_script_is_not_a_proposal() {
        let conn = setup();
        let id = request_proposal(&conn, 1, "claude").unwrap();
        claim(&conn, id).unwrap();
        let asked = job(&conn, id).unwrap().unwrap();
        assert!(matches!(complete_proposal(&conn, &asked, "I could not work it out."), Err(StoreError::Invalid(_))));
        // 何も要らない、という答えは、説明だけの提案になる。
        complete_proposal(&conn, &asked, "{\"note\": \"Nothing is needed.\", \"script\": \"\"}").unwrap();
        assert_eq!(proposal(&conn, 1).unwrap().unwrap().script, "");
        assert!(matches!(approve_and_run(&conn, 1, "  \n"), Err(StoreError::Invalid(_))));
        assert_eq!(tail(&"x".repeat(MAX_OUTPUT + 10)).len(), MAX_OUTPUT + "(the beginning is left out)\n".len());
    }
}
