//! スレッド型の会話の表示と操作（開始・返信・解決・コメント編集）。issue と PR で共用する。

use askama::Template;
use axum::Form;
use axum::extract::{FromRequest, Request};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::browse::enc;
use super::pages::{crumbs, form_error, render, Crumb};
use super::{AppError, AppState};
use crate::api;
use crate::discuss::{self, Note, Subject};
use crate::markdown;
use crate::model::{Group, Repo, StoreError};
use crate::timefmt::ago;

// ---- 表示用の構造 ----

/// コメントで呼ばれたエージェントへの依頼。
pub struct JobView {
    pub id: i64,
    pub display_name: String,
    /// "queued" / "running" / "done" / "error"
    pub state: String,
    /// `state` が "error" のときの原因。それ以外は空。
    pub error: String,
    /// issue のほかのスレッドも全部渡した依頼か。
    pub all_threads: bool,
    /// issue のブランチのほかのブランチも読ませた依頼か。
    pub all_branches: bool,
    /// 処理待ちのまま始まらない理由（任せるワーカーが接続していない、など）。無ければ空。
    pub waiting: String,
}

pub struct NoteView {
    pub id: i64,
    pub author: String,
    pub when: String,
    pub edited: bool,
    pub html: String,
    pub edit_href: String,
    /// 本文のチェックボックスを押したときの送り先。
    pub tasks_href: String,
    pub delete_href: String,
    /// PDF にするための印刷用ページ。AI のコメントにだけある。
    pub pdf_href: Option<String>,
    pub jobs: Vec<JobView>,
}

/// コメント時点の diff の1行。
pub struct ContextLine {
    pub class: &'static str,
    pub text: String,
}

/// 行に付いたスレッドが指している場所。
pub struct LocationView {
    pub label: String,
    pub href: String,
    pub lines: Vec<ContextLine>,
}

pub struct ThreadView {
    pub id: i64,
    pub resolved: bool,
    /// いつ解決したか（「2 days ago」）。未解決なら空。
    pub resolved_when: String,
    pub starter: String,
    pub started: String,
    pub replies: usize,
    pub notes: Vec<NoteView>,
    /// `<対象のURL>/threads/<id>`
    pub base: String,
    /// 操作後に戻る画面。空なら対象のトップ、"changes" なら差分のタブ、"commits/<sha>" ならその
    /// コミットの画面。
    pub return_to: String,
    pub location: Option<LocationView>,
    /// 見出しに添える場所: 複数行を指すスレッドを差分の中で見せるときの範囲（「lines 12–18」）、
    /// コミットのスレッドを会話の中で見せるときのコミット（「commit 1a2b3c4d」）。それ以外は空。
    pub range: String,
}

/// 「クローズした」などの自動記録。
pub struct EventView {
    pub id: i64,
    /// 出来事の種類: "closed" / "reopened" / "merged" / "other"。アイコンと色を決める。
    pub kind: &'static str,
    pub author: String,
    pub text: String,
    pub when: String,
}

/// 会話の1項目。`event` と `thread` のどちらか一方だけが入る。
pub struct TimelineItem {
    pub event: Option<EventView>,
    pub thread: Option<ThreadView>,
}

/// 操作のあとに戻るタブ。フォームの値だが、決まった候補にしか対応しない。
/// 表示中の本文で、チェックボックスを1つ押した。
#[derive(Deserialize)]
pub struct TaskForm {
    /// 押したチェックボックスの順番（0 始まり）。
    index: usize,
    /// 画面にあったチェックボックスの数。本文が変わっていないかを確かめるのに使う。
    count: usize,
    /// 押したあとの状態。`1` ならチェックあり。
    #[serde(default)]
    checked: String,
}

impl TaskForm {
    /// 書き換えたあとの本文。画面が古ければ `None`。
    pub fn apply(&self, body: &str) -> Option<String> {
        markdown::set_task(body, self.index, self.count, self.checked == "1")
    }

    /// 画面が古いときの返事。画面の側で、読み込み直すよう伝える。
    pub fn stale() -> Response {
        StatusCode::CONFLICT.into_response()
    }

    pub fn failed(e: StoreError) -> AppError {
        match e {
            StoreError::Db(e) => e.into(),
            StoreError::Invalid(_) => AppError::NotFound,
        }
    }
}

fn page_of(return_to: &str) -> String {
    match return_to {
        "changes" => "/changes".to_string(),
        // あるコミットの画面（`commits/<sha>`）。
        other => match other.strip_prefix("commits/") {
            Some(sha) if !sha.is_empty() && sha.bytes().all(|b| b.is_ascii_hexdigit()) => format!("/commits/{sha}"),
            _ => String::new(),
        },
    }
}

pub fn unresolved(threads: &[api::Thread]) -> usize {
    threads.iter().filter(|thread| !thread.resolved).count()
}

/// 最初の未解決スレッドの ID。「未解決 N 件」からそこへ飛べるようにする。
pub fn first_unresolved(threads: &[api::Thread]) -> Option<i64> {
    threads.iter().find(|thread| !thread.resolved).map(|thread| thread.id)
}

/// 自動記録の文面（「closed this issue」など）から種類を決める。
fn event_kind(text: &str) -> &'static str {
    match text.split(' ').next().unwrap_or("") {
        "closed" => "closed",
        "reopened" => "reopened",
        "merged" => "merged",
        _ => "other",
    }
}

fn context_lines(context: &str) -> Vec<ContextLine> {
    context
        .split('\n')
        .map(|line| {
            let mut chars = line.chars();
            let class = match chars.next() {
                Some('+') => "add",
                Some('-') => "del",
                _ => "ctx",
            };
            ContextLine {
                class,
                text: chars.as_str().to_string(),
            }
        })
        .collect()
}

/// スレッドを表示用にする。`subject_href` は issue / PR のページの URL。
/// `with_location` が真なら、行に付いたスレッドにその場所とコメント時点のコードを添える。
pub fn thread_view(
    thread: api::Thread,
    subject_href: &str,
    now: i64,
    return_to: &str,
    with_location: bool,
) -> ThreadView {
    let (starter, started) = thread
        .notes
        .first()
        .map(|first| (first.author.clone(), ago(now, first.created_at)))
        .unwrap_or_default();
    // 差分の中では最後の行の下に出るので、範囲のときはどこからかを添える。
    let range = thread
        .position
        .as_ref()
        .filter(|position| !with_location && position.start_line.is_some())
        .map(|position| position.lines_label())
        // 会話の中では、コミットのスレッドがどのコミットのものかを添える。
        .or_else(|| thread.commit_sha.as_deref().filter(|_| with_location).map(|sha| format!("commit {}", &sha[..sha.len().min(8)])))
        .unwrap_or_default();
    let location = thread.position.filter(|_| with_location).map(|position| LocationView {
        label: format!("{} · {}", position.path, position.lines_label()),
        // どのページの差分にあるかは、開くときに調べる（コミットの差分を順に読むので）。
        href: format!("{subject_href}/threads/{}/where", thread.id),
        lines: context_lines(&position.context),
    });
    ThreadView {
        range,
        id: thread.id,
        resolved: thread.resolved,
        resolved_when: thread.resolved_at.map(|then| ago(now, then)).unwrap_or_default(),
        starter,
        started,
        replies: thread.notes.len().saturating_sub(1),
        base: format!("{subject_href}/threads/{}", thread.id),
        return_to: return_to.to_string(),
        location,
        notes: thread
            .notes
            .into_iter()
            .map(|note| NoteView {
                id: note.id,
                when: ago(now, note.created_at),
                edited: note.edited,
                html: markdown::render(&note.body, None),
                edit_href: format!("{subject_href}/notes/{}/edit", note.id),
                tasks_href: format!("{subject_href}/notes/{}/tasks", note.id),
                delete_href: format!("{subject_href}/notes/{}/delete", note.id),
                pdf_href: note.by_agent.then(|| format!("{subject_href}/notes/{}/pdf", note.id)),
                author: note.author,
                jobs: note
                    .agent_jobs
                    .into_iter()
                    .map(|job| JobView {
                        id: job.id,
                        display_name: job.display_name,
                        state: job.state,
                        error: job.error.unwrap_or_default(),
                        all_threads: job.all_threads,
                        all_branches: job.all_branches,
                        waiting: job.waiting.unwrap_or_default(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// スレッドと自動記録を、起きた順に1本に並べて、対象のトップ画面に出す形にする。
pub fn timeline(threads: Vec<api::Thread>, events: Vec<api::Event>, subject_href: &str, now: i64) -> Vec<TimelineItem> {
    // 起点のコメントの ID は作られた順に増えるので、それで並べる。
    let mut items: Vec<(i64, TimelineItem)> = Vec::with_capacity(threads.len() + events.len());
    for event in events {
        let item = TimelineItem {
            event: Some(EventView {
                id: event.id,
                kind: event_kind(&event.text),
                author: event.author,
                text: event.text,
                when: ago(now, event.created_at),
            }),
            thread: None,
        };
        items.push((event.id, item));
    }
    for thread in threads {
        let order = thread.notes.first().map_or(i64::MAX, |note| note.id);
        let item = TimelineItem {
            event: None,
            thread: Some(thread_view(thread, subject_href, now, "", true)),
        };
        items.push((order, item));
    }
    items.sort_by_key(|(order, _)| *order);
    items.into_iter().map(|(_, item)| item).collect()
}

// ---- 操作 ----

#[derive(Deserialize)]
struct CommentForm {
    body: String,
    #[serde(default)]
    return_to: String,
    /// 入っていれば、そのコミットについてのスレッドとして始める（コミット 1 つにつき 1 つ）。
    #[serde(default)]
    commit_sha: String,
    /// "1" なら、このコメントで呼んだエージェントに、issue のほかのスレッドも全部渡す（issue でだけ効く）。
    #[serde(default)]
    all_threads: String,
    /// "1" なら、このコメントで呼んだエージェントに、issue のブランチのほかのブランチも読ませる（issue でだけ効く）。
    #[serde(default)]
    all_branches: String,
}

#[derive(Deserialize)]
struct ResolveForm {
    resolved: String,
    #[serde(default)]
    return_to: String,
}

#[derive(Deserialize)]
struct RetryForm {
    #[serde(default)]
    return_to: String,
}

#[derive(Template)]
#[template(path = "note_edit.html")]
struct NotePage<'a> {
    crumbs: Vec<Crumb>,
    place_path: &'a str,
    repo: Option<&'a Repo>,
    group: Option<&'a Group>,
    tab: &'a str,
    rev_href: String,
    label: &'a str,
    action: String,
    cancel_href: String,
    body: &'a str,
    error: Option<String>,
}

/// コメントを1つだけ載せた、印刷用のページ。開くとブラウザの印刷の画面が出るので、
/// そこで PDF に保存する。
#[derive(Template)]
#[template(path = "print.html")]
pub struct PrintPage {
    /// ページの題。ブラウザは、これを PDF のファイル名の候補にする。
    pub title: String,
    /// どこに書かれたものか（`acme/cli · #3 タイトル`）。
    pub place: String,
    /// 誰がいつ書いたか（`Claude · 2026-12-11`）。
    pub credit: String,
    pub back_href: String,
    pub html: String,
}

pub fn print_page(page: PrintPage) -> Response {
    render(StatusCode::OK, page).unwrap_or_else(IntoResponse::into_response)
}

#[derive(Template)]
#[template(path = "note_delete.html")]
struct NoteDeletePage<'a> {
    crumbs: Vec<Crumb>,
    place_path: &'a str,
    repo: Option<&'a Repo>,
    group: Option<&'a Group>,
    tab: &'a str,
    rev_href: String,
    label: &'a str,
    action: String,
    cancel_href: String,
    author: String,
    html: String,
    /// スレッドの最初のコメントで、消すとスレッドごと消える。
    whole_thread: bool,
    replies: i64,
    /// 1回目の確認が済んでいる（最後の確認を出す）。
    last_step: bool,
    error: Option<String>,
}

#[derive(Deserialize, Default)]
struct DeleteForm {
    /// "1": 1回目の確認が済んだ（最後の確認を出す）/ "2": 最後の確認も済んだ（消す）
    #[serde(default)]
    step: String,
    /// 消したあとに戻る画面。コメントの場所のダイアログから消したときに入っている。
    #[serde(default)]
    return_to: String,
}

/// ある issue / PR に対する会話の操作。
pub struct Threads<'a> {
    pub state: &'a AppState,
    /// 対象があるリポジトリ。グループの issue なら `None` で、`group` のほうが入る。
    pub repo: Option<&'a Repo>,
    pub group: Option<&'a Group>,
    pub subject: Subject,
    /// 対象のページの URL（`/<repo>/-/issues/3` など）。
    pub href: String,
    /// リポジトリのどのタブに属するか。
    pub tab: &'static str,
    /// コメント編集画面に出す見出し（`#3 タイトル` など）。
    pub label: String,
}

impl Threads<'_> {
    /// 対象があるリポジトリかグループのパス。
    fn place_path(&self) -> &str {
        match (self.repo, self.group) {
            (Some(repo), _) => &repo.full_path,
            (None, Some(group)) => &group.full_path,
            (None, None) => "",
        }
    }

    /// リポジトリのメニューで、Commits の行き先にするブランチ。
    fn rev_href(&self) -> String {
        self.repo.map(|repo| enc(&repo.default_branch)).unwrap_or_default()
    }

    fn user(&self) -> &str {
        &self.state.config().user_name
    }

    /// 操作後の戻り先。`return_to` はフォームの値だが、決まった候補にしか対応しないので
    /// 任意の URL へ飛ばされることはない。
    fn back(&self, return_to: &str, anchor: &str) -> Response {
        Redirect::to(&format!("{}{}{anchor}", self.href, page_of(return_to))).into_response()
    }

    /// 入力欄のチェックボックス（全スレッドを渡す、ほかのブランチも読ませる）を、いま保存したコメントの依頼に付ける。
    /// コメントを保存したのと同じ鍵（`db`）の中で呼ぶ: 依頼がワーカーに渡る前に決まる。issue でだけ効く。
    fn set_ask_options(&self, db: &rusqlite::Connection, form: &CommentForm, note: i64) -> Result<(), AppError> {
        if matches!(self.subject, Subject::Issue(_)) {
            let options = crate::agents::AskOptions { all_threads: form.all_threads == "1", all_branches: form.all_branches == "1" };
            crate::agents::set_ask_options(db, note, options)?;
        }
        Ok(())
    }

    /// `<対象>/threads...` と `<対象>/notes...` を処理する。`tail` は対象より後ろのパス。
    pub async fn handle(&self, method: Method, tail: &[&str], req: Request) -> Result<Response, AppError> {
        match (method, tail) {
            (Method::POST, ["threads"]) => {
                let Form(form): Form<CommentForm> = Form::from_request(req, self.state).await?;
                let started = {
                    let db = self.state.db();
                    let started = if !form.commit_sha.trim().is_empty() {
                        discuss::start_commit_thread(&db, self.subject, self.user(), &form.body, &form.commit_sha)
                    } else {
                        discuss::start_discussion(&db, self.subject, self.user(), &form.body)
                    };
                    if let Ok(note) = &started {
                        self.set_ask_options(&db, &form, *note)?;
                    }
                    started
                };
                self.commented(&form.return_to, started.map(Some))
            }
            (Method::POST, ["threads", id, "reply"]) => {
                let id = id.parse().map_err(|_| AppError::NotFound)?;
                let Form(form): Form<CommentForm> = Form::from_request(req, self.state).await?;
                let replied = {
                    let db = self.state.db();
                    let replied = discuss::reply(&db, self.subject, id, self.user(), &form.body);
                    if let Ok(Some(note)) = &replied {
                        self.set_ask_options(&db, &form, *note)?;
                    }
                    replied
                };
                self.commented(&form.return_to, replied)
            }
            (Method::POST, ["threads", id, "resolve"]) => {
                let id: i64 = id.parse().map_err(|_| AppError::NotFound)?;
                let Form(form): Form<ResolveForm> = Form::from_request(req, self.state).await?;
                if !discuss::set_resolved(&self.state.db(), self.subject, id, form.resolved == "1")? {
                    return Err(AppError::NotFound);
                }
                Ok(self.back(&form.return_to, &format!("#thread-{id}")))
            }
            (Method::POST, ["threads", id, "jobs", job, "retry"]) => {
                // エラーで終わったエージェントへの依頼を、もう一度並べる。
                let id: i64 = id.parse().map_err(|_| AppError::NotFound)?;
                let job: i64 = job.parse().map_err(|_| AppError::NotFound)?;
                let Form(form): Form<RetryForm> = Form::from_request(req, self.state).await?;
                if discuss::subject_of_discussion(&self.state.db(), id)? != Some(self.subject) {
                    return Err(AppError::NotFound);
                }
                // 戻せなかったら（もう動き直している、など）、いまの状態を見せるだけ。
                crate::agents::retry_failed(&self.state.db(), id, job)?;
                // 依頼を書いたコメントの位置に戻る（スレッドの先頭には飛ばさない）。
                let note = crate::agents::note_of_job(&self.state.db(), job, id)?;
                let anchor = note.map_or_else(|| format!("#thread-{id}"), |note| format!("#note-{note}"));
                Ok(self.back(&form.return_to, &anchor))
            }
            (Method::GET, ["notes", id, "edit"]) => {
                let note = self.find_note(id)?;
                self.note_form(&note, &note.body, None)
            }
            (Method::POST, ["notes", id, "edit"]) => {
                let note = self.find_note(id)?;
                let Form(form): Form<CommentForm> = Form::from_request(req, self.state).await?;
                let updated = discuss::update_note(&self.state.db(), note.id, &form.body);
                match updated {
                    // コメントの場所で編集したときは、編集を始めた画面（Changes など）へ戻る。
                    Ok(()) => Ok(self.back(&form.return_to, &format!("#note-{}", note.id))),
                    Err(e) => self.note_form(&note, &form.body, Some(form_error(e)?)),
                }
            }
            (Method::POST, ["notes", id, "tasks"]) => {
                let note = self.find_note(id)?;
                let Form(form): Form<TaskForm> = Form::from_request(req, self.state).await?;
                let Some(body) = form.apply(&note.body) else { return Ok(TaskForm::stale()) };
                discuss::update_note(&self.state.db(), note.id, &body).map_err(TaskForm::failed)?;
                Ok(StatusCode::NO_CONTENT.into_response())
            }
            (Method::GET, ["notes", id, "pdf"]) => {
                let note = self.find_note(id)?;
                let author = match crate::users::get(&self.state.db(), &note.author)? {
                    Some(user) => user.display_name,
                    None => self.state.config().nickname.clone(),
                };
                let date = crate::timefmt::date(note.created_at);
                Ok(print_page(PrintPage {
                    title: format!("{} · {author} · {date}", self.label),
                    place: format!("{} · {}", self.place_path(), self.label),
                    credit: format!("{author} · {date}"),
                    back_href: format!("{}#note-{}", self.href, note.id),
                    html: markdown::render(&note.body, None),
                }))
            }
            (Method::GET, ["notes", id, "delete"]) => {
                let note = self.find_note(id)?;
                self.delete_form(&note, false, None)
            }
            // 消すまでに2回確かめる。1回目の送信では最後の確認を出すだけで、2回目で初めて消す。
            (Method::POST, ["notes", id, "delete"]) => {
                let note = self.find_note(id)?;
                let form = Form::<DeleteForm>::from_request(req, self.state).await.map(|Form(form)| form).unwrap_or_default();
                if form.step != "2" {
                    return self.delete_form(&note, true, None);
                }
                let deleted = discuss::delete_note(&self.state.db(), self.subject, note.id);
                match deleted {
                    Ok(Some(_)) => Ok(self.back(&form.return_to, "")),
                    Ok(None) => Err(AppError::NotFound),
                    Err(e) => self.delete_form(&note, false, Some(form_error(e)?)),
                }
            }
            _ => Err(AppError::NotFound),
        }
    }

    fn delete_form(&self, note: &Note, last_step: bool, error: Option<String>) -> Result<Response, AppError> {
        let (_, whole_thread, replies) =
            discuss::note_place(&self.state.db(), self.subject, note.id)?.ok_or(AppError::NotFound)?;
        let author = match crate::users::get(&self.state.db(), &note.author)? {
            Some(user) => user.display_name,
            None => self.state.config().nickname.clone(),
        };
        let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
        render(
            status,
            NoteDeletePage {
                crumbs: crumbs(self.place_path()),
                place_path: self.place_path(),
                repo: self.repo,
                group: self.group,
                tab: self.tab,
                rev_href: self.rev_href(),
                label: &self.label,
                action: format!("{}/notes/{}/delete", self.href, note.id),
                cancel_href: format!("{}#note-{}", self.href, note.id),
                author,
                html: crate::markdown::render(&note.body, None),
                whole_thread,
                replies,
                last_step,
                error,
            },
        )
    }

    /// 空のコメントはブラウザ側の `required` で止まるので、ここに来るのは手で送られた場合だけ。
    /// エラー画面は出さず、何も作らずに元の画面へ戻す。
    pub fn commented(&self, return_to: &str, result: Result<Option<i64>, StoreError>) -> Result<Response, AppError> {
        match result {
            Ok(Some(note_id)) => Ok(self.back(return_to, &format!("#note-{note_id}"))),
            Ok(None) => Err(AppError::NotFound),
            // 受け付けなかった理由を伝える（クローズ済み、issue での `fix` など）。コメントは保存されていない。
            Err(StoreError::Invalid(message)) => {
                let page = page_of(return_to);
                Ok(super::notice_page(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "The comment was not posted",
                    &message,
                    &format!("{}{page}", self.href),
                    "Go back",
                ))
            }
            Err(StoreError::Db(e)) => Err(e.into()),
        }
    }

    fn find_note(&self, id: &str) -> Result<Note, AppError> {
        let id = id.parse().map_err(|_| AppError::NotFound)?;
        discuss::note(&self.state.db(), self.subject, id)?.ok_or(AppError::NotFound)
    }

    fn note_form(&self, note: &Note, body: &str, error: Option<String>) -> Result<Response, AppError> {
        let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
        render(
            status,
            NotePage {
                crumbs: crumbs(self.place_path()),
                place_path: self.place_path(),
                repo: self.repo,
                group: self.group,
                tab: self.tab,
                rev_href: self.rev_href(),
                label: &self.label,
                action: format!("{}/notes/{}/edit", self.href, note.id),
                cancel_href: format!("{}#note-{}", self.href, note.id),
                body,
                error,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: i64, body: &str) -> api::Note {
        api::Note {
            id,
            author: "Me".into(),
            body: body.into(),
            created_at: 1000,
            edited: false,
            by_agent: false,
            agent_jobs: Vec::new(),
        }
    }

    fn thread(id: i64, resolved_at: Option<i64>, notes: Vec<api::Note>) -> api::Thread {
        api::Thread {
            commit_sha: None,
            id,
            resolved: resolved_at.is_some(),
            resolved_at,
            position: None,
            notes,
        }
    }

    #[test]
    fn threads_are_shown_with_rendered_notes() {
        let thread = thread(7, Some(1000 + 60), vec![note(1, "**hi** <script>x</script>"), note(2, "reply")]);
        let mut items = timeline(vec![thread], Vec::new(), "/acme/cli/-/issues/3", 1000 + 120);
        let item = items.remove(0);
        assert!(item.event.is_none());
        let thread = item.thread.unwrap();
        assert_eq!(thread.base, "/acme/cli/-/issues/3/threads/7");
        assert_eq!((thread.replies, thread.resolved), (1, true));
        assert_eq!(thread.started, "2 minutes ago");
        assert_eq!(thread.resolved_when, "1 minute ago");
        assert_eq!(thread.starter, "Me");
        assert!(thread.location.is_none());
        assert!(thread.notes[0].html.contains("<strong>hi</strong>"));
        assert!(!thread.notes[0].html.contains("<script"));
        assert_eq!(thread.notes[1].edit_href, "/acme/cli/-/issues/3/notes/2/edit");
    }

    #[test]
    fn notes_show_the_agents_they_called() {
        let mut asked = note(1, "@claude why?");
        asked.agent_jobs.push(api::AgentJob {
            id: 4,
            agent: "claude".into(),
            display_name: "Claude".into(),
            all_threads: false,
            all_branches: false,
            state: "queued".into(),
            created_at: 1000,
            error: None,
            waiting: None,
        });
        let shown = thread_view(thread(7, None, vec![asked, note(2, "reply")]), "/acme/cli/-/issues/3", 1000, "", true);
        let jobs: Vec<_> = shown.notes[0]
            .jobs
            .iter()
            .map(|j| (j.display_name.as_str(), j.state.as_str()))
            .collect();
        assert_eq!(jobs, [("Claude", "queued")]);
        assert!(shown.notes[1].jobs.is_empty());
    }

    #[test]
    fn events_and_threads_are_interleaved_in_the_order_they_happened() {
        let threads = vec![thread(8, None, vec![note(4, "first")]), thread(9, Some(1500), vec![note(6, "third")])];
        let events = vec![api::Event {
            id: 5,
            author: "Me".into(),
            text: "closed this issue".into(),
            created_at: 1000,
        }];
        assert_eq!(unresolved(&threads), 1);
        assert_eq!(first_unresolved(&threads), Some(8));

        let items = timeline(threads, events, "/acme/cli/-/issues/3", 1000);
        let kinds: Vec<_> = items
            .iter()
            .map(|item| match (&item.event, &item.thread) {
                (Some(event), None) => format!("event {} {}", event.id, event.kind),
                (None, Some(thread)) => format!("thread {}", thread.id),
                _ => "?".to_string(),
            })
            .collect();
        assert_eq!(kinds, ["thread 8", "event 5 closed", "thread 9"]);
    }

    #[test]
    fn line_threads_show_where_they_point() {
        let make = || api::Thread {
            position: Some(api::Position {
                path: "src/lib.rs".into(),
                side: "old".into(),
                line: 4,
                context: " fn a() {\n+    added();\n-    removed();".into(),
                start_side: None,
                start_line: None,
            }),
            ..thread(3, None, vec![note(1, "why?")])
        };
        let shown = thread_view(make(), "/acme/cli/-/reviews/2", 1000, "", true);
        let location = shown.location.unwrap();
        assert_eq!(location.label, "src/lib.rs · removed line 4");
        assert_eq!(location.href, "/acme/cli/-/reviews/2/threads/3/where");
        let lines: Vec<_> = location.lines.iter().map(|l| (l.class, l.text.as_str())).collect();
        assert_eq!(lines, [("ctx", "fn a() {"), ("add", "    added();"), ("del", "    removed();")]);

        // 差分の中に置くときは、場所は自明なので付けない。
        let inline = thread_view(make(), "/acme/cli/-/reviews/2", 1000, "changes", false);
        assert!(inline.location.is_none());
        assert_eq!(inline.return_to, "changes");
    }
}
