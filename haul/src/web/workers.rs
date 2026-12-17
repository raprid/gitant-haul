//! Settings の Workers: ワーカーの一覧、登録、状態、CLI のログイン。
//!
//! ワーカー（gitant-worker）は、ここで登録して、表示されたトークンで接続する。CLI（Claude Code・Codex・
//! GitHub CLI）の状態は、ワーカーが報告したものを出す。ログインも、ここから始められる: 実際にコマンドを
//! 動かすのはワーカーで、認可のページの URL とコードが、ここに中継されてくる。

use askama::Template;
use axum::Form;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use crate::protocol::{CliStatus, Instruction, LoginProgress, WorkerStatus};
use crate::workers::{self, Worker};
use crate::{dispatch, model};
use serde::Deserialize;

use super::pages::ok;
use super::{AppError, AppState, Flash};
use crate::timefmt::{ago, now};

/// 設定画面の知らせを置く鍵（[`super::settings`] と同じ場所を使う）。
const FLASH_KEY: i64 = 0;

/// CLI 1 つ分の、画面に出す形。
pub struct CliView {
    pub status: CliStatus,
    pub title: &'static str,
    pub detail: &'static str,
    /// 進行中か、終わったばかりのログイン。
    pub login: Option<LoginProgress>,
}

impl CliView {
    /// ログインの途中か。
    pub fn logging_in(&self) -> bool {
        self.login.as_ref().is_some_and(|login| login.state == "running")
    }
}

/// 状態ごとの見出しと説明。
fn state_text(state: &str) -> (&'static str, &'static str) {
    match state {
        "logged_in" => ("Logged in", "Requests on this worker run with this login."),
        "logged_out" => ("Not logged in", "Log in to use it on this worker."),
        "not_installed" => ("Not installed", "The command was not found on this worker."),
        _ => ("Unknown", "The login status could not be determined."),
    }
}

/// ワーカー 1 台分の、画面に出す形。
pub struct WorkerView {
    pub worker: Worker,
    pub online: bool,
    /// 「connected」「last seen 3 minutes ago」「never connected」
    pub seen: String,
    pub running: usize,
    pub clis: Vec<CliView>,
    /// CLI の状態を調べた時期。まだなら空。
    pub checked: String,
    pub sandbox: bool,
    pub home: String,
    /// コンテナの中でシェルを開くコマンド。出せないときは空で、理由が `terminal_unavailable` に入る。
    pub terminal: String,
    pub terminal_unavailable: String,
}

impl WorkerView {
    pub fn new(state: &AppState, worker: Worker) -> Result<WorkerView, AppError> {
        let now = now();
        let online = worker.online(now);
        let seen = match (online, worker.last_seen_at) {
            (true, _) => "connected".to_string(),
            (false, Some(seen)) => format!("last seen {}", ago(now, seen)),
            (false, None) => "never connected".to_string(),
        };
        let reported: WorkerStatus = worker.status.as_deref().and_then(|text| serde_json::from_str(text).ok()).unwrap_or_default();
        let logins = state.hub().logins(worker.id);
        let clis = reported
            .clis
            .into_iter()
            .map(|status| {
                let (title, detail) = state_text(&status.state);
                CliView { login: logins.iter().find(|login| login.cli == status.name).cloned(), title, detail, status }
            })
            .collect();
        let (terminal, terminal_unavailable) = if !online {
            (String::new(), "The worker is not connected.".to_string())
        } else if reported.container.is_empty() || reported.home.is_empty() {
            (String::new(), "The worker does not report a container to open a shell in. It must run in Docker, on a version that reports it.".to_string())
        } else {
            match super::pulls::terminal_command(&reported.container, &reported.home) {
                Some(command) => (command, String::new()),
                None => (String::new(), format!("The worker reports a container name that cannot be used in a command: {}", reported.container)),
            }
        };
        Ok(WorkerView {
            terminal,
            terminal_unavailable,
            running: dispatch::running_on(&state.db(), worker.id)?,
            online,
            seen,
            clis,
            checked: if reported.checked_at > 0 { ago(now, reported.checked_at) } else { String::new() },
            sandbox: reported.sandbox,
            home: reported.home,
            worker,
        })
    }
}

#[derive(Template)]
#[template(path = "workers.html")]
struct WorkersPage {
    workers: Vec<WorkerView>,
    flash: Option<Flash>,
}

#[derive(Template)]
#[template(path = "worker.html")]
struct WorkerPage {
    view: WorkerView,
    /// 作ったばかりのトークン。この 1 回だけ出す。
    token: Option<String>,
    /// このサーバーの URL（ワーカーの起動のしかたの案内に使う）。
    port: u16,
    /// 引き継ぎも含めて、このワーカーに任されているリポジトリ。
    repos: Vec<String>,
    /// このワーカーを名指しで選んでいるグループとリポジトリ。
    chosen_groups: Vec<String>,
    chosen_repos: Vec<String>,
    /// 付け替え先にできる、ほかのワーカー。
    others: Vec<Worker>,
    /// 消すのに、付け替え先が要るか。
    needs_replacement: bool,
    /// エージェントごとの、モデルの選択。
    models: Vec<ModelChoice>,
    /// ログインの様子を見るために、画面を自動で読み直すか。
    refresh: bool,
    flash: Option<Flash>,
}

fn said(error: model::StoreError) -> Result<String, AppError> {
    match error {
        model::StoreError::Invalid(message) => Ok(message),
        model::StoreError::Db(e) => Err(e.into()),
    }
}

fn back(id: i64) -> Response {
    Redirect::to(&format!("/-/settings/workers/{id}")).into_response()
}

fn found(state: &AppState, id: i64) -> Result<Worker, AppError> {
    workers::get(&state.db(), id)?.ok_or(AppError::NotFound)
}

pub async fn list(State(state): State<AppState>) -> Result<Response, AppError> {
    let listed = workers::list(&state.db())?;
    let workers = listed.into_iter().map(|worker| WorkerView::new(&state, worker)).collect::<Result<_, _>>()?;
    ok(WorkersPage { workers, flash: state.take_flash(FLASH_KEY) })
}

fn detail(state: &AppState, worker: Worker, token: Option<String>) -> Result<Response, AppError> {
    let (repos, (chosen_groups, chosen_repos), others) = {
        let db = state.db();
        let others: Vec<Worker> = workers::list(&db)?.into_iter().filter(|other| other.id != worker.id).collect();
        (workers::repos_of(&db, worker.id)?, workers::chosen_by(&db, worker.id)?, others)
    };
    let models = {
        let db = state.db();
        crate::models::agents()
            .map(|(agent, families)| {
                Ok(ModelChoice {
                    agent,
                    title: if agent == "claude" { "Claude" } else { "Codex" },
                    builtin: families.first().copied().unwrap_or_default(),
                    families,
                    chosen: workers::model_of(&db, worker.id, agent)?.unwrap_or_default(),
                })
            })
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let needs_replacement = !chosen_groups.is_empty() || !chosen_repos.is_empty() || (worker.is_default && !others.is_empty());
    let view = WorkerView::new(state, worker)?;
    // ログインを始めた直後は、URL が出るまで読み直す。コードの入力欄があるときは、入力を消さないよう、読み直さない。
    let refresh = token.is_none()
        && view.clis.iter().filter_map(|cli| cli.login.as_ref()).any(|login| login.state == "running" && (login.url.is_none() || !login.wants_code));
    ok(WorkerPage {
        view,
        token,
        port: state.config().port,
        repos,
        chosen_groups,
        chosen_repos,
        others,
        needs_replacement,
        models,
        refresh,
        flash: state.take_flash(FLASH_KEY),
    })
}

pub async fn show(State(state): State<AppState>, Path(id): Path<i64>) -> Result<Response, AppError> {
    let worker = found(&state, id)?;
    detail(&state, worker, None)
}

#[derive(Deserialize)]
pub struct NewWorker {
    #[serde(default)]
    name: String,
}

/// `POST /-/settings/workers`: ワーカーを登録して、トークンを見せる。
pub async fn create(State(state): State<AppState>, Form(form): Form<NewWorker>) -> Result<Response, AppError> {
    let added = workers::add(&state.db(), &form.name);
    match added {
        Ok((worker, token)) => detail(&state, worker, Some(token)),
        Err(error) => {
            state.set_flash(FLASH_KEY, said(error)?, false);
            Ok(Redirect::to("/-/settings/workers").into_response())
        }
    }
}

#[derive(Deserialize)]
pub struct WorkerAction {
    /// 付け替え先のワーカー（消すとき）。
    #[serde(default)]
    replacement: String,
    /// エージェントごとのモデル（`models` のとき）。空なら、元々の既定。
    #[serde(default)]
    claude: String,
    #[serde(default)]
    codex: String,
}

/// モデルの選択欄、エージェント 1 つ分。
pub struct ModelChoice {
    /// "claude" / "codex"
    pub agent: &'static str,
    pub title: &'static str,
    /// 元々の既定の系統。
    pub builtin: &'static str,
    pub families: &'static [&'static str],
    /// 選んである系統。空なら、元々の既定。
    pub chosen: String,
}

/// `POST /-/settings/workers/<id>/<action>`
pub async fn act(State(state): State<AppState>, Path((id, action)): Path<(i64, String)>, Form(form): Form<WorkerAction>) -> Result<Response, AppError> {
    let worker = found(&state, id)?;
    match action.as_str() {
        "default" => {
            workers::set_default(&state.db(), id)?;
            state.set_flash(FLASH_KEY, format!("`{}` is now the default worker.", worker.name), true);
        }
        "token" => {
            let token = workers::renew_token(&state.db(), id).map_err(|error| AppError::Internal(format!("{error:?}")))?;
            return detail(&state, worker, Some(token));
        }
        "models" => {
            let saved = {
                let db = state.db();
                [("claude", &form.claude), ("codex", &form.codex)]
                    .into_iter()
                    .try_for_each(|(agent, family)| workers::set_model(&db, id, agent, Some(family)))
            };
            match saved {
                Ok(()) => state.set_flash(FLASH_KEY, format!("Saved the models of `{}`. They are used from the next request on.", worker.name), true),
                Err(error) => state.set_flash(FLASH_KEY, said(error)?, false),
            }
        }
        "check" => {
            state.hub().instruct(id, Instruction::Check);
            state.set_flash(FLASH_KEY, "Asked the worker to check again. Reload in a moment.".to_string(), true);
        }
        "remove" => {
            let removed = workers::remove(&state.db(), id, form.replacement.parse().ok());
            return Ok(match removed {
                Ok(()) => {
                    state.hub().forget(id);
                    state.set_flash(FLASH_KEY, format!("Removed the worker `{}`.", worker.name), true);
                    Redirect::to("/-/settings/workers").into_response()
                }
                Err(error) => {
                    state.set_flash(FLASH_KEY, said(error)?, false);
                    back(id)
                }
            });
        }
        _ => return Err(AppError::NotFound),
    }
    Ok(back(id))
}

#[derive(Deserialize)]
pub struct LoginForm {
    #[serde(default)]
    code: String,
}

/// `POST /-/settings/workers/<id>/cli/<cli>/<action>`: CLI のログインとログアウト。動かすのはワーカー。
pub async fn cli(
    State(state): State<AppState>,
    Path((id, cli, action)): Path<(i64, String, String)>,
    Form(form): Form<LoginForm>,
) -> Result<Response, AppError> {
    let worker = found(&state, id)?;
    if !matches!(cli.as_str(), "claude" | "codex" | "gh") {
        return Err(AppError::NotFound);
    }
    if action == "dismiss" {
        state.hub().clear_login(id, &cli);
        return Ok(back(id));
    }
    if !worker.online(now()) {
        state.set_flash(FLASH_KEY, format!("`{}` is not connected, so it cannot do this now.", worker.name), false);
        return Ok(back(id));
    }
    let instruction = match action.as_str() {
        "login" => Instruction::Login { cli },
        "logout" => Instruction::Logout { cli },
        "cancel" => Instruction::LoginCancel { cli },
        "code" if !form.code.trim().is_empty() => Instruction::LoginCode { cli, code: form.code.trim().to_string() },
        "code" => return Ok(back(id)),
        _ => return Err(AppError::NotFound),
    };
    state.hub().instruct(id, instruction);
    // ワーカーが受け取って、様子を伝えてくるまで、少し待ってから画面を出す。
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    Ok(back(id))
}
