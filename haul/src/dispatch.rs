//! エージェントへの依頼を、ワーカーに渡して、結果を受け取る。
//!
//! ワーカーは DB を開かない。サーバーが、始めてよい依頼を選んで確保し（[`next_for`]）、処理に要るものを
//! 全部まとめて渡す（[`JobSpec`]）。ワーカーが返した結果（[`JobResult`]）を、サーバーが DB に書く
//! （[`complete`]）。
//!
//! どの依頼をどのワーカーに渡すかは、依頼の持ち主（リポジトリかグループ）の設定で 1 台に決まる
//! （[`crate::workers`]）。そのワーカーが止まっていれば、依頼は処理待ちのまま残る。

use rusqlite::{Connection, OptionalExtension, params};

use crate::agents::{self, Claimed};
use crate::config::Config;
use crate::discuss::Subject;
use crate::model::{self, Repo, StoreError};
use crate::prompts;
use crate::protocol::{self, AnswerShape, JobResult, JobSpec, LocalNotes, RepoSpec, RunSpec, SetupSpec, TargetSpec, Work};
use crate::tracker::Owner;
use crate::workers::{self, Worker};
use crate::{setups, users};

type Result<T = ()> = std::result::Result<T, String>;

fn db(e: rusqlite::Error) -> String {
    e.to_string()
}

fn store(e: StoreError) -> String {
    match e {
        StoreError::Invalid(message) => message,
        StoreError::Db(e) => format!("The answer could not be saved: {e}"),
    }
}

/// 依頼の持ち主。任せるワーカーは、ここから決まる。
fn owner_of_agent_job(conn: &Connection, job_id: i64) -> rusqlite::Result<Option<Owner>> {
    let found: Option<(Option<i64>, Option<i64>, Option<i64>)> = conn
        .query_row(
            "SELECT p.repo_id, i.repo_id, i.group_id FROM agent_jobs j \
               JOIN notes n ON n.id = j.note_id JOIN discussions d ON d.id = n.discussion_id \
               LEFT JOIN pulls p ON p.id = d.pull_id LEFT JOIN issues i ON i.id = d.issue_id WHERE j.id = ?1",
            [job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    Ok(found.and_then(|(pull_repo, issue_repo, group)| match (pull_repo.or(issue_repo), group) {
        (Some(repo), _) => Some(Owner::Repo(repo)),
        (None, Some(group)) => Some(Owner::Group(group)),
        (None, None) => None,
    }))
}

fn worker_of(conn: &Connection, owner: Option<Owner>) -> rusqlite::Result<Option<Worker>> {
    Ok(match owner {
        Some(Owner::Repo(id)) => workers::of_repo(conn, id)?,
        Some(Owner::Group(id)) => workers::of_group(conn, id)?,
        None => None,
    }
    .map(|(worker, _)| worker))
}

/// スレッドのコメントからの依頼を任せるワーカー。
pub fn worker_of_agent_job(conn: &Connection, job_id: i64) -> rusqlite::Result<Option<Worker>> {
    worker_of(conn, owner_of_agent_job(conn, job_id)?)
}

/// 処理待ちの依頼が、なぜ始まらないか。ワーカーの側に理由があるときだけ返す（順番待ちは `None`）。
pub fn waiting_reason(worker: Option<&Worker>, now: i64) -> Option<String> {
    match worker {
        None => Some("No worker is registered. Add one in Settings → Workers.".to_string()),
        Some(worker) if !worker.online(now) => Some(format!("The worker `{}` is not connected.", worker.name)),
        Some(_) => None,
    }
}

/// そのワーカーが、いま実行中のジョブの数（質問と、環境づくりの合計）。
pub fn running_on(conn: &Connection, worker_id: i64) -> rusqlite::Result<usize> {
    let count: i64 = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM agent_jobs WHERE worker_id = ?1 AND state = 'running') \
              + (SELECT COUNT(*) FROM setup_jobs WHERE worker_id = ?1 AND state = 'running')",
        [worker_id],
        |row| row.get(0),
    )?;
    Ok(count.max(0) as usize)
}

/// そのワーカーに渡してよい依頼を 1 件選び、確保して、渡すものをまとめる。無ければ `None`。
///
/// 段取りを決められなかった依頼（スレッドが消えた、ブランチが無い、など）は、ここで error にして、次を探す。
pub fn next_for(config: &Config, conn: &Connection, worker: &Worker) -> Result<Option<JobSpec>> {
    if running_on(conn, worker.id).map_err(db)? >= worker.jobs_limit {
        return Ok(None);
    }
    // 環境づくり（スクリプトの提案と実行）を先に。ほかの依頼は、その環境の上で動く。
    for id in setups::queued(conn).map_err(db)? {
        let Some(job) = setups::job(conn, id).map_err(db)? else { continue };
        if workers::of_repo(conn, job.repo_id).map_err(db)?.is_none_or(|(chosen, _)| chosen.id != worker.id) {
            continue;
        }
        if !setups::claim(conn, id).map_err(db)? {
            continue;
        }
        match prepare_setup(config, conn, &job) {
            Ok(mut spec) => {
                spec.token = hand_over(conn, "setup_jobs", id, worker.id)?;
                use_worker_model(conn, worker, &mut spec)?;
                return Ok(Some(spec));
            }
            Err(error) => setups::fail(conn, id, &error).map_err(db)?,
        }
    }
    for id in agents::queued(conn).map_err(db)? {
        if worker_of_agent_job(conn, id).map_err(db)?.is_none_or(|chosen| chosen.id != worker.id) {
            continue;
        }
        let Some(claimed) = agents::claim(conn, id).map_err(db)? else { continue };
        match prepare(config, conn, &claimed) {
            Ok(mut spec) => {
                spec.token = hand_over(conn, "agent_jobs", id, worker.id)?;
                use_worker_model(conn, worker, &mut spec)?;
                return Ok(Some(spec));
            }
            Err(error) => agents::fail(conn, id, &error).map_err(db)?,
        }
    }
    Ok(None)
}

/// 依頼にモデルの指定が無ければ、そのワーカーで決めてあるモデルを添える。それも無ければ、エージェントの
/// 既定を添える（既定はここで決めて渡すので、ワーカーのプログラムが古くても同じモデルになる）。
fn use_worker_model(conn: &Connection, worker: &Worker, spec: &mut JobSpec) -> Result {
    if spec.model.is_none() {
        spec.model = workers::model_of(conn, worker.id, &spec.agent)
            .map_err(db)?
            .or_else(|| crate::models::default_family(&spec.agent).map(str::to_string));
    }
    Ok(())
}

/// 確保した依頼に、渡したワーカーと、その依頼の間だけ使えるトークンを記録する。トークンを返す。
fn hand_over(conn: &Connection, table: &str, id: i64, worker_id: i64) -> Result<String> {
    let token = workers::new_token("gtj")?;
    conn.execute(
        &format!("UPDATE {table} SET worker_id = ?2, token_hash = ?3, heartbeat_at = unixepoch() WHERE id = ?1"),
        params![id, worker_id, workers::hash(&token)],
    )
    .map_err(db)?;
    Ok(token)
}

/// そのリポジトリの、許可済みの環境づくりのスクリプト。
fn setup_spec(conn: &Connection, repo_id: i64) -> Result<Option<SetupSpec>> {
    Ok(setups::script(conn, repo_id).map_err(db)?.map(|script| SetupSpec { hash: workers::hash(&script), script, timeout_secs: setups::TIMEOUT_SECS }))
}

/// 環境づくりの依頼の段取り。提案は、調査と同じ（読むだけの）呼び出し方でエージェントを動かす。実行は、
/// エージェントを使わずに、許可されたスクリプトをそのまま流す。
fn prepare_setup(config: &Config, conn: &Connection, job: &setups::Job) -> Result<JobSpec> {
    let repo = model::repo_by_id(conn, job.repo_id).map_err(db)?.ok_or("the repository no longer exists")?;
    let (kind, work, prompt, run) = match job.kind.as_str() {
        "run" => {
            let script = job.script.clone().filter(|script| !script.trim().is_empty()).ok_or("there is no script to run")?;
            let run = RunSpec { command: None, timeout_secs: setups::TIMEOUT_SECS, format: None };
            ("setup run", Work::Setup { hash: workers::hash(&script), script, timeout_secs: setups::TIMEOUT_SECS }, String::new(), run)
        }
        _ => {
            let run = config.agent_run(&job.agent);
            let current = setups::script(conn, repo.id).map_err(db)?;
            let run = RunSpec { command: run.command, timeout_secs: run.timeout_secs, format: run.format };
            ("setup propose", Work::Read, setups::prompt(&repo, current.as_deref()), run)
        }
    };
    Ok(JobSpec {
        queue: "setup".to_string(),
        id: job.id,
        kind: kind.to_string(),
        agent: job.agent.clone(),
        display_name: job.display_name.clone(),
        model: None,
        token: String::new(),
        run,
        branch: repo.default_branch.clone(),
        repo: Some(repo_spec(&repo)),
        on_branch: false,
        target: None,
        on_issue: false,
        reference: repo.full_path.clone(),
        thread: 0,
        work,
        prompt,
        notes: LocalNotes::default(),
        // スクリプトは長くなることがある。切らずに受け取る。
        answer: AnswerShape::Text { cut: 20_000 },
        setup: None,
    })
}

fn repo_spec(repo: &Repo) -> RepoSpec {
    RepoSpec { path: repo.full_path.clone(), default_branch: repo.default_branch.clone() }
}

/// 作者の表示名: アカウントならその表示名、それ以外は本人。
fn shown_names(config: &Config, conn: &Connection) -> Result<impl Fn(&str) -> String> {
    let accounts = users::list(conn).map_err(db)?;
    let nickname = config.nickname.clone();
    Ok(move |author: &str| -> String {
        accounts.iter().find(|user| user.name == author).map_or_else(|| nickname.clone(), |user| user.display_name.clone())
    })
}

/// 質問文の、issue の見出しの直前に書き足す。
fn insert_before_issue(prompt: &mut String, reference: &str, note: &str) {
    let heading = format!("# Issue {reference}: ");
    match prompt.find(&heading) {
        Some(at) => prompt.insert_str(at, note),
        None => prompt.push_str(note),
    }
}

/// ジョブの段取りを決めて、ワーカーに渡すものをまとめる（トークンは、まだ入っていない）。
fn prepare(config: &Config, conn: &Connection, job: &Claimed) -> Result<JobSpec> {
    let context = agents::context(conn, job).map_err(db)?.ok_or("the thread this job belongs to no longer exists")?;
    if let Some(group) = context.group.as_ref().filter(|group| group.chosen.is_none()) {
        // グループの issue で、対象のリポジトリが 1 つも無い。
        return Err(format!(
            "No repository is chosen for this issue of `{}`, so there is no code to look at. Edit the issue and              choose the repositories it is about.",
            group.path
        ));
    }
    let repo = model::repo_by_id(conn, context.repo_id).map_err(db)?.ok_or("the repository this job belongs to no longer exists")?;
    let run = config.agent_run(&job.agent);
    let shown = shown_names(config, conn)?;
    let branch = match (&context.branches, &context.issue_branch) {
        (Some((source, _)), _) => source.clone(),
        (None, Some(branch)) => branch.clone(),
        (None, None) => repo.default_branch.clone(),
    };
    let on_issue = matches!(context.subject, Subject::Issue(_));
    // 入力欄で頼まれていれば、issue の質問に、その issue のほかのスレッドも渡す。
    let whole = match context.subject {
        Subject::Issue(issue_id) if job.all_threads => {
            Some(prompts::whole_issue(conn, issue_id, job.discussion_id, &shown)?)
        }
        _ => None,
    };
    let mut prompt = prompts::prompt(job, &repo, &context, &branch, whole.as_deref(), (run.max_output_tokens, run.cut_output_tokens), &shown);

    // issue の目的が決めてあれば、質問文の最初に一文で伝える。
    if let Subject::Issue(issue_id) = context.subject
        && let Some(purpose) = crate::tracker::issue_by_id(conn, issue_id).map_err(db)?.and_then(|issue| issue.purpose)
    {
        prompt.insert_str(0, &format!("{}

", purpose.prompt_line()));
    }

    // ワーカーのディスクの上の場所は、ワーカーが書き足す。
    let group = context.group.as_ref().map(|group| {
        let targets = group
            .targets
            .iter()
            .map(|target| TargetSpec {
                repo: RepoSpec { path: target.repo_path.clone(), default_branch: target.default_branch.clone() },
                branch: target.branch.clone(),
            })
            .collect();
        (group.path.clone(), targets)
    });
    // issue の質問では、読んでよい範囲をワーカーに書き足させる: ふつうはその issue のブランチだけ、入力欄で
    // 頼まれていれば、ほかのブランチも。
    let notes = if on_issue { LocalNotes { ask: Some(job.all_branches), group } } else { LocalNotes::default() };
    if notes != LocalNotes::default() {
        insert_before_issue(&mut prompt, &context.reference, protocol::LOCAL_NOTES);
    }

    Ok(JobSpec {
        queue: "agent".to_string(),
        id: job.id,
        kind: "ask".to_string(),
        agent: job.agent.clone(),
        display_name: job.display_name.clone(),
        model: None,
        token: String::new(),
        run: RunSpec { command: run.command, timeout_secs: run.timeout_secs, format: run.format },
        repo: Some(repo_spec(&repo)),
        on_branch: context.branches.is_some() || context.issue_branch.is_some(),
        target: context.branches.as_ref().map(|(_, target)| target.clone()),
        branch,
        on_issue,
        reference: context.reference.clone(),
        thread: job.discussion_id,
        work: Work::Read,
        prompt,
        notes,
        answer: AnswerShape::Text { cut: run.cut_output_tokens },
        setup: setup_spec(conn, repo.id)?,
    })
}

/// 実行中のジョブが、そのワーカーに渡したものか。
fn held_by(conn: &Connection, table: &str, id: i64, worker_id: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        &format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE id = ?1 AND worker_id = ?2 AND state = 'running')"),
        [id, worker_id],
        |row| row.get(0),
    )
}

fn table_of(queue: &str) -> Option<&'static str> {
    match queue {
        "agent" => Some("agent_jobs"),
        "setup" => Some("setup_jobs"),
        _ => None,
    }
}

/// 実行中の生存報告。そのジョブが、もうそのワーカーのものでなければ `false`（ワーカーは止めてよい）。
pub fn heartbeat(conn: &Connection, worker_id: i64, queue: &str, id: i64) -> rusqlite::Result<bool> {
    let Some(table) = table_of(queue) else { return Ok(false) };
    let changed = conn.execute(
        &format!("UPDATE {table} SET heartbeat_at = unixepoch() WHERE id = ?1 AND worker_id = ?2 AND state = 'running'"),
        [id, worker_id],
    )?;
    Ok(changed == 1)
}

/// ジョブが終わったので、そのトークンを使えなくする。
fn retire(conn: &Connection, table: &str, id: i64) {
    let _ = conn.execute(&format!("UPDATE {table} SET token_hash = NULL WHERE id = ?1"), [id]);
}

/// ワーカーが返した結果を保存する。そのワーカーに渡したジョブでなければ、何もしないで `false`。
///
/// 保存できなかったとき（回答が空、review を開けない、など）は、ジョブを error にする。
pub fn complete(conn: &Connection, worker_id: i64, queue: &str, id: i64, result: &JobResult) -> Result<bool> {
    let Some(table) = table_of(queue) else { return Ok(false) };
    if !held_by(conn, table, id, worker_id).map_err(db)? {
        return Ok(false);
    }
    let saved = match (queue, &result.error) {
        (_, Some(error)) => Err(error.clone()),
        ("setup", None) => save_setup(conn, id, result),
        (_, None) => save(conn, id, result),
    };
    if let Err(error) = saved {
        match queue {
            "setup" => setups::fail(conn, id, &error).map_err(db)?,
            _ => agents::fail(conn, id, &error).map_err(db)?,
        }
    }
    retire(conn, table, id);
    Ok(true)
}

fn save_setup(conn: &Connection, id: i64, result: &JobResult) -> Result {
    let job = setups::job(conn, id).map_err(db)?.ok_or("the request no longer exists")?;
    match job.kind.as_str() {
        "run" => setups::complete_run(conn, &job, result.exit_code, &result.answer).map_err(db),
        _ => setups::complete_proposal(conn, &job, &result.answer).map_err(|e| match e {
            StoreError::Invalid(message) => message,
            StoreError::Db(e) => format!("The proposal could not be saved: {e}"),
        }),
    }
}

/// 質問への回答を、スレッドへの返信として保存する。
fn save(conn: &Connection, id: i64, result: &JobResult) -> Result {
    let job = agents::claimed(conn, id).map_err(db)?.ok_or("the job is no longer running")?;
    agents::complete(conn, &job, result.answer.trim()).map_err(store)?;
    Ok(())
}

/// 返ってこないジョブを error にする。直した件数を返す。
///
/// - 渡したワーカーから、生存報告が長く来ていないもの
/// - どのワーカーにも渡していないのに実行中のもの（ワーカーが DB を直接見ていたころの残り）
pub fn fail_lost(conn: &Connection) -> rusqlite::Result<usize> {
    let mut count = 0;
    for table in ["agent_jobs", "setup_jobs"] {
        count += conn.execute(
            &format!(
                "UPDATE {table} SET state = 'error', finished_at = unixepoch(), token_hash = NULL, \
                        error = 'The worker stopped responding while it was working on this. Ask again.' \
                  WHERE state = 'running' AND (worker_id IS NULL OR heartbeat_at IS NULL OR heartbeat_at < unixepoch() - ?1)"
            ),
            [workers::SILENT_AFTER_SECS],
        )?;
    }
    Ok(count)
}

/// ワーカーが起動し直した（`stopped` なら、止まると知らせてきた）。前に渡してあったジョブは、もう誰も
/// 処理していない。
pub fn fail_held_by(conn: &Connection, worker_id: i64, stopped: bool) -> rusqlite::Result<usize> {
    let error = format!("The worker was {} while it was working on this. Ask again.", if stopped { "stopped" } else { "restarted" });
    let mut count = 0;
    for table in ["agent_jobs", "setup_jobs"] {
        count += conn.execute(
            &format!(
                "UPDATE {table} SET state = 'error', finished_at = unixepoch(), token_hash = NULL, error = ?2 \
                  WHERE state = 'running' AND worker_id = ?1"
            ),
            params![worker_id, error],
        )?;
    }
    Ok(count)
}

/// ジョブのトークンで、してよいこと。
#[derive(Debug, Clone, PartialEq)]
pub struct Grant {
    /// clone / fetch してよいリポジトリ。push は、どのトークンにも許さない。
    pub read: Vec<i64>,
}

/// トークンから、それに許されていることを求める。
///
/// 実行中のジョブのトークンなら、そのジョブに要る分。ワーカー自身のトークンなら、そのワーカーが
/// 担当するリポジトリの読み取り（人が読むための作業ツリーを用意するのに使う）。どちらでもなければ `None`。
pub fn grant(conn: &Connection, token: &str) -> rusqlite::Result<Option<Grant>> {
    if let Some(worker) = workers::by_token(conn, token)? {
        let mut statement = conn.prepare("SELECT id FROM repositories")?;
        let repos: Vec<i64> = statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        let mut read = Vec::new();
        for repo in repos {
            if workers::of_repo(conn, repo)?.is_some_and(|(assigned, _)| assigned.id == worker.id) {
                read.push(repo);
            }
        }
        return Ok(Some(Grant { read }));
    }
    let hash = workers::hash(token);
    let agent: Option<i64> =
        conn.query_row("SELECT id FROM agent_jobs WHERE token_hash = ?1 AND state = 'running'", [&hash], |row| row.get(0)).optional()?;
    if let Some(id) = agent {
        let Some(job) = agents::claimed(conn, id)? else { return Ok(None) };
        let Some(context) = agents::context(conn, &job)? else { return Ok(None) };
        let mut read = vec![context.repo_id];
        if let Some(group) = &context.group {
            read.extend(group.targets.iter().map(|target| target.repo_id));
        }
        read.retain(|id| *id != 0);
        return Ok(Some(Grant { read }));
    }
    let setup: Option<i64> =
        conn.query_row("SELECT repo_id FROM setup_jobs WHERE token_hash = ?1 AND state = 'running'", [&hash], |row| row.get(0)).optional()?;
    if let Some(repo) = setup {
        return Ok(Some(Grant { read: vec![repo] }));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{discuss, tracker};
    use crate::db::open_in_memory;

    fn config() -> Config {
        let dir = std::env::temp_dir().join(format!("gitant-dispatch-test-{}", std::process::id()));
        Config::load(Some(dir), None).unwrap()
    }

    /// グループ acme に、リポジトリ cli と api。それぞれに issue が 1 つ。ワーカーは w1（既定）と w2。
    fn setup() -> (Connection, [Subject; 2], [Worker; 2]) {
        let conn = open_in_memory();
        model::create_group(&conn, None, "acme", "", "").unwrap();
        let group = model::group_by_path(&conn, "acme").unwrap().unwrap();
        let mut subjects = Vec::new();
        for slug in ["cli", "api"] {
            model::create_repo(&conn, &group, slug, "", "main").unwrap();
            let repo = model::repo_by_path(&conn, &format!("acme/{slug}")).unwrap().unwrap();
            let number = tracker::create_issue(&conn, repo.id, &format!("Issue of {slug}"), "The description.", "ant").unwrap();
            subjects.push(Subject::Issue(tracker::issue(&conn, repo.id, number).unwrap().unwrap().id));
        }
        users::create(&conn, "claude", "Claude", "ai").unwrap();
        let (w1, _) = workers::add(&conn, "w1").unwrap();
        let (w2, _) = workers::add(&conn, "w2").unwrap();
        for worker in [&w1, &w2] {
            workers::hello(&conn, worker.id, "0.1.0", "host", "linux", 1, None).unwrap();
        }
        let reload = |id| workers::get(&conn, id).unwrap().unwrap();
        let workers = [reload(w1.id), reload(w2.id)];
        (conn, [subjects[0], subjects[1]], workers)
    }

    fn state_of(conn: &Connection, id: i64) -> (String, Option<i64>, Option<String>) {
        conn.query_row("SELECT state, worker_id, error FROM agent_jobs WHERE id = ?1", [id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap()
    }

    #[test]
    fn a_worker_may_read_the_repositories_it_serves_with_its_own_token() {
        let conn = open_in_memory();
        model::create_group(&conn, None, "acme", "", "").unwrap();
        let group = model::group_by_path(&conn, "acme").unwrap().unwrap();
        for slug in ["cli", "api"] {
            model::create_repo(&conn, &group, slug, "", "main").unwrap();
        }
        let repo = |slug: &str| model::repo_by_path(&conn, &format!("acme/{slug}")).unwrap().unwrap().id;
        // w1 が既定のワーカー。api だけは w2 に任せる。
        let (_, first) = workers::add(&conn, "w1").unwrap();
        let (w2, second) = workers::add(&conn, "w2").unwrap();
        conn.execute("UPDATE repositories SET worker_id = ?2 WHERE id = ?1", (repo("api"), w2.id)).unwrap();

        let of_first = grant(&conn, &first).unwrap().unwrap();
        assert_eq!(of_first.read, [repo("cli")]);
        let of_second = grant(&conn, &second).unwrap().unwrap();
        assert_eq!(of_second.read, [repo("api")]);
        assert!(grant(&conn, "gtw_unknown").unwrap().is_none());
    }

    #[test]
    fn a_job_goes_to_the_worker_of_its_repository_and_to_no_other() {
        let (conn, [cli, _], [w1, w2]) = setup();
        let config = config();
        // cli の依頼は、w2 に任せる。
        workers::choose_for_repo(&conn, 1, Some(w2.id)).unwrap();
        discuss::start_discussion(&conn, cli, "ant", "@claude ask what does it do?").unwrap();
        // 既定のワーカーが空いていても、渡さない。
        assert!(next_for(&config, &conn, &w1).unwrap().is_none());
        let spec = next_for(&config, &conn, &w2).unwrap().expect("the job of cli");
        assert_eq!((spec.queue.as_str(), spec.kind.as_str(), spec.agent.as_str()), ("agent", "ask", "claude"));
        assert_eq!(spec.repo, Some(RepoSpec { path: "acme/cli".to_string(), default_branch: "main".to_string() }));
        assert!(spec.token.starts_with("gtj_") && spec.work == Work::Read);
        // 質問文には、issue とスレッドが入っている。ワーカーが自分の場所を書き足す印は、issue の見出しの前。
        let (marker, heading) = (spec.prompt.find(protocol::LOCAL_NOTES).unwrap(), spec.prompt.find("# Issue #1: Issue of cli").unwrap());
        assert!(marker < heading && spec.prompt.contains("what does it do?"));
        assert_eq!(spec.notes.ask, Some(false));
        assert_eq!(state_of(&conn, spec.id), ("running".to_string(), Some(w2.id), None));

        // トークンで読めるのは、そのジョブのリポジトリだけ。何も push できない。
        assert_eq!(grant(&conn, &spec.token).unwrap(), Some(Grant { read: vec![1] }));
        assert_eq!(grant(&conn, "gtj_wrong").unwrap(), None);

        // 生存報告と結果は、渡したワーカーからだけ受け取る。
        assert!(heartbeat(&conn, w2.id, "agent", spec.id).unwrap());
        assert!(!heartbeat(&conn, w1.id, "agent", spec.id).unwrap());
        let result = JobResult { answer: "It prints.".to_string(), ..JobResult::default() };
        assert!(!complete(&conn, w1.id, "agent", spec.id, &result).unwrap());
        assert!(complete(&conn, w2.id, "agent", spec.id, &result).unwrap());
        assert_eq!(state_of(&conn, spec.id).0, "done");
        let replies: i64 = conn.query_row("SELECT COUNT(*) FROM notes WHERE author = 'claude' AND body = 'It prints.'", [], |row| row.get(0)).unwrap();
        assert_eq!(replies, 1);
        // 終わったジョブのトークンは、もう使えない。
        assert_eq!(grant(&conn, &spec.token).unwrap(), None);
        assert!(!complete(&conn, w2.id, "agent", spec.id, &result).unwrap());
    }

    #[test]
    fn a_worker_takes_no_more_than_it_runs_at_a_time() {
        let (conn, [cli, api], [w1, _]) = setup();
        let config = config();
        discuss::start_discussion(&conn, cli, "ant", "@claude ask one").unwrap();
        discuss::start_discussion(&conn, api, "ant", "@claude ask two").unwrap();
        let first = next_for(&config, &conn, &w1).unwrap().expect("the first job");
        // 同時に 1 件まで、と名乗っている。
        assert!(next_for(&config, &conn, &w1).unwrap().is_none());
        // うまくいかなかった結果は、ジョブを error にして、スレッドには何も書かない。
        let failed = JobResult { error: Some("the agent returned an empty answer".to_string()), ..JobResult::default() };
        assert!(complete(&conn, w1.id, "agent", first.id, &failed).unwrap());
        assert_eq!(state_of(&conn, first.id), ("error".to_string(), Some(w1.id), Some("the agent returned an empty answer".to_string())));
        let notes: i64 = conn.query_row("SELECT COUNT(*) FROM notes WHERE author = 'claude'", [], |row| row.get(0)).unwrap();
        assert_eq!(notes, 0);
        assert!(next_for(&config, &conn, &w1).unwrap().is_some());
    }

    #[test]
    fn jobs_wait_for_their_worker_and_lost_ones_are_failed() {
        let (conn, [cli, _], [w1, w2]) = setup();
        let config = config();
        let now = workers::now();
        // 任せるワーカーが接続していなければ、その理由が分かる。
        assert_eq!(waiting_reason(None, now).unwrap(), "No worker is registered. Add one in Settings → Workers.");
        assert_eq!(waiting_reason(Some(&w1), now), None);
        assert_eq!(waiting_reason(Some(&w1), now + workers::SILENT_AFTER_SECS + 1).unwrap(), "The worker `w1` is not connected.");

        discuss::start_discussion(&conn, cli, "ant", "@claude ask one").unwrap();
        let spec = next_for(&config, &conn, &w1).unwrap().unwrap();
        // 生存報告が続いている間は、そのまま。
        assert_eq!(fail_lost(&conn).unwrap(), 0);
        conn.execute("UPDATE agent_jobs SET heartbeat_at = unixepoch() - ?1 - 1", [workers::SILENT_AFTER_SECS]).unwrap();
        assert_eq!(fail_lost(&conn).unwrap(), 1);
        assert_eq!(state_of(&conn, spec.id).0, "error");
        assert_eq!(grant(&conn, &spec.token).unwrap(), None);

        // 起動し直したワーカーに渡してあったジョブも、error にする。ほかのワーカーのものには触らない。
        workers::choose_for_repo(&conn, 1, Some(w2.id)).unwrap();
        discuss::start_discussion(&conn, cli, "ant", "@claude ask two").unwrap();
        let spec = next_for(&config, &conn, &w2).unwrap().unwrap();
        assert_eq!(fail_held_by(&conn, w1.id, false).unwrap(), 0);
        assert_eq!(fail_held_by(&conn, w2.id, false).unwrap(), 1);
        assert!(state_of(&conn, spec.id).2.unwrap().contains("restarted"));
    }

}
