//! リポジトリの中身の閲覧（ツリー、ファイル、履歴、コミット、ブランチ）。

use askama::Template;
use axum::body::Body;
use axum::extract::Query;
use axum::http::{Uri, header};
use axum::response::{IntoResponse, Redirect, Response};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

use super::pages::{Crumb, crumbs, ok};
use super::changes::{self, ChangesView, TreeView};
use super::{AppError, AppState, Flash};
use crate::diff;
use crate::gitrepo::{CommitDetail, CommitSummary, EntryKind, GitRepo, RefInfo, RefKind, short_sha};
use crate::markdown::{self, LinkBase};
use crate::model::Repo;

/// これより大きいファイルは画面に展開せず、raw へのリンクだけ出す。
const MAX_BLOB_VIEW: u64 = 512 * 1024;
const MAX_README: u64 = 256 * 1024;
/// これより大きい diff は途中で打ち切る。
pub(super) const MAX_DIFF: usize = 1024 * 1024;
const COMMITS_PER_PAGE: usize = 30;
/// バイナリ判定のために先読みするバイト数（git と同じ基準: NUL を含めばバイナリ）。
const SNIFF_LEN: usize = 8000;

const README_NAMES: [&str; 4] = ["readme.md", "readme.markdown", "readme", "readme.txt"];

/// パスを URL に埋め込むときにエスケープしない文字。`/` は区切りとして残す。
const PATH_SAFE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub(super) fn enc(path: &str) -> String {
    utf8_percent_encode(path, PATH_SAFE).to_string()
}

/// リポジトリ内の各画面への URL を組み立てる。
struct Links {
    /// `/<repo>/-`
    base: String,
}

impl Links {
    fn new(repo: &Repo) -> Self {
        Links {
            base: format!("/{}/-", repo.full_path),
        }
    }

    fn at(&self, verb: &str, rev: &str, path: &str) -> String {
        if path.is_empty() {
            format!("{}/{verb}/{}", self.base, enc(rev))
        } else {
            format!("{}/{verb}/{}/{}", self.base, enc(rev), enc(path))
        }
    }

    fn commit(&self, sha: &str) -> String {
        format!("{}/commit/{sha}", self.base)
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

// ---- URL 中の ref とパスの解釈 ----

/// `/-/tree/<ref>/<path>` の `<ref>/<path>` 部分。ブランチ名は `/` を含みうるので、
/// 既知の ref 名のうち最長一致するものを ref とみなす。一致しなければ先頭セグメント（SHA など）。
fn split_ref<'a>(refs: &'a [RefInfo], rest: &'a str) -> (Option<&'a RefInfo>, &'a str, &'a str) {
    let matched = refs
        .iter()
        .filter(|r| {
            rest.strip_prefix(r.name.as_str())
                .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
        })
        .max_by_key(|r| (r.name.len(), r.kind == RefKind::Branch));
    let (name, path) = match matched {
        Some(r) => rest.split_at(r.name.len()),
        None => rest.split_once('/').unwrap_or((rest, "")),
    };
    (matched, name, path.trim_matches('/'))
}

struct Target {
    /// URL に現れた ref 名（ブランチ名、タグ名、SHA）。リンクの生成に使い回す。
    rev: String,
    sha: String,
    path: String,
}

async fn resolve_target(git: &GitRepo, refs: &[RefInfo], rest: &str) -> Result<Target, AppError> {
    let (matched, name, path) = split_ref(refs, rest);
    // 同名のブランチとタグがあっても取り違えないよう、既知の ref は完全な名前で解決する。
    let spec = match matched {
        Some(r) if r.kind == RefKind::Branch => format!("refs/heads/{name}"),
        Some(r) if r.kind == RefKind::Remote => format!("refs/remotes/{name}"),
        Some(_) => format!("refs/tags/{name}"),
        None => name.to_string(),
    };
    let sha = git.resolve(&spec).await?.ok_or(AppError::NotFound)?;
    Ok(Target {
        rev: name.to_string(),
        sha,
        path: path.to_string(),
    })
}

fn open(state: &AppState, repo: &Repo) -> GitRepo {
    GitRepo::new(&state.config().repos_dir(), &repo.full_path)
}

/// Clone のメニューに出す、ディスク上の場所の1つ。
struct DiskPath {
    /// 入力欄の id（コピーのボタンが指す）。
    id: &'static str,
    label: String,
    hint: &'static str,
    path: String,
}

/// リポジトリの、このコンピューター上の場所: 本体（bare）。エージェントは、ワーカーの中の clone で作業する。
fn disk_paths(state: &AppState, repo: &Repo) -> Vec<DiskPath> {
    let config = state.config();
    let paths = vec![DiskPath {
        id: "disk-bare",
        label: "Repository (bare)".to_string(),
        hint: "What gitant serves. Its branches are refs/heads/*; the fetched upstream is refs/remotes/origin/*.",
        path: crate::git::repo_dir(&config.repos_dir(), &repo.full_path).display().to_string(),
    }];
    paths
}

fn clone_url(state: &AppState, repo: &Repo) -> String {
    format!("http://localhost:{}/{}.git", state.config().port, repo.full_path)
}

// ---- 入口 ----

#[derive(Template)]
#[template(path = "repo_empty.html")]
struct EmptyPage<'a> {
    crumbs: Vec<Crumb>,
    repo: &'a Repo,
    tab: &'a str,
    rev_href: String,
    clone_url: String,
    flash: Option<Flash>,
}

/// `/<repo>`: 既定ブランチのルート。まだ何も push されていなければ手順を表示する。
pub async fn home(state: &AppState, repo: Repo) -> Result<Response, AppError> {
    let git = open(state, &repo);
    let refs = git.refs().await?;
    let mut branches = refs.iter().filter(|r| r.kind == RefKind::Branch);
    // 既定ブランチ以外だけが push されている場合は、ある中で最初のブランチを表示する。
    let branch = branches
        .clone()
        .find(|r| r.name == repo.default_branch)
        .or_else(|| branches.next());
    let Some(branch) = branch else {
        return ok(EmptyPage {
            crumbs: crumbs(&repo.full_path),
            repo: &repo,
            tab: "code",
            rev_href: String::new(),
            clone_url: clone_url(state, &repo),
            flash: state.take_flash(repo.id),
        });
    };
    let target = resolve_target(&git, &refs, &branch.name).await?;
    tree_page(state, &repo, &git, &refs, target).await
}

/// `/<repo>/-/<verb>/<rest>` の GET。`rest` は URL エンコードされたまま受け取る。
pub async fn handle(state: &AppState, repo: Repo, verb: &str, rest: &str, uri: &Uri) -> Result<Response, AppError> {
    let rest = percent_decode_str(rest).decode_utf8().map_err(|_| AppError::NotFound)?;
    let git = open(state, &repo);
    match verb {
        "branches" if rest.is_empty() => branches_page(state, &repo, &git, uri).await,
        "commit" => commit_page(&repo, &git, &rest).await,
        "tree" | "blob" | "raw" | "commits" if !rest.is_empty() => {
            let refs = git.refs_with_remotes().await?;
            // Issue 画面などのタブは既定ブランチが在る前提でリンクを張る。まだ何も push されて
            // いないリポジトリでは 404 にせず、手順を表示するトップへ戻す。
            if refs.is_empty() {
                return Ok(Redirect::to(&format!("/{}", repo.full_path)).into_response());
            }
            let target = resolve_target(&git, &refs, &rest).await?;
            match verb {
                "tree" => tree_page(state, &repo, &git, &refs, target).await,
                "blob" => blob_page(&repo, &git, target).await,
                "raw" => raw(&git, target).await,
                _ => commits_page(&repo, &git, target, uri).await,
            }
        }
        _ => Err(AppError::NotFound),
    }
}

/// ファイル位置のパンくず。先頭はリポジトリのルート。
fn path_crumbs(links: &Links, repo: &Repo, rev: &str, path: &str) -> Vec<Crumb> {
    let mut out = vec![Crumb {
        label: repo.slug.clone(),
        href: links.at("tree", rev, ""),
    }];
    let mut prefix = String::new();
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        prefix = join(&prefix, segment);
        out.push(Crumb {
            label: segment.to_string(),
            href: links.at("tree", rev, &prefix),
        });
    }
    out
}

// ---- ツリー ----

struct EntryView {
    name: String,
    href: Option<String>,
    /// "dir" / "file" / "submodule"
    kind: &'static str,
    /// アイコンの名前（`icons.svg` の id）。
    icon: &'static str,
    size: String,
}

/// リポジトリのトップに出す数。
struct Stats {
    commits: usize,
    commits_href: String,
    branches: usize,
    tags: usize,
    branches_href: String,
}

struct Readme {
    name: String,
    html: String,
}

#[derive(Template)]
#[template(path = "tree.html")]
struct TreePage<'a> {
    crumbs: Vec<Crumb>,
    repo: &'a Repo,
    tab: &'a str,
    rev: &'a str,
    rev_href: String,
    branch_links: Vec<Crumb>,
    tag_links: Vec<Crumb>,
    path_crumbs: Vec<Crumb>,
    is_root: bool,
    /// ルートでだけ出す。
    stats: Option<Stats>,
    clone_url: String,
    /// このコンピューター上の場所。ターミナルで開いて、git で直接さわるために見せる。
    disk_paths: Vec<DiskPath>,
    flash: Option<Flash>,
    last: Option<CommitSummary>,
    last_href: String,
    entries: Vec<EntryView>,
    readme: Option<Readme>,
}

async fn tree_page(
    state: &AppState,
    repo: &Repo,
    git: &GitRepo,
    refs: &[RefInfo],
    target: Target,
) -> Result<Response, AppError> {
    let links = Links::new(repo);
    let Target { rev, sha, path } = &target;
    match git.object_type(sha, path).await?.as_deref() {
        Some("tree") => {}
        Some("blob") => return Ok(Redirect::to(&links.at("blob", rev, path)).into_response()),
        _ => return Err(AppError::NotFound),
    }

    let entries = git.tree(sha, path).await?;
    let readme_entry = entries.iter().find(|e| {
        e.kind == EntryKind::Blob
            && README_NAMES.contains(&e.name.to_ascii_lowercase().as_str())
            && e.size.is_some_and(|size| size <= MAX_README)
    });
    let readme = match readme_entry {
        Some(entry) => {
            let bytes = git.blob(sha, &join(path, &entry.name)).await?;
            let text = String::from_utf8_lossy(&bytes);
            let lower = entry.name.to_ascii_lowercase();
            let is_markdown = lower.ends_with(".md") || lower.ends_with(".markdown");
            let html = if is_markdown {
                let dir = if path.is_empty() { String::new() } else { format!("{path}/") };
                let base = LinkBase {
                    blob: &format!("{}/", links.at("blob", rev, &dir).trim_end_matches('/')),
                    raw: &format!("{}/", links.at("raw", rev, &dir).trim_end_matches('/')),
                };
                markdown::render(&text, Some(&base))
            } else {
                markdown::render_plain(&text)
            };
            Some(Readme {
                name: entry.name.clone(),
                html,
            })
        }
        None => None,
    };

    let entries = entries
        .into_iter()
        .map(|entry| {
            let full = join(path, &entry.name);
            let (kind, icon, href) = match entry.kind {
                EntryKind::Tree => ("dir", "group", Some(links.at("tree", rev, &full))),
                EntryKind::Blob => ("file", "file", Some(links.at("blob", rev, &full))),
                EntryKind::Commit => ("submodule", "repo", None),
            };
            EntryView {
                name: entry.name,
                href,
                kind,
                icon,
                size: entry.size.map(human_size).unwrap_or_default(),
            }
        })
        .collect();

    let last = git.log(sha, 0, 1).await?.into_iter().next();
    let ref_links = |kind: RefKind| -> Vec<Crumb> {
        refs.iter()
            .filter(|r| r.kind == kind)
            .map(|r| Crumb {
                label: r.name.clone(),
                href: links.at("tree", &r.name, ""),
            })
            .collect()
    };
    let (branch_links, tag_links) = (ref_links(RefKind::Branch), ref_links(RefKind::Tag));
    let stats = if path.is_empty() {
        Some(Stats {
            commits: git.commit_count(sha).await?,
            commits_href: links.at("commits", rev, ""),
            branches: branch_links.len(),
            tags: tag_links.len(),
            branches_href: format!("/{}/-/branches", repo.full_path),
        })
    } else {
        None
    };
    ok(TreePage {
        crumbs: crumbs(&repo.full_path),
        repo,
        tab: "code",
        rev,
        rev_href: enc(rev),
        branch_links,
        tag_links,
        stats,
        path_crumbs: path_crumbs(&links, repo, rev, path),
        is_root: path.is_empty(),
        clone_url: clone_url(state, repo),
        disk_paths: disk_paths(state, repo),
        // 知らせを出す場所があるのはルートだけなので、ほかの階層では取り出さずに残す。
        flash: if path.is_empty() { state.take_flash(repo.id) } else { None },
        last_href: last.as_ref().map(|c| links.commit(&c.sha)).unwrap_or_default(),
        last,
        entries,
        readme,
    })
}

// ---- ファイル ----

#[derive(Template)]
#[template(path = "blob.html")]
struct BlobPage<'a> {
    crumbs: Vec<Crumb>,
    repo: &'a Repo,
    tab: &'a str,
    rev: &'a str,
    rev_href: String,
    path_crumbs: Vec<Crumb>,
    size: String,
    raw_href: String,
    /// テキストとして表示できる場合の各行。
    lines: Option<Vec<String>>,
    is_image: bool,
    /// 中身を表示しない理由。
    notice: Option<&'static str>,
}

fn image_type(path: &str) -> Option<&'static str> {
    let extension = path.rsplit_once('.')?.1.to_ascii_lowercase();
    // SVG はスクリプトを含められるので画像として配信しない（テキストとして見せる）。
    Some(match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

async fn blob_page(repo: &Repo, git: &GitRepo, target: Target) -> Result<Response, AppError> {
    let links = Links::new(repo);
    let Target { rev, sha, path } = &target;
    match git.object_type(sha, path).await?.as_deref() {
        Some("blob") => {}
        Some("tree") => return Ok(Redirect::to(&links.at("tree", rev, path)).into_response()),
        _ => return Err(AppError::NotFound),
    }

    let size = git.blob_size(sha, path).await?;
    let is_image = image_type(path).is_some();
    let (lines, notice) = if is_image {
        (None, None)
    } else if size > MAX_BLOB_VIEW {
        (None, Some("This file is too large to display."))
    } else {
        let bytes = git.blob(sha, path).await?;
        if bytes.iter().take(SNIFF_LEN).any(|&b| b == 0) {
            (None, Some("Binary file."))
        } else {
            let text = String::from_utf8_lossy(&bytes);
            (Some(text.lines().map(str::to_string).collect()), None)
        }
    };

    ok(BlobPage {
        crumbs: crumbs(&repo.full_path),
        repo,
        tab: "code",
        rev,
        rev_href: enc(rev),
        path_crumbs: path_crumbs(&links, repo, rev, path),
        size: human_size(size),
        raw_href: links.at("raw", rev, path),
        lines,
        is_image,
        notice,
    })
}

/// ファイルの中身をそのまま返す。リポジトリの内容は信頼できないので、ブラウザに HTML や
/// スクリプトとして解釈させない（text/plain か画像か octet-stream のいずれかに限定し、sandbox も掛ける）。
async fn raw(git: &GitRepo, target: Target) -> Result<Response, AppError> {
    let Target { sha, path, .. } = &target;
    if git.object_type(sha, path).await?.as_deref() != Some("blob") {
        return Err(AppError::NotFound);
    }
    let mut stdout = git.blob_stream(sha, path)?;

    let mut head = vec![0u8; SNIFF_LEN];
    let mut filled = 0;
    while filled < head.len() {
        match stdout.read(&mut head[filled..]).await? {
            0 => break,
            n => filled += n,
        }
    }
    head.truncate(filled);

    let content_type = match (head.contains(&0), image_type(path)) {
        (false, _) => "text/plain; charset=utf-8",
        (true, Some(image)) => image,
        (true, None) => "application/octet-stream",
    };
    let body = Body::from_stream(ReaderStream::new(std::io::Cursor::new(head).chain(stdout)));
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CONTENT_SECURITY_POLICY, "default-src 'none'; sandbox"),
        ],
        body,
    )
        .into_response())
}

// ---- 履歴 ----

struct CommitRow {
    commit: CommitSummary,
    href: String,
}

#[derive(Deserialize)]
struct PageQuery {
    page: Option<usize>,
}

#[derive(Template)]
#[template(path = "commits.html")]
struct CommitsPage<'a> {
    crumbs: Vec<Crumb>,
    repo: &'a Repo,
    tab: &'a str,
    rev: &'a str,
    rev_href: String,
    commits: Vec<CommitRow>,
    newer: Option<String>,
    older: Option<String>,
}

async fn commits_page(
    repo: &Repo,
    git: &GitRepo,
    target: Target,
    uri: &Uri,
) -> Result<Response, AppError> {
    if !target.path.is_empty() {
        return Err(AppError::NotFound);
    }
    let links = Links::new(repo);
    let page = Query::<PageQuery>::try_from_uri(uri)
        .ok()
        .and_then(|Query(query)| query.page)
        .unwrap_or(1)
        .clamp(1, 1_000_000);

    // 次ページの有無を知るために 1 件多く取る。
    let mut commits = git
        .log(&target.sha, (page - 1) * COMMITS_PER_PAGE, COMMITS_PER_PAGE + 1)
        .await?;
    let has_older = commits.len() > COMMITS_PER_PAGE;
    commits.truncate(COMMITS_PER_PAGE);

    let page_href = |page: usize| format!("{}?page={page}", links.at("commits", &target.rev, ""));
    ok(CommitsPage {
        crumbs: crumbs(&repo.full_path),
        repo,
        tab: "commits",
        rev: &target.rev,
        rev_href: enc(&target.rev),
        commits: commits
            .into_iter()
            .map(|commit| CommitRow {
                href: links.commit(&commit.sha),
                commit,
            })
            .collect(),
        newer: (page > 1).then(|| page_href(page - 1)),
        older: has_older.then(|| page_href(page + 1)),
    })
}

// ---- コミット ----

#[derive(Template)]
#[template(path = "commit.html")]
struct CommitPage<'a> {
    crumbs: Vec<Crumb>,
    repo: &'a Repo,
    tab: &'a str,
    rev_href: String,
    commit: &'a CommitDetail,
    parents: Vec<Crumb>,
    browse_href: String,
    /// メッセージの2行目以降の行数（折りたたんだ見出しに出す）。
    body_lines: usize,
    /// 差分の本体（review の Changes と同じ部品で出す）。
    changes: ChangesView,
    /// スレッドの部品が見る値。コミットの画面にスレッドは無いので、いつも空。
    lock_notice: String,
}

async fn commit_page(repo: &Repo, git: &GitRepo, rev: &str) -> Result<Response, AppError> {
    let links = Links::new(repo);
    let sha = git.resolve(rev).await?.ok_or(AppError::NotFound)?;
    let commit = git.commit(&sha).await?;
    let (text, truncated) = git.commit_diff(&commit, MAX_DIFF).await?;
    let files = diff::parse(&text);
    let note = if commit.parents.len() > 1 { "merge commit, compared with its first parent" } else { "" };

    ok(CommitPage {
        crumbs: crumbs(&repo.full_path),
        repo,
        tab: "commits",
        rev_href: sha.clone(),
        parents: commit
            .parents
            .iter()
            .map(|parent| Crumb {
                label: short_sha(parent).to_string(),
                href: links.commit(parent),
            })
            .collect(),
        browse_href: links.at("tree", &sha, ""),
        body_lines: commit.body.lines().count(),
        changes: changes::plain(files, truncated, note.to_string()),
        lock_notice: String::new(),
        commit: &commit,
    })
}

// ---- ブランチ ----

struct RefRow {
    info: RefInfo,
    /// 表示する名前。origin のブランチでは `origin/` を除いたもの。
    label: String,
    href: String,
    is_default: bool,
    /// origin の同じ名前のブランチとの差（「2 ahead, 1 behind」など）。同じか、相手が無ければ空。
    versus_origin: String,
    /// origin のブランチで、同じ名前のブランチがこちらにまだ無い（作れる）。
    can_track: bool,
}

/// `feat/` のような接頭辞でまとめたブランチ。`/` を含まないブランチは `prefix` が空の組に入る。
struct BranchGroup {
    prefix: String,
    rows: Vec<RefRow>,
}

/// 最初の `/` までを接頭辞として、ブランチを束ねる。接頭辞の無いものを先頭に置く。
fn group_by_prefix(rows: Vec<RefRow>) -> Vec<BranchGroup> {
    let mut groups: Vec<BranchGroup> = Vec::new();
    for row in rows {
        let prefix = row.label.split_once('/').map(|(head, _)| format!("{head}/")).unwrap_or_default();
        match groups.iter_mut().find(|group| group.prefix == prefix) {
            Some(group) => group.rows.push(row),
            None => groups.push(BranchGroup { prefix, rows: vec![row] }),
        }
    }
    // 中の並び（名前順）はそのままに、組だけを並べ替える。
    groups.sort_by(|a, b| a.prefix.cmp(&b.prefix));
    groups
}

fn versus(ahead: u32, behind: u32) -> String {
    match (ahead, behind) {
        (0, 0) => String::new(),
        (ahead, 0) => format!("{ahead} ahead of origin"),
        (0, behind) => format!("{behind} behind origin"),
        (ahead, behind) => format!("{ahead} ahead of, {behind} behind origin"),
    }
}

#[derive(Deserialize)]
struct BranchesQuery {
    #[serde(default)]
    tab: String,
}

#[derive(Template)]
#[template(path = "branches.html")]
struct BranchesPage<'a> {
    crumbs: Vec<Crumb>,
    repo: &'a Repo,
    tab: &'a str,
    rev_href: String,
    /// local / origin のタブを出すか。取り込み元が無いリポジトリでは出さない。
    has_origin: bool,
    showing_origin: bool,
    local_count: usize,
    origin_count: usize,
    flash: Option<Flash>,
    groups: Vec<BranchGroup>,
    tags: Vec<RefRow>,
}

async fn branches_page(state: &AppState, repo: &Repo, git: &GitRepo, uri: &Uri) -> Result<Response, AppError> {
    let links = Links::new(repo);
    let refs = git.refs_with_remotes().await?;
    let of = |kind: RefKind| refs.iter().filter(move |r| r.kind == kind);
    let has_default = of(RefKind::Branch).any(|r| r.name == repo.default_branch);
    let (local_count, origin_count) = (of(RefKind::Branch).count(), of(RefKind::Remote).count());
    let has_origin = !repo.upstream_url.is_empty() || origin_count > 0;
    let showing_origin = has_origin
        && Query::<BranchesQuery>::try_from_uri(uri).is_ok_and(|Query(query)| query.tab == "origin");

    let row = |info: &RefInfo| RefRow {
        label: info.name.clone(),
        href: links.at("tree", &info.name, ""),
        is_default: info.kind == RefKind::Branch && info.name == repo.default_branch,
        versus_origin: String::new(),
        can_track: false,
        info: info.clone(),
    };
    let mut rows = Vec::new();
    if showing_origin {
        for info in of(RefKind::Remote) {
            let label = info.name.strip_prefix("origin/").unwrap_or(&info.name).to_string();
            let can_track = !of(RefKind::Branch).any(|local| local.name == label);
            rows.push(RefRow { label, can_track, ..row(info) });
        }
    } else {
        for info in of(RefKind::Branch) {
            let origin = of(RefKind::Remote).find(|r| r.name.strip_prefix("origin/") == Some(info.name.as_str()));
            let versus_origin = match origin {
                Some(origin) if origin.sha != info.sha => git
                    .ahead_behind(&info.sha, &origin.sha)
                    .await?
                    .map(|(ahead, behind)| versus(ahead, behind))
                    .unwrap_or_default(),
                _ => String::new(),
            };
            rows.push(RefRow { versus_origin, ..row(info) });
        }
    }

    ok(BranchesPage {
        crumbs: crumbs(&repo.full_path),
        repo,
        tab: "branches",
        // 既定ブランチがまだ無ければ Commits タブの行き先が無いので、タブごと隠す。
        rev_href: if has_default { enc(&repo.default_branch) } else { String::new() },
        has_origin,
        showing_origin,
        local_count,
        origin_count,
        flash: state.take_flash(repo.id),
        groups: group_by_prefix(rows),
        tags: of(RefKind::Tag).map(row).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refs(names: &[(&str, RefKind)]) -> Vec<RefInfo> {
        names
            .iter()
            .map(|(name, kind)| RefInfo {
                kind: kind.clone(),
                name: name.to_string(),
                sha: String::new(),
                when: String::new(),
                subject: String::new(),
            })
            .collect()
    }

    #[test]
    fn branches_are_grouped_by_their_first_segment() {
        let row = |name: &str| RefRow {
            info: refs(&[(name, RefKind::Branch)]).remove(0),
            label: name.to_string(),
            href: String::new(),
            is_default: false,
            versus_origin: String::new(),
            can_track: false,
        };
        let groups = group_by_prefix(["dev", "feat/a", "feat/b/c", "fix/x", "main"].map(row).into());
        let shape: Vec<(&str, Vec<&str>)> = groups
            .iter()
            .map(|group| (group.prefix.as_str(), group.rows.iter().map(|row| row.label.as_str()).collect()))
            .collect();
        assert_eq!(
            shape,
            [("", vec!["dev", "main"]), ("feat/", vec!["feat/a", "feat/b/c"]), ("fix/", vec!["fix/x"])]
        );
    }

    #[test]
    fn the_difference_from_origin_is_spelled_out() {
        assert_eq!(versus(0, 0), "");
        assert_eq!(versus(2, 0), "2 ahead of origin");
        assert_eq!(versus(0, 3), "3 behind origin");
        assert_eq!(versus(2, 3), "2 ahead of, 3 behind origin");
    }

    #[test]
    fn splits_ref_from_path_using_known_refs() {
        let refs = refs(&[
            ("main", RefKind::Branch),
            ("feature", RefKind::Branch),
            ("feature/big", RefKind::Branch),
            ("v1.0", RefKind::Tag),
        ]);
        let split = |rest| {
            let (matched, name, path) = split_ref(&refs, rest);
            (matched.is_some(), name, path)
        };
        assert_eq!(split("main"), (true, "main", ""));
        assert_eq!(split("main/src/lib.rs"), (true, "main", "src/lib.rs"));
        // 最長一致: feature ではなく feature/big。
        assert_eq!(split("feature/big/src"), (true, "feature/big", "src"));
        assert_eq!(split("feature/other"), (true, "feature", "other"));
        assert_eq!(split("v1.0/README.md"), (true, "v1.0", "README.md"));
        // 前方一致しても区切りが `/` でなければ別物。
        assert_eq!(split("mainline/x"), (false, "mainline", "x"));
        assert_eq!(split("0123abcd/src/"), (false, "0123abcd", "src"));
    }

    #[test]
    fn same_named_branch_wins_over_tag() {
        let refs = refs(&[("v1", RefKind::Tag), ("v1", RefKind::Branch)]);
        let (matched, _, _) = split_ref(&refs, "v1/x");
        assert_eq!(matched.unwrap().kind, RefKind::Branch);
    }

    #[test]
    fn urls_are_encoded_but_keep_slashes() {
        let repo = Repo {
            id: 1,
            slug: "cli".into(),
            full_path: "acme/cli".into(),
            description: String::new(),
            default_branch: "main".into(),
            upstream_url: String::new(),
            open_issues: 0,
            open_pulls: 0,
        };
        let links = Links::new(&repo);
        assert_eq!(links.at("tree", "main", ""), "/acme/cli/-/tree/main");
        assert_eq!(
            links.at("blob", "feature/big", "docs/read me #1?.md"),
            "/acme/cli/-/blob/feature/big/docs/read%20me%20%231%3F.md"
        );
        assert_eq!(links.at("blob", "main", "日本語.txt"), "/acme/cli/-/blob/main/%E6%97%A5%E6%9C%AC%E8%AA%9E.txt");

        let crumbs = path_crumbs(&links, &repo, "main", "src/web/mod.rs");
        let hrefs: Vec<_> = crumbs.iter().map(|c| c.href.as_str()).collect();
        assert_eq!(
            hrefs,
            [
                "/acme/cli/-/tree/main",
                "/acme/cli/-/tree/main/src",
                "/acme/cli/-/tree/main/src/web",
                "/acme/cli/-/tree/main/src/web/mod.rs",
            ]
        );
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn only_raster_images_are_served_as_images() {
        assert_eq!(image_type("a/logo.PNG"), Some("image/png"));
        assert_eq!(image_type("photo.jpeg"), Some("image/jpeg"));
        assert_eq!(image_type("icon.svg"), None);
        assert_eq!(image_type("page.html"), None);
        assert_eq!(image_type("noext"), None);
    }
}
