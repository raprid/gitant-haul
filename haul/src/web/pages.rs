//! グループとリポジトリの画面（一覧・作成・編集・削除）。

use askama::Template;
use axum::extract::{FromRequest, Query, Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Form;
use serde::Deserialize;

use super::{AppError, AppState, api as json_api, browse, data, git_http, issues, pulls};
use crate::api;
use crate::git;
use crate::model::{self, Group, Repo, StoreError};
use crate::timefmt::{ago, now};

// ---- 共通 ----

pub(super) struct Crumb {
    pub label: String,
    pub href: String,
}

/// `acme/tools/cli` → acme, tools, cli それぞれへのリンク。
pub(super) fn crumbs(full_path: &str) -> Vec<Crumb> {
    let mut href = String::new();
    full_path
        .split('/')
        .map(|segment| {
            href.push('/');
            href.push_str(segment);
            Crumb {
                label: segment.to_string(),
                href: href.clone(),
            }
        })
        .collect()
}

pub(super) fn render(status: StatusCode, page: impl Template) -> Result<Response, AppError> {
    Ok((status, Html(page.render()?)).into_response())
}

pub(super) fn ok(page: impl Template) -> Result<Response, AppError> {
    render(StatusCode::OK, page)
}

/// 入力エラーはフォームの再表示に、DB エラーは 500 に振り分ける。
pub(super) fn form_error(e: StoreError) -> Result<String, AppError> {
    match e {
        StoreError::Invalid(message) => Ok(message),
        StoreError::Db(e) => Err(e.into()),
    }
}

/// 作成フォームのパンくず。トップレベルに作るときは空。
fn parent_crumbs(parent: &str) -> Vec<Crumb> {
    if parent.is_empty() { Vec::new() } else { crumbs(parent) }
}

/// `parent` の下に作るものの URL の、入力するパスより前の部分。
fn url_base(state: &AppState, parent: &str) -> String {
    let port = state.config().port;
    if parent.is_empty() {
        format!("http://localhost:{port}/")
    } else {
        format!("http://localhost:{port}/{parent}/")
    }
}

fn see(path: &str) -> Response {
    Redirect::to(&format!("/{path}")).into_response()
}

// ---- トップ ----

#[derive(Template)]
#[template(path = "index.html")]
struct IndexPage {
    groups: Vec<api::Group>,
}

pub async fn index(State(state): State<AppState>) -> Result<Response, AppError> {
    ok(IndexPage {
        groups: data::groups(&state)?,
    })
}

// ---- グループ作成 ----

#[derive(Deserialize)]
pub struct NewGroupQuery {
    #[serde(default)]
    parent: String,
}

#[derive(Deserialize)]
pub struct NewGroupForm {
    #[serde(default)]
    parent: String,
    slug: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
}

#[derive(Template)]
#[template(path = "group_new.html")]
struct GroupNewPage<'a> {
    crumbs: Vec<Crumb>,
    /// 入力するパスの前に付く URL（`http://localhost:7300/acme/`）。
    url_base: String,
    parent: &'a str,
    slug: &'a str,
    name: &'a str,
    description: &'a str,
    error: Option<String>,
}

/// `parent` が空ならトップレベル（`None`）。指定されているのに存在しなければ 404。
fn find_parent(state: &AppState, parent: &str) -> Result<Option<Group>, AppError> {
    if parent.is_empty() {
        return Ok(None);
    }
    match model::group_by_path(&state.db(), parent)? {
        Some(group) => Ok(Some(group)),
        None => Err(AppError::NotFound),
    }
}

pub async fn new_group_form(
    State(state): State<AppState>,
    Query(query): Query<NewGroupQuery>,
) -> Result<Response, AppError> {
    find_parent(&state, &query.parent)?;
    ok(GroupNewPage {
        crumbs: parent_crumbs(&query.parent),
        url_base: url_base(&state, &query.parent),
        parent: &query.parent,
        slug: "",
        name: "",
        description: "",
        error: None,
    })
}

pub async fn new_group(
    State(state): State<AppState>,
    Form(form): Form<NewGroupForm>,
) -> Result<Response, AppError> {
    let parent = find_parent(&state, &form.parent)?;
    let slug = form.slug.trim();
    let created = model::create_group(&state.db(), parent.as_ref(), slug, &form.name, &form.description);
    match created {
        Ok(full_path) => Ok(see(&full_path)),
        Err(e) => render(
            StatusCode::UNPROCESSABLE_ENTITY,
            GroupNewPage {
                crumbs: parent_crumbs(&form.parent),
                url_base: url_base(&state, &form.parent),
                parent: &form.parent,
                slug,
                name: &form.name,
                description: &form.description,
                error: Some(form_error(e)?),
            },
        ),
    }
}

// ---- リポジトリ作成 ----

#[derive(Deserialize)]
pub struct NewRepoQuery {
    group: String,
}

#[derive(Deserialize)]
pub struct NewRepoForm {
    group: String,
    slug: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    default_branch: String,
    #[serde(default)]
    import_url: String,
}

#[derive(Template)]
#[template(path = "repo_new.html")]
struct RepoNewPage<'a> {
    import_url: &'a str,
    crumbs: Vec<Crumb>,
    url_base: String,
    group: &'a str,
    slug: &'a str,
    description: &'a str,
    default_branch: &'a str,
    error: Option<String>,
}

pub async fn new_repo_form(
    State(state): State<AppState>,
    Query(query): Query<NewRepoQuery>,
) -> Result<Response, AppError> {
    if model::group_by_path(&state.db(), &query.group)?.is_none() {
        return Err(AppError::NotFound);
    }
    ok(RepoNewPage {
        crumbs: parent_crumbs(&query.group),
        url_base: url_base(&state, &query.group),
        group: &query.group,
        slug: "",
        description: "",
        default_branch: "main",
        import_url: "",
        error: None,
    })
}

pub async fn new_repo(
    State(state): State<AppState>,
    Form(form): Form<NewRepoForm>,
) -> Result<Response, AppError> {
    let Some(group) = model::group_by_path(&state.db(), &form.group)? else {
        return Err(AppError::NotFound);
    };
    let slug = form.slug.trim();
    let branch = match form.default_branch.trim() {
        "" => "main",
        branch => branch,
    };
    let import_url = form.import_url.trim();
    let result = if import_url.is_empty() {
        create_repo(&state, &group, slug, &form.description, branch)
    } else {
        // 取り込むときは、既定ブランチも取り込み元に合わせる。
        import_repo(&state, &group, slug, &form.description, None, import_url).await
    };
    match result {
        Ok(full_path) => Ok(see(&full_path)),
        Err(e) => render(
            StatusCode::UNPROCESSABLE_ENTITY,
            RepoNewPage {
                crumbs: parent_crumbs(&form.group),
                url_base: url_base(&state, &form.group),
                group: &form.group,
                slug,
                description: &form.description,
                default_branch: branch,
                import_url,
                error: Some(form_error(e)?),
            },
        ),
    }
}

/// DB の行と bare リポジトリを両方作る。片方だけ残らないよう、git 側が失敗したら行を戻す。
pub(super) fn create_repo(
    state: &AppState,
    group: &Group,
    slug: &str,
    description: &str,
    branch: &str,
) -> Result<String, StoreError> {
    if !git::is_valid_branch_name(branch) {
        return Err(StoreError::Invalid(format!("'{branch}' is not a valid branch name.")));
    }
    let mut db = state.db();
    let tx = db.transaction()?;
    let full_path = model::create_repo(&tx, group, slug, description, branch)?;
    let dir = git::repo_dir(&state.config().repos_dir(), &full_path);
    if let Err(e) = git::init_bare(&dir, branch) {
        // tx は drop でロールバックされる。
        return Err(StoreError::Invalid(format!("Could not create the repository on disk: {e}")));
    }
    tx.commit()?;
    Ok(full_path)
}

/// 取り込み元（GitHub など）からブランチとタグを取り込んで、リポジトリを作る。
/// 以後もそこから追従できるよう、URL を覚えておく。取り込めなければ、作ったものは消す。
///
/// `branch` が `None` なら、既定ブランチは取り込み元のものに合わせる。
pub(super) async fn import_repo(
    state: &AppState,
    group: &Group,
    slug: &str,
    description: &str,
    branch: Option<&str>,
    url: &str,
) -> Result<String, StoreError> {
    // 先に取り込み元へ届くかを確かめる。届かないなら、何も作らない。
    let upstream_branch = crate::upstream::default_branch(url).await.map_err(StoreError::Invalid)?;
    let branch = branch.map(str::to_string).or(upstream_branch).unwrap_or_else(|| "main".to_string());
    let full_path = create_repo(state, group, slug, description, &branch)?;
    let repo = model::repo_by_path(&state.db(), &full_path)?
        .ok_or_else(|| StoreError::Invalid("The repository disappeared while it was being created.".into()))?;
    model::set_upstream(&state.db(), repo.id, url)?;
    let dir = git::repo_dir(&state.config().repos_dir(), &full_path);
    if let Err(error) = crate::upstream::fetch(&dir, url).await {
        let _ = delete_repo(state, &repo);
        return Err(StoreError::Invalid(error));
    }
    // `git clone` と同じく、こちらに作るのは既定ブランチだけ。ほかは origin 側にある。
    // 取り込み元が空なら、作るものが無い。
    let _ = crate::upstream::track(&dir, &branch).await;
    Ok(full_path)
}

/// 取り込み元から fetch して、ブランチとタグを追従させる。
pub(super) async fn sync_repo(state: &AppState, repo: &Repo) -> Result<api::SyncResult, StoreError> {
    if repo.upstream_url.is_empty() {
        return Err(StoreError::Invalid(format!(
            "{} has no upstream. Set one in the repository settings, or with `gitant repo edit --upstream <url>`.",
            repo.full_path
        )));
    }
    let dir = git::repo_dir(&state.config().repos_dir(), &repo.full_path);
    let summary = crate::upstream::fetch(&dir, &repo.upstream_url).await.map_err(StoreError::Invalid)?;
    // 取り込み元でマージされたレビューを merged にし、残りは見えている範囲を覚え直す。
    let merged = pulls::Ctx::new(state, repo).after_fetch().await.map_err(|_| {
        StoreError::Invalid("Fetched, but the reviews could not be checked against the upstream.".into())
    })?;
    Ok(api::SyncResult {
        merged,
        upstream_url: repo.upstream_url.clone(),
        created: summary.created,
        updated: summary.updated,
        removed: summary.removed,
        forwarded: summary.forwarded,
        kept: summary.kept,
    })
}

/// origin のブランチから、同じ名前のブランチを作る。
pub(super) async fn track_branch(state: &AppState, repo: &Repo, branch: &str) -> Result<(), StoreError> {
    let dir = git::repo_dir(&state.config().repos_dir(), &repo.full_path);
    crate::upstream::track(&dir, branch.trim()).await.map_err(StoreError::Invalid)
}

/// リポジトリの設定を変える。`None` の項目は変えない。
pub(super) fn edit_repo(state: &AppState, repo: &Repo, edit: &api::EditPlace) -> Result<(), StoreError> {
    let dir = git::repo_dir(&state.config().repos_dir(), &repo.full_path);
    // 先に全部を確かめて、途中まで変わった状態を作らない。
    let branch = edit.default_branch.as_deref().map(str::trim).filter(|b| *b != repo.default_branch);
    if let Some(branch) = branch {
        if !git::is_valid_branch_name(branch) {
            return Err(StoreError::Invalid(format!("'{branch}' is not a valid branch name.")));
        }
        // 空のリポジトリでは、これから push するブランチの名前を先に決められる。
        if git::has_any_branch(&dir) && !git::has_branch(&dir, branch) {
            return Err(StoreError::Invalid(format!("There is no branch '{branch}' in {}.", repo.full_path)));
        }
    }
    let upstream = edit.upstream_url.as_deref().map(str::trim).filter(|u| *u != repo.upstream_url);
    if let Some(url) = upstream.filter(|u| !u.is_empty()) {
        crate::upstream::check_url(url).map_err(StoreError::Invalid)?;
    }

    let db = state.db();
    if let Some(description) = &edit.description {
        model::update_repo(&db, repo.id, description)?;
    }
    if let Some(branch) = branch {
        git::set_head(&dir, branch)
            .map_err(|e| StoreError::Invalid(format!("Could not change the default branch: {e}")))?;
        model::set_default_branch(&db, repo.id, branch)?;
    }
    if let Some(url) = upstream {
        model::set_upstream(&db, repo.id, url)?;
    }
    Ok(())
}

// ---- /<path>... の振り分け ----

#[derive(Debug, PartialEq)]
enum Target<'a> {
    /// `/<repo>.git/<rest>`
    Git { repo: &'a str, rest: &'a str },
    /// `/<repo>.git`（ブラウザで clone URL を開いた場合）
    GitRoot { repo: &'a str },
    /// `/<path>/-/<action>`
    Action { path: &'a str, action: &'a str },
    /// `/<path>`
    View { path: &'a str },
}

/// URL パスを解釈する。グループ／リポジトリのパス部分が slug 規則に合わなければ `None`。
fn parse_target(uri_path: &str) -> Option<Target<'_>> {
    let path = uri_path.strip_prefix('/')?;
    let path = path.strip_suffix('/').unwrap_or(path);
    // `/-/` を先に見る。ファイルパスに `.git/` を含む閲覧 URL を git のエンドポイントと取り違えないため。
    // slug は `.git` で終われないので、それ以外で `.git/` が現れるのはリポジトリパスの終端だけになる。
    let target = if let Some((path, action)) = path.split_once("/-/") {
        Target::Action { path, action }
    } else if let Some((repo, rest)) = path.split_once(".git/") {
        Target::Git { repo, rest }
    } else if let Some(repo) = path.strip_suffix(".git") {
        Target::GitRoot { repo }
    } else {
        Target::View { path }
    };
    let resource = match target {
        Target::Git { repo, .. } | Target::GitRoot { repo } => repo,
        Target::Action { path, .. } | Target::View { path } => path,
    };
    model::is_valid_path(resource).then_some(target)
}

pub(super) enum Resource {
    Group(Group),
    Repo(Repo),
}

fn find_resource(state: &AppState, path: &str) -> Result<Resource, AppError> {
    let db = state.db();
    if let Some(group) = model::group_by_path(&db, path)? {
        return Ok(Resource::Group(group));
    }
    if let Some(repo) = model::repo_by_path(&db, path)? {
        return Ok(Resource::Repo(repo));
    }
    Err(AppError::NotFound)
}

pub async fn dispatch(State(state): State<AppState>, req: Request) -> Result<Response, AppError> {
    let uri_path = req.uri().path().to_string();
    let target = parse_target(&uri_path).ok_or(AppError::NotFound)?;
    let method = req.method().clone();

    match target {
        Target::Git { repo, rest } => git_http::serve(&state, repo, rest, req).await,
        Target::GitRoot { repo } => Ok(see(repo)),
        Target::View { path } if method == Method::GET => match find_resource(&state, path)? {
            Resource::Group(group) => group_page(&state, group).await,
            Resource::Repo(repo) => browse::home(&state, repo).await,
        },
        Target::Action { path, action } => {
            // action は `edit` のような単語か、`tree/main/src` のように対象を続けたもの。
            let (verb, rest) = action.split_once('/').unwrap_or((action, ""));
            if verb == "api" {
                // API では、対象が無いときも HTML ではなく JSON で答える。
                return Ok(match find_resource(&state, path) {
                    Ok(resource) => json_api::scoped(&state, resource, rest, req).await,
                    Err(e) => json_api::error(e),
                });
            }
            let resource = find_resource(&state, path)?;
            match (resource, verb, method) {
                (Resource::Group(group), "edit", Method::GET) if rest.is_empty() => group_edit_page(&state, &group, None),
                (Resource::Group(group), "edit", Method::POST) if rest.is_empty() => {
                    let Form(form) = Form::from_request(req, &state).await?;
                    group_update(&state, group, form)
                }
                (Resource::Group(group), "delete", Method::POST) if rest.is_empty() => group_delete(&state, group),
                (Resource::Group(group), "issues", _) => issues::handle_group(&state, group, rest, req).await,
                (Resource::Repo(repo), "edit", Method::GET) if rest.is_empty() => repo_edit_page(&state, &repo, None),
                (Resource::Repo(repo), "edit", Method::POST) if rest.is_empty() => {
                    let Form(form) = Form::from_request(req, &state).await?;
                    repo_update(&state, repo, form)
                }
                (Resource::Group(group), "worker", Method::POST) if rest.is_empty() => {
                    let Form(form): Form<WorkerForm> = Form::from_request(req, &state).await?;
                    let worker = chosen_worker(&state, &form)?;
                    crate::workers::choose_for_group(&state.db(), group.id, worker)?;
                    Ok(see(&format!("{}/-/edit", group.full_path)))
                }
                (Resource::Repo(repo), "worker", Method::POST) if rest.is_empty() => {
                    let Form(form): Form<WorkerForm> = Form::from_request(req, &state).await?;
                    let worker = chosen_worker(&state, &form)?;
                    crate::workers::choose_for_repo(&state.db(), repo.id, worker)?;
                    Ok(see(&format!("{}/-/edit", repo.full_path)))
                }
                (Resource::Repo(repo), "setup", Method::POST) => {
                    let Form(form): Form<SetupForm> = Form::from_request(req, &state).await?;
                    repo_setup(&state, &repo, rest, form)
                }
                (Resource::Repo(repo), "sync", Method::POST) if rest.is_empty() => {
                    let form = Form::<SyncForm>::from_request(req, &state).await.map(|Form(form)| form).unwrap_or_default();
                    repo_sync(&state, repo, form).await
                }
                (Resource::Repo(repo), "pull", Method::POST) if rest.is_empty() => {
                    let Form(form): Form<TrackForm> = Form::from_request(req, &state).await?;
                    let branch = form.branch.trim();
                    let dir = git::repo_dir(&state.config().repos_dir(), &repo.full_path);
                    let (message, ok) = if repo.upstream_url.is_empty() {
                        ("This repository has no upstream to pull from.".to_string(), false)
                    } else {
                        match crate::upstream::pull(&dir, &repo.upstream_url, branch).await {
                            Ok(pulled) => pulled.sentence(branch),
                            Err(error) => (error, false),
                        }
                    };
                    state.set_flash(repo.id, message, ok);
                    Ok(see(&format!("{}/-/branches", repo.full_path)))
                }
                (Resource::Repo(repo), "track", Method::POST) if rest.is_empty() => {
                    let Form(form): Form<TrackForm> = Form::from_request(req, &state).await?;
                    Ok(match track_branch(&state, &repo, &form.branch).await {
                        Ok(()) => see(&format!("{}/-/branches", repo.full_path)),
                        Err(e) => super::notice_page(
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "Could not create the branch",
                            &form_error(e)?,
                            &format!("/{}/-/branches?tab=origin", repo.full_path),
                            "Back to the branches",
                        ),
                    })
                }
                (Resource::Repo(repo), "delete", Method::POST) if rest.is_empty() => {
                    let Form(form) = Form::from_request(req, &state).await?;
                    repo_delete(&state, repo, form)
                }
                (Resource::Repo(repo), "issues", _) => issues::handle(&state, repo, rest, req).await,
                (Resource::Repo(repo), "reviews", _) => pulls::handle(&state, repo, rest, req).await,
                // 以前の URL。同じ場所の新しい URL へ送る。
                (Resource::Repo(repo), "pulls", Method::GET) => {
                    let tail = if rest.is_empty() { String::new() } else { format!("/{rest}") };
                    let query = req.uri().query().map(|q| format!("?{q}")).unwrap_or_default();
                    Ok(Redirect::permanent(&format!("/{}/-/reviews{tail}{query}", repo.full_path)).into_response())
                }
                (Resource::Repo(repo), _, Method::GET) => browse::handle(&state, repo, verb, rest, req.uri()).await,
                _ => Err(AppError::NotFound),
            }
        }
        _ => Err(AppError::NotFound),
    }
}

/// 親グループのパス。トップレベルなら空文字（= `/`）。
fn parent_path(full_path: &str) -> &str {
    full_path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

// ---- グループ ----

#[derive(Template)]
#[template(path = "group.html")]
struct GroupPage<'a> {
    crumbs: Vec<Crumb>,
    group: &'a Group,
    subgroups: Vec<api::Group>,
    repos: Vec<RepoRowView>,
}

struct RepoRowView {
    repo: api::Repo,
    /// 最新のコミットがいつか（「3 days ago」）。空のリポジトリなら `None`。
    updated: Option<String>,
}

async fn group_page(state: &AppState, group: Group) -> Result<Response, AppError> {
    let detail = data::group_detail(state, &group).await?;
    let now = now();
    ok(GroupPage {
        crumbs: crumbs(&group.full_path),
        group: &group,
        subgroups: detail.subgroups,
        repos: detail
            .repos
            .into_iter()
            .map(|repo| RepoRowView {
                updated: repo.updated_at.map(|then| ago(now, then)),
                repo,
            })
            .collect(),
    })
}

#[derive(Deserialize)]
struct GroupEditForm {
    name: String,
    #[serde(default)]
    description: String,
}

#[derive(Template)]
#[template(path = "group_edit.html")]
struct GroupEditPage<'a> {
    crumbs: Vec<Crumb>,
    group: &'a Group,
    error: Option<String>,
    worker: WorkerChoice,
}

/// 設定画面の「Worker」: 依頼を任せるワーカーの選択。
struct WorkerChoice {
    workers: Vec<crate::workers::Worker>,
    /// ここで選んであるワーカー。引き継いでいるなら `None`。
    own: Option<i64>,
    /// 引き継いでいるときに、いま決まっているワーカーの名前と、どこから来たか。
    inherited: Option<(String, String)>,
}

impl WorkerChoice {
    fn is_chosen(&self, id: impl std::borrow::Borrow<i64>) -> bool {
        self.own == Some(*id.borrow())
    }

    // DB の鍵は 1 回だけ取る（同じ式の中で 2 回取ると、自分を待って止まる）。
    fn of_repo(state: &AppState, repo_id: i64) -> Result<WorkerChoice, AppError> {
        let db = state.db();
        Ok(Self::new(crate::workers::list(&db)?, crate::workers::own_of_repo(&db, repo_id)?, crate::workers::of_repo(&db, repo_id)?))
    }

    fn of_group(state: &AppState, group_id: i64) -> Result<WorkerChoice, AppError> {
        let db = state.db();
        Ok(Self::new(crate::workers::list(&db)?, crate::workers::own_of_group(&db, group_id)?, crate::workers::of_group(&db, group_id)?))
    }

    fn new(workers: Vec<crate::workers::Worker>, own: Option<i64>, effective: Option<(crate::workers::Worker, crate::workers::Source)>) -> WorkerChoice {
        WorkerChoice { workers, own, inherited: effective.filter(|_| own.is_none()).map(|(worker, source)| (worker.name, source.label())) }
    }
}

#[derive(Deserialize)]
struct WorkerForm {
    /// ワーカーの ID。空なら、上から引き継ぐ。
    #[serde(default)]
    worker: String,
}

/// フォームで選ばれたワーカー。空なら `None`（引き継ぐ）。知らないワーカーなら、エラー。
fn chosen_worker(state: &AppState, form: &WorkerForm) -> Result<Option<i64>, AppError> {
    match form.worker.trim() {
        "" => Ok(None),
        id => {
            let id: i64 = id.parse().map_err(|_| AppError::NotFound)?;
            crate::workers::get(&state.db(), id)?.map(|worker| Some(worker.id)).ok_or(AppError::NotFound)
        }
    }
}

/// `group` の name / description はフォームに表示する値（再表示時は入力値）。
fn group_edit_page(state: &AppState, group: &Group, error: Option<String>) -> Result<Response, AppError> {
    let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
    render(
        status,
        GroupEditPage {
            crumbs: crumbs(&group.full_path),
            group,
            error,
            worker: WorkerChoice::of_group(state, group.id)?,
        },
    )
}

fn group_update(state: &AppState, mut group: Group, form: GroupEditForm) -> Result<Response, AppError> {
    let updated = model::update_group(&state.db(), group.id, &form.name, &form.description);
    match updated {
        Ok(()) => Ok(see(&group.full_path)),
        Err(e) => {
            group.name = form.name;
            group.description = form.description;
            group_edit_page(state, &group, Some(form_error(e)?))
        }
    }
}

/// 空のグループを消す。中身が残っていれば `StoreError::Invalid`。
pub(super) fn delete_group(state: &AppState, group: &Group) -> Result<(), StoreError> {
    model::delete_group(&state.db(), group.id)?;
    // 配下のリポジトリを置いていたディレクトリが空で残っていれば片付ける（失敗しても害はない）。
    let _ = std::fs::remove_dir(state.config().repos_dir().join(&group.full_path));
    Ok(())
}

fn group_delete(state: &AppState, group: Group) -> Result<Response, AppError> {
    match delete_group(state, &group) {
        Ok(()) => Ok(see(parent_path(&group.full_path))),
        Err(e) => group_edit_page(state, &group, Some(form_error(e)?)),
    }
}

// ---- リポジトリ ----

#[derive(Deserialize)]
struct RepoEditForm {
    #[serde(default)]
    description: String,
    #[serde(default)]
    default_branch: String,
    #[serde(default)]
    upstream_url: String,
}

#[derive(Deserialize, Default)]
struct SyncForm {
    /// ボタンを押した画面。"branches" ならブランチ一覧。
    #[serde(default)]
    from: String,
}

#[derive(Deserialize)]
struct TrackForm {
    branch: String,
}

#[derive(Deserialize)]
struct RepoDeleteForm {
    #[serde(default)]
    confirm: String,
}

#[derive(Template)]
#[template(path = "repo_edit.html")]
struct RepoEditPage<'a> {
    crumbs: Vec<Crumb>,
    repo: &'a Repo,
    tab: &'a str,
    rev_href: String,
    error: Option<String>,
    worker: WorkerChoice,
    setup: SetupView,
    flash: Option<super::Flash>,
}

/// 設定画面の「Environment」: リポジトリに要るものを、ワーカーのコンテナに入れるスクリプト。
struct SetupView {
    /// 入力欄に出すスクリプト: 提案があればそれ、無ければ許可済みのもの。
    script: String,
    /// 許可済みのスクリプトがあるか。
    approved: bool,
    /// 入力欄のスクリプトが、まだ許可されていない提案か。
    proposed: bool,
    /// 提案の説明（HTML）と、提案したアカウント。
    note_html: String,
    proposed_by: String,
    /// 提案を頼めるアカウント（名前, 表示名）。
    agents: Vec<(String, String)>,
    /// いちばん新しい依頼。
    job: Option<SetupJobView>,
    /// 担当のワーカーの名前と、そこでスクリプトを流せるか（コンテナの中で動いているか）。
    worker: Option<(String, bool)>,
    /// 依頼が終わるのを待って、画面を読み直すか。
    refresh: bool,
}

struct SetupJobView {
    /// "propose" / "run"
    kind: String,
    state: String,
    pending: bool,
    agent: String,
    error: String,
    output: String,
    when: String,
}

impl SetupView {
    fn of(state: &AppState, repo: &Repo) -> Result<SetupView, AppError> {
        use crate::setups;
        let db = state.db();
        let approved = setups::script(&db, repo.id)?;
        let proposal = setups::proposal(&db, repo.id)?;
        let job = setups::latest_job(&db, repo.id)?;
        let agents = crate::users::list(&db)?.into_iter().filter(|user| user.kind == "ai").map(|user| (user.name, user.display_name)).collect();
        let worker = crate::workers::of_repo(&db, repo.id)?.map(|(worker, _)| {
            let runs = worker.status.as_deref().and_then(|text| serde_json::from_str::<crate::protocol::WorkerStatus>(text).ok()).is_some_and(|status| status.setup);
            (worker.name, runs)
        });
        let now = crate::timefmt::now();
        Ok(SetupView {
            refresh: job.as_ref().is_some_and(setups::Job::pending),
            job: job.map(|job| SetupJobView {
                pending: job.pending(),
                when: crate::timefmt::ago(now, job.finished_at.unwrap_or(job.created_at)),
                kind: job.kind,
                state: job.state,
                agent: job.display_name,
                error: job.error.unwrap_or_default(),
                output: job.output.unwrap_or_default(),
            }),
            proposed: proposal.is_some(),
            note_html: proposal.as_ref().map(|proposal| crate::markdown::render(&proposal.note, None)).unwrap_or_default(),
            proposed_by: proposal.as_ref().map(|proposal| proposal.agent.clone()).unwrap_or_default(),
            script: proposal.map(|proposal| proposal.script).or(approved.clone()).unwrap_or_default(),
            approved: approved.is_some(),
            agents,
            worker,
        })
    }
}

#[derive(Deserialize)]
struct SetupForm {
    #[serde(default)]
    agent: String,
    #[serde(default)]
    script: String,
}

/// `POST /<repo>/-/setup/<action>`: 環境づくりのスクリプトの提案を頼む、許可して流す、提案を捨てる、外す。
fn repo_setup(state: &AppState, repo: &Repo, action: &str, form: SetupForm) -> Result<Response, AppError> {
    use crate::setups;
    let done: Result<&str, StoreError> = {
        let db = state.db();
        match action {
            "propose" => setups::request_proposal(&db, repo.id, form.agent.trim()).map(|_| "Asked for a setup script. It appears here when it has arrived."),
            "run" => setups::approve_and_run(&db, repo.id, &form.script).map(|_| "The script was approved and is queued to run on the worker."),
            "discard" => setups::discard_proposal(&db, repo.id).map(|()| "Discarded the proposal.").map_err(StoreError::Db),
            "remove" => setups::remove_script(&db, repo.id).map(|()| "Removed the setup script. What it installed stays in the container that has it."),
            _ => return Err(AppError::NotFound),
        }
    };
    match done {
        Ok(message) => state.set_flash(repo.id, message.to_string(), true),
        Err(error) => state.set_flash(repo.id, form_error(error)?, false),
    }
    Ok(see(&format!("{}/-/edit#environment", repo.full_path)))
}

fn repo_edit_page(state: &AppState, repo: &Repo, error: Option<String>) -> Result<Response, AppError> {
    let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
    render(
        status,
        RepoEditPage {
            crumbs: crumbs(&repo.full_path),
            repo,
            tab: "settings",
            rev_href: browse::enc(&repo.default_branch),
            error,
            worker: WorkerChoice::of_repo(state, repo.id)?,
            setup: SetupView::of(state, repo)?,
            flash: state.take_flash(repo.id),
        },
    )
}

fn repo_update(state: &AppState, repo: Repo, form: RepoEditForm) -> Result<Response, AppError> {
    let edit = api::EditPlace {
        name: None,
        description: Some(form.description),
        default_branch: Some(form.default_branch).filter(|b| !b.trim().is_empty()),
        upstream_url: Some(form.upstream_url),
    };
    match edit_repo(state, &repo, &edit) {
        Ok(()) => Ok(see(&repo.full_path)),
        Err(e) => repo_edit_page(state, &repo, Some(form_error(e)?)),
    }
}

/// 「Fetch」ボタン。取り込み元から取り込んで、押した画面へ戻る。結果は戻った先の上に一度だけ出す。
async fn repo_sync(state: &AppState, repo: Repo, form: SyncForm) -> Result<Response, AppError> {
    match sync_repo(state, &repo).await {
        Ok(result) => state.set_flash(repo.id, format!("Fetched. {}", result.sentence()), true),
        Err(e) => state.set_flash(repo.id, form_error(e)?, false),
    }
    Ok(match form.from.as_str() {
        // 取り込んだものが見えるよう、origin のタブへ戻す。
        "branches" => see(&format!("{}/-/branches?tab=origin", repo.full_path)),
        _ => see(&repo.full_path),
    })
}

/// 取り消せない操作なので、フルパスの入力一致を要求する。
fn repo_delete(state: &AppState, repo: Repo, form: RepoDeleteForm) -> Result<Response, AppError> {
    if form.confirm.trim() != repo.full_path {
        let message = format!("Type '{}' to confirm deletion.", repo.full_path);
        return repo_edit_page(state, &repo, Some(message));
    }
    delete_repo(state, &repo)?;
    Ok(see(parent_path(&repo.full_path)))
}

/// リポジトリを、行も git のデータも消す。取り消せない。
pub(super) fn delete_repo(state: &AppState, repo: &Repo) -> Result<(), AppError> {
    // 先に行を消す。ディレクトリ削除が失敗しても、UI からは見えず同名の再作成が
    // 「already exists」で止まるだけで、中途半端なリポジトリが公開されることはない。
    model::delete_repo(&state.db(), repo.id)?;
    let dir = git::repo_dir(&state.config().repos_dir(), &repo.full_path);
    if let Err(e) = std::fs::remove_dir_all(&dir) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(AppError::Internal(format!("removing {}: {e}", dir.display())));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_targets() {
        assert_eq!(parse_target("/acme"), Some(Target::View { path: "acme" }));
        assert_eq!(parse_target("/acme/tools/"), Some(Target::View { path: "acme/tools" }));
        assert_eq!(
            parse_target("/acme/tools/-/edit"),
            Some(Target::Action { path: "acme/tools", action: "edit" })
        );
        assert_eq!(
            parse_target("/acme/cli.git/info/refs"),
            Some(Target::Git { repo: "acme/cli", rest: "info/refs" })
        );
        assert_eq!(parse_target("/acme/cli.git"), Some(Target::GitRoot { repo: "acme/cli" }));
        // 閲覧 URL のファイルパスに `.git/` や `/-/` が含まれていても、最初の `/-/` で区切る。
        assert_eq!(
            parse_target("/acme/cli/-/blob/main/vendor/x.git/-/HEAD"),
            Some(Target::Action { path: "acme/cli", action: "blob/main/vendor/x.git/-/HEAD" })
        );
    }

    #[test]
    fn rejects_unsafe_paths() {
        for bad in [
            "/",
            "/acme/../etc",
            "/../etc/passwd.git/info/refs",
            "/acme/%2e%2e/x",
            "/Acme",
            "/-/unknown",
            "/acme//cli",
            "/.git/config",
        ] {
            assert_eq!(parse_target(bad), None, "{bad}");
        }
    }

    #[test]
    fn crumbs_link_each_ancestor() {
        let crumbs = crumbs("acme/tools/cli");
        let hrefs: Vec<_> = crumbs.iter().map(|c| c.href.as_str()).collect();
        assert_eq!(hrefs, ["/acme", "/acme/tools", "/acme/tools/cli"]);
        assert_eq!(crumbs[2].label, "cli");
    }

    #[test]
    fn parent_paths() {
        assert_eq!(parent_path("acme/tools/cli"), "acme/tools");
        assert_eq!(parent_path("acme"), "");
    }
}
