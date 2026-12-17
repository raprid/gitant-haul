mod api;
mod browse;
mod changes;
mod data;
mod diagrams;
pub mod git_http;
mod guard;
mod issues;
mod pages;
mod pulls;
mod search;
mod settings;
mod threads;
pub mod uploads;
pub mod worker_api;
mod workers;

use std::sync::{Arc, Mutex, MutexGuard};

use axum::Router;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::extract::Form;
use axum::response::Html;
use axum::routing::{get, post};
use serde::Deserialize;
use rusqlite::Connection;

use crate::config::Config;

#[derive(Clone)]
pub struct AppState(Arc<Inner>);

struct Inner {
    config: Config,
    // クエリは短時間で終わるローカル SQLite なので、ハンドラ内で同期的にロックして使う。
    // ロックを保持したまま .await しないこと。
    db: Mutex<Connection>,
    /// ワーカーとのやり取りのうち、DB に置かないもの（待っている要求への合図、指示、ログインの進み具合）。
    hub: worker_api::Hub,
    /// 操作の結果を、次にそのリポジトリの画面を出すときに一度だけ伝えるための置き場。
    flashes: Mutex<std::collections::HashMap<i64, Flash>>,
    /// review の Changes タブを表示するか。設定画面から、動いたまま切り替えられる。
    show_changes: std::sync::atomic::AtomicBool,
}

/// 操作の結果の知らせ。画面の上に一度だけ出す。
#[derive(Debug, Clone)]
pub struct Flash {
    pub message: String,
    pub ok: bool,
}

impl AppState {
    pub fn new(config: Config, db: Connection) -> Self {
        AppState(Arc::new(Inner {
            show_changes: std::sync::atomic::AtomicBool::new(config.show_changes_tab),
            config,
            db: Mutex::new(db),
            hub: worker_api::Hub::default(),
            flashes: Mutex::new(std::collections::HashMap::new()),
        }))
    }

    pub fn hub(&self) -> &worker_api::Hub {
        &self.0.hub
    }

    pub fn config(&self) -> &Config {
        &self.0.config
    }

    /// review の Changes タブを表示するか（いまの値）。
    pub fn show_changes(&self) -> bool {
        self.0.show_changes.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Changes タブの表示を切り替えて、設定ファイルにも書く。
    pub fn set_show_changes(&self, show: bool) -> Result<(), String> {
        crate::config::set(Some(self.0.config.data_dir.clone()), "show_changes_tab", if show { "true" } else { "false" })?;
        self.0.show_changes.store(show, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// リポジトリの画面に次の一度だけ出す知らせを置く。
    pub fn set_flash(&self, repo_id: i64, message: String, ok: bool) {
        let mut flashes = self.0.flashes.lock().unwrap_or_else(|e| e.into_inner());
        flashes.insert(repo_id, Flash { message, ok });
    }

    /// 置いてあった知らせを取り出す（取り出すと消える）。
    pub fn take_flash(&self, repo_id: i64) -> Option<Flash> {
        self.0.flashes.lock().unwrap_or_else(|e| e.into_inner()).remove(&repo_id)
    }

    pub fn db(&self) -> MutexGuard<'_, Connection> {
        self.0.db.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// URL 設計:
///
/// - `/`                         グループ一覧
/// - `/-/...`                    特定のパスに属さない画面（作成フォーム、検索、アセット）
/// - `/<path>`                   グループまたはリポジトリ
/// - `/<path>/-/<action>`        そのグループ／リポジトリへの操作（`edit`、`tree/<ref>/<file>` など）
/// - `/-/api/v1/...`            JSON API（全体）。`/<path>/-/api/v1/...` はそのグループ／リポジトリのもの
/// - `/<path>.git/...`           git smart HTTP
///
/// `-` は slug として無効なので、ユーザーが作るパスと衝突しない。
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(pages::index))
        .route("/-/assets/style.css", get(stylesheet))
        .route("/-/assets/logo.svg", get(logo))
        .route("/-/assets/logo-dark.svg", get(logo_dark))
        .route("/-/assets/icons.svg", get(icons))
        .route("/-/assets/app.js", get(script))
        .route("/-/assets/boot.js", get(boot_script))
        .route("/-/assets/mermaid.js", get(diagrams::mermaid_script))
        .route("/-/markdown", post(markdown_preview))
        .route("/-/plantuml", post(diagrams::plantuml))
        .route(
            "/-/uploads",
            post(uploads::create).layer(axum::extract::DefaultBodyLimit::max(uploads::MAX_BYTES)),
        )
        .route("/-/uploads/{name}", get(uploads::show))
        .route("/-/api/v1", axum::routing::any(api::global))
        .route("/-/api/v1/{*rest}", axum::routing::any(api::global))
        // ブラウザが既定で取りに来る場所。
        .route("/favicon.ico", get(favicon))
        .route("/-/search", get(search::search))
        .route("/-/settings", get(settings::page))
        .route("/-/settings/display/changes", get(settings::display_again).post(settings::display))
        .route("/-/settings/workers", get(workers::list).post(workers::create))
        .route("/-/settings/workers/{id}", get(workers::show))
        .route("/-/settings/workers/{id}/{action}", post(workers::act))
        .route("/-/settings/workers/{id}/cli/{cli}/{action}", post(workers::cli))
        .route("/-/groups/new", get(pages::new_group_form).post(pages::new_group))
        .route("/-/repos/new", get(pages::new_repo_form).post(pages::new_repo))
        .route("/-/worker/v1/hello", post(worker_api::hello))
        .route("/-/worker/v1/jobs/request", post(worker_api::request))
        .route("/-/worker/v1/jobs/{queue}/{id}/heartbeat", post(worker_api::heartbeat))
        .route("/-/worker/v1/jobs/{queue}/{id}/complete", post(worker_api::complete))
        .route("/-/worker/v1/status", post(worker_api::status))
        .route("/-/worker/v1/bye", post(worker_api::bye))
        .fallback(pages::dispatch)
        .layer(axum::middleware::from_fn_with_state(state.clone(), wake_after_changes))
        .layer(axum::middleware::from_fn_with_state(state.clone(), guard::local_only))
        .with_state(state)
}

/// 何かを変える要求が済んだら、仕事を待っているワーカーを起こす。依頼は、コメントの投稿、やり直し、
/// 環境づくりの依頼など、いろいろな所から積まれるので、ここでまとめて合図する。
async fn wake_after_changes(axum::extract::State(state): axum::extract::State<AppState>, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let changes = !matches!(*req.method(), axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS);
    // ワーカー自身の呼び出しは、要るところで自分で合図する（仕事を待つ要求が、互いを起こし続けないように）。
    let from_worker = req.uri().path().starts_with("/-/worker/");
    let response = next.run(req).await;
    if changes && !from_worker {
        state.hub().wake();
    }
    response
}

/// ハンドラ共通のエラー。内部エラーの詳細は標準エラーに出し、ブラウザには要約だけ返す。
pub enum AppError {
    NotFound,
    Internal(String),
}

impl<E: std::error::Error> From<E> for AppError {
    fn from(e: E) -> Self {
        AppError::Internal(e.to_string())
    }
}

#[derive(askama::Template)]
#[template(path = "error.html")]
struct ErrorPage<'a> {
    code: u16,
    title: &'a str,
    message: &'a str,
    /// 次に進む先のリンク。
    link_href: &'a str,
    link_label: &'a str,
}

fn error_page(status: StatusCode, title: &'static str, message: &'static str) -> Response {
    notice_page(status, title, message, "/", "Go to groups")
}

/// 見出し・説明・戻り先のリンクだけのページ。エラーや、操作を受け付けられなかった理由を伝える。
pub(crate) fn notice_page(status: StatusCode, title: &str, message: &str, link_href: &str, link_label: &str) -> Response {
    use askama::Template;
    let page = ErrorPage {
        code: status.as_u16(),
        title,
        message,
        link_href,
        link_label,
    };
    match page.render() {
        Ok(html) => (status, Html(html)).into_response(),
        Err(_) => (status, title.to_string()).into_response(),
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match self {
            AppError::NotFound => error_page(
                StatusCode::NOT_FOUND,
                "Page not found",
                "There is no group, repository or page at this address.",
            ),
            AppError::Internal(detail) => {
                eprintln!("gitant: internal error: {detail}");
                error_page(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Something went wrong",
                    "gitant could not complete this request. The details are in the server log.",
                )
            }
        }
    }
}

/// バイナリに埋め込んだ静的ファイルを返す。
fn asset(content_type: &'static str, body: &'static [u8]) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
}

async fn stylesheet() -> impl IntoResponse {
    asset("text/css; charset=utf-8", include_bytes!("../../assets/style.css"))
}

async fn logo() -> impl IntoResponse {
    asset("image/svg+xml", include_bytes!("../../assets/brand/gitant-haul-light.svg"))
}

async fn logo_dark() -> impl IntoResponse {
    asset("image/svg+xml", include_bytes!("../../assets/brand/gitant-haul-dark.svg"))
}

async fn icons() -> impl IntoResponse {
    asset("image/svg+xml", include_bytes!("../../assets/icons.svg"))
}

async fn boot_script() -> impl IntoResponse {
    asset("text/javascript; charset=utf-8", include_bytes!("../../assets/boot.js"))
}

async fn script() -> impl IntoResponse {
    asset("text/javascript; charset=utf-8", include_bytes!("../../assets/app.js"))
}

#[derive(Deserialize)]
struct PreviewForm {
    #[serde(default)]
    body: String,
}

/// 入力中の Markdown を、保存後と同じ見た目の HTML にして返す（Preview タブ用）。何も保存しない。
async fn markdown_preview(Form(form): Form<PreviewForm>) -> Html<String> {
    Html(crate::markdown::render(&crate::discuss::clean_body(&form.body), None))
}

async fn favicon() -> impl IntoResponse {
    asset("image/x-icon", include_bytes!("../../assets/brand/gitant-haul-light.ico"))
}
