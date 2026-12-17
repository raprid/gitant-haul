//! Issue の画面。会話の操作は `threads` モジュールに委ねる。

use askama::Template;
use axum::Form;
use axum::extract::{FromRequest, Query, Request};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::browse::enc;
use super::data;
use super::pages::{Crumb, crumbs, form_error, ok, render};
use super::threads::{self, Threads, TimelineItem};
use super::{AppError, AppState};
use crate::discuss::Subject;
use crate::markdown;
use crate::model::{self, Group, Repo};
use crate::timefmt::{ago, now};
use crate::tracker::{self, Issue, Purpose};

/// issue の持ち主: リポジトリか、グループ。
#[derive(Clone, Copy)]
pub enum Owner<'a> {
    Repo(&'a Repo),
    Group(&'a Group),
}

/// `/<repo>/-/issues/<rest>` を処理する。
pub async fn handle(state: &AppState, repo: Repo, rest: &str, req: Request) -> Result<Response, AppError> {
    serve(state, Owner::Repo(&repo), rest, req).await
}

/// `/<group>/-/issues/<rest>` を処理する。
pub async fn handle_group(state: &AppState, group: Group, rest: &str, req: Request) -> Result<Response, AppError> {
    serve(state, Owner::Group(&group), rest, req).await
}

async fn serve(state: &AppState, owner: Owner<'_>, rest: &str, req: Request) -> Result<Response, AppError> {
    let method = req.method().clone();
    let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    let ctx = Ctx { state, owner };

    match (method, segments.as_slice()) {
        (Method::GET, []) => ctx.list(req.uri()),
        (Method::GET, ["new"]) => ctx.new_form("", "", "", "", None, None).await,
        (Method::POST, ["new"]) => {
            let form = IssueForm::read(req, state).await?;
            ctx.create(form).await
        }
        (method, [number, tail @ ..]) => {
            let number: i64 = number.parse().map_err(|_| AppError::NotFound)?;
            let issue = tracker::issue_of(&state.db(), ctx.key(), number)?.ok_or(AppError::NotFound)?;
            match (method, tail) {
                (Method::GET, []) => ctx.view(&issue).await,
                (Method::GET, ["edit"]) => {
                    let branch = issue.branch.as_deref().unwrap_or("");
                    let chosen = ctx.chosen_targets(&issue)?;
                    let purpose = issue.purpose.map_or("", Purpose::as_str);
                    ctx.edit_form(&issue, &issue.title, &issue.body, branch, purpose, chosen, None).await
                }
                (Method::POST, ["edit"]) => {
                    let form = IssueForm::read(req, state).await?;
                    ctx.update(&issue, form).await
                }
                (Method::POST, ["tasks"]) => {
                    let Form(form): Form<threads::TaskForm> = Form::from_request(req, state).await?;
                    let Some(body) = form.apply(&issue.body) else { return Ok(threads::TaskForm::stale()) };
                    tracker::update_issue(&state.db(), issue.id, &issue.title, &body).map_err(threads::TaskForm::failed)?;
                    Ok(StatusCode::NO_CONTENT.into_response())
                }
                (Method::POST, ["delete"]) => {
                    let Form(form) = Form::from_request(req, state).await?;
                    ctx.delete(&issue, form)
                }
                (Method::POST, ["state"]) => {
                    let Form(form) = Form::from_request(req, state).await?;
                    ctx.set_state(&issue, form)
                }
                (method, tail @ (["threads", ..] | ["notes", ..])) => {
                    let threads = Threads {
                        state,
                        repo: ctx.repo(),
                        group: ctx.group(),
                        subject: Subject::Issue(issue.id),
                        href: ctx.issue_href(&issue),
                        tab: "issues",
                        label: format!("#{} {}", issue.number, issue.title),
                    };
                    threads.handle(method, tail, req).await
                }
                _ => Err(AppError::NotFound),
            }
        }
        _ => Err(AppError::NotFound),
    }
}

#[derive(Deserialize)]
struct ListQuery {
    state: Option<String>,
    /// 目的で絞り込む（[`Purpose::as_str`]）。
    purpose: Option<String>,
}

/// 選択肢の値: そのリポジトリを対象にしない。
const NOT_INCLUDED: &str = "-";

#[derive(Default)]
struct IssueForm {
    title: String,
    body: String,
    /// 対応するブランチ。空なら既定ブランチ。リポジトリの issue だけ。
    branch: String,
    /// 目的（[`Purpose::as_str`]）。空なら、選んでいない。
    purpose: String,
    /// グループの issue の、リポジトリごとの選択（`target-<リポジトリの ID>`）。値はブランチの名前で、
    /// 空なら既定ブランチ、[`NOT_INCLUDED`] なら対象外。
    targets: Vec<(i64, String)>,
}

impl IssueForm {
    /// 欄の名前が決まっていない（リポジトリごとの選択がある）ので、名前と値の組で読む。
    async fn read(req: Request, state: &AppState) -> Result<IssueForm, AppError> {
        let Form(pairs): Form<Vec<(String, String)>> = Form::from_request(req, state).await?;
        let mut form = IssueForm::default();
        for (name, value) in pairs {
            match name.as_str() {
                "title" => form.title = value,
                "body" => form.body = value,
                "branch" => form.branch = value,
                "purpose" => form.purpose = value,
                other => {
                    if let Some(repo) = other.strip_prefix("target-").and_then(|id| id.parse().ok()) {
                        form.targets.push((repo, value));
                    }
                }
            }
        }
        Ok(form)
    }
}

#[derive(Deserialize)]
struct DeleteForm {
    /// 消す前に打たせる言葉。`approve` でなければ消さない。
    #[serde(default)]
    confirm: String,
}

/// issue を消すときに打たせる言葉。
const DELETE_WORD: &str = "approve";

#[derive(Deserialize)]
struct StateForm {
    state: String,
}

// ---- 表示用の構造 ----

struct IssueRowView {
    /// `#3`。リポジトリの一覧に出すグループの issue では、`acme#3`。
    reference: String,
    /// グループの issue を、対象のリポジトリの一覧に出している（そのグループのパス）。
    group: Option<String>,
    created_at: i64,
    title: String,
    href: String,
    opened: String,
    author: String,
    updated: String,
    comments: i64,
    /// 目的の名前。決めていなければ `None`。
    purpose: Option<&'static str>,
}

/// 一覧の、目的での絞り込みの選択肢。
struct PurposeFilter {
    label: &'static str,
    href: String,
    active: bool,
}

/// 入力画面の、目的の選択肢。
pub(super) struct PurposeOption {
    pub value: &'static str,
    pub label: &'static str,
    pub selected: bool,
}

/// 入力画面の、目的の欄。
pub(super) struct PurposeField {
    pub options: Vec<PurposeOption>,
    /// 「決めない」を選べるか。目的ができる前からある issue を、そのままにしておける。
    pub optional: bool,
    /// どれも選ばれていない。
    pub unset: bool,
}

#[derive(Template)]
#[template(path = "issues.html")]
struct ListPage<'a> {
    crumbs: Vec<Crumb>,
    place_path: &'a str,
    repo: Option<&'a Repo>,
    group: Option<&'a Group>,
    tab: &'a str,
    rev_href: String,
    base: String,
    show_open: bool,
    open_count: i64,
    closed_count: i64,
    rows: Vec<IssueRowView>,
    /// 目的での絞り込み（All と、目的ごと）。
    purposes: Vec<PurposeFilter>,
    /// 目的で絞り込んでいる。
    filtered: bool,
}

/// タイトルと本文の入力画面。PR の編集でも使う。
#[derive(Template)]
#[template(path = "issue_form.html")]
pub(super) struct FormPage<'a> {
    pub crumbs: Vec<Crumb>,
    pub place_path: &'a str,
    pub repo: Option<&'a Repo>,
    pub group: Option<&'a Group>,
    /// グループの issue の、配下のリポジトリごとの選択。それ以外では空。
    pub targets: Vec<TargetRow>,
    pub tab: &'a str,
    pub rev_href: String,
    pub heading: String,
    pub action: String,
    pub submit: &'a str,
    pub cancel_href: String,
    pub title: &'a str,
    pub body: &'a str,
    /// 選べるブランチ。`None` ならブランチの欄を出さない（review の編集）。
    pub branches: Option<Vec<String>>,
    /// 取り込み元のブランチ（`origin/<名前>`）が選択肢にあるか。
    pub has_origin: bool,
    /// 選んであるブランチ。空なら既定ブランチ。
    pub branch: &'a str,
    /// 目的の欄。`None` なら出さない（review の編集）。
    pub purpose: Option<PurposeField>,
    pub error: Option<String>,
}

/// グループの issue の入力画面の、リポジトリ1つ分の行。
pub(super) struct TargetRow {
    pub repo_id: i64,
    /// グループからの相対パス。
    pub path: String,
    pub default_branch: String,
    pub branches: Vec<String>,
    pub has_origin: bool,
    /// 選んである値: ブランチの名前、空（既定ブランチ）、[`NOT_INCLUDED`]。
    pub value: String,
}

/// グループの issue の画面に出す、対象のリポジトリ。
struct TargetView {
    /// グループからの相対パス。
    path: String,
    branch: String,
    /// そのブランチのコードへのリンク。
    href: String,
    /// 決めてあるブランチが、もう無い。
    missing: bool,
}

#[derive(Template)]
#[template(path = "issue.html")]
struct ViewPage<'a> {
    crumbs: Vec<Crumb>,
    place_path: &'a str,
    repo: Option<&'a Repo>,
    group: Option<&'a Group>,
    /// グループの issue の、対象のリポジトリ。
    targets: Vec<TargetView>,
    tab: &'a str,
    rev_href: String,
    issue: &'a Issue,
    base: String,
    opened: String,
    author: String,
    body_html: String,
    /// 対応するブランチと、そのコードへのリンク。
    branch: Option<(String, String)>,
    /// 目的の名前。決めていなければ `None`。
    purpose: Option<&'static str>,
    /// 決めてあるブランチが、もう無い。
    branch_missing: bool,
    /// 決めてあるブランチが、取り込み元の同じ名前のブランチと違う位置にある。
    branch_differs: bool,
    items: Vec<TimelineItem>,
    unresolved: usize,
    first_unresolved: Option<i64>,
    /// コメントを追加できない理由。追加できるなら空。
    lock_notice: String,
}

struct Ctx<'a> {
    state: &'a AppState,
    owner: Owner<'a>,
}

impl<'a> Ctx<'a> {
    fn repo(&self) -> Option<&'a Repo> {
        match self.owner {
            Owner::Repo(repo) => Some(repo),
            Owner::Group(_) => None,
        }
    }

    fn group(&self) -> Option<&'a Group> {
        match self.owner {
            Owner::Repo(_) => None,
            Owner::Group(group) => Some(group),
        }
    }

    /// 持ち主のパス。
    fn path(&self) -> &'a str {
        match self.owner {
            Owner::Repo(repo) => &repo.full_path,
            Owner::Group(group) => &group.full_path,
        }
    }

    fn key(&self) -> tracker::Owner {
        match self.owner {
            Owner::Repo(repo) => tracker::Owner::Repo(repo.id),
            Owner::Group(group) => tracker::Owner::Group(group.id),
        }
    }

    /// グループの issue で、いま選んであるリポジトリを、入力画面の値の形にする。リポジトリの issue なら `None`。
    fn chosen_targets(&self, issue: &Issue) -> Result<Option<Vec<(i64, String)>>, AppError> {
        if self.group().is_none() {
            return Ok(None);
        }
        let targets = tracker::targets(&self.state.db(), issue.id)?;
        Ok(Some(targets.into_iter().map(|target| (target.repo_id, target.branch.unwrap_or_default())).collect()))
    }

    fn user(&self) -> &str {
        &self.state.config().user_name
    }

    /// 作者として画面に出す名前。
    fn nickname(&self) -> &str {
        &self.state.config().nickname
    }

    /// `/<repo>/-/issues`
    fn list_href(&self) -> String {
        format!("/{}/-/issues", self.path())
    }

    fn issue_href(&self, issue: &Issue) -> String {
        format!("{}/{}", self.list_href(), issue.number)
    }

    fn rev_href(&self) -> String {
        self.repo().map(|repo| enc(&repo.default_branch)).unwrap_or_default()
    }

    fn back_to(&self, issue: &Issue, anchor: &str) -> Response {
        Redirect::to(&format!("{}{anchor}", self.issue_href(issue))).into_response()
    }

    // ---- 一覧 ----

    fn list(&self, uri: &Uri) -> Result<Response, AppError> {
        let query = Query::<ListQuery>::try_from_uri(uri).ok().map(|Query(query)| query);
        let show_open = query.as_ref().and_then(|query| query.state.as_deref()).is_none_or(|state| state != "closed");
        let wanted = query.as_ref().and_then(|query| query.purpose.as_deref()).and_then(Purpose::parse);
        let now = now();
        let base = self.list_href();
        let nickname = self.nickname().to_string();
        let row = |row: tracker::IssueRow, base: &str, group: Option<String>| IssueRowView {
            reference: match &group {
                Some(group) => format!("{group}#{}", row.issue.number),
                None => format!("#{}", row.issue.number),
            },
            href: format!("{base}/{}", row.issue.number),
            opened: ago(now, row.issue.created_at),
            updated: ago(now, row.updated_at),
            author: nickname.clone(),
            created_at: row.issue.created_at,
            purpose: row.issue.purpose.map(Purpose::label),
            title: row.issue.title,
            comments: row.comments,
            group,
        };
        let (rows, (open_count, closed_count)) = {
            let db = self.state.db();
            let mut rows: Vec<IssueRowView> =
                tracker::list_of(&db, self.key(), show_open)?.into_iter().map(|found| row(found, &base, None)).collect();
            let (mut open_count, mut closed_count) = tracker::count_of(&db, self.key())?;
            if let Owner::Repo(repo) = self.owner {
                // このリポジトリを対象にしている、グループの issue も並べる。
                let targeting = tracker::issues_targeting(&db, repo.id, show_open)?;
                if !targeting.is_empty() {
                    rows.extend(targeting.into_iter().map(|(found, group)| row(found, &format!("/{group}/-/issues"), Some(group))));
                    rows.sort_by_key(|row| std::cmp::Reverse(row.created_at));
                }
                let (open, closed) = tracker::count_targeting(&db, repo.id)?;
                open_count += open;
                closed_count += closed;
            }
            (rows, (open_count, closed_count))
        };
        // 目的での絞り込み。件数（Open / Closed）は、絞り込む前のもの。
        let rows: Vec<IssueRowView> = match wanted {
            Some(purpose) => rows.into_iter().filter(|row| row.purpose == Some(purpose.label())).collect(),
            None => rows,
        };
        let filter_href = |purpose: Option<Purpose>| {
            let mut pairs = Vec::new();
            if !show_open {
                pairs.push("state=closed".to_string());
            }
            if let Some(purpose) = purpose {
                pairs.push(format!("purpose={}", purpose.as_str()));
            }
            if pairs.is_empty() { base.clone() } else { format!("{base}?{}", pairs.join("&")) }
        };
        let mut purposes = vec![PurposeFilter { label: "All", href: filter_href(None), active: wanted.is_none() }];
        purposes.extend(Purpose::ALL.into_iter().map(|purpose| PurposeFilter {
            label: purpose.label(),
            href: filter_href(Some(purpose)),
            active: wanted == Some(purpose),
        }));
        ok(ListPage {
            crumbs: crumbs(self.path()),
            place_path: self.path(),
            repo: self.repo(),
            group: self.group(),
            tab: "issues",
            rev_href: self.rev_href(),
            show_open,
            open_count,
            closed_count,
            rows,
            purposes,
            filtered: wanted.is_some(),
            base,
        })
    }

    // ---- 作成・編集 ----

    #[allow(clippy::too_many_arguments)]
    async fn form_page(
        &self,
        heading: String,
        action: String,
        submit: &str,
        cancel_href: String,
        title: &str,
        body: &str,
        branch: &str,
        purpose: &str,
        purpose_optional: bool,
        chosen: Option<Vec<(i64, String)>>,
        error: Option<String>,
    ) -> Result<Response, AppError> {
        let selected = Purpose::parse(purpose);
        let purpose = PurposeField {
            options: Purpose::ALL
                .into_iter()
                .map(|purpose| PurposeOption { value: purpose.as_str(), label: purpose.label(), selected: selected == Some(purpose) })
                .collect(),
            optional: purpose_optional,
            unset: selected.is_none(),
        };
        let mut branches = Vec::new();
        let mut targets = Vec::new();
        match self.owner {
            Owner::Repo(repo) => {
                branches = data::issue_branches(self.state, repo).await?;
                // 消えたブランチを指したままでも、いまの設定が見えるようにする。
                if !branch.is_empty() && !branches.iter().any(|name| name == branch) {
                    branches.insert(0, branch.to_string());
                }
            }
            Owner::Group(group) => {
                let repos = model::repos_under(&self.state.db(), &group.full_path)?;
                for repo in repos {
                    // まだ何も選んでいない（新しい issue）なら、全部を既定ブランチで対象にする。選んだあとで
                    // 増えたリポジトリは、対象外から始める。
                    let value = match &chosen {
                        None => String::new(),
                        Some(chosen) => chosen
                            .iter()
                            .find(|(id, _)| *id == repo.id)
                            .map_or_else(|| NOT_INCLUDED.to_string(), |(_, value)| value.clone()),
                    };
                    let mut branches = data::issue_branches(self.state, &repo).await?;
                    if !value.is_empty() && value != NOT_INCLUDED && !branches.iter().any(|name| *name == value) {
                        branches.insert(0, value.clone());
                    }
                    targets.push(TargetRow {
                        repo_id: repo.id,
                        path: repo.full_path.strip_prefix(&group.full_path).unwrap_or(&repo.full_path).trim_start_matches('/').to_string(),
                        has_origin: branches.iter().any(|name| crate::pulls::is_origin(name)),
                        default_branch: repo.default_branch,
                        branches,
                        value,
                    });
                }
            }
        }
        let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
        render(
            status,
            FormPage {
                crumbs: crumbs(self.path()),
                place_path: self.path(),
                repo: self.repo(),
                group: self.group(),
                targets,
                tab: "issues",
                rev_href: self.rev_href(),
                heading,
                action,
                submit,
                cancel_href,
                title,
                body,
                has_origin: branches.iter().any(|name| crate::pulls::is_origin(name)),
                branches: self.repo().map(|_| branches),
                branch,
                purpose: Some(purpose),
                error,
            },
        )
    }

    async fn new_form(
        &self,
        title: &str,
        body: &str,
        branch: &str,
        purpose: &str,
        chosen: Option<Vec<(i64, String)>>,
        error: Option<String>,
    ) -> Result<Response, AppError> {
        let list = self.list_href();
        self.form_page("New issue".into(), format!("{list}/new"), "Create issue", list, title, body, branch, purpose, false, chosen, error)
            .await
    }

    /// グループの issue の入力から、対象にするリポジトリとブランチを決める。選べないものがあれば、その理由。
    ///
    /// 取り込み元のブランチが選ばれたら、リポジトリの issue と同じく、同じ名前のこちらのブランチを（無ければ
    /// 作って）使う。`current` は、いま決めてある対象（編集のとき。消えたブランチを指したままでも通す）。
    async fn checked_targets(
        &self,
        group: &Group,
        form: &IssueForm,
        current: &[tracker::Target],
    ) -> Result<Result<Vec<(i64, Option<String>)>, String>, AppError> {
        let repos = model::repos_under(&self.state.db(), &group.full_path)?;
        let mut wanted = Vec::new();
        for repo in &repos {
            let value = form.targets.iter().find(|(id, _)| *id == repo.id).map_or(NOT_INCLUDED, |(_, value)| value.as_str());
            if value == NOT_INCLUDED {
                continue;
            }
            let now = current.iter().find(|target| target.repo_id == repo.id).and_then(|target| target.branch.as_deref());
            match data::checked_issue_branch(self.state, repo, value, now).await? {
                Ok(branch) => wanted.push((repo.id, branch)),
                Err(message) => return Ok(Err(message)),
            }
        }
        Ok(Ok(wanted))
    }

    async fn create(&self, form: IssueForm) -> Result<Response, AppError> {
        // 新しい issue には、目的を選んでもらう。
        let purpose = match Purpose::checked(&form.purpose) {
            Ok(Some(purpose)) => purpose,
            Ok(None) | Err(_) => {
                let chosen = self.group().map(|_| form.targets.clone());
                let message = "Choose the purpose of the issue.".to_string();
                return self.new_form(&form.title, &form.body, &form.branch, "", chosen, Some(message)).await;
            }
        };
        let (branch, targets) = match self.owner {
            Owner::Repo(repo) => match data::checked_issue_branch(self.state, repo, &form.branch, None).await? {
                Ok(branch) => (branch, None),
                Err(message) => return self.new_form(&form.title, &form.body, "", &form.purpose, None, Some(message)).await,
            },
            Owner::Group(group) => match self.checked_targets(group, &form, &[]).await? {
                Ok(targets) => (None, Some(targets)),
                Err(message) => {
                    return self.new_form(&form.title, &form.body, "", &form.purpose, Some(form.targets.clone()), Some(message)).await;
                }
            },
        };
        let created = {
            let db = self.state.db();
            tracker::create_for(&db, self.key(), &form.title, &form.body, self.user()).and_then(|number| {
                if let Some(issue) = tracker::issue_of(&db, self.key(), number)? {
                    tracker::set_issue_purpose(&db, issue.id, Some(purpose))?;
                    if let Some(branch) = &branch {
                        tracker::set_issue_branch(&db, issue.id, Some(branch))?;
                    }
                    if let Some(targets) = &targets {
                        tracker::set_targets(&db, &issue, targets)?;
                    }
                }
                Ok(number)
            })
        };
        match created {
            Ok(number) => Ok(Redirect::to(&format!("{}/{number}", self.list_href())).into_response()),
            Err(e) => {
                let chosen = self.group().map(|_| form.targets.clone());
                self.new_form(&form.title, &form.body, &form.branch, &form.purpose, chosen, Some(form_error(e)?)).await
            }
        }
    }

    async fn edit_form(
        &self,
        issue: &Issue,
        title: &str,
        body: &str,
        branch: &str,
        purpose: &str,
        chosen: Option<Vec<(i64, String)>>,
        error: Option<String>,
    ) -> Result<Response, AppError> {
        let href = self.issue_href(issue);
        self.form_page(
            format!("Edit issue #{}", issue.number),
            format!("{href}/edit"),
            "Save changes",
            href,
            title,
            body,
            branch,
            purpose,
            // 目的を決めていない issue は、決めないままにしておける。
            issue.purpose.is_none(),
            chosen,
            error,
        )
        .await
    }

    async fn update(&self, issue: &Issue, form: IssueForm) -> Result<Response, AppError> {
        // 一度決めた目的は、もう一方に変えられるが、外せない。
        let purpose = match Purpose::checked(&form.purpose) {
            Ok(purpose) if purpose.is_some() || issue.purpose.is_none() => purpose,
            _ => {
                let chosen = self.group().map(|_| form.targets.clone());
                let kept = issue.purpose.map_or("", Purpose::as_str);
                let message = "Choose the purpose of the issue.".to_string();
                return self.edit_form(issue, &form.title, &form.body, &form.branch, kept, chosen, Some(message)).await;
            }
        };
        let current = issue.branch.as_deref();
        let (branch, targets) = match self.owner {
            Owner::Repo(repo) => match data::checked_issue_branch(self.state, repo, &form.branch, current).await? {
                Ok(branch) => (branch, None),
                Err(message) => {
                    let kept = current.unwrap_or("");
                    return self.edit_form(issue, &form.title, &form.body, kept, &form.purpose, None, Some(message)).await;
                }
            },
            Owner::Group(group) => {
                let now = tracker::targets(&self.state.db(), issue.id)?;
                match self.checked_targets(group, &form, &now).await? {
                    Ok(targets) => (None, Some(targets)),
                    Err(message) => {
                        let chosen = self.chosen_targets(issue)?;
                        return self.edit_form(issue, &form.title, &form.body, "", &form.purpose, chosen, Some(message)).await;
                    }
                }
            }
        };
        let updated = {
            let db = self.state.db();
            tracker::update_issue(&db, issue.id, &form.title, &form.body).and_then(|()| {
                tracker::set_issue_purpose(&db, issue.id, purpose)?;
                Ok(())
            }).and_then(|()| match &targets {
                Some(targets) => tracker::set_targets(&db, issue, targets),
                None => Ok(tracker::set_issue_branch(&db, issue.id, branch.as_deref())?),
            })
        };
        match updated {
            Ok(()) => Ok(self.back_to(issue, "")),
            Err(e) => {
                let chosen = self.group().map(|_| form.targets.clone());
                self.edit_form(issue, &form.title, &form.body, &form.branch, &form.purpose, chosen, Some(form_error(e)?)).await
            }
        }
    }

    fn set_state(&self, issue: &Issue, form: StateForm) -> Result<Response, AppError> {
        let open = match form.state.as_str() {
            "open" => true,
            "closed" => false,
            _ => return Err(AppError::NotFound),
        };
        tracker::set_issue_open(&self.state.db(), issue, open, self.user())?;
        Ok(self.back_to(issue, ""))
    }

    /// issue を消す（元に戻せない）。確かめの言葉が違えば、何もせずに issue に戻る。
    fn delete(&self, issue: &Issue, form: DeleteForm) -> Result<Response, AppError> {
        if form.confirm.trim() != DELETE_WORD {
            return Ok(self.back_to(issue, ""));
        }
        match tracker::delete_issue(&self.state.db(), issue) {
            Ok(()) => Ok(Redirect::to(&self.list_href()).into_response()),
            Err(e) => Err(AppError::Internal(form_error(e)?)),
        }
    }

    // ---- 表示 ----

    async fn view(&self, issue: &Issue) -> Result<Response, AppError> {
        let (mut branch_missing, mut branch_differs, mut targets) = (false, false, Vec::new());
        match self.owner {
            Owner::Repo(repo) => {
                if let Some(branch) = &issue.branch {
                    branch_missing = !data::branch_exists(self.state, repo, branch).await?;
                    branch_differs = !branch_missing && data::differs_from_origin(self.state, repo, branch).await?;
                }
            }
            Owner::Group(group) => {
                let chosen = tracker::targets(&self.state.db(), issue.id)?;
                for target in chosen {
                    let repo = model::repo_by_id(&self.state.db(), target.repo_id)?;
                    let missing = match (&repo, &target.branch) {
                        (Some(repo), Some(branch)) => !data::branch_exists(self.state, repo, branch).await?,
                        _ => false,
                    };
                    targets.push(TargetView {
                        path: target.repo_path.strip_prefix(&group.full_path).unwrap_or(&target.repo_path).trim_start_matches('/').to_string(),
                        href: format!("/{}/-/tree/{}", target.repo_path, enc(target.branch_name())),
                        branch: target.branch_name().to_string(),
                        missing,
                    });
                }
            }
        }
        let (threads, events) = data::conversation_of(self.state, Subject::Issue(issue.id))?;
        let now = now();
        let base = self.issue_href(issue);
        let unresolved = threads::unresolved(&threads);
        let first_unresolved = threads::first_unresolved(&threads);
        let items = threads::timeline(threads, events, &base, now);
        ok(ViewPage {
            crumbs: crumbs(self.path()),
            place_path: self.path(),
            repo: self.repo(),
            group: self.group(),
            targets,
            tab: "issues",
            rev_href: self.rev_href(),
            issue,
            opened: ago(now, issue.created_at),
            author: self.nickname().to_string(),
            body_html: markdown::render(&issue.body, None),
            purpose: issue.purpose.map(Purpose::label),
            branch: match (self.repo(), &issue.branch) {
                (Some(repo), Some(branch)) => Some((branch.clone(), format!("/{}/-/tree/{}", repo.full_path, enc(branch)))),
                _ => None,
            },
            branch_missing,
            branch_differs,
            items,
            unresolved,
            first_unresolved,
            lock_notice: if issue.open {
                String::new()
            } else {
                "This issue is closed. Reopen it to add comments.".to_string()
            },
            base,
        })
    }
}
