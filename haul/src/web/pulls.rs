//! Pull request の画面: 一覧、作成、概要（会話とマージ）、コミット、差分（行コメント）。

use std::collections::HashMap;

use askama::Template;
use axum::Form;
use axum::extract::{FromRequest, Query, Request};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::browse::{MAX_DIFF, enc};
use super::changes::{self, ChangesView, FileView, HunkView, LineForm, LineView, TreeView};
use super::data;
use super::issues::FormPage;
use super::pages::{Crumb, crumbs, form_error, ok, render};
use super::threads::{self, Threads, TimelineItem};
use super::{AppError, AppState};
use crate::api;
use crate::diff::{self, FileDiff, line_key, locate};
use crate::discuss::{self, Position, Side, Subject};
use crate::gitrepo::{GitRepo, MergeCheck, RefKind, short_sha};
use crate::markdown;
use crate::model::{Repo, StoreError};
use crate::pulls::{self, Pull, PullCounts, PullState};
use crate::timefmt::{ago, now};

/// コミット一覧タブに出す上限。
pub(super) const MAX_COMMITS: usize = 250;

/// `/<repo>/-/pulls/<rest>` を処理する。
pub async fn handle(state: &AppState, repo: Repo, rest: &str, req: Request) -> Result<Response, AppError> {
    let method = req.method().clone();
    let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    let ctx = Ctx::new(state, &repo);

    match (method, segments.as_slice()) {
        (Method::GET, []) => ctx.list(req.uri()).await,
        (Method::GET, ["new"]) => ctx.new_form(req.uri()).await,
        (Method::POST, ["new"]) => {
            let Form(form) = Form::from_request(req, state).await?;
            ctx.create(form).await
        }
        (Method::POST, ["import"]) => {
            let Form(form): Form<ImportForm> = Form::from_request(req, state).await?;
            match ctx.try_import(&form.pull_request).await? {
                Ok(number) => Ok(Redirect::to(&format!("{}/{number}", ctx.list_href())).into_response()),
                Err(message) => {
                    let branches = ctx.branches().await?;
                    ctx.new_page(branches, "", "", "", "", Some(message))
                }
            }
        }
        (method, [number, tail @ ..]) => {
            let number: i64 = number.parse().map_err(|_| AppError::NotFound)?;
            let pull = pulls::get(&state.db(), repo.id, number)?.ok_or(AppError::NotFound)?;
            match (method, tail) {
                (Method::GET, []) => ctx.overview(&pull, None).await,
                (Method::GET, ["commits"]) => ctx.commits(&pull).await,
                (Method::GET, ["commits", sha]) => ctx.commit(&pull, sha, req.uri()).await,
                (Method::POST, ["commits", sha, "line-threads"]) => {
                    let Form(form) = Form::from_request(req, state).await?;
                    ctx.start_line_thread(&pull, form, Some(sha)).await
                }
                (Method::POST, ["commits", sha, "state"]) => {
                    let Form(form): Form<CommitStateForm> = Form::from_request(req, state).await?;
                    ctx.set_commit_state(&pull, sha, &form.state).await
                }
                (Method::GET, ["threads", id, "where"]) => ctx.thread_place(&pull, id).await,
                (Method::GET, ["changes"]) => ctx.changes(&pull, req.uri()).await,
                (Method::GET, ["edit"]) => ctx.edit_form(&pull, &pull.title, &pull.body, None),
                (Method::POST, ["edit"]) => {
                    let Form(form) = Form::from_request(req, state).await?;
                    ctx.update(&pull, form)
                }
                (Method::POST, ["open"]) => ctx.prepare_checkout(&pull),
                (Method::POST, ["tasks"]) => {
                    let Form(form): Form<threads::TaskForm> = Form::from_request(req, state).await?;
                    let Some(body) = form.apply(&pull.body) else { return Ok(threads::TaskForm::stale()) };
                    pulls::update(&state.db(), pull.id, &pull.title, &body).map_err(threads::TaskForm::failed)?;
                    Ok(StatusCode::NO_CONTENT.into_response())
                }
                (Method::POST, ["state"]) => {
                    let Form(form) = Form::from_request(req, state).await?;
                    ctx.set_state(&pull, form).await
                }
                (Method::POST, ["merge"]) => {
                    let Form(form) = Form::from_request(req, state).await?;
                    ctx.merge(&pull, form).await
                }
                (Method::POST, ["line-threads"]) => {
                    let Form(form) = Form::from_request(req, state).await?;
                    ctx.start_line_thread(&pull, form, None).await
                }
                (method, tail @ (["threads", ..] | ["notes", ..])) => {
                    ctx.threads(&pull).handle(method, tail, req).await
                }
                _ => Err(AppError::NotFound),
            }
        }
        _ => Err(AppError::NotFound),
    }
}

// ---- フォーム ----

#[derive(Deserialize)]
struct ListQuery {
    state: Option<String>,
}

#[derive(Deserialize)]
struct NewQuery {
    source: Option<String>,
    target: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct NewForm {
    pub(super) source: String,
    pub(super) target: String,
    pub(super) title: String,
    #[serde(default)]
    pub(super) body: String,
}

#[derive(Deserialize)]
struct CommitStateForm {
    /// "none" / "reviewing" / "reviewed"
    state: String,
}

#[derive(Deserialize)]
struct ImportForm {
    #[serde(default)]
    pull_request: String,
}

#[derive(Deserialize)]
struct EditForm {
    title: String,
    #[serde(default)]
    body: String,
}

#[derive(Deserialize)]
struct StateForm {
    state: String,
}

#[derive(Deserialize)]
pub(super) struct MergeForm {
    /// "merge" / "squash" / "ff"
    pub(super) method: String,
    /// 値があれば、マージ後に source ブランチを消す。
    pub(super) delete_branch: Option<String>,
}

#[derive(Deserialize)]
struct ChangesQuery {
    cpath: Option<String>,
    cside: Option<String>,
    cline: Option<u32>,
    /// 複数行を指すときの、範囲の最初の行。
    sside: Option<String>,
    sline: Option<u32>,
}

impl ChangesQuery {
    /// コメントを書こうとしている行と、範囲ならその最初の行。
    fn composing(self) -> Option<Composing> {
        let start = self.sside.as_deref().and_then(Side::parse).zip(self.sline);
        Some(((self.cpath?, Side::parse(&self.cside?)?, self.cline?), start))
    }
}

/// コメントを書こうとしている行（ファイル・側・行番号）と、範囲ならその最初の行。
type Composing = ((String, Side, u32), Option<(Side, u32)>);

#[derive(Deserialize)]
struct LineThreadForm {
    path: String,
    side: String,
    line: u32,
    /// 複数行を指すときの、範囲の最初の行（1行だけなら送られてこない）。
    #[serde(default)]
    start_side: String,
    #[serde(default)]
    start_line: Option<u32>,
    body: String,
}

/// 入力欄の出ている行を最後とする範囲に印を付ける。
///
/// `start` が同じ hunk の中で、入力欄の行より前に無ければ、1行のままにする。
fn select_range(lines: &mut [LineView], start: (Side, u32)) {
    let Some(last) = lines.iter().position(|line| line.form.is_some()) else { return };
    let Some(first) = lines[..last].iter().position(|line| line.key == Some(start)) else { return };
    let end = lines[last].key;
    for line in &mut lines[first..=last] {
        line.selected = true;
    }
    if let (Some(form), Some((side, number))) = (lines[last].form.as_mut(), end) {
        form.start_side = start.0.as_str();
        form.start_line = start.1;
        form.label = discuss::lines_label(side, number, Some(start));
    }
}

// ---- 差分の範囲 ----

/// PR が持ち込む変更の範囲。`base` は target と source の分岐点、`head` は source の先端。
pub(super) struct Range {
    pub(super) base: String,
    pub(super) head: String,
    /// target の現在の先端。open の PR でだけ分かる。
    pub(super) target: Option<String>,
}

impl Range {
    /// 共通データに入っている範囲（分岐点と source の先端）。
    fn of(detail: &api::PullDetail) -> Option<Range> {
        Some(Range {
            base: detail.base_sha.clone()?,
            head: detail.head_sha.clone()?,
            target: None,
        })
    }

    /// source に、target へまだ入っていないコミットがあるか。
    fn has_changes(&self) -> bool {
        self.base != self.head
    }
}

// ---- 表示用の構造 ----

struct PullRowView {
    number: i64,
    title: String,
    href: String,
    opened: String,
    author: String,
    updated: String,
    source: String,
    target: String,
    comments: i64,
    /// このままではマージできない理由（「Conflicts」など）。問題なければ空。
    blocker: &'static str,
}

#[derive(Template)]
#[template(path = "pulls.html")]
struct ListPage<'a> {
    crumbs: Vec<Crumb>,
    repo: &'a Repo,
    tab: &'a str,
    rev_href: String,
    base: String,
    showing: &'a str,
    counts: PullCounts,
    rows: Vec<PullRowView>,
}

#[derive(Template)]
#[template(path = "pull_new.html")]
struct NewPage<'a> {
    crumbs: Vec<Crumb>,
    repo: &'a Repo,
    tab: &'a str,
    rev_href: String,
    base: String,
    branches: Vec<String>,
    /// 取り込み元のブランチ（`origin/<名前>`）が選択肢にあるか。
    has_origin: bool,
    source: &'a str,
    target: &'a str,
    title: &'a str,
    body: &'a str,
    error: Option<String>,
}

/// PR の各タブに共通の見出し部分。
struct Head<'a> {
    pull: &'a Pull,
    /// `/<repo>/-/pulls/<n>`
    base: String,
    opened: String,
    author: String,
    state_class: &'static str,
    /// 表示中のタブ: "overview" / "commits" / "changes"
    sub: &'static str,
    /// Changes タブを出すか（設定で隠せる）。
    show_changes: bool,
    unresolved: usize,
    first_unresolved: Option<i64>,
    /// タブに出す件数。ブランチが消えているなどで求められなければ `None`。
    commit_count: Option<usize>,
    file_count: Option<usize>,
    /// スレッドの数（Conversation のタブに出す）。
    thread_count: usize,
    /// コミットのうち、レビュー完了にした数。
    commit_done: usize,
    /// 変更の行数の合計（タブの右端に出す）。
    additions: Option<usize>,
    deletions: Option<usize>,
    /// 状態の行の動詞（「wants to merge」など）。
    verb: &'static str,
    /// VS Code で開くためのボタンとダイアログ（見出しの右上）。
    editor: EditorView,
    /// origin のブランチを含む（ここではマージしない）。文面を「比べている」に変える。
    review_only: bool,
}

/// 概要タブ下部の、マージに関する表示。
struct MergeBox {
    /// "merged" / "closed" / "missing" / "nothing" / "conflict" / "ready"
    kind: String,
    conflicts: Vec<String>,
    can_fast_forward: bool,
    can_delete_branch: bool,
    merge_href: String,
    merge_short: String,
}

#[derive(Template)]
#[template(path = "pull.html")]
struct OverviewPage<'a> {
    crumbs: Vec<Crumb>,
    repo: &'a Repo,
    tab: &'a str,
    rev_href: String,
    head: Head<'a>,
    base: String,
    body_html: String,
    items: Vec<TimelineItem>,
    merge: MergeBox,
    error: Option<String>,
    /// コメントを追加できない理由。追加できるなら空。
    lock_notice: String,
    /// まだレビュー完了にしていないコミットの数（1 つでも進み具合を付けた review でだけ数える）。
    commits_left: usize,
}

/// review のブランチを、ワーカーのコンテナの中で VS Code から開くための欄。
struct EditorView {
    /// 使えない理由（ワーカーが無い、つながっていない、など）。使えるなら空。
    unavailable: String,
    /// 端末で実行するコマンド。作業ツリーの場所は決まっているので、用意を待たずに出す。
    command: String,
    /// ワーカーのコンテナの中で、作業ツリーの場所のシェルを開くコマンド。
    terminal: String,
    /// 作業ツリーの用意の進み具合: ""（頼んでいない）/ "running" / "done" / "error"
    progress: &'static str,
    /// 用意に失敗した理由。
    error: String,
    /// 用意を頼む先。
    action: String,
}

impl EditorView {
    fn unavailable(reason: impl Into<String>) -> Self {
        EditorView { unavailable: reason.into(), command: String::new(), terminal: String::new(), progress: "", error: String::new(), action: String::new() }
    }

}

/// 実行中のコンテナの中のフォルダーを、VS Code（Dev Containers 拡張）で開くコマンド。
///
/// 行き先は `vscode-remote://attached-container+<設定の JSON を16進にしたもの>/<パス>`。設定には、コンテナと、
/// それが居る Docker のコンテキストを書く。コンテキストを書かないと、拡張は `default` を見に行くので、
/// Colima などを使っているとコンテナが見つからない。コンテキストは開く人の環境のものなので、
/// コマンドの中で `docker context show` に答えさせる。
///
/// コンテナの名前は、Docker が名前に許す文字だけのものに限る（シェルに意味のある文字が入らない）。
/// パスは、シェルにも URL にも意味のある文字を残さないように、英数字と `-._~/` 以外を全部 %XX にする。
fn vscode_command(container: &str, path: &str) -> Option<String> {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_');
    if container.is_empty() || !container.bytes().all(plain) {
        return None;
    }
    let mut encoded = String::with_capacity(path.len());
    for byte in path.bytes() {
        match byte {
            b'~' | b'/' => encoded.push(byte as char),
            byte if plain(byte) => encoded.push(byte as char),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    Some(format!(
        "code --folder-uri \"vscode-remote://attached-container+$(printf '{{\"containerName\":\"%s\",\"settings\":{{\"context\":\"%s\"}}}}' \
         {container} \"$(docker context show)\" | od -An -tx1 | tr -d ' \\n'){encoded}\""
    ))
}

/// 実行中のコンテナの中で、そのフォルダーを居場所にしたシェルを開くコマンド。
///
/// コンテナの名前は、Docker が名前に許す文字だけのものに限る。パスは、シェルに意味のある文字が効かない
/// ように、単引用符で囲む（中の単引用符は、いったん閉じて書く）。
pub(super) fn terminal_command(container: &str, path: &str) -> Option<String> {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_');
    if container.is_empty() || !container.bytes().all(plain) || path.is_empty() || path.contains(['\n', '\r', '\0']) {
        return None;
    }
    Some(format!("docker exec -it -w '{}' {container} bash", path.replace('\'', "'\\''")))
}

struct CommitRow {
    commit: api::Commit,
    href: String,
    /// "none" / "reviewing" / "reviewed"
    state: &'static str,
    state_label: &'static str,
    /// 進み具合を最後に変えた時期。未レビューなら空。
    state_when: String,
    /// このコミットのスレッドのコメント数と、解決済みか。
    comments: usize,
    resolved: bool,
}

/// コミットのレビューの進み具合と、それを変える欄。
struct CommitState {
    /// "none" / "reviewing" / "reviewed"
    state: &'static str,
    label: &'static str,
    /// 状態を送る先。レビューがクローズ済みなら空（変えられない）。
    action: String,
}

/// コミットのスレッドを始める欄。
struct CommitThreadForm {
    action: String,
    sha: String,
    return_to: String,
}

#[derive(Template)]
#[template(path = "pull_commit.html")]
struct PullCommitPage<'a> {
    crumbs: Vec<Crumb>,
    repo: &'a Repo,
    tab: &'a str,
    rev_href: String,
    head: Head<'a>,
    commit: &'a crate::gitrepo::CommitDetail,
    /// review の中で何番目のコミットか（古い順）。
    position: usize,
    total: usize,
    previous: Option<String>,
    next: Option<String>,
    /// コミットの一覧へ戻る先。
    all_href: String,
    browse_href: String,
    body_lines: usize,
    /// 変更の下に出す、このコミットのスレッド。まだ無ければ、始める欄（`thread_form`）を出す。
    commit_thread: Option<threads::ThreadView>,
    thread_form: Option<CommitThreadForm>,
    /// レビューの進み具合を出す・変える欄。
    state: CommitState,
    changes: ChangesView,
    /// コメントを追加できない理由。追加できるなら空。
    lock_notice: String,
}

#[derive(Template)]
#[template(path = "pull_commits.html")]
struct CommitsPage<'a> {
    crumbs: Vec<Crumb>,
    repo: &'a Repo,
    tab: &'a str,
    rev_href: String,
    head: Head<'a>,
    commits: Vec<CommitRow>,
    truncated: bool,
    missing: bool,
    /// 進み具合ごとのコミットの数と、帯の幅。
    reviewed: usize,
    reviewing: usize,
    not_reviewed: usize,
    reviewed_percent: usize,
    reviewing_percent: usize,
}

#[derive(Template)]
#[template(path = "pull_changes.html")]
struct ChangesPage<'a> {
    crumbs: Vec<Crumb>,
    repo: &'a Repo,
    tab: &'a str,
    rev_href: String,
    head: Head<'a>,
    /// 差分の本体（ファイルの木と、ファイルごとの差分）。
    changes: ChangesView,
    missing: bool,
    /// Changes タブを隠す設定になっている。差分は出さず、ほかの読み方を案内する。
    hidden: bool,
    /// 隠しているときに添える、取り込み元（GitHub）での同じ比較へのリンク。
    compare_href: Option<String>,
    /// コードが変わって、差分の中に置けなくなった行スレッドの数。
    outdated: usize,
    /// コメントを追加できない理由。追加できるなら空。
    lock_notice: String,
}

pub(super) struct Ctx<'a> {
    state: &'a AppState,
    repo: &'a Repo,
    pub(super) git: GitRepo,
}

impl<'a> Ctx<'a> {
    pub(super) fn new(state: &'a AppState, repo: &'a Repo) -> Self {
        Ctx {
            state,
            repo,
            git: GitRepo::new(&state.config().repos_dir(), &repo.full_path),
        }
    }
}

impl Ctx<'_> {
    fn user(&self) -> &str {
        &self.state.config().user_name
    }

    /// `/<repo>/-/pulls`
    fn list_href(&self) -> String {
        format!("/{}/-/reviews", self.repo.full_path)
    }

    fn pull_href(&self, pull: &Pull) -> String {
        format!("{}/{}", self.list_href(), pull.number)
    }

    fn commit_href(&self, sha: &str) -> String {
        format!("/{}/-/commit/{sha}", self.repo.full_path)
    }

    fn rev_href(&self) -> String {
        enc(&self.repo.default_branch)
    }

    fn back_to(&self, pull: &Pull) -> Response {
        Redirect::to(&self.pull_href(pull)).into_response()
    }

    fn subject(pull: &Pull) -> Subject {
        Subject::Pull(pull.id)
    }

    fn threads<'a>(&'a self, pull: &Pull) -> Threads<'a> {
        Threads {
            state: self.state,
            repo: Some(self.repo),
            group: None,
            subject: Self::subject(pull),
            href: self.pull_href(pull),
            tab: "pulls",
            label: format!("!{} {}", pull.number, pull.title),
        }
    }

    fn head<'a>(&self, pull: &'a Pull, sub: &'static str, detail: &api::PullDetail, now: i64) -> Head<'a> {
        Head {
            pull,
            editor: self.editor(pull).unwrap_or_else(|_| EditorView::unavailable("The worker of this repository could not be looked up.")),
            base: self.pull_href(pull),
            opened: ago(now, pull.created_at),
            author: detail.author.clone(),
            state_class: pull.state.as_str(),
            sub,
            show_changes: self.state.show_changes(),
            unresolved: threads::unresolved(&detail.threads),
            first_unresolved: threads::first_unresolved(&detail.threads),
            commit_count: detail.commit_count,
            file_count: detail.changed_files,
            thread_count: detail.threads.len(),
            commit_done: pulls::commits_reviewed(&self.state.db(), pull.id).unwrap_or(0),
            additions: detail.additions,
            deletions: detail.deletions,
            verb: match (pull.state, pull.review_only()) {
                (PullState::Merged, _) => "merged",
                (PullState::Open, true) => "is reviewing",
                (PullState::Closed, true) => "reviewed",
                (PullState::Open, false) => "wants to merge",
                (PullState::Closed, false) => "wanted to merge",
            },
            review_only: pull.review_only() && pull.state != PullState::Merged,
        }
    }

    /// コメントを追加できない理由。open なら空。
    fn lock_notice(pull: &Pull) -> String {
        match pull.state {
            PullState::Open => String::new(),
            PullState::Merged => "This review has been merged, so comments can no longer be added.".to_string(),
            PullState::Closed => "This review is closed. Reopen it to add comments.".to_string(),
        }
    }

    /// この PR について画面と API が共通で使うデータ。
    async fn detail(&self, pull: &Pull) -> Result<api::PullDetail, AppError> {
        data::pull_detail(self.state, self.repo, self, pull).await
    }

    async fn branches(&self) -> Result<Vec<String>, AppError> {
        Ok(self
            .git
            .refs_with_remotes()
            .await?
            .into_iter()
            .filter(|r| r.kind != RefKind::Tag)
            .map(|r| r.name)
            .collect())
    }

    /// Fetch のあとで、origin のブランチを含む open のレビューを見直す。
    ///
    /// source のコミットがすべて target に入っていれば、取り込み元でマージされたものとして merged に
    /// する。そうでなければ、いま見えている範囲を覚え直す。merged にしたレビューの番号を返す。
    pub(super) async fn after_fetch(&self) -> Result<Vec<i64>, AppError> {
        let open = pulls::list(&self.state.db(), self.repo.id, PullState::Open)?;
        let mut merged = Vec::new();
        for pull in open.into_iter().map(|row| row.pull).filter(Pull::review_only) {
            let Some(target) = self.git.branch_sha(&pull.target).await? else { continue };
            let source = self.git.branch_sha(&pull.source).await?;
            // source が取り込み元から消えていたら、最後に見た先端で判定する。
            let Some(head) = source.clone().or_else(|| pull.head_sha.clone()) else { continue };
            if pull.source != pull.target && self.git.count_commits(&target, &head).await.unwrap_or(1) == 0 {
                let base = pull.base_sha.clone().unwrap_or_else(|| head.clone());
                pulls::mark_merged(&self.state.db(), &pull, self.user(), "merged on the upstream", &base, &head, "")?;
                merged.push(pull.number);
            } else if source.is_some() {
                if let Some(base) = self.git.merge_base(&target, &head).await? {
                    pulls::remember_range(&self.state.db(), pull.id, &base, &head)?;
                }
            }
        }
        Ok(merged)
    }

    /// PR の変更範囲。open ならブランチの現在位置から、そうでなければ記録から求める。
    /// ブランチが消えているなどで求められなければ `None`。
    pub(super) async fn range(&self, pull: &Pull) -> Result<Option<Range>, AppError> {
        if pull.state != PullState::Open {
            return Ok(match (&pull.base_sha, &pull.head_sha) {
                (Some(base), Some(head)) => Some(Range {
                    base: base.clone(),
                    head: head.clone(),
                    target: None,
                }),
                _ => None,
            });
        }
        let (Some(head), Some(target)) = (
            self.git.branch_sha(&pull.source).await?,
            self.git.branch_sha(&pull.target).await?,
        ) else {
            // 取り込み元でブランチが消えていても、最後に見た範囲が分かればそれを見せる。
            return Ok(match (&pull.base_sha, &pull.head_sha) {
                (Some(base), Some(head)) if pull.review_only() => Some(Range {
                    base: base.clone(),
                    head: head.clone(),
                    target: None,
                }),
                _ => None,
            });
        };
        let Some(base) = self.git.merge_base(&target, &head).await? else {
            return Ok(None);
        };
        Ok(Some(Range {
            base,
            head,
            target: Some(target),
        }))
    }

    // ---- 一覧 ----

    /// open の PR がこのままマージできない理由。問題なければ空文字列。
    pub(super) async fn blocker(&self, pull: &Pull) -> Result<&'static str, AppError> {
        // レビュー専用のものはここではマージしないので、妨げるものも無い。
        if pull.state != PullState::Open || pull.review_only() {
            return Ok("");
        }
        let (Some(head), Some(target)) = (
            self.git.branch_sha(&pull.source).await?,
            self.git.branch_sha(&pull.target).await?,
        ) else {
            return Ok("branch missing");
        };
        Ok(match self.git.merge_tree(&target, &head).await {
            Ok(MergeCheck::Conflicts(_)) => "conflicts",
            // 履歴が無関係などで判定できないときは、一覧では何も出さない（詳細画面で分かる）。
            Ok(MergeCheck::Clean { .. }) | Err(_) => "",
        })
    }

    async fn list(&self, uri: &Uri) -> Result<Response, AppError> {
        let showing = Query::<ListQuery>::try_from_uri(uri)
            .ok()
            .and_then(|Query(query)| query.state)
            .and_then(|state| PullState::parse(&state))
            .unwrap_or(PullState::Open);
        let states = [showing];
        let rows = data::pulls(self.state, self.repo, self, &states).await?;
        let counts = pulls::counts(&self.state.db(), self.repo.id)?;
        let now = now();
        let base = self.list_href();
        let views = rows
            .into_iter()
            .map(|pull| PullRowView {
                number: pull.number,
                href: format!("{base}/{}", pull.number),
                opened: ago(now, pull.created_at),
                updated: ago(now, pull.updated_at),
                author: pull.author,
                title: pull.title,
                source: pull.source_branch,
                target: pull.target_branch,
                comments: pull.comments,
                blocker: match pull.blocker.as_str() {
                    "conflicts" => "Conflicts",
                    "branch missing" => "Branch missing",
                    _ => "",
                },
            })
            .collect();
        ok(ListPage {
            crumbs: crumbs(&self.repo.full_path),
            repo: self.repo,
            tab: "pulls",
            rev_href: self.rev_href(),
            showing: showing.as_str(),
            counts,
            rows: views,
            base,
        })
    }

    // ---- 作成 ----

    fn new_page(
        &self,
        branches: Vec<String>,
        source: &str,
        target: &str,
        title: &str,
        body: &str,
        error: Option<String>,
    ) -> Result<Response, AppError> {
        let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
        render(
            status,
            NewPage {
                crumbs: crumbs(&self.repo.full_path),
                repo: self.repo,
                tab: "pulls",
                rev_href: self.rev_href(),
                base: self.list_href(),
                has_origin: branches.iter().any(|name| pulls::is_origin(name)),
                branches,
                source,
                target,
                title,
                body,
                error,
            },
        )
    }

    async fn new_form(&self, uri: &Uri) -> Result<Response, AppError> {
        let query = Query::<NewQuery>::try_from_uri(uri).map(|Query(q)| q).ok();
        let branches = self.branches().await?;
        let known = |name: Option<String>| name.filter(|name| branches.contains(name));
        let source = known(query.as_ref().and_then(|q| q.source.clone()));
        let target = known(query.and_then(|q| q.target))
            .or_else(|| known(Some(self.repo.default_branch.clone())))
            .unwrap_or_default();

        // source が決まっていれば、タイトルの初期値を用意する（コミットが1つならその件名、複数ならブランチ名）。
        let mut title = String::new();
        if let Some(source) = &source {
            title = source.clone();
            if let (Some(head), Some(base)) = (
                self.git.branch_sha(source).await?,
                self.git.branch_sha(&target).await?,
            ) {
                if self.git.count_commits(&base, &head).await? == 1 {
                    if let Some(commit) = self.git.log(&head, 0, 1).await?.into_iter().next() {
                        title = commit.subject;
                    }
                }
            }
        }
        self.new_page(branches, source.as_deref().unwrap_or(""), &target, &title, "", None)
    }

    async fn create(&self, form: NewForm) -> Result<Response, AppError> {
        match self.try_create(&form).await? {
            Ok(number) => Ok(Redirect::to(&format!("{}/{number}", self.list_href())).into_response()),
            Err(message) => {
                let branches = self.branches().await?;
                self.new_page(branches, &form.source, &form.target, &form.title, &form.body, Some(message))
            }
        }
    }

    /// GitHub の Pull request から review を作る。写すのは、タイトル、説明、ブランチの組だけ。
    /// 内側の `Err` は利用者に見せる入力エラー。
    ///
    /// ブランチは取り込み元のもの（`origin/<名前>`）を使うので、先に取り込み元から fetch する。
    pub(super) async fn try_import(&self, reference: &str) -> Result<Result<i64, String>, AppError> {
        let upstream = crate::github::repository(&self.repo.upstream_url);
        let (named, number) = match crate::github::parse_reference(reference) {
            Ok(parsed) => parsed,
            Err(message) => return Ok(Err(message)),
        };
        let Some(upstream) = upstream else {
            return Ok(Err(format!(
                "{} does not follow a GitHub repository. Set its upstream in the repository settings first.",
                self.repo.full_path
            )));
        };
        if let Some(named) = named.filter(|named| *named != upstream) {
            return Ok(Err(format!(
                "That pull request belongs to {named}, but {} follows {upstream}.",
                self.repo.full_path
            )));
        }
        let found = match crate::github::pull_request(&upstream, number).await {
            Ok(found) => found,
            Err(message) => return Ok(Err(message)),
        };
        if found.cross_repository {
            return Ok(Err(format!(
                "Pull request #{number} comes from a fork, which is not supported yet: its branch is not in {upstream}."
            )));
        }
        // 両方のブランチを、いまの状態で手元に持ってくる。
        if let Err(e) = super::pages::sync_repo(self.state, self.repo).await {
            return Ok(Err(form_error(e)?));
        }
        let form = NewForm {
            source: format!("origin/{}", found.head),
            target: format!("origin/{}", found.base),
            title: found.title,
            body: found.body,
        };
        self.try_create(&form).await
    }

    /// 内側の `Err` は利用者に見せる入力エラー。
    pub(super) async fn try_create(&self, form: &NewForm) -> Result<Result<i64, String>, AppError> {
        let (Some(head), Some(target)) = (
            self.git.branch_sha(&form.source).await?,
            self.git.branch_sha(&form.target).await?,
        ) else {
            return Ok(Err("Choose an existing source and target branch.".into()));
        };
        if form.source != form.target && self.git.count_commits(&target, &head).await? == 0 {
            return Ok(Err(format!(
                "'{}' has no commits that are not already in '{}'.",
                form.source, form.target
            )));
        }
        let created = pulls::create(
            &self.state.db(),
            self.repo.id,
            &form.title,
            &form.body,
            self.user(),
            &form.source,
            &form.target,
        );
        match created {
            Ok(number) => {
                // 人がエディターで開けるように、ワーカーに作業ツリーを用意させておく。
                self.request_checkout(&form.source)?;
                if pulls::is_origin(&form.source) || pulls::is_origin(&form.target) {
                    // DB のロックを持ったまま次のロックを取りに行かないよう、1つずつ済ませる。
                    let base = self.git.merge_base(&target, &head).await?;
                    let pull = pulls::get(&self.state.db(), self.repo.id, number)?;
                    if let (Some(base), Some(pull)) = (base, pull) {
                        pulls::remember_range(&self.state.db(), pull.id, &base, &head)?;
                    }
                }
                Ok(Ok(number))
            }
            Err(e) => Ok(Err(form_error(e)?)),
        }
    }

    // ---- 編集・状態 ----

    fn edit_form(&self, pull: &Pull, title: &str, body: &str, error: Option<String>) -> Result<Response, AppError> {
        let href = self.pull_href(pull);
        let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
        render(
            status,
            FormPage {
                crumbs: crumbs(&self.repo.full_path),
                place_path: &self.repo.full_path,
                repo: Some(self.repo),
                group: None,
                targets: Vec::new(),
                tab: "pulls",
                rev_href: self.rev_href(),
                heading: format!("Edit review !{}", pull.number),
                action: format!("{href}/edit"),
                submit: "Save changes",
                cancel_href: href,
                title,
                body,
                branches: None,
                has_origin: false,
                branch: "",
                purpose: None,
                error,
            },
        )
    }

    fn update(&self, pull: &Pull, form: EditForm) -> Result<Response, AppError> {
        let updated = pulls::update(&self.state.db(), pull.id, &form.title, &form.body);
        match updated {
            Ok(()) => Ok(self.back_to(pull)),
            Err(e) => self.edit_form(pull, &form.title, &form.body, Some(form_error(e)?)),
        }
    }

    async fn set_state(&self, pull: &Pull, form: StateForm) -> Result<Response, AppError> {
        match self.try_set_state(pull, &form.state).await? {
            Ok(()) => Ok(self.back_to(pull)),
            Err(message) => self.overview(pull, Some(message)).await,
        }
    }

    /// クローズ（`"closed"`）または再オープン（`"open"`）する。できない理由があれば内側の `Err`。
    pub(super) async fn try_set_state(&self, pull: &Pull, state: &str) -> Result<Result<(), String>, AppError> {
        match state {
            "closed" => {
                let range = self.range(pull).await?;
                let recorded = range.as_ref().map(|r| (r.base.as_str(), r.head.as_str()));
                pulls::close(&self.state.db(), pull, self.user(), recorded)?;
            }
            "open" => {
                // 再オープン後は差分をブランチから求めるので、両方が残っている必要がある。
                if pull.state == PullState::Closed {
                    let exists = self.git.branch_sha(&pull.source).await?.is_some()
                        && self.git.branch_sha(&pull.target).await?.is_some();
                    if !exists {
                        return Ok(Err("Cannot reopen: the source or target branch no longer exists.".into()));
                    }
                }
                if let Err(e) = pulls::reopen(&self.state.db(), pull, self.user()) {
                    return Ok(Err(form_error(e)?));
                }
            }
            _ => return Err(AppError::NotFound),
        }
        Ok(Ok(()))
    }

    // ---- エディターで開く ----

    /// この review のリポジトリを担当していて、いま頼めるワーカーと、それが居るコンテナ、作業場所。
    /// 頼めなければ、その理由。
    fn editor_worker(&self) -> Result<Result<(crate::workers::Worker, String, String), String>, AppError> {
        let Some((worker, _)) = crate::workers::of_repo(&self.state.db(), self.repo.id)? else {
            return Ok(Err("No worker is registered, so there is no checkout to open.".to_string()));
        };
        if !worker.online(now()) {
            return Ok(Err(format!("The worker `{}` is not connected.", worker.name)));
        }
        let status: crate::protocol::WorkerStatus = worker.status.as_deref().and_then(|text| serde_json::from_str(text).ok()).unwrap_or_default();
        if status.container.is_empty() || status.home.is_empty() {
            return Ok(Err(format!(
                "The worker `{}` does not report a container to attach to. It must run in Docker, on a version that reports it.",
                worker.name
            )));
        }
        Ok(Ok((worker, status.container, status.home)))
    }

    fn checkout_spec(&self) -> crate::protocol::RepoSpec {
        crate::protocol::RepoSpec { path: self.repo.full_path.clone(), default_branch: self.repo.default_branch.clone() }
    }

    /// 作業ツリーは、review を作ったときにワーカーに用意させる。まだ頼んでいなければ（前からある review、
    /// エージェントが作った review、サーバーを起動し直したあと）、画面を開いたこのときに頼む。
    fn editor(&self, pull: &Pull) -> Result<EditorView, AppError> {
        let (worker, container, home) = match self.editor_worker()? {
            Ok(found) => found,
            Err(reason) => return Ok(EditorView::unavailable(reason)),
        };
        let hub = self.state.hub();
        let known = hub.checkout_of(worker.id, &self.repo.full_path, &pull.source);
        // 閉じた review では、ブランチがもう無いことがある。頼まれたときだけ用意する。
        let ask = known.is_none() && pull.state == PullState::Open;
        if ask {
            hub.checkout(worker.id, self.checkout_spec(), &pull.source);
        }
        let (progress, error, prepared) = match &known {
            None if ask => ("running", String::new(), None),
            None => ("", String::new(), None),
            Some(found) => match found.state.as_str() {
                "done" => ("done", String::new(), Some(found.path.clone()).filter(|path| !path.is_empty())),
                "error" => ("error", found.error.clone(), None),
                _ => ("running", String::new(), None),
            },
        };
        // ワーカーが作業ツリーを置く場所（`worker/src/checkout.rs` の `branch_dir`）。
        let path = prepared.unwrap_or_else(|| format!("{}/workspaces/{}/.worktrees/{}", home.trim_end_matches('/'), self.repo.full_path, pull.source));
        let (Some(command), Some(terminal)) = (vscode_command(&container, &path), terminal_command(&container, &path)) else {
            return Ok(EditorView::unavailable(format!("The worker reports a container name that cannot be used in a command: {container}")));
        };
        Ok(EditorView { unavailable: String::new(), command, terminal, progress, error, action: format!("{}/open", self.pull_href(pull)) })
    }

    /// ワーカーに、この review のブランチの作業ツリーを用意させる（無ければ作り、あれば新しいコミットを取り込む）。
    fn prepare_checkout(&self, pull: &Pull) -> Result<Response, AppError> {
        self.request_checkout(&pull.source)?;
        // 戻った画面で、ダイアログを開き直して結果を見せる。
        Ok(Redirect::to(&format!("{}#open-in-editor", self.pull_href(pull))).into_response())
    }

    fn request_checkout(&self, branch: &str) -> Result<(), AppError> {
        if let Ok((worker, _, _)) = self.editor_worker()? {
            self.state.hub().checkout(worker.id, self.checkout_spec(), branch);
        }
        Ok(())
    }

    // ---- 概要 ----

    async fn overview(&self, pull: &Pull, error: Option<String>) -> Result<Response, AppError> {
        let detail = self.detail(pull).await?;
        let now = now();
        let head = self.head(pull, "overview", &detail, now);
        let commits_left = match head.commit_count {
            Some(total) if pull.state == PullState::Open && head.commit_done > 0 => total.saturating_sub(head.commit_done),
            _ => 0,
        };
        let merge = self.merge_box(pull, detail.merge);
        let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
        render(
            status,
            OverviewPage {
                crumbs: crumbs(&self.repo.full_path),
                repo: self.repo,
                tab: "pulls",
                rev_href: self.rev_href(),
                base: head.base.clone(),
                items: threads::timeline(detail.threads, detail.events, &head.base, now),
                head,
                body_html: markdown::render(&pull.body, None),
                merge,
                error,
                lock_notice: Self::lock_notice(pull),
                commits_left,
            },
        )
    }

    /// マージできるかどうか。`range` は [`Self::range`] の結果。
    pub(super) async fn merge_status(&self, pull: &Pull, range: Option<Range>) -> Result<api::MergeStatus, AppError> {
        let mut conflicts = Vec::new();
        let mut can_fast_forward = false;
        let status = match pull.state {
            PullState::Merged => "merged",
            PullState::Closed => "closed",
            PullState::Open => match range {
                None => "missing",
                Some(range) if !range.has_changes() => "nothing",
                Some(_) if pull.review_only() => "review_only",
                Some(range) => {
                    let target = range.target.as_deref().unwrap_or(&range.base);
                    can_fast_forward = target == range.base;
                    match self.git.merge_tree(target, &range.head).await? {
                        MergeCheck::Clean { .. } => "ready",
                        MergeCheck::Conflicts(files) => {
                            conflicts = files;
                            "conflict"
                        }
                    }
                }
            },
        };
        Ok(api::MergeStatus {
            status: status.to_string(),
            conflicts,
            can_fast_forward,
        })
    }

    /// マージ欄の表示内容。
    fn merge_box(&self, pull: &Pull, status: api::MergeStatus) -> MergeBox {
        MergeBox {
            kind: status.status,
            conflicts: status.conflicts,
            can_fast_forward: status.can_fast_forward,
            can_delete_branch: pull.source != self.repo.default_branch,
            merge_href: pull.merge_sha.as_deref().map(|sha| self.commit_href(sha)).unwrap_or_default(),
            merge_short: pull.merge_sha.as_deref().map(short_sha).unwrap_or_default().to_string(),
        }
    }

    // ---- マージ ----

    async fn merge(&self, pull: &Pull, form: MergeForm) -> Result<Response, AppError> {
        match self.try_merge(pull, &form).await? {
            Ok(()) => Ok(self.back_to(pull)),
            Err(message) => self.overview(pull, Some(message)).await,
        }
    }

    /// 内側の `Err` は「マージできなかった理由」で、利用者に見せる。
    pub(super) async fn try_merge(&self, pull: &Pull, form: &MergeForm) -> Result<Result<(), String>, AppError> {
        if pull.state != PullState::Open {
            return Ok(Err("This review is not open.".into()));
        }
        if pull.review_only() {
            return Ok(Err(
                "This review involves a branch on the upstream, so it cannot be merged here. Merge it on the \
                 upstream and fetch."
                    .into(),
            ));
        }
        let Some(range) = self.range(pull).await? else {
            return Ok(Err("The source or target branch no longer exists.".into()));
        };
        let Some(target) = range.target.as_deref() else {
            return Ok(Err("The target branch no longer exists.".into()));
        };
        if !range.has_changes() {
            return Ok(Err("There is nothing to merge.".into()));
        }
        let config = self.state.config();

        // target に載せるコミットを用意する。この時点ではまだどの参照も動かさない。
        let (new_target, how) = match form.method.as_str() {
            "ff" => {
                if target != range.base {
                    let message = format!(
                        "Fast-forward is not possible: '{}' has commits that are not in '{}'.",
                        pull.target, pull.source
                    );
                    return Ok(Err(message));
                }
                (range.head.clone(), "merged by fast-forward")
            }
            method @ ("merge" | "squash") => {
                let tree = match self.git.merge_tree(target, &range.head).await? {
                    MergeCheck::Clean { tree } => tree,
                    MergeCheck::Conflicts(_) => {
                        return Ok(Err("There are merge conflicts. Resolve them on the source branch and push.".into()));
                    }
                };
                let (parents, message, how): (Vec<&str>, String, &str) = if method == "merge" {
                    (
                        vec![target, &range.head],
                        format!(
                            "Merge branch '{}' into '{}'\n\n{} (!{})",
                            pull.source, pull.target, pull.title, pull.number
                        ),
                        "merged with a merge commit",
                    )
                } else {
                    (
                        vec![target],
                        format!("{} (!{})\n\n{}", pull.title, pull.number, pull.body).trim().to_string(),
                        "squashed and merged",
                    )
                };
                let commit = self
                    .git
                    .commit_tree(&tree, &parents, &message, &config.user_name, &config.user_email)
                    .await?;
                (commit, how)
            }
            _ => return Err(AppError::NotFound),
        };

        // 確認してから今までの間に target へ push があれば、ここで失敗する（そのコミットを消さない）。
        if !self.git.move_branch(&pull.target, &new_target, target).await? {
            return Ok(Err(format!("'{}' changed while merging. Please try again.", pull.target)));
        }
        pulls::mark_merged(
            &self.state.db(),
            pull,
            self.user(),
            how,
            &range.base,
            &range.head,
            &new_target,
        )?;
        if form.delete_branch.is_some() && pull.source != self.repo.default_branch {
            // 失敗しても（マージ中に source へ push があった場合など）マージ自体は成立している。
            self.git.delete_branch(&pull.source, &range.head).await?;
        }
        Ok(Ok(()))
    }

    // ---- コミット ----

    /// review のコミットを、読む順（古い順）に。新しすぎて一覧に入りきらない分は、含まない。
    async fn ordered_commits(&self, pull: &Pull, detail: &api::PullDetail) -> Result<(Vec<api::Commit>, bool, bool), AppError> {
        let range = Range::of(detail);
        let (mut commits, truncated) = data::pull_commits(self, range.as_ref()).await?;
        commits.reverse();
        // review にもう無いコミット（rebase で作り直されたもの）の進み具合は、ここで手放す。
        if range.is_some() && !truncated {
            let shas: Vec<&str> = commits.iter().map(|commit| commit.sha.as_str()).collect();
            pulls::keep_commit_progress(&self.state.db(), pull.id, &shas)?;
        }
        Ok((commits, truncated, range.is_none()))
    }

    async fn commits(&self, pull: &Pull) -> Result<Response, AppError> {
        let detail = self.detail(pull).await?;
        let (commits, truncated, missing) = self.ordered_commits(pull, &detail).await?;
        let now = now();
        let progress = pulls::commit_progress(&self.state.db(), pull.id)?;
        let state_of = |sha: &str| progress.get(sha).map_or((pulls::Progress::NotReviewed, None), |(state, at)| (*state, Some(*at)));
        let count = |wanted: pulls::Progress| commits.iter().filter(|commit| state_of(&commit.sha).0 == wanted).count();
        let (reviewed, reviewing, total) = (count(pulls::Progress::Reviewed), count(pulls::Progress::Reviewing), commits.len());
        let percent = |part: usize| if total == 0 { 0 } else { part * 100 / total };
        let rows = commits
            .into_iter()
            .map(|commit| {
                let (state, at) = state_of(&commit.sha);
                let thread = detail.threads.iter().find(|thread| thread.commit_sha.as_deref() == Some(commit.sha.as_str()));
                CommitRow {
                    // review の中で見る（見出しとタブを保ったまま）。
                    href: format!("{}/commits/{}", self.pull_href(pull), commit.sha),
                    state: state.as_str(),
                    state_label: state.label(),
                    state_when: at.map(|at| ago(now, at)).unwrap_or_default(),
                    comments: thread.map_or(0, |thread| thread.notes.len()),
                    resolved: thread.is_some_and(|thread| thread.resolved),
                    commit,
                }
            })
            .collect();
        ok(CommitsPage {
            crumbs: crumbs(&self.repo.full_path),
            repo: self.repo,
            tab: "pulls",
            rev_href: self.rev_href(),
            head: self.head(pull, "commits", &detail, now),
            commits: rows,
            truncated,
            missing,
            reviewed,
            reviewing,
            not_reviewed: total - reviewed - reviewing,
            reviewed_percent: percent(reviewed),
            reviewing_percent: percent(reviewing),
        })
    }

    /// review のコミットのうち、`sha`（先頭だけでもよい）のものの位置。
    fn commit_at(commits: &[api::Commit], sha: &str) -> Option<usize> {
        (!sha.is_empty()).then(|| commits.iter().position(|commit| commit.sha == sha || commit.sha.starts_with(sha))).flatten()
    }

    /// コミット 1 つの差分（マージコミットは、最初の親との差分）。
    async fn commit_files(&self, sha: &str) -> Result<(crate::gitrepo::CommitDetail, Vec<FileDiff>, bool), AppError> {
        let commit = self.git.commit(sha).await?;
        let (text, truncated) = self.git.commit_diff(&commit, MAX_DIFF).await?;
        Ok((commit, diff::parse(&text), truncated))
    }

    async fn set_commit_state(&self, pull: &Pull, sha: &str, state: &str) -> Result<Response, AppError> {
        if pull.state != PullState::Open {
            return Err(AppError::NotFound);
        }
        let wanted = pulls::Progress::parse(state).ok_or(AppError::NotFound)?;
        let detail = self.detail(pull).await?;
        let (commits, _, _) = self.ordered_commits(pull, &detail).await?;
        let index = Self::commit_at(&commits, sha).ok_or(AppError::NotFound)?;
        pulls::set_commit_progress(&self.state.db(), pull.id, &commits[index].sha, wanted)?;
        Ok(Redirect::to(&format!("{}/commits/{}", self.pull_href(pull), commits[index].sha)).into_response())
    }

    /// review に含まれるコミット1つ。見出しとタブはそのままに、そのコミットだけの変更を
    /// Changes と同じ形で見せる。行へのコメント、このコミットのスレッド、レビューの進み具合も、ここで扱う。
    /// review に含まれないコミットは扱わない。
    async fn commit(&self, pull: &Pull, sha: &str, uri: &Uri) -> Result<Response, AppError> {
        let mut detail = self.detail(pull).await?;
        let (ordered, _, _) = self.ordered_commits(pull, &detail).await?;
        let index = Self::commit_at(&ordered, sha).ok_or(AppError::NotFound)?;
        let (commit, files, truncated) = self.commit_files(&ordered[index].sha).await?;
        let note = if commit.parents.len() > 1 { "merge commit, compared with its first parent" } else { "" };
        let base = self.pull_href(pull);
        let within = |at: Option<usize>| at.and_then(|at| ordered.get(at)).map(|c| format!("{base}/commits/{}", c.sha));
        let return_to = format!("commits/{}", commit.sha);
        let now = now();
        // このコミットのスレッド（コミット 1 つにつき 1 つ）。
        let commit_thread = detail
            .threads
            .iter()
            .position(|thread| thread.commit_sha.as_deref() == Some(commit.sha.as_str()))
            .map(|at| detail.threads.swap_remove(at))
            .map(|thread| threads::thread_view(thread, &base, now, &return_to, false));
        let locked = pull.state != PullState::Open;
        let progress = pulls::commit_progress(&self.state.db(), pull.id)?
            .get(&commit.sha)
            .map_or(pulls::Progress::NotReviewed, |(state, _)| *state);
        let state = CommitState {
            state: progress.as_str(),
            label: progress.label(),
            action: if locked { String::new() } else { format!("{base}/commits/{}/state", commit.sha) },
        };
        let thread_form = (commit_thread.is_none() && !locked).then(|| CommitThreadForm {
            action: format!("{base}/threads"),
            sha: commit.sha.clone(),
            return_to: return_to.clone(),
        });
        let head = self.head(pull, "commits", &detail, now);

        // 行に付いたスレッドを、このコミットの差分の中に置く。位置は review 全体の差分での行番号で
        // 持っているので、コメント時点のコードで照らし合わせて、ここでの行番号に直す。
        let files = diff::in_tree_order(files);
        let mut by_position: HashMap<(String, Side, u32), Vec<api::Thread>> = HashMap::new();
        for thread in std::mem::take(&mut detail.threads) {
            let key = thread.position.as_ref().and_then(|position| {
                let side = Side::parse(&position.side)?;
                let (line, _) = diff::find_line(&files, &position.path, side, position.line, &position.context)?;
                Some((position.path.clone(), side, line))
            });
            if let Some(key) = key {
                by_position.entry(key).or_default().push(thread);
            }
        }
        let composing = Query::<ChangesQuery>::try_from_uri(uri).ok().and_then(|Query(query)| query.composing());
        let tree = changes::tree_view(&files);
        let (additions, deletions) = (files.iter().map(|f| f.additions).sum(), files.iter().map(|f| f.deletions).sum());
        let files = files
            .into_iter()
            .map(|file| self.file_view(file, &base, now, composing.as_ref(), &mut by_position, locked, &return_to))
            .collect();
        let changes = ChangesView {
            files,
            tree,
            additions,
            deletions,
            truncated,
            commentable: !locked,
            note: note.to_string(),
            line_action: format!("{base}/commits/{}/line-threads", commit.sha),
            cancel_href: format!("{base}/commits/{}", commit.sha),
        };
        ok(PullCommitPage {
            crumbs: crumbs(&self.repo.full_path),
            repo: self.repo,
            tab: "pulls",
            rev_href: self.rev_href(),
            head,
            position: index + 1,
            total: ordered.len(),
            previous: within(index.checked_sub(1)),
            next: within(Some(index + 1)),
            all_href: format!("{base}/commits"),
            browse_href: format!("/{}/-/tree/{}", self.repo.full_path, commit.sha),
            body_lines: commit.body.lines().count(),
            commit_thread,
            thread_form,
            state,
            changes,
            lock_notice: Self::lock_notice(pull),
            commit: &commit,
        })
    }

    // ---- 差分と行コメント ----

    async fn diff(&self, range: &Range) -> Result<(Vec<FileDiff>, bool), AppError> {
        let (text, truncated) = self.git.diff(&range.base, &range.head, MAX_DIFF).await?;
        // 左の木と同じ順に並べる。
        Ok((diff::in_tree_order(diff::parse(&text)), truncated))
    }

    async fn changes(&self, pull: &Pull, uri: &Uri) -> Result<Response, AppError> {
        let detail = self.detail(pull).await?;
        let now = now();
        let range = Range::of(&detail);
        let head = self.head(pull, "changes", &detail, now);
        if !self.state.show_changes() {
            return ok(ChangesPage {
                crumbs: crumbs(&self.repo.full_path),
                repo: self.repo,
                tab: "pulls",
                rev_href: self.rev_href(),
                changes: changes::plain(Vec::new(), false, String::new()),
                head,
                missing: false,
                hidden: true,
                compare_href: self.compare_href(pull).await?,
                outdated: 0,
                lock_notice: String::new(),
            });
        }
        let (files, truncated) = match &range {
            Some(range) => self.diff(range).await?,
            None => (Vec::new(), false),
        };

        // コメントを書こうとしている行（あれば）。
        let composing = Query::<ChangesQuery>::try_from_uri(uri).ok().and_then(|Query(query)| query.composing());

        // 行スレッドを位置ごとにまとめる。
        let mut by_position: HashMap<(String, Side, u32), Vec<api::Thread>> = HashMap::new();
        for thread in detail.threads {
            let key = thread
                .position
                .as_ref()
                .and_then(|position| Some((position.path.clone(), Side::parse(&position.side)?, position.line)));
            if let Some(key) = key {
                by_position.entry(key).or_default().push(thread);
            }
        }

        // クローズ済みなら、行へのコメントの入口を出さない。
        let locked = pull.state != PullState::Open;
        let additions = files.iter().map(|f| f.additions).sum();
        let deletions = files.iter().map(|f| f.deletions).sum();
        let tree = changes::tree_view(&files);
        let files = files
            .into_iter()
            .map(|file| self.file_view(file, &head.base, now, composing.as_ref(), &mut by_position, locked, "changes"))
            .collect();

        ok(ChangesPage {
            crumbs: crumbs(&self.repo.full_path),
            repo: self.repo,
            tab: "pulls",
            rev_href: self.rev_href(),
            changes: ChangesView {
                files,
                tree,
                additions,
                deletions,
                truncated,
                commentable: !locked,
                note: String::new(),
                line_action: format!("{}/line-threads", head.base),
                cancel_href: format!("{}/changes", head.base),
            },
            head,
            missing: range.is_none(),
            hidden: false,
            compare_href: None,
            // 差分の中に置き場所が見つからなかったものが残っている。
            outdated: by_position.values().map(Vec::len).sum(),
            lock_notice: Self::lock_notice(pull),
        })
    }

    fn file_view(
        &self,
        file: FileDiff,
        pull_href: &str,
        now: i64,
        composing: Option<&Composing>,
        by_position: &mut HashMap<(String, Side, u32), Vec<api::Thread>>,
        locked: bool,
        // この差分を出しているページ（"changes" / "commits/<sha>"）。
        page: &str,
    ) -> FileView {
        let title = file.title();
        let path = file.path().to_string();
        let status_label = file.status_label();
        let paths = (file.old_path, file.new_path);
        let hunks = file
            .hunks
            .into_iter()
            .map(|hunk| HunkView {
                header: hunk.header,
                lines: hunk
                    .lines
                    .into_iter()
                    .map(|line| {
                        let class = line.class();
                        let (old, new) = (line.old(), line.new());
                        let location = line_key(&line).and_then(|(side, number)| {
                            let path = match side {
                                Side::Old => paths.0.as_ref(),
                                Side::New => paths.1.as_ref(),
                            }?;
                            Some((path.clone(), side, number))
                        });
                        let mut threads = Vec::new();
                        let mut form = None;
                        let mut comment_href = None;
                        if let Some(key) = location {
                            // 同じ位置でも、行の中身がコメント時点と違えば別のコードなのでここには出さない。
                            if let Some(waiting) = by_position.get_mut(&key) {
                                let (here, elsewhere): (Vec<_>, Vec<_>) = std::mem::take(waiting)
                                    .into_iter()
                                    .partition(|d| d.position.as_ref().is_some_and(|p| p.target_text() == line.text));
                                threads = here
                                    .into_iter()
                                    .map(|thread| threads::thread_view(thread, pull_href, now, page, false))
                                    .collect();
                                if elsewhere.is_empty() {
                                    by_position.remove(&key);
                                } else {
                                    *waiting = elsewhere;
                                }
                            }
                            let (path, side, number) = &key;
                            comment_href = (!locked).then(|| format!(
                                "{pull_href}/{page}?cpath={}&cside={}&cline={number}#new-comment",
                                enc(path),
                                side.as_str()
                            ));
                            if !locked && composing.is_some_and(|(at, _)| *at == key) {
                                form = Some(LineForm {
                                    path: path.clone(),
                                    side: side.as_str(),
                                    line: *number,
                                    start_side: "",
                                    start_line: 0,
                                    label: discuss::lines_label(*side, *number, None),
                                });
                            }
                        }
                        let key = line_key(&line);
                        LineView {
                            class,
                            old,
                            new,
                            text: line.text,
                            comment_href,
                            threads,
                            form,
                            key,
                            selected: false,
                        }
                    })
                    .collect(),
            })
            .map(|mut hunk: HunkView| {
                if let Some((_, Some(start))) = composing {
                    select_range(&mut hunk.lines, *start);
                }
                hunk
            })
            .collect();
        FileView {
            title,
            path,
            status_label,
            additions: file.additions,
            deletions: file.deletions,
            binary: file.binary,
            too_large: file.too_large,
            hunks,
        }
    }

    /// 取り込み元が GitHub で、両方のブランチがそこにもあれば、GitHub での同じ比較のページ。
    async fn compare_href(&self, pull: &Pull) -> Result<Option<String>, AppError> {
        let Some(repository) = crate::github::repository(&self.repo.upstream_url) else {
            return Ok(None);
        };
        let mut names = Vec::new();
        for branch in [&pull.target, &pull.source] {
            let name = branch.strip_prefix("origin/").unwrap_or(branch);
            if self.git.branch_sha(&format!("origin/{name}")).await?.is_none() {
                return Ok(None);
            }
            names.push(name.split('/').map(|part| enc(part)).collect::<Vec<_>>().join("/"));
        }
        Ok(Some(format!("https://github.com/{repository}/compare/{}...{}", names[0], names[1])))
    }

    /// 行にスレッドを付ける。`commit` があれば、そのコミットの画面で選ばれた行。
    async fn start_line_thread(&self, pull: &Pull, form: LineThreadForm, commit: Option<&str>) -> Result<Response, AppError> {
        let side = Side::parse(&form.side).ok_or(AppError::NotFound)?;
        let range = self.range(pull).await?.ok_or(AppError::NotFound)?;
        let (files, _) = self.diff(&range).await?;
        // コミットの画面からなら、review に含まれるコミットであること。
        let commit = match commit {
            Some(sha) => {
                let detail = self.detail(pull).await?;
                let (commits, _, _) = self.ordered_commits(pull, &detail).await?;
                let index = Self::commit_at(&commits, sha).ok_or(AppError::NotFound)?;
                Some(commits[index].sha.clone())
            }
            None => None,
        };
        let page = commit.as_ref().map_or("changes".to_string(), |sha| format!("commits/{sha}"));
        let start = Side::parse(&form.start_side).zip(form.start_line);
        // 差分に実在する行にしかコメントを付けさせない。範囲なら、1つの hunk の中に収まっていること。
        let seen_in = |files: &[FileDiff]| match start {
            Some(start) => diff::locate_range(files, &form.path, start, (side, form.line)),
            None => locate(files, &form.path, side, form.line),
        };
        let position = match &commit {
            None => Position {
                context: seen_in(&files).ok_or(AppError::NotFound)?,
                path: form.path,
                side,
                line: form.line,
                start,
            },
            Some(sha) => {
                let (_, commit_files, _) = self.commit_files(sha).await?;
                let seen = seen_in(&commit_files).ok_or(AppError::NotFound)?;
                // 位置は、どのコミットで付けても review 全体の差分での行番号で持つ（コミットは作り直される
                // ことがあるので）。全体の差分に同じ行が見つからなければ、ここで見えていたとおりに持つ。
                match diff::find_line(&files, &form.path, side, form.line, &seen) {
                    // 範囲のときは、選んだ行をそのまま持つ。最初の行の番号だけ、全体の差分でのものにする。
                    Some((line, _)) if start.is_some() => Position {
                        start: diff::range_start(&files, &form.path, (side, line), seen.split('\n').count()).or(start),
                        context: seen,
                        path: form.path,
                        side,
                        line,
                    },
                    Some((line, _)) => Position {
                        context: locate(&files, &form.path, side, line).unwrap_or(seen),
                        path: form.path,
                        side,
                        line,
                        start: None,
                    },
                    None => Position { path: form.path, side, line: form.line, context: seen, start },
                }
            }
        };
        let started: Result<i64, StoreError> = discuss::start_line_discussion(
            &self.state.db(),
            Self::subject(pull),
            self.user(),
            &form.body,
            &position,
        );
        self.threads(pull).commented(&page, started.map(Some))
    }

    /// 行に付いたスレッドを、差分の中で見られるページへ送る。
    ///
    /// その行を変更しているコミット、無ければその行が見えているコミット、それも無ければ（表示して
    /// いれば）Changes タブ。どこにも無ければ、会話の中のそのスレッドへ戻す。
    async fn thread_place(&self, pull: &Pull, id: &str) -> Result<Response, AppError> {
        let id: i64 = id.parse().map_err(|_| AppError::NotFound)?;
        let detail = self.detail(pull).await?;
        let (commits, _, _) = self.ordered_commits(pull, &detail).await?;
        let position = detail
            .threads
            .into_iter()
            .find(|thread| thread.id == id)
            .and_then(|thread| thread.position)
            .ok_or(AppError::NotFound)?;
        let base = self.pull_href(pull);
        let mut seen_in = None;
        if let Some(side) = Side::parse(&position.side) {
            for commit in &commits {
                let (_, files, _) = self.commit_files(&commit.sha).await?;
                match diff::find_line(&files, &position.path, side, position.line, &position.context) {
                    Some((_, true)) => {
                        seen_in = Some(&commit.sha);
                        break;
                    }
                    Some((_, false)) if seen_in.is_none() => seen_in = Some(&commit.sha),
                    _ => {}
                }
            }
        }
        let place = match seen_in {
            Some(sha) => format!("{base}/commits/{sha}#thread-{id}"),
            None if self.state.show_changes() => format!("{base}/changes#thread-{id}"),
            None => format!("{base}#thread-{id}"),
        };
        Ok(Redirect::to(&place).into_response())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lines_up_to_the_one_being_commented_on_are_selected() {
        let line = |number: u32, form: bool| LineView {
            class: "add",
            old: String::new(),
            new: number.to_string(),
            text: String::new(),
            comment_href: None,
            threads: Vec::new(),
            form: form.then(|| LineForm {
                path: "a.rs".into(),
                side: "new",
                line: number,
                start_side: "",
                start_line: 0,
                label: "line 4".into(),
            }),
            key: Some((Side::New, number)),
            selected: false,
        };
        let lines = || vec![line(1, false), line(2, false), line(3, false), line(4, true), line(5, false)];
        let selected = |lines: &[LineView]| lines.iter().map(|line| line.selected).collect::<Vec<_>>();

        let mut range = lines();
        select_range(&mut range, (Side::New, 2));
        assert_eq!(selected(&range), [false, true, true, true, false]);
        let form = range[3].form.as_ref().unwrap();
        assert_eq!((form.start_side, form.start_line, form.label.as_str()), ("new", 2, "lines 2–4"));

        // 入力欄の行より後ろや、この hunk に無い行からは、範囲にならない。
        for start in [(Side::New, 5), (Side::New, 4), (Side::Old, 2), (Side::New, 9)] {
            let mut single = lines();
            select_range(&mut single, start);
            assert_eq!(selected(&single), [false; 5]);
            assert_eq!(single[3].form.as_ref().unwrap().start_side, "");
        }
    }

    #[test]
    fn the_command_opens_a_shell_in_a_folder_of_a_running_container() {
        assert_eq!(
            terminal_command("gitant-worker", "/home/worker/ws/acme/cli/.worktrees/feat/x").as_deref(),
            Some("docker exec -it -w '/home/worker/ws/acme/cli/.worktrees/feat/x' gitant-worker bash")
        );
        // シェルに意味のある文字は、引用の外に出ない。
        assert_eq!(
            terminal_command("w", "/a b/$(rm -rf ~)/it's").as_deref(),
            Some("docker exec -it -w '/a b/$(rm -rf ~)/it'\\''s' w bash")
        );
        assert_eq!(terminal_command("bad name; rm", "/a"), None);
        assert_eq!(terminal_command("", "/a"), None);
        assert_eq!(terminal_command("w", ""), None);
        assert_eq!(terminal_command("w", "/a\nb"), None);
    }

    #[test]
    fn the_command_opens_a_folder_of_a_running_container() {
        let command = vscode_command("gitant-worker", "/home/worker/ws/acme/cli/.worktrees/feat/x").unwrap();
        assert_eq!(
            command,
            "code --folder-uri \"vscode-remote://attached-container+$(printf '{\"containerName\":\"%s\",\"settings\":{\"context\":\"%s\"}}' \
             gitant-worker \"$(docker context show)\" | od -An -tx1 | tr -d ' \\n')/home/worker/ws/acme/cli/.worktrees/feat/x\""
        );
        // シェルや URL に意味のある文字は、そのままでは残さない。
        let command = vscode_command("c", "/w/a b/$(x)/\"q\"/#1").unwrap();
        assert!(command.ends_with("/w/a%20b/%24%28x%29/%22q%22/%231\""), "{command}");
        assert_eq!(vscode_command("a;rm -rf", "/w"), None);
        assert_eq!(vscode_command("", "/w"), None);
    }


    const DIFF: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,5 +1,6 @@
 one
 two
-three
+THREE
+three and a half
 four
 five
diff --git a/old.txt b/old.txt
deleted file mode 100644
--- a/old.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
";

    #[test]
    fn locates_lines_on_either_side_with_context() {
        let files = diff::parse(DIFF);
        // 追加行: 変更後の 3 行目。
        assert_eq!(
            locate(&files, "src/lib.rs", Side::New, 3).as_deref(),
            Some(" one\n two\n-three\n+THREE")
        );
        // 削除行: 変更前の 3 行目。
        assert_eq!(
            locate(&files, "src/lib.rs", Side::Old, 3).as_deref(),
            Some(" one\n two\n-three")
        );
        // 変更のない行は変更後の番号で指す。
        assert_eq!(
            locate(&files, "src/lib.rs", Side::New, 5).as_deref(),
            Some("-three\n+THREE\n+three and a half\n four")
        );
        // hunk の先頭は、前の行が無いのでその行だけ。
        assert_eq!(locate(&files, "src/lib.rs", Side::New, 1).as_deref(), Some(" one"));
        // 削除されたファイルは変更前の側にだけ存在する。
        assert_eq!(locate(&files, "old.txt", Side::Old, 1).as_deref(), Some("-bye"));
        assert_eq!(locate(&files, "old.txt", Side::New, 1), None);
    }

    #[test]
    fn rejects_positions_outside_the_diff() {
        let files = diff::parse(DIFF);
        assert_eq!(locate(&files, "src/lib.rs", Side::New, 99), None);
        assert_eq!(locate(&files, "src/other.rs", Side::New, 1), None);
        // 変更前の 4 行目（four）は削除行ではないので、Old 側では指せない。
        assert_eq!(locate(&files, "src/lib.rs", Side::Old, 4), None);
    }

    #[test]
    fn stored_context_round_trips_to_the_target_line() {
        let files = diff::parse(DIFF);
        let position = api::Position {
            path: "src/lib.rs".into(),
            side: "new".into(),
            line: 4,
            context: locate(&files, "src/lib.rs", Side::New, 4).unwrap(),
            start_side: None,
            start_line: None,
        };
        assert_eq!(position.target_text(), "three and a half");
    }
}
