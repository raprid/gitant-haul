//! `/-/settings`: アプリ全体の設定。
//!
//! ほぼ見るための画面で、設定は `config.toml`（`gitant config set`）で変える。ここから変えられるのは、
//! 表示の切り替えだけ。エージェントを動かすワーカーは、Workers のタブ（[`super::workers`]）で扱う。

use askama::Template;
use axum::Form;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::pages::ok;
use super::{AppError, AppState, Flash, data};
use crate::api;

#[derive(Deserialize)]
pub struct SettingsQuery {
    #[serde(default)]
    tab: String,
    /// "1" なら、覚えている最新版を忘れて、配布元に尋ね直す（「Check again」）。
    #[serde(default)]
    fresh: String,
}

#[derive(Template)]
#[template(path = "settings.html")]
struct SettingsPage {
    /// "general" / "github"
    tab: String,
    settings: api::Settings,
    workers: Vec<super::workers::WorkerView>,
    /// GitHub タブの見出しと説明（状態ごと）。
    github_title: &'static str,
    github_detail: &'static str,
    /// review の Changes タブを表示しているか。
    show_changes: bool,
    /// 直前の操作（更新など）の結果。
    flash: Option<Flash>,
}

#[derive(Deserialize)]
pub struct DisplayForm {
    /// "1" なら表示する、それ以外は隠す。
    #[serde(default)]
    show: String,
    /// "2" なら確認済み。
    #[serde(default)]
    step: String,
}

/// Changes タブを表示にする前の確認。
#[derive(Template)]
#[template(path = "settings_changes.html")]
struct ConfirmChangesPage {}

/// `POST /-/settings/display/changes`: review の Changes タブを表示する／隠す。
///
/// 表示にするときは、メモリの使用量が増えることを伝えて、もう一度確かめる。
pub async fn display(State(state): State<AppState>, Form(form): Form<DisplayForm>) -> Result<Response, AppError> {
    let show = form.show == "1";
    if show && form.step != "2" {
        return ok(ConfirmChangesPage {});
    }
    match state.set_show_changes(show) {
        Ok(()) => {
            let message = if show { "The Changes tab is now shown on reviews." } else { "The Changes tab is now hidden." };
            state.set_flash(FLASH_KEY, message.to_string(), true);
        }
        Err(message) => state.set_flash(FLASH_KEY, format!("The setting could not be saved: {message}"), false),
    }
    Ok(Redirect::to("/-/settings").into_response())
}

/// 確認の画面を開き直したとき。設定画面へ戻す。
pub async fn display_again() -> Response {
    Redirect::to("/-/settings").into_response()
}

/// 設定画面の知らせを置く鍵（リポジトリの ID は 1 から始まるので、重ならない）。
const FLASH_KEY: i64 = 0;

pub async fn page(State(state): State<AppState>, Query(query): Query<SettingsQuery>) -> Result<Response, AppError> {
    if query.fresh == "1" {
        crate::clis::forget_latest("gh");
    }
    let settings = data::settings(&state).await?;
    let tab = if query.tab == "github" { "github" } else { "general" }.to_string();
    let listed = crate::workers::list(&state.db())?;
    let workers = listed.into_iter().map(|worker| super::workers::WorkerView::new(&state, worker)).collect::<Result<_, _>>()?;
    let (github_title, github_detail) = match settings.github.cli.state.as_str() {
        "logged_in" => ("Logged in", "gitant reads pull requests with this login."),
        "logged_out" => ("Not logged in", "Pull requests cannot be read until you log in."),
        "not_installed" => ("Not installed", "The gh command was not found on the PATH the server runs with."),
        _ => ("Unknown", "The login status could not be determined."),
    };
    let flash = state.take_flash(FLASH_KEY);
    let show_changes = state.show_changes();
    ok(SettingsPage { tab, settings, workers, github_title, github_detail, show_changes, flash })
}
