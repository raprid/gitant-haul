//! 全体検索の画面。

use askama::Template;
use axum::extract::{Query, State};
use axum::response::Response;
use serde::Deserialize;

use super::pages::ok;
use super::{AppError, AppState};
use super::data;
use crate::api;
use crate::search;
use crate::timefmt::{ago, now};

#[derive(Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    q: String,
    /// 表示する種類: "groups" / "repos" / "issues" / "pulls"。
    #[serde(default)]
    kind: String,
}

struct ItemView {
    href: String,
    /// `acme/todo-cli#3` や `acme/todo-cli!1`
    reference: String,
    title: String,
    state: String,
    opened: String,
}

#[derive(Template)]
#[template(path = "search.html")]
struct SearchPage<'a> {
    query: &'a str,
    searched: bool,
    nothing: bool,
    /// 表示中の種類。
    kind: &'static str,
    /// 種類を切り替えるリンクの共通部分（`/-/search?q=...&kind=`）。
    kind_href: String,
    truncated: bool,
    limit: usize,
    groups: Vec<api::SearchPlace>,
    repos: Vec<api::SearchPlace>,
    issues: Vec<ItemView>,
    pulls: Vec<ItemView>,
}

fn item_views(hits: Vec<api::SearchItem>, segment: &str, sigil: char, now: i64) -> Vec<ItemView> {
    hits.into_iter()
        .map(|hit| ItemView {
            href: format!("/{}/-/{segment}/{}", hit.repo, hit.number),
            reference: format!("{}{sigil}{}", hit.repo, hit.number),
            title: hit.title,
            state: hit.state,
            opened: ago(now, hit.created_at),
        })
        .collect()
}

/// `/-/search?q=...`
pub async fn search(State(state): State<AppState>, Query(query): Query<SearchQuery>) -> Result<Response, AppError> {
    let q = query.q.trim();
    let found = data::search(&state, q)?;
    let now = now();
    // 指定が無い（または結果が無い種類を指している）ときは、結果のある最初の種類を見せる。
    let counts = [
        ("groups", found.groups.len()),
        ("repos", found.repos.len()),
        ("issues", found.issues.len()),
        ("reviews", found.pulls.len()),
    ];
    let kind = counts
        .iter()
        .find(|(name, count)| (*name == query.kind || (*name == "reviews" && query.kind == "pulls")) && *count > 0)
        .or_else(|| counts.iter().find(|(_, count)| *count > 0))
        .map_or("groups", |(name, _)| *name);
    ok(SearchPage {
        kind,
        kind_href: format!("/-/search?q={}&kind=", super::browse::enc(q).replace('/', "%2F")),
        query: q,
        searched: !q.is_empty(),
        nothing: counts.iter().all(|(_, count)| *count == 0),
        truncated: found.truncated,
        limit: search::LIMIT,
        groups: found.groups,
        repos: found.repos,
        issues: item_views(found.issues, "issues", '#', now),
        pulls: item_views(found.pulls, "reviews", '!', now),
    })
}
