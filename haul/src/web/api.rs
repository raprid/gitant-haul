//! JSON API。コマンドラインから使う。
//!
//! - `/-/api/v1/...`          全体（情報、グループ、リポジトリ、検索）
//! - `/<path>/-/api/v1/...`   そのグループ／リポジトリのもの
//!
//! 返すデータは [`super::data`] が組み立てる（画面と共通）。ここは URL の振り分けと、
//! リクエストの読み取り、エラーの JSON 化だけを受け持つ。

use axum::Json;
use axum::extract::{FromRequest, Query, Request, State};
use axum::http::{Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::browse::MAX_DIFF;
use super::data;
use super::pages::{self, Resource};
use super::pulls::{Ctx as PullCtx, MergeForm, NewForm, Range};
use super::{AppError, AppState};
use crate::api;
use crate::discuss::{self, Subject};
use crate::model::{self, Group, Repo, StoreError};
use crate::pulls::{self, PullState};
use crate::tracker;

// ---- エラー ----

enum ApiError {
    NotFound,
    /// リクエストの形の問題（400）。メッセージはそのまま返す。
    Bad(String),
    /// 内容の問題（422）: 空のタイトル、存在しないブランチ、マージできない状態など。
    Invalid(String),
    MethodNotAllowed,
    Internal(String),
}

impl From<AppError> for ApiError {
    fn from(e: AppError) -> Self {
        match e {
            AppError::NotFound => ApiError::NotFound,
            AppError::Internal(detail) => ApiError::Internal(detail),
        }
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        ApiError::Internal(e.to_string())
    }
}

impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> Self {
        ApiError::Internal(e.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            ApiError::NotFound => (StatusCode::NOT_FOUND, "not found".to_string()),
            ApiError::Bad(message) => (StatusCode::BAD_REQUEST, message),
            ApiError::Invalid(message) => (StatusCode::UNPROCESSABLE_ENTITY, message),
            ApiError::MethodNotAllowed => (StatusCode::METHOD_NOT_ALLOWED, "method not allowed".to_string()),
            ApiError::Internal(detail) => {
                eprintln!("gitant: internal error: {detail}");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal server error".to_string())
            }
        };
        (status, Json(api::ErrorBody { error: message })).into_response()
    }
}

type ApiResult = Result<Response, ApiError>;

/// 画面用のエラーを、API の形（JSON）の応答にする。
pub fn error(e: AppError) -> Response {
    ApiError::from(e).into_response()
}

fn json<T: serde::Serialize>(value: T) -> ApiResult {
    Ok(Json(value).into_response())
}

#[derive(Deserialize)]
struct StateQuery {
    state: Option<String>,
}

/// `?state=` の値。無ければ "open"。
fn state_param(uri: &Uri) -> String {
    Query::<StateQuery>::try_from_uri(uri)
        .ok()
        .and_then(|Query(query)| query.state)
        .unwrap_or_else(|| "open".to_string())
}

/// issue の `?state=`: `Some(true)` は open、`Some(false)` は closed、`None` は全部。
fn issue_filter(state: &str) -> Result<Option<bool>, ApiError> {
    match state {
        "open" => Ok(Some(true)),
        "closed" => Ok(Some(false)),
        "all" => Ok(None),
        other => Err(ApiError::Bad(format!("unknown state '{other}': use open, closed or all"))),
    }
}

fn pull_filter(state: &str) -> Result<&'static [PullState], ApiError> {
    match state {
        "open" => Ok(&[PullState::Open]),
        "merged" => Ok(&[PullState::Merged]),
        "closed" => Ok(&[PullState::Closed]),
        "all" => Ok(&[PullState::Open, PullState::Merged, PullState::Closed]),
        other => Err(ApiError::Bad(format!("unknown state '{other}': use open, merged, closed or all"))),
    }
}

// ---- 全体 ----

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

/// リクエスト本文の JSON を読む。`Content-Type: application/json` でなければ受け付けない
/// （他サイトのページから事前確認なしに送れる形式を通さないため）。
async fn body<T: DeserializeOwned>(req: Request) -> Result<T, ApiError> {
    let Json(value) = Json::<T>::from_request(req, &())
        .await
        .map_err(|rejection| ApiError::Bad(rejection.body_text()))?;
    Ok(value)
}

fn created<T: serde::Serialize>(value: T) -> ApiResult {
    Ok((StatusCode::CREATED, Json(value)).into_response())
}

fn no_content() -> ApiResult {
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// 入力の問題は 422、DB の問題は 500。
fn invalid(e: StoreError) -> ApiError {
    match e {
        StoreError::Invalid(message) => ApiError::Invalid(message),
        StoreError::Db(e) => e.into(),
    }
}

/// `/-/api/v1/...`
pub async fn global(State(state): State<AppState>, req: Request) -> Response {
    let rest = req.uri().path().strip_prefix("/-/api/v1").unwrap_or("").to_string();
    global_inner(&state, &rest, req)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}

async fn global_inner(state: &AppState, rest: &str, req: Request) -> ApiResult {
    let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    match (req.method().clone(), segments.as_slice()) {
        (Method::GET, [] | ["info"]) => json(api::Info {
            version: env!("CARGO_PKG_VERSION").to_string(),
            nickname: state.config().nickname.clone(),
            url: data::origin(state),
        }),
        (Method::GET, ["groups"]) => json(data::groups(state)?),
        // GitHub CLI に状態を尋ねるので、少し待つ。
        (Method::GET, ["settings"]) => json(data::settings(state).await?),
        (Method::POST, ["groups"]) => create_group(state, None, body(req).await?),
        (Method::GET, ["repos"]) => json(data::repos(state)?),
        (Method::GET, ["users"]) => json(data::users(state)?),
        (Method::POST, ["users"]) => {
            let new: api::NewUser = body(req).await?;
            let kind = if new.kind.is_empty() { "ai" } else { new.kind.as_str() };
            let user = crate::users::create(&state.db(), &new.name, &new.display_name, kind).map_err(invalid)?;
            created(data::user_json(user))
        }
        (Method::GET, ["users", name]) => {
            let user = crate::users::get(&state.db(), name)?.ok_or(ApiError::NotFound)?;
            json(data::user_json(user))
        }
        // どこからも指されていない添付画像を片付ける。起動時にも同じ処理が走る。
        (Method::POST, ["uploads", "sweep"]) => {
            let options: api::SweepUploads = body(req).await?;
            let removed = crate::uploads::sweep(&state.config().data_dir, &state.db(), options.all, options.dry_run)
                .map_err(ApiError::Internal)?;
            json(api::SweptUploads { removed, dry_run: options.dry_run })
        }
        (Method::GET, ["search"]) => {
            let Query(query) =
                Query::<SearchQuery>::try_from_uri(req.uri()).map_err(|e| ApiError::Bad(e.to_string()))?;
            json(data::search(state, query.q.trim())?)
        }
        (_, [] | ["info"] | ["settings"] | ["groups"] | ["repos"] | ["search"] | ["users"] | ["users", _]) => {
            Err(ApiError::MethodNotAllowed)
        }
        _ => Err(ApiError::NotFound),
    }
}

// ---- グループ ----

/// `/<path>/-/api/<rest>`。`rest` は `v1` から始まる。
pub async fn scoped(state: &AppState, resource: Resource, rest: &str, req: Request) -> Response {
    scoped_inner(state, resource, rest, req)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}

async fn scoped_inner(state: &AppState, resource: Resource, rest: &str, req: Request) -> ApiResult {
    let mut segments = rest.split('/').filter(|s| !s.is_empty());
    if segments.next() != Some("v1") {
        return Err(ApiError::NotFound);
    }
    let segments: Vec<&str> = segments.collect();
    match resource {
        Resource::Group(group) => group_api(state, group, &segments, req).await,
        Resource::Repo(repo) => repo_api(state, repo, &segments, req).await,
    }
}

fn create_group(state: &AppState, parent: Option<&Group>, new: api::NewGroup) -> ApiResult {
    let created_path =
        model::create_group(&state.db(), parent, new.path.trim(), &new.name, &new.description).map_err(invalid)?;
    let group = model::group_by_path(&state.db(), &created_path)?.ok_or(ApiError::NotFound)?;
    created(data::group_json(&data::origin(state), &group))
}

async fn group_api(state: &AppState, group: Group, segments: &[&str], req: Request) -> ApiResult {
    match (req.method().clone(), segments) {
        (Method::GET, []) => json(data::group_detail(state, &group).await?),
        (Method::PATCH, []) => {
            let edit: api::EditPlace = body(req).await?;
            let name = edit.name.unwrap_or_else(|| group.name.clone());
            let description = edit.description.unwrap_or_else(|| group.description.clone());
            model::update_group(&state.db(), group.id, &name, &description).map_err(invalid)?;
            let group = model::group_by_path(&state.db(), &group.full_path)?.ok_or(ApiError::NotFound)?;
            json(data::group_detail(state, &group).await?)
        }
        (Method::DELETE, []) => {
            pages::delete_group(state, &group).map_err(invalid)?;
            no_content()
        }
        (Method::POST, ["groups"]) => create_group(state, Some(&group), body(req).await?),
        (Method::POST, ["repos"]) => {
            let new: api::NewRepo = body(req).await?;
            let branch = match new.default_branch.trim() {
                "" => "main",
                branch => branch,
            };
            let import_url = new.import_url.trim();
            let created_path = if import_url.is_empty() {
                pages::create_repo(state, &group, new.path.trim(), &new.description, branch)
            } else {
                let branch = Some(new.default_branch.trim()).filter(|b| !b.is_empty());
                pages::import_repo(state, &group, new.path.trim(), &new.description, branch, import_url).await
            }
            .map_err(invalid)?;
            let repo = model::repo_by_path(&state.db(), &created_path)?.ok_or(ApiError::NotFound)?;
            created(data::repo(state, &repo).await)
        }
        (_, [] | ["groups"] | ["repos"]) => Err(ApiError::MethodNotAllowed),
        _ => Err(ApiError::NotFound),
    }
}

// ---- リポジトリ ----

async fn repo_api(state: &AppState, repo: Repo, segments: &[&str], req: Request) -> ApiResult {
    let origin = data::origin(state);
    let nickname = state.config().nickname.as_str();
    let user = state.config().user_name.as_str();
    let method = req.method().clone();
    // 変更後の状態を読み直して返す。
    let issue_detail = |number: i64| -> Result<api::IssueDetail, ApiError> {
        let issue = tracker::issue(&state.db(), repo.id, number)?.ok_or(ApiError::NotFound)?;
        Ok(data::issue_detail(state, &repo, &issue)?)
    };
    match (method, segments) {
        (Method::GET, []) => json(data::repo(state, &repo).await),
        (Method::PATCH, []) => {
            let edit: api::EditPlace = body(req).await?;
            pages::edit_repo(state, &repo, &edit).map_err(invalid)?;
            let repo = model::repo_by_path(&state.db(), &repo.full_path)?.ok_or(ApiError::NotFound)?;
            json(data::repo(state, &repo).await)
        }
        (Method::DELETE, []) => {
            let delete: api::DeleteRepo = body(req).await?;
            if delete.confirm != repo.full_path {
                return Err(ApiError::Invalid(format!(
                    "set \"confirm\" to \"{}\" to delete this repository",
                    repo.full_path
                )));
            }
            pages::delete_repo(state, &repo)?;
            no_content()
        }
        (_, []) => Err(ApiError::MethodNotAllowed),

        (Method::POST, ["sync"]) => json(pages::sync_repo(state, &repo).await.map_err(invalid)?),
        (_, ["sync"]) => Err(ApiError::MethodNotAllowed),
        (Method::POST, ["track"]) => {
            let track: api::TrackBranch = body(req).await?;
            pages::track_branch(state, &repo, &track.branch).await.map_err(invalid)?;
            json(data::refs(state, &repo).await?)
        }
        (_, ["track"]) => Err(ApiError::MethodNotAllowed),
        (Method::GET, ["refs"]) => json(data::refs(state, &repo).await?),

        (Method::GET, ["issues"]) => {
            let filter = issue_filter(&state_param(req.uri()))?;
            json(data::issues(&state.db(), &repo, filter, &origin, nickname)?)
        }
        (Method::POST, ["issues"]) => {
            let new: api::NewIssue = body(req).await?;
            let wanted = new.branch.as_deref().unwrap_or("");
            let branch = data::checked_issue_branch(state, &repo, wanted, None).await?.map_err(ApiError::Invalid)?;
            let purpose = tracker::Purpose::checked(new.purpose.as_deref().unwrap_or("")).map_err(invalid)?;
            let number = tracker::create_issue(&state.db(), repo.id, &new.title, &new.body, user).map_err(invalid)?;
            if branch.is_some() || purpose.is_some() {
                let db = state.db();
                let issue = tracker::issue(&db, repo.id, number)?.ok_or(ApiError::NotFound)?;
                if let Some(branch) = branch {
                    tracker::set_issue_branch(&db, issue.id, Some(&branch))?;
                }
                tracker::set_issue_purpose(&db, issue.id, purpose)?;
            }
            created(issue_detail(number)?)
        }
        (method, ["issues", number, tail @ ..]) => {
            let number: i64 = number.parse().map_err(|_| ApiError::NotFound)?;
            let issue = tracker::issue(&state.db(), repo.id, number)?.ok_or(ApiError::NotFound)?;
            match (method, tail) {
                (Method::GET, []) => json(data::issue_detail(state, &repo, &issue)?),
                (Method::PATCH, []) => {
                    let edit: api::EditItem = body(req).await?;
                    let open = match edit.state.as_deref() {
                        None => None,
                        Some("open") => Some(true),
                        Some("closed") => Some(false),
                        Some(other) => return Err(ApiError::Bad(format!("unknown state '{other}': use open or closed"))),
                    };
                    // 先に全部確かめて、半分だけ変わることがないようにする。
                    let branch = match edit.branch.as_deref() {
                        Some(wanted) => Some(
                            data::checked_issue_branch(state, &repo, wanted, issue.branch.as_deref())
                                .await?
                                .map_err(ApiError::Invalid)?,
                        ),
                        None => None,
                    };
                    let purpose = match edit.purpose.as_deref() {
                        Some(wanted) => Some(tracker::Purpose::checked(wanted).map_err(invalid)?),
                        None => None,
                    };
                    if edit.title.is_some() || edit.body.is_some() {
                        let title = edit.title.as_deref().unwrap_or(&issue.title);
                        let text = edit.body.as_deref().unwrap_or(&issue.body);
                        tracker::update_issue(&state.db(), issue.id, title, text).map_err(invalid)?;
                    }
                    if let Some(branch) = branch {
                        tracker::set_issue_branch(&state.db(), issue.id, branch.as_deref())?;
                    }
                    if let Some(purpose) = purpose {
                        tracker::set_issue_purpose(&state.db(), issue.id, purpose)?;
                    }
                    if let Some(open) = open {
                        tracker::set_issue_open(&state.db(), &issue, open, user)?;
                    }
                    json(issue_detail(number)?)
                }
                (_, []) => Err(ApiError::MethodNotAllowed),
                (method, tail) => conversation_api(state, Subject::Issue(issue.id), method, tail, req).await,
            }
        }

        (Method::GET, ["reviews" | "pulls"]) => {
            let filter = pull_filter(&state_param(req.uri()))?;
            json(data::pulls(state, &repo, &PullCtx::new(state, &repo), filter).await?)
        }
        (Method::POST, ["reviews" | "pulls"]) => {
            let new: api::NewPull = body(req).await?;
            let ctx = PullCtx::new(state, &repo);
            let form = NewForm {
                source: new.source_branch,
                target: new.target_branch,
                title: new.title,
                body: new.body,
            };
            let number = ctx.try_create(&form).await?.map_err(ApiError::Invalid)?;
            let pull = pulls::get(&state.db(), repo.id, number)?.ok_or(ApiError::NotFound)?;
            created(data::pull_detail(state, &repo, &ctx, &pull).await?)
        }
        // GitHub の Pull request から作る。
        (Method::POST, ["reviews" | "pulls", "import"]) => {
            let import: api::ImportPull = body(req).await?;
            let ctx = PullCtx::new(state, &repo);
            let number = ctx.try_import(&import.pull_request).await?.map_err(ApiError::Invalid)?;
            let pull = pulls::get(&state.db(), repo.id, number)?.ok_or(ApiError::NotFound)?;
            created(data::pull_detail(state, &repo, &ctx, &pull).await?)
        }
        (method, ["reviews" | "pulls", number, tail @ ..]) => {
            let number: i64 = number.parse().map_err(|_| ApiError::NotFound)?;
            let pull = pulls::get(&state.db(), repo.id, number)?.ok_or(ApiError::NotFound)?;
            let ctx = PullCtx::new(state, &repo);
            // 変更後の状態を読み直して返す。
            let reload = || -> Result<pulls::Pull, ApiError> {
                pulls::get(&state.db(), repo.id, number)?.ok_or(ApiError::NotFound)
            };
            match (method, tail) {
                (Method::GET, []) => json(data::pull_detail(state, &repo, &ctx, &pull).await?),
                (Method::PATCH, []) => {
                    let edit: api::EditItem = body(req).await?;
                    if let Some(other) = edit.state.as_deref().filter(|s| !matches!(*s, "open" | "closed")) {
                        return Err(ApiError::Bad(format!("unknown state '{other}': use open or closed")));
                    }
                    if edit.branch.is_some() {
                        return Err(ApiError::Bad("the branches of a review cannot be changed".to_string()));
                    }
                    if edit.title.is_some() || edit.body.is_some() {
                        let title = edit.title.as_deref().unwrap_or(&pull.title);
                        let text = edit.body.as_deref().unwrap_or(&pull.body);
                        pulls::update(&state.db(), pull.id, title, text).map_err(invalid)?;
                    }
                    if let Some(state_name) = edit.state.as_deref() {
                        ctx.try_set_state(&pull, state_name).await?.map_err(ApiError::Invalid)?;
                    }
                    json(data::pull_detail(state, &repo, &ctx, &reload()?).await?)
                }
                (_, []) => Err(ApiError::MethodNotAllowed),
                (Method::GET, ["commits"]) => {
                    let range: Option<Range> = ctx.range(&pull).await?;
                    json(data::pull_commits(&ctx, range.as_ref()).await?.0)
                }
                (Method::GET, ["diff"]) => pull_diff(&ctx, &pull).await,
                (Method::POST, ["merge"]) => {
                    let merge: api::Merge = body(req).await?;
                    if !matches!(merge.method.as_str(), "merge" | "squash" | "ff") {
                        return Err(ApiError::Bad(format!(
                            "unknown method '{}': use merge, squash or ff",
                            merge.method
                        )));
                    }
                    let form = MergeForm {
                        method: merge.method,
                        delete_branch: merge.delete_branch.then(|| "1".to_string()),
                    };
                    ctx.try_merge(&pull, &form).await?.map_err(ApiError::Invalid)?;
                    json(data::pull_detail(state, &repo, &ctx, &reload()?).await?)
                }
                (_, ["commits"] | ["diff"] | ["merge"]) => Err(ApiError::MethodNotAllowed),
                (method, tail) => conversation_api(state, Subject::Pull(pull.id), method, tail, req).await,
            }
        }
        // スレッドは ID だけでも扱える（どの issue / pull request のものかはサーバーが調べる）。
        (method, ["threads", id, ..]) => {
            let id: i64 = id.parse().map_err(|_| ApiError::NotFound)?;
            let subject = discuss::subject_of(&state.db(), repo.id, id)?.ok_or(ApiError::NotFound)?;
            conversation_api(state, subject, method, segments, req).await
        }
        // コメントも同じ。
        (method, ["notes", id]) => {
            let id: i64 = id.parse().map_err(|_| ApiError::NotFound)?;
            let thread = discuss::discussion_of_note(&state.db(), id)?.ok_or(ApiError::NotFound)?;
            let subject = discuss::subject_of(&state.db(), repo.id, thread)?.ok_or(ApiError::NotFound)?;
            conversation_api(state, subject, method, segments, req).await
        }
        (_, ["refs"] | ["issues"] | ["reviews"] | ["pulls"]) => Err(ApiError::MethodNotAllowed),
        _ => Err(ApiError::NotFound),
    }
}

// ---- 会話（issue と pull request で共通）----

/// `subject` のスレッドのうち、`id` のもの。
fn thread(state: &AppState, subject: Subject, id: i64) -> Result<api::Thread, ApiError> {
    let (threads, _) = data::conversation_of(state, subject)?;
    threads.into_iter().find(|thread| thread.id == id).ok_or(ApiError::NotFound)
}

fn delete_comment(state: &AppState, subject: Subject, note_id: i64, confirm: api::DeleteComment, what: &str) -> ApiResult {
    if confirm.confirm != note_id {
        return Err(ApiError::Invalid(format!("set \"confirm\" to {note_id} to delete this {what}")));
    }
    match discuss::delete_note(&state.db(), subject, note_id).map_err(invalid)? {
        Some(_) => no_content(),
        None => Err(ApiError::NotFound),
    }
}

/// コメント `note_id` を含むスレッド。
fn thread_of_note(state: &AppState, subject: Subject, note_id: i64) -> Result<api::Thread, ApiError> {
    let (threads, _) = data::conversation_of(state, subject)?;
    threads
        .into_iter()
        .find(|thread| thread.notes.iter().any(|note| note.id == note_id))
        .ok_or(ApiError::NotFound)
}

/// `<対象>/threads...` と `<対象>/notes...`。どれも、変更後のスレッドを返す。
async fn conversation_api(state: &AppState, subject: Subject, method: Method, tail: &[&str], req: Request) -> ApiResult {
    let user = state.config().user_name.as_str();
    match (method, tail) {
        (Method::POST, ["threads"]) => {
            let comment: api::Comment = body(req).await?;
            let note_id = {
                let db = state.db();
                let note_id = discuss::start_discussion(&db, subject, user, &comment.body).map_err(invalid)?;
                if matches!(subject, Subject::Issue(_)) {
                    let options = crate::agents::AskOptions { all_threads: comment.all_threads, all_branches: comment.all_branches };
                    crate::agents::set_ask_options(&db, note_id, options)?;
                }
                note_id
            };
            created(thread_of_note(state, subject, note_id)?)
        }
        (Method::GET, ["threads", id]) => {
            let id: i64 = id.parse().map_err(|_| ApiError::NotFound)?;
            json(thread(state, subject, id)?)
        }
        (Method::PATCH, ["threads", id]) => {
            let id: i64 = id.parse().map_err(|_| ApiError::NotFound)?;
            let edit: api::EditThread = body(req).await?;
            if !discuss::set_resolved(&state.db(), subject, id, edit.resolved)? {
                return Err(ApiError::NotFound);
            }
            json(thread(state, subject, id)?)
        }
        (Method::POST, ["threads", id, "replies"]) => {
            let id: i64 = id.parse().map_err(|_| ApiError::NotFound)?;
            let comment: api::Comment = body(req).await?;
            {
                let db = state.db();
                let note_id = discuss::reply(&db, subject, id, user, &comment.body).map_err(invalid)?.ok_or(ApiError::NotFound)?;
                if matches!(subject, Subject::Issue(_)) {
                    let options = crate::agents::AskOptions { all_threads: comment.all_threads, all_branches: comment.all_branches };
                    crate::agents::set_ask_options(&db, note_id, options)?;
                }
            }
            created(thread(state, subject, id)?)
        }
        (Method::PATCH, ["notes", id]) => {
            let id: i64 = id.parse().map_err(|_| ApiError::NotFound)?;
            let comment: api::Comment = body(req).await?;
            if discuss::note(&state.db(), subject, id)?.is_none() {
                return Err(ApiError::NotFound);
            }
            discuss::update_note(&state.db(), id, &comment.body).map_err(invalid)?;
            json(thread_of_note(state, subject, id)?)
        }
        // コメントを消す。スレッドの最初のコメントなら、スレッドごと消える。
        (Method::DELETE, ["notes", id]) => {
            let id: i64 = id.parse().map_err(|_| ApiError::NotFound)?;
            delete_comment(state, subject, id, body(req).await?, "comment")
        }
        // スレッドを消す（最初のコメントを消すのと同じ）。
        (Method::DELETE, ["threads", id]) => {
            let id: i64 = id.parse().map_err(|_| ApiError::NotFound)?;
            let opener = thread(state, subject, id)?.notes.first().map(|note| note.id).ok_or(ApiError::NotFound)?;
            let confirm: api::DeleteComment = body(req).await?;
            if confirm.confirm != id {
                return Err(ApiError::Invalid(format!("set \"confirm\" to {id} to delete this thread")));
            }
            delete_comment(state, subject, opener, api::DeleteComment { confirm: opener }, "thread")
        }
        (_, ["threads"] | ["threads", _] | ["threads", _, "replies"] | ["notes", _]) => Err(ApiError::MethodNotAllowed),
        _ => Err(ApiError::NotFound),
    }
}

/// unified diff をそのままテキストで返す。大きすぎるときは途中まで（`X-Gitant-Truncated: 1` が付く）。
async fn pull_diff(ctx: &PullCtx<'_>, pull: &pulls::Pull) -> ApiResult {
    let Some(range) = ctx.range(pull).await? else {
        return Err(ApiError::Invalid(
            "the source or target branch no longer exists, so there is no diff".to_string(),
        ));
    };
    let (text, truncated) = ctx.git.diff(&range.base, &range.head, MAX_DIFF).await?;
    let mut response = ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response();
    if truncated {
        response
            .headers_mut()
            .insert("x-gitant-truncated", header::HeaderValue::from_static("1"));
    }
    Ok(response)
}
