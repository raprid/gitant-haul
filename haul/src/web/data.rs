//! 画面と JSON API が共通で使うデータの組み立て。
//!
//! DB と git から読んだものを [`crate::api`] の形にするのはここだけ。JSON API はそれをそのまま返し、
//! 画面はそこから表示用の値（相対時刻、変換済みの Markdown、リンク）を作る。

use std::collections::HashMap;

use rusqlite::Connection;

use super::pulls::{Ctx as PullCtx, MAX_COMMITS, Range};
use super::{AppError, AppState};
use crate::agents;
use crate::api;
use crate::discuss::{self, Discussion, Subject};
use crate::gitrepo::{GitRepo, RefKind};
use crate::model::{self, Group, Repo};
use crate::pulls::{self, Pull, PullState};
use crate::tracker::{self, Issue};
use crate::search;
use crate::users;

/// `http://localhost:<port>`
pub fn origin(state: &AppState) -> String {
    format!("http://localhost:{}", state.config().port)
}

fn git(state: &AppState, repo: &Repo) -> GitRepo {
    GitRepo::new(&state.config().repos_dir(), &repo.full_path)
}

// ---- グループとリポジトリ ----

pub fn group_json(origin: &str, group: &Group) -> api::Group {
    api::Group {
        url: format!("{origin}/{}", group.full_path),
        path: group.full_path.clone(),
        name: group.name.clone(),
        description: group.description.clone(),
        subgroup_count: group.subgroup_count,
        repo_count: group.repo_count,
    }
}

pub fn repo_json(origin: &str, repo: &Repo, updated_at: Option<i64>) -> api::Repo {
    api::Repo {
        url: format!("{origin}/{}", repo.full_path),
        clone_url: format!("{origin}/{}.git", repo.full_path),
        path: repo.full_path.clone(),
        name: repo.slug.clone(),
        description: repo.description.clone(),
        default_branch: repo.default_branch.clone(),
        upstream_url: repo.upstream_url.clone(),
        open_issues: repo.open_issues,
        open_pulls: repo.open_pulls,
        updated_at,
    }
}

/// トップレベルのグループ。
pub fn groups(state: &AppState) -> Result<Vec<api::Group>, AppError> {
    let origin = origin(state);
    let groups = model::top_groups(&state.db())?;
    Ok(groups.iter().map(|group| group_json(&origin, group)).collect())
}

/// すべてのリポジトリ。数が多くなりうるので、最新コミットの時刻は調べない。
pub fn repos(state: &AppState) -> Result<Vec<api::Repo>, AppError> {
    let origin = origin(state);
    let repos = model::all_repos(&state.db())?;
    Ok(repos.iter().map(|repo| repo_json(&origin, repo, None)).collect())
}

/// リポジトリ1件。最新コミットの時刻を添える。
pub async fn repo(state: &AppState, repo: &Repo) -> api::Repo {
    // 時刻は補助情報なので、git が失敗しても出さないだけにする。
    let updated_at = git(state, repo).last_commit_time().await.ok().flatten();
    repo_json(&origin(state), repo, updated_at)
}

pub async fn group_detail(state: &AppState, group: &Group) -> Result<api::GroupDetail, AppError> {
    let origin = origin(state);
    let (subgroups, repos) = {
        let db = state.db();
        (model::subgroups(&db, group.id)?, model::repos_in(&db, group.id)?)
    };
    let mut repo_list = Vec::with_capacity(repos.len());
    for item in &repos {
        repo_list.push(repo(state, item).await);
    }
    Ok(api::GroupDetail {
        group: group_json(&origin, group),
        subgroups: subgroups.iter().map(|g| group_json(&origin, g)).collect(),
        repos: repo_list,
    })
}

/// ブランチ、タグ、取り込み元のブランチ（kind は "remote"、名前は `origin/...`）。
pub async fn refs(state: &AppState, repo: &Repo) -> Result<Vec<api::Ref>, AppError> {
    let refs = git(state, repo).refs_with_remotes().await?;
    Ok(refs
        .into_iter()
        .map(|info| {
            let is_branch = info.kind == RefKind::Branch;
            let kind = match info.kind {
                RefKind::Branch => "branch",
                RefKind::Tag => "tag",
                RefKind::Remote => "remote",
            };
            api::Ref {
                is_default: is_branch && info.name == repo.default_branch,
                kind: kind.to_string(),
                name: info.name,
                subject: info.subject,
                when: info.when,
            }
        })
        .collect())
}

// ---- 設定 ----

/// GitHub への接続（`gh` コマンド）の状態。
async fn github_settings(state: &AppState) -> Result<api::GithubSettings, AppError> {
    let command = "gh";
    let (status, latest_version) = tokio::join!(crate::clis::github(command), crate::clis::latest_github(command));
    let update_available = match (&latest_version, &status.version) {
        (Some(latest), Some(installed)) => crate::clis::is_newer(latest, installed),
        _ => false,
    };
    let active = status.accounts.iter().find(|account| account.active && account.ok);
    let repositories = model::all_repos(&state.db())?
        .into_iter()
        .filter_map(|repo| Some(api::GithubRepository { upstream: crate::github::repository(&repo.upstream_url)?, path: repo.full_path }))
        .collect();
    Ok(api::GithubSettings {
        cli: api::CliStatus {
            state: status.state.as_str().to_string(),
            command: command.to_string(),
            path: status.path,
            version: status.version,
            latest_version,
            update_available,
            method: None,
            account: active.map(|account| account.login.clone()),
            organization: None,
            plan: None,
            expires_at: None,
            message: status.message,
        },
        accounts: status
            .accounts
            .into_iter()
            .map(|account| api::GithubAccount {
                host: account.host,
                login: account.login,
                active: account.active,
                ok: account.ok,
                token_source: account.token_source,
                scopes: account.scopes,
                git_protocol: account.git_protocol,
                error: account.error,
            })
            .collect(),
        repositories,
    })
}

/// アプリ全体の設定と、エージェントの CLI の状態。CLI に状態を尋ねるので、少し時間がかかる。
pub async fn settings(state: &AppState) -> Result<api::Settings, AppError> {
    let config = state.config();
    let github = github_settings(state).await;
    let (queued_jobs, running_jobs) = agents::load(&state.db())?;
    Ok(api::Settings {
        version: env!("CARGO_PKG_VERSION").to_string(),
        url: origin(state),
        data_dir: config.data_dir.display().to_string(),
        config_file: config.data_dir.join("config.toml").display().to_string(),
        port: config.port,
        nickname: config.nickname.clone(),
        user_name: config.user_name.clone(),
        user_email: config.user_email.clone(),
        queued_jobs,
        running_jobs,
        github: github?,
    })
}

// ---- アカウント ----

pub fn user_json(user: users::User) -> api::User {
    api::User {
        name: user.name,
        display_name: user.display_name,
        kind: user.kind,
        created_at: user.created_at,
    }
}

pub fn users(state: &AppState) -> Result<Vec<api::User>, AppError> {
    Ok(users::list(&state.db())?.into_iter().map(user_json).collect())
}

// ---- 会話 ----

/// 会話を、スレッドと自動記録に分ける。
///
/// 作者は、アカウント（`accounts`: 名前 → 表示名）の投稿ならその表示名、それ以外は本人なので
/// 設定のニックネームにする。`jobs` は、コメントの ID ごとのエージェントへの依頼。
/// `agents` は、AI のアカウントの名前。
pub fn conversation(
    discussions: Vec<Discussion>,
    nickname: &str,
    accounts: &HashMap<String, String>,
    agents: &std::collections::HashSet<String>,
    mut jobs: HashMap<i64, Vec<agents::Job>>,
) -> (Vec<api::Thread>, Vec<api::Event>) {
    let shown = |author: &str| accounts.get(author).cloned().unwrap_or_else(|| nickname.to_string());
    let mut threads = Vec::new();
    let mut events = Vec::new();
    for discussion in discussions {
        if discussion.is_system() {
            events.extend(discussion.notes.into_iter().map(|note| api::Event {
                id: note.id,
                author: shown(&note.author),
                text: note.body,
                created_at: note.created_at,
            }));
            continue;
        }
        threads.push(api::Thread {
            id: discussion.id,
            resolved: discussion.resolved,
            resolved_at: discussion.resolved_at,
            commit_sha: discussion.commit_sha,
            position: discussion.position.map(|position| api::Position {
                path: position.path,
                side: position.side.as_str().to_string(),
                line: position.line,
                context: position.context,
                start_side: position.start.map(|(side, _)| side.as_str().to_string()),
                start_line: position.start.map(|(_, line)| line),
            }),
            notes: discussion
                .notes
                .into_iter()
                .map(|note| api::Note {
                    id: note.id,
                    author: shown(&note.author),
                    by_agent: agents.contains(&note.author),
                    body: note.body,
                    created_at: note.created_at,
                    edited: note.edited,
                    agent_jobs: jobs
                        .remove(&note.id)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|job| api::AgentJob {
                            id: job.id,
                            agent: job.agent,
                            display_name: job.display_name,
                            state: job.state,
                            created_at: job.created_at,
                            all_threads: job.all_threads,
                            all_branches: job.all_branches,
                            error: job.error,
                            waiting: None,
                        })
                        .collect(),
                })
                .collect(),
        });
    }
    (threads, events)
}

/// `subject` に付いたスレッドと自動記録。
pub fn conversation_of(state: &AppState, subject: Subject) -> Result<(Vec<api::Thread>, Vec<api::Event>), AppError> {
    let (discussions, accounts, ai, jobs) = {
        let db = state.db();
        let users = users::list(&db)?;
        let ai = users.iter().filter(|user| user.kind == "ai").map(|user| user.name.clone()).collect();
        let accounts = users.into_iter().map(|user| (user.name, user.display_name)).collect();
        (
            discuss::discussions(&db, subject)?,
            accounts,
            ai,
            agents::jobs_by_note(&db, subject)?,
        )
    };
    let (mut threads, events) = conversation(discussions, &state.config().nickname, &accounts, &ai, jobs);
    // 処理待ちの依頼が、ワーカーの側の理由で始まらないなら、それを添える。任せるワーカーは、この issue / review の
    // 依頼のどれでも同じなので、1 回だけ調べる。
    let queued = threads.iter().flat_map(|thread| &thread.notes).flat_map(|note| &note.agent_jobs).find(|job| job.state == "queued").map(|job| job.id);
    if let Some(id) = queued {
        let reason = {
            let db = state.db();
            let worker = crate::dispatch::worker_of_agent_job(&db, id)?;
            crate::dispatch::waiting_reason(worker.as_ref(), crate::timefmt::now())
        };
        if reason.is_some() {
            for job in threads.iter_mut().flat_map(|thread| &mut thread.notes).flat_map(|note| &mut note.agent_jobs).filter(|job| job.state == "queued") {
                job.waiting = reason.clone();
            }
        }
    }
    Ok((threads, events))
}

// ---- Issue ----

/// `open` が `Some(true)` なら open、`Some(false)` なら closed、`None` なら両方。新しい順。
pub fn issues(
    conn: &Connection,
    repo: &Repo,
    open: Option<bool>,
    origin: &str,
    nickname: &str,
) -> rusqlite::Result<Vec<api::Issue>> {
    let mut rows = Vec::new();
    for wanted in [true, false] {
        if open.is_none_or(|open| open == wanted) {
            rows.extend(tracker::list_issues(conn, repo.id, wanted)?);
        }
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.issue.number));
    Ok(rows
        .into_iter()
        .map(|row| api::Issue {
            url: format!("{origin}/{}/-/issues/{}", repo.full_path, row.issue.number),
            number: row.issue.number,
            title: row.issue.title,
            state: if row.issue.open { "open" } else { "closed" }.to_string(),
            author: nickname.to_string(),
            created_at: row.issue.created_at,
            updated_at: row.updated_at,
            comments: row.comments,
            purpose: row.issue.purpose.map(|purpose| purpose.as_str().to_string()),
            branch: row.issue.branch,
        })
        .collect())
}

/// issue に選べるブランチ。gitant のものと、取り込み元のもの（`origin/<名前>`）。
pub async fn issue_branches(state: &AppState, repo: &Repo) -> Result<Vec<String>, AppError> {
    let git = GitRepo::new(&state.config().repos_dir(), &repo.full_path);
    Ok(git
        .refs_with_remotes()
        .await?
        .into_iter()
        .filter(|r| r.kind != RefKind::Tag)
        .map(|r| r.name)
        .collect())
}

/// issue のブランチがいまも在るか。
pub async fn branch_exists(state: &AppState, repo: &Repo, branch: &str) -> Result<bool, AppError> {
    let git = GitRepo::new(&state.config().repos_dir(), &repo.full_path);
    Ok(git.branch_sha(branch).await?.is_some())
}

/// issue に決めようとしているブランチを確かめる。空なら `None`（既定ブランチ）。
///
/// 取り込み元のブランチ（`origin/<名前>`）が選ばれたら、同じ名前のこちらのブランチを（無ければ取り込み元の
/// 先端から作って）返す。issue に決めるのは、いつもこちらのブランチ: review を向けられるのも、エージェントが
/// コミットを積めるのも、こちらのブランチだけなので。
///
/// 無いブランチは断る。ただし、いま決めてあるものと同じ名前はそのまま通す（消えたブランチを指した
/// ままの issue でも、タイトルや本文は直せるように）。
pub async fn checked_issue_branch(
    state: &AppState,
    repo: &Repo,
    wanted: &str,
    current: Option<&str>,
) -> Result<Result<Option<String>, String>, AppError> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return Ok(Ok(None));
    }
    if let Some(name) = wanted.strip_prefix("origin/") {
        if branch_exists(state, repo, wanted).await? {
            if !branch_exists(state, repo, name).await? {
                let dir = crate::git::repo_dir(&state.config().repos_dir(), &repo.full_path);
                if let Err(error) = crate::upstream::track(&dir, name).await {
                    return Ok(Err(format!("The local branch '{name}' could not be created from '{wanted}': {error}")));
                }
            }
            return Ok(Ok(Some(name.to_string())));
        }
    }
    if current != Some(wanted) && !branch_exists(state, repo, wanted).await? {
        return Ok(Err(format!("The branch '{wanted}' does not exist in {}.", repo.full_path)));
    }
    Ok(Ok(Some(wanted.to_string())))
}

/// issue のブランチ（こちらのブランチ）が、取り込み元の同じ名前のブランチと違う位置にあるか。
/// 取り込み元に同じ名前のブランチが無ければ `false`。
pub async fn differs_from_origin(state: &AppState, repo: &Repo, branch: &str) -> Result<bool, AppError> {
    if crate::pulls::is_origin(branch) {
        return Ok(false);
    }
    let git = GitRepo::new(&state.config().repos_dir(), &repo.full_path);
    let (local, origin) = (git.branch_sha(branch).await?, git.branch_sha(&format!("origin/{branch}")).await?);
    Ok(matches!((local, origin), (Some(local), Some(origin)) if local != origin))
}

pub fn issue_detail(state: &AppState, repo: &Repo, issue: &Issue) -> Result<api::IssueDetail, AppError> {
    let (threads, events) = conversation_of(state, Subject::Issue(issue.id))?;
    Ok(api::IssueDetail {
        url: format!("{}/{}/-/issues/{}", origin(state), repo.full_path, issue.number),
        number: issue.number,
        title: issue.title.clone(),
        body: issue.body.clone(),
        state: if issue.open { "open" } else { "closed" }.to_string(),
        purpose: issue.purpose.map(|purpose| purpose.as_str().to_string()),
        branch: issue.branch.clone(),
        author: state.config().nickname.clone(),
        created_at: issue.created_at,
        threads,
        events,
    })
}

// ---- Pull request ----

/// 指定した状態のもの。新しい順。マージできるかどうか（`blocker`）はまだ入らない。
pub fn pull_rows(
    conn: &Connection,
    repo: &Repo,
    states: &[PullState],
    origin: &str,
    nickname: &str,
) -> rusqlite::Result<Vec<(Pull, api::Pull)>> {
    let mut rows = Vec::new();
    for state in states {
        rows.extend(pulls::list(conn, repo.id, *state)?);
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.pull.number));
    Ok(rows
        .into_iter()
        .map(|row| {
            let json = api::Pull {
                url: format!("{origin}/{}/-/reviews/{}", repo.full_path, row.pull.number),
                number: row.pull.number,
                title: row.pull.title.clone(),
                state: row.pull.state.as_str().to_string(),
                author: nickname.to_string(),
                source_branch: row.pull.source.clone(),
                target_branch: row.pull.target.clone(),
                created_at: row.pull.created_at,
                updated_at: row.updated_at,
                comments: row.comments,
                blocker: String::new(),
            };
            (row.pull, json)
        })
        .collect())
}

/// 一覧。open のものには、マージを妨げているもの（コンフリクトなど）を調べて添える。
pub async fn pulls(state: &AppState, repo: &Repo, ctx: &PullCtx<'_>, states: &[PullState]) -> Result<Vec<api::Pull>, AppError> {
    let rows = pull_rows(&state.db(), repo, states, &origin(state), &state.config().nickname)?;
    let mut out = Vec::with_capacity(rows.len());
    for (pull, mut json) in rows {
        json.blocker = ctx.blocker(&pull).await?.to_string();
        out.push(json);
    }
    Ok(out)
}

pub async fn pull_detail(state: &AppState, repo: &Repo, ctx: &PullCtx<'_>, pull: &Pull) -> Result<api::PullDetail, AppError> {
    let (threads, events) = conversation_of(state, Subject::Pull(pull.id))?;
    let range = ctx.range(pull).await?;
    let (commit_count, totals, base_sha, head_sha) = match &range {
        Some(range) => (
            Some(ctx.git.count_commits(&range.base, &range.head).await?),
            Some(ctx.git.diff_totals(&range.base, &range.head).await?),
            Some(range.base.clone()),
            Some(range.head.clone()),
        ),
        None => (None, None, None, None),
    };
    let changed_files = totals.map(|(files, _, _)| files);
    let merge = ctx.merge_status(pull, range).await?;
    Ok(api::PullDetail {
        url: format!("{}/{}/-/reviews/{}", origin(state), repo.full_path, pull.number),
        number: pull.number,
        title: pull.title.clone(),
        body: pull.body.clone(),
        state: pull.state.as_str().to_string(),
        author: state.config().nickname.clone(),
        source_branch: pull.source.clone(),
        target_branch: pull.target.clone(),
        created_at: pull.created_at,
        merge,
        base_sha,
        head_sha,
        merge_sha: pull.merge_sha.clone(),
        commit_count,
        changed_files,
        additions: totals.map(|(_, additions, _)| additions),
        deletions: totals.map(|(_, _, deletions)| deletions),
        threads,
        events,
    })
}

/// 変更の範囲に含まれるコミット。新しい順で、多すぎるときは先頭の [`MAX_COMMITS`] 件と `true`。
pub async fn pull_commits(ctx: &PullCtx<'_>, range: Option<&Range>) -> Result<(Vec<api::Commit>, bool), AppError> {
    let Some(range) = range else {
        return Ok((Vec::new(), false));
    };
    let spec = format!("{}..{}", range.base, range.head);
    let mut commits = ctx.git.log(&spec, 0, MAX_COMMITS + 1).await?;
    let truncated = commits.len() > MAX_COMMITS;
    commits.truncate(MAX_COMMITS);
    let commits = commits
        .into_iter()
        .map(|commit| api::Commit {
            sha: commit.sha,
            author: commit.author,
            subject: commit.subject,
            when: commit.when,
        })
        .collect();
    Ok((commits, truncated))
}

// ---- 検索 ----

pub fn search(state: &AppState, query: &str) -> Result<api::SearchResults, AppError> {
    let origin = origin(state);
    let found = search::search(&state.db(), query)?;
    let place = |hit: search::PlaceHit| api::SearchPlace {
        url: format!("{origin}/{}", hit.full_path),
        path: hit.full_path,
        description: hit.description,
    };
    let item = |segment: &'static str| {
        let origin = &origin;
        move |hit: search::ItemHit| api::SearchItem {
            url: format!("{origin}/{}/-/{segment}/{}", hit.repo_path, hit.number),
            repo: hit.repo_path,
            number: hit.number,
            title: hit.title,
            state: hit.state,
            created_at: hit.created_at,
        }
    };
    Ok(api::SearchResults {
        groups: found.groups.into_iter().map(place).collect(),
        repos: found.repos.into_iter().map(place).collect(),
        issues: found.issues.into_iter().map(item("issues")).collect(),
        pulls: found.pulls.into_iter().map(item("reviews")).collect(),
        truncated: found.truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    const ORIGIN: &str = "http://localhost:7300";

    fn setup() -> (Connection, Repo) {
        let conn = db::open_in_memory();
        model::create_group(&conn, None, "acme", "Acme", "").unwrap();
        let group = model::group_by_path(&conn, "acme").unwrap().unwrap();
        model::create_repo(&conn, &group, "cli", "A tool", "main").unwrap();
        let repo = model::repo_by_path(&conn, "acme/cli").unwrap().unwrap();
        (conn, repo)
    }

    #[test]
    fn repositories_carry_their_urls() {
        let (_, repo) = setup();
        let repo = repo_json(ORIGIN, &repo, Some(42));
        assert_eq!(repo.path, "acme/cli");
        assert_eq!(repo.name, "cli");
        assert_eq!(repo.url, "http://localhost:7300/acme/cli");
        assert_eq!(repo.clone_url, "http://localhost:7300/acme/cli.git");
        assert_eq!(repo.updated_at, Some(42));
    }

    #[test]
    fn issues_are_filtered_by_state_and_listed_newest_first() {
        let (conn, repo) = setup();
        let first = tracker::create_issue(&conn, repo.id, "One", "", "ant").unwrap();
        let second = tracker::create_issue(&conn, repo.id, "Two", "", "ant").unwrap();
        let issue = tracker::issue(&conn, repo.id, first).unwrap().unwrap();
        tracker::set_issue_open(&conn, &issue, false, "ant").unwrap();

        let numbers = |open: Option<bool>| -> Vec<i64> {
            issues(&conn, &repo, open, ORIGIN, "Me").unwrap().iter().map(|i| i.number).collect()
        };
        assert_eq!(numbers(Some(true)), [second]);
        assert_eq!(numbers(Some(false)), [first]);
        assert_eq!(numbers(None), [second, first]);

        let open = issues(&conn, &repo, Some(true), ORIGIN, "Me").unwrap();
        assert_eq!(open[0].author, "Me");
        assert_eq!(open[0].url, "http://localhost:7300/acme/cli/-/issues/2");
    }

    #[test]
    fn pull_requests_are_filtered_by_state() {
        let (conn, repo) = setup();
        let first = pulls::create(&conn, repo.id, "A", "", "ant", "a", "main").unwrap();
        let second = pulls::create(&conn, repo.id, "B", "", "ant", "b", "main").unwrap();
        let pull = pulls::get(&conn, repo.id, first).unwrap().unwrap();
        pulls::close(&conn, &pull, "ant", None).unwrap();

        let numbers = |states: &[PullState]| -> Vec<i64> {
            pull_rows(&conn, &repo, states, ORIGIN, "Me").unwrap().iter().map(|(_, p)| p.number).collect()
        };
        assert_eq!(numbers(&[PullState::Open]), [second]);
        assert_eq!(numbers(&[PullState::Closed]), [first]);
        assert!(numbers(&[PullState::Merged]).is_empty());
        assert_eq!(numbers(&[PullState::Open, PullState::Merged, PullState::Closed]), [second, first]);
    }

    #[test]
    fn conversations_split_into_threads_and_events() {
        let (conn, repo) = setup();
        let number = tracker::create_issue(&conn, repo.id, "One", "", "ant").unwrap();
        let issue = tracker::issue(&conn, repo.id, number).unwrap().unwrap();
        let subject = Subject::Issue(issue.id);
        discuss::start_discussion(&conn, subject, "ant", "first").unwrap();
        let thread_id = discuss::discussions(&conn, subject).unwrap()[0].id;
        discuss::reply(&conn, subject, thread_id, "ant", "second").unwrap();
        discuss::set_resolved(&conn, subject, thread_id, true).unwrap();
        tracker::set_issue_open(&conn, &issue, false, "ant").unwrap();

        let (threads, events) = conversation(discuss::discussions(&conn, subject).unwrap(), "Me", &HashMap::new(), &Default::default(), HashMap::new());
        assert!(threads[0].notes[0].agent_jobs.is_empty());
        assert_eq!(threads.len(), 1);
        assert!(threads[0].resolved && threads[0].resolved_at.is_some());
        let bodies: Vec<&str> = threads[0].notes.iter().map(|n| n.body.as_str()).collect();
        assert_eq!(bodies, ["first", "second"]);
        assert_eq!(threads[0].notes[0].author, "Me");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].text, "closed this issue");
    }

    #[test]
    fn notes_carry_the_agent_jobs_they_queued() {
        let (conn, repo) = setup();
        crate::users::create(&conn, "claude", "", "ai").unwrap();
        let number = tracker::create_issue(&conn, repo.id, "One", "", "ant").unwrap();
        let issue = tracker::issue(&conn, repo.id, number).unwrap().unwrap();
        let subject = Subject::Issue(issue.id);
        discuss::start_discussion(&conn, subject, "ant", "@claude why?").unwrap();
        discuss::start_discussion(&conn, subject, "ant", "nothing to ask").unwrap();

        let jobs = agents::jobs_by_note(&conn, subject).unwrap();
        let (threads, _) = conversation(discuss::discussions(&conn, subject).unwrap(), "Me", &HashMap::new(), &Default::default(), jobs);
        let job = &threads[0].notes[0].agent_jobs[0];
        assert_eq!((job.agent.as_str(), job.display_name.as_str(), job.state.as_str()), ("claude", "Claude", "queued"));
        assert!(threads[1].notes[0].agent_jobs.is_empty());
    }

    #[test]
    fn agent_replies_are_shown_under_the_agents_name() {
        let (conn, repo) = setup();
        crate::users::create(&conn, "claude", "", "ai").unwrap();
        let number = tracker::create_issue(&conn, repo.id, "One", "", "ant").unwrap();
        let issue = tracker::issue(&conn, repo.id, number).unwrap().unwrap();
        let subject = Subject::Issue(issue.id);
        discuss::start_discussion(&conn, subject, "ant", "@claude why?").unwrap();
        let job = agents::claim_next(&conn).unwrap().unwrap();
        agents::complete(&conn, &job, "Because.").unwrap();

        let accounts = HashMap::from([("claude".to_string(), "Claude".to_string())]);
        let jobs = agents::jobs_by_note(&conn, subject).unwrap();
        let ai = std::collections::HashSet::from(["claude".to_string()]);
        let (threads, _) = conversation(discuss::discussions(&conn, subject).unwrap(), "Me", &accounts, &ai, jobs);
        let notes: Vec<_> = threads[0].notes.iter().map(|n| (n.author.as_str(), n.body.as_str())).collect();
        assert_eq!(notes, [("Me", "@claude why?"), ("Claude", "Because.")]);
        // PDF にするボタンは、AI のコメントにだけ出す。
        assert_eq!(threads[0].notes.iter().map(|n| n.by_agent).collect::<Vec<_>>(), [false, true]);
        assert_eq!(threads[0].notes[0].agent_jobs[0].state, "done");
    }
}
