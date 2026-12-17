//! JSON API でやり取りするデータの形。サーバーが組み立て、コマンドラインの側が読む。
//!
//! 時刻は UNIX 秒。`url` はブラウザで開けるページの URL。

use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct Info {
    pub version: String,
    pub nickname: String,
    pub url: String,
}

/// アプリ全体の設定と、エージェントの CLI の状態。
#[derive(Debug, Serialize, Deserialize)]
pub struct Settings {
    pub version: String,
    pub url: String,
    pub data_dir: String,
    pub config_file: String,
    pub port: u16,
    pub nickname: String,
    pub user_name: String,
    pub user_email: String,
    /// いま待っている／動いているエージェントのジョブの数。
    pub queued_jobs: usize,
    pub running_jobs: usize,
    /// GitHub への接続（`gh` コマンド）。
    pub github: GithubSettings,
}

/// `gh` コマンドの状態と、ログインしているアカウント。
#[derive(Debug, Serialize, Deserialize)]
pub struct GithubSettings {
    pub cli: CliStatus,
    pub accounts: Vec<GithubAccount>,
    /// 取り込み元が GitHub のリポジトリ（`gh` を使って Pull request を読める）。
    pub repositories: Vec<GithubRepository>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GithubAccount {
    pub host: String,
    pub login: String,
    /// そのホストで、いま使われるアカウント。
    pub active: bool,
    /// ログインが有効か。
    pub ok: bool,
    pub token_source: Option<String>,
    pub scopes: Option<String>,
    pub git_protocol: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GithubRepository {
    /// gitant でのパス。
    pub path: String,
    /// GitHub での `owner/name`。
    pub upstream: String,
}

/// CLI が、この PC で使える状態か。
#[derive(Debug, Serialize, Deserialize)]
pub struct CliStatus {
    /// "logged_in" / "logged_out" / "not_installed" / "unknown"
    pub state: String,
    /// 探したコマンドの名前。
    pub command: String,
    /// 見つかった実行ファイル。
    pub path: Option<String>,
    pub version: Option<String>,
    /// 公開されている最新のバージョン。調べられなければ `None`。
    pub latest_version: Option<String>,
    /// 入っているものより新しい版が出ている。
    #[serde(default)]
    pub update_available: bool,
    pub method: Option<String>,
    pub account: Option<String>,
    pub organization: Option<String>,
    pub plan: Option<String>,
    pub expires_at: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Group {
    pub path: String,
    pub name: String,
    pub description: String,
    pub subgroup_count: i64,
    pub repo_count: i64,
    pub url: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GroupDetail {
    #[serde(flatten)]
    pub group: Group,
    pub subgroups: Vec<Group>,
    pub repos: Vec<Repo>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Repo {
    pub path: String,
    pub name: String,
    pub description: String,
    pub default_branch: String,
    pub open_issues: i64,
    #[serde(rename = "open_reviews", alias = "open_pulls")]
    pub open_pulls: i64,
    pub url: String,
    pub clone_url: String,
    /// 取り込み元（GitHub など）の URL。無ければ省く。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub upstream_url: String,
    /// いちばん新しいコミットの時刻。空のリポジトリでは無い。全リポジトリの一覧では省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

impl Group {
    /// アバターの色番号と頭文字。
    pub fn hue(&self) -> u32 {
        crate::model::hue_of(&self.path)
    }

    pub fn initial(&self) -> String {
        crate::model::initial_of(&self.name)
    }
}

impl Repo {
    pub fn hue(&self) -> u32 {
        crate::model::hue_of(&self.path)
    }

    pub fn initial(&self) -> String {
        crate::model::initial_of(&self.name)
    }
}

/// ブランチまたはタグ。
#[derive(Debug, Serialize, Deserialize)]
pub struct Ref {
    pub name: String,
    /// "branch" / "tag" / "remote"（取り込み元のブランチ。名前は `origin/...`）
    pub kind: String,
    pub is_default: bool,
    /// 先端のコミットの件名と、いつのものか（「3 days ago」）。
    pub subject: String,
    pub when: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Issue {
    pub number: i64,
    pub title: String,
    /// "open" / "closed"
    pub state: String,
    pub author: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub comments: i64,
    pub url: String,
    /// 対応するブランチ。決めていなければ無い（エージェントは既定ブランチを読む）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// 目的（"investigation" / "requirements"）。決めていなければ無い。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct IssueDetail {
    pub number: i64,
    pub title: String,
    pub body: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// 目的（"investigation" / "requirements"）。決めていなければ無い。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    pub author: String,
    pub created_at: i64,
    pub url: String,
    pub threads: Vec<Thread>,
    pub events: Vec<Event>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Pull {
    pub number: i64,
    pub title: String,
    /// "open" / "merged" / "closed"
    pub state: String,
    pub author: String,
    pub source_branch: String,
    pub target_branch: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub comments: i64,
    /// open なのにこのままではマージできない理由（"conflicts" / "branch missing"）。問題なければ空。
    #[serde(default)]
    pub blocker: String,
    pub url: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PullDetail {
    pub number: i64,
    pub title: String,
    pub body: String,
    pub state: String,
    pub author: String,
    pub source_branch: String,
    pub target_branch: String,
    pub created_at: i64,
    pub url: String,
    pub merge: MergeStatus,
    /// 変更の範囲（分岐点と source の先端）。ブランチが消えているなどで求められなければ `None`。
    pub base_sha: Option<String>,
    pub head_sha: Option<String>,
    pub merge_sha: Option<String>,
    /// 承認されて作業場所（workspace）の本流に積まれ、まだサーバーに push されていないコミットの数。
    #[serde(default)]
    /// ブランチが消えているなどで求められなければ `None`。
    pub commit_count: Option<usize>,
    pub changed_files: Option<usize>,
    /// 追加・削除された行数の合計。
    #[serde(default)]
    pub additions: Option<usize>,
    #[serde(default)]
    pub deletions: Option<usize>,
    pub threads: Vec<Thread>,
    pub events: Vec<Event>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MergeStatus {
    /// "ready" / "conflict" / "nothing" / "missing" / "merged" / "closed" /
    /// "review_only"（origin のブランチを含むので、マージは取り込み元でする）
    pub status: String,
    /// コンフリクトしているファイル。
    pub conflicts: Vec<String>,
    pub can_fast_forward: bool,
}

/// スレッド。先頭のコメントが起点で、残りは返信。
#[derive(Debug, Serialize, Deserialize)]
pub struct Thread {
    pub id: i64,
    pub resolved: bool,
    pub resolved_at: Option<i64>,
    /// 差分の行に付いたスレッドなら、その場所。
    pub position: Option<Position>,
    /// あるコミットについてのスレッドなら、そのコミットの SHA。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    pub notes: Vec<Note>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Position {
    pub path: String,
    /// "old"（変更前の行番号）/ "new"
    pub side: String,
    pub line: u32,
    /// コメント時点の対象行と直前数行。各行の先頭1文字は diff の記号（' ' '+' '-'）。最終行が対象行。
    #[serde(default)]
    pub context: String,
    /// 複数行を指すときの、範囲の最初の行（`side` / `line` は最後の行）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_side: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
}

impl Position {
    /// 指している行の言い方（「line 12」「lines 12–18」）。
    pub fn lines_label(&self) -> String {
        use crate::discuss::{Side, lines_label};
        let start = self.start_side.as_deref().and_then(Side::parse).zip(self.start_line);
        lines_label(Side::parse(&self.side).unwrap_or(Side::New), self.line, start)
    }

    /// 対象行の中身（diff の記号を除く）。
    pub fn target_text(&self) -> &str {
        let last = self.context.rsplit('\n').next().unwrap_or("");
        let mut chars = last.chars();
        chars.next();
        chars.as_str()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Note {
    pub id: i64,
    pub author: String,
    pub body: String,
    pub created_at: i64,
    pub edited: bool,
    /// AI のアカウントが書いたコメント。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_agent: bool,
    /// このコメントで呼ばれたエージェントへの依頼。無ければ省く。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_jobs: Vec<AgentJob>,
}

/// エージェント（AI のアカウント）への依頼の状況。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentJob {
    pub id: i64,
    /// 呼ばれたアカウントの名前と表示名。
    pub agent: String,
    pub display_name: String,
    /// "queued" / "running" / "done" / "error"
    pub state: String,
    pub created_at: i64,
    /// issue のほかのスレッドも全部渡した依頼か。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_threads: bool,
    /// issue のブランチのほかのブランチも読ませた依頼か。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_branches: bool,
    /// `state` が "error" のときの原因。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `state` が "queued" で、任せるワーカーの側に始まらない理由があるとき（接続していない、など）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<String>,
}

/// 「closed this issue」などの自動記録。
#[derive(Debug, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub author: String,
    pub text: String,
    pub created_at: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Commit {
    pub sha: String,
    pub author: String,
    pub subject: String,
    pub when: String,
}

impl Commit {
    /// 表示用に縮めた SHA。
    pub fn short(&self) -> &str {
        crate::gitrepo::short_sha(&self.sha)
    }
}

/// 添付画像の片付けの頼み方。
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SweepUploads {
    /// 送られたばかり（1日以内）の画像も対象にする。
    #[serde(default)]
    pub all: bool,
    /// 消さずに、消すはずのものだけ答える。
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SweptUploads {
    /// 消した（`dry_run` なら、消すはずの）画像の名前。
    pub removed: Vec<String>,
    pub dry_run: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SearchResults {
    pub groups: Vec<SearchPlace>,
    pub repos: Vec<SearchPlace>,
    pub issues: Vec<SearchItem>,
    #[serde(rename = "reviews", alias = "pulls")]
    pub pulls: Vec<SearchItem>,
    /// どれかの種類が上限で打ち切られた。
    pub truncated: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SearchPlace {
    pub path: String,
    pub description: String,
    pub url: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SearchItem {
    pub repo: String,
    pub number: i64,
    pub title: String,
    pub state: String,
    pub created_at: i64,
    pub url: String,
}

/// 投稿者として使えるアカウント（AI エージェントなど）。
#[derive(Debug, Serialize, Deserialize)]
pub struct User {
    pub name: String,
    pub display_name: String,
    /// "ai" / "human"
    pub kind: String,
    pub created_at: i64,
}

// ---- 書き込みのリクエスト ----

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct NewUser {
    pub name: String,
    /// 空なら、名前の先頭を大文字にしたもの。
    #[serde(default)]
    pub display_name: String,
    /// "ai"（既定）/ "human"
    #[serde(default)]
    pub kind: String,
}


/// グループまたはサブグループの作成。
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct NewGroup {
    /// URL に使う名前（1セグメント）。
    pub path: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct NewRepo {
    pub path: String,
    #[serde(default)]
    pub description: String,
    /// 空なら "main"。取り込むときは、空なら取り込み元の既定ブランチ。
    #[serde(default)]
    pub default_branch: String,
    /// ここからブランチとタグを取り込んで作る（ssh か https の URL）。以後の追従元にもなる。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub import_url: String,
}

/// グループ／リポジトリの編集。`None` の項目は変えない。リポジトリに `name` は無い。
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct EditPlace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// リポジトリだけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    /// リポジトリだけ。空文字にすると、取り込み元を外す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_url: Option<String>,
}

/// 取り込み元からの fetch の結果。
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SyncResult {
    pub upstream_url: String,
    /// origin 側に新しくできたブランチと、新しいタグの数。
    pub created: usize,
    /// origin 側で動いたブランチの数。
    pub updated: usize,
    /// 取り込み元から消えたので、origin 側から消したブランチの数。
    #[serde(default)]
    pub removed: usize,
    /// 同じ名前の origin のブランチまで進めた、こちらのブランチ。
    #[serde(default)]
    pub forwarded: Vec<String>,
    /// origin と食い違っていて、そのままにしたこちらのブランチ。
    pub kept: Vec<String>,
    /// 取り込み元でマージされていたので、merged にしたレビューの番号。
    #[serde(default)]
    pub merged: Vec<i64>,
}

impl SyncResult {
    /// 人に見せる文。
    pub fn sentence(&self) -> String {
        let mut text = if self.created + self.updated + self.removed == 0 {
            "origin is already up to date.".to_string()
        } else {
            format!("origin: {} new, {} updated, {} removed.", self.created, self.updated, self.removed)
        };
        if !self.forwarded.is_empty() {
            text.push_str(&format!(" Fast-forwarded: {}.", self.forwarded.join(", ")));
        }
        if !self.kept.is_empty() {
            text.push_str(&format!(" Left alone because they have diverged from origin: {}.", self.kept.join(", ")));
        }
        if !self.merged.is_empty() {
            let numbers: Vec<String> = self.merged.iter().map(|number| format!("!{number}")).collect();
            text.push_str(&format!(" Merged on the upstream: {}.", numbers.join(", ")));
        }
        text
    }
}

/// origin のブランチから、同じ名前のブランチを作る。
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct TrackBranch {
    pub branch: String,
}

/// コメントまたはスレッドの削除。取り消せないので、対象の ID を `confirm` に添えさせる。
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct DeleteComment {
    pub confirm: i64,
}

/// リポジトリの削除。取り消せないので、フルパスを添えさせる。
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct DeleteRepo {
    pub confirm: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct NewIssue {
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// 対応するブランチ（`feat/x` や `origin/main`）。省けば既定ブランチ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// 目的（"investigation" / "requirements"）。省けば決めない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
}

/// GitHub の Pull request から review を作る。
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ImportPull {
    /// Pull request の URL か、番号（番号だけなら、このリポジトリの取り込み元のもの）。
    pub pull_request: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct NewPull {
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub source_branch: String,
    pub target_branch: String,
}

/// issue / pull request の編集。`None` の項目は変えない。
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct EditItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// "open" / "closed"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// issue に対応するブランチ。空文字なら既定ブランチに戻す。review では変えられない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// issue の目的（"investigation" / "requirements"）。空文字なら、決めていない状態に戻す。review には無い。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
}

/// スレッドの開始、返信、コメントの編集。
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Comment {
    pub body: String,
    /// issue のコメントで、呼んだエージェントに、その issue のほかのスレッドも全部渡すか。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_threads: bool,
    /// issue のコメントで、呼んだエージェントに、その issue のブランチのほかのブランチも読ませるか。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_branches: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct EditThread {
    pub resolved: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Merge {
    /// "merge" / "squash" / "ff"
    pub method: String,
    #[serde(default)]
    pub delete_branch: bool,
}

/// 失敗したときの本文。
#[derive(Debug, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
}
