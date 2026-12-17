//! サーバーとワーカーの間でやり取りする JSON の形（Worker API、`/-/worker/v1/`）。
//!
//! サーバー（gitant）とワーカー（gitant-worker）の両方が、この crate を使う。古いワーカーと新しいサーバーが
//! つながることもあるので、形を変えるときは、足すだけにする（知らない項目は読み飛ばされる）。足すだけで済まない変更をするときは、[`API_VERSION`] を上げる。

use serde::{Deserialize, Serialize};

/// この API の版。ワーカーが起動を知らせるときに名乗り、合わなければサーバーが断る。
pub const API_VERSION: u32 = 1;

/// ワーカーが起動を知らせる（`POST hello`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub api: u32,
    pub version: String,
    pub hostname: String,
    pub os: String,
    /// 同時に動かすジョブの数。
    pub jobs: usize,
    /// CLI の状態。
    #[serde(default)]
    pub status: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelloReply {
    /// サーバーに登録されている、このワーカーの名前。
    pub name: String,
    pub server_version: String,
}

/// 仕事を要求する（`POST jobs/request`）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Poll {
    /// いま空いている実行枠の数。0 なら、ジョブは返さない（指示だけを待つ）。
    pub free: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PollReply {
    #[serde(default)]
    pub job: Option<JobSpec>,
    /// サーバーからの指示（ログインを始める、など）。
    #[serde(default)]
    pub instructions: Vec<Instruction>,
}

/// サーバーからワーカーへの指示。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Instruction {
    /// CLI のログインを始める。`cli` は "claude" / "codex" / "gh"。
    Login { cli: String },
    /// 認可のページが表示したコードを、ログイン中の CLI に渡す。
    LoginCode { cli: String, code: String },
    LoginCancel { cli: String },
    Logout { cli: String },
    /// CLI の状態を調べ直して、報告する。
    Check,
    /// 人が読むための作業ツリーを用意する（review のブランチを、エディターで開けるようにする）。
    /// 進み具合は [`CheckoutProgress`] で報告する。`container` を報告したワーカーにだけ送る。
    Checkout { repo: RepoSpec, branch: String },
}

/// ワーカーが、CLI の状態やログインの進み具合を報告する（`POST status`）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatusReport {
    /// CLI の状態。変わっていなければ省く。
    #[serde(default)]
    pub status: Option<serde_json::Value>,
    /// 進行中か、終わったばかりのログイン。
    #[serde(default)]
    pub logins: Vec<LoginProgress>,
    /// 用意を頼まれた作業ツリー。
    #[serde(default)]
    pub checkouts: Vec<CheckoutProgress>,
}

/// 人が読むための作業ツリーの、用意の進み具合。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CheckoutProgress {
    /// `acme/tools/api`
    pub repo: String,
    pub branch: String,
    /// "running" / "done" / "error"
    pub state: String,
    /// 用意できた作業ツリーの場所（ワーカーの中のパス）。
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub error: String,
    /// この状態になった時刻（UNIX 秒）。
    #[serde(default)]
    pub at: i64,
}

/// CLI のログインの進み具合。認可の URL とコードは、サーバーのメモリーの上にだけ置く。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginProgress {
    pub cli: String,
    /// "running" / "succeeded" / "failed" / "cancelled"
    pub state: String,
    /// 開いて認可するページ。
    #[serde(default)]
    pub url: Option<String>,
    /// そのページで入力するコード（デバイス認証）。
    #[serde(default)]
    pub code: Option<String>,
    /// ページが表示したコードを、画面から渡す必要があるか。
    #[serde(default)]
    pub wants_code: bool,
    #[serde(default)]
    pub message: Option<String>,
}

/// 実行中の生存報告への返事（`POST jobs/<queue>/<id>/heartbeat`）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HeartbeatReply {
    /// サーバー側で、もうこのジョブは実行中ではない（消された、ほかで片付いた）。止めてよい。
    #[serde(default)]
    pub cancel: bool,
}

/// リポジトリ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepoSpec {
    /// `acme/tools/api`。clone する URL は `<サーバー>/<path>.git`。
    pub path: String,
    pub default_branch: String,
}

/// エージェントの呼び出し方（サーバーの設定から決まる分）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSpec {
    /// 設定ファイルに書かれたコマンド。無ければ、ワーカーが既定の呼び出し方を使う。
    #[serde(default)]
    pub command: Option<Vec<String>>,
    pub timeout_secs: u64,
    /// "text" / "claude-json" / "claude-stream"。無ければ、ワーカーがコマンドから決める。
    #[serde(default)]
    pub format: Option<String>,
}

/// 作業のしかた。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Work {
    /// 読むだけ。終わったら、作業ツリーを始める前の状態に戻す。
    Read,
    /// 利用者が許可したスクリプトを、リポジトリの checkout で実行する（環境づくり）。エージェントは動かさない。
    Setup { script: String, hash: String, timeout_secs: u64 },
}

/// そのリポジトリの、許可済みの環境づくりのスクリプト。ワーカーは、まだ流していないコンテナでは、
/// ジョブの前にこれを流す。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetupSpec {
    pub script: String,
    /// スクリプトのハッシュ。流したかどうかの控えに使う。
    pub hash: String,
    pub timeout_secs: u64,
}

/// グループの issue の対象のリポジトリ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetSpec {
    pub repo: RepoSpec,
    /// 見るブランチ。`None` なら既定ブランチ。
    #[serde(default)]
    pub branch: Option<String>,
}

/// ワーカーが、自分のディスクの上の場所を書き足すための材料。質問文の中の [`LOCAL_NOTES`] の位置に入る。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LocalNotes {
    /// issue の質問なら、読んでよい範囲。`Some(false)` はその issue のブランチだけ、`Some(true)` はほかのブランチも。
    #[serde(default)]
    pub ask: Option<bool>,
    /// グループの issue なら、そのグループのパスと、対象のリポジトリ（作業するものも含む）。
    #[serde(default)]
    pub group: Option<(String, Vec<TargetSpec>)>,
}

/// 質問文の中で、ワーカーが [`LocalNotes`] から作った文に置き換える印。
pub const LOCAL_NOTES: &str = "<<gitant:local-notes>>\n";

/// 回答の形と、長さの上限（tiktoken で数えたトークン数）。数えるのはワーカー。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum AnswerShape {
    /// そのままの文。`cut` を超えたら切る。
    Text { cut: usize },
}

/// ワーカーに渡すジョブ。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobSpec {
    /// "agent"（スレッドのコメントからの依頼）/ "setup"（環境づくり）。
    pub queue: String,
    pub id: i64,
    /// "ask"（質問）/ "setup propose" / "setup run"
    pub kind: String,
    /// 呼ばれたアカウントの名前（"claude" / "codex"）と表示名。
    pub agent: String,
    pub display_name: String,
    /// モデルの系統。無ければ、そのエージェントの既定。
    #[serde(default)]
    pub model: Option<String>,
    /// このジョブの間だけ使えるトークン。リポジトリの clone に使う。
    pub token: String,
    pub run: RunSpec,
    /// 作業するリポジトリ。無ければ、空の場所で動かす。
    #[serde(default)]
    pub repo: Option<RepoSpec>,
    /// 作業ツリーに出すブランチ。review なら source、issue なら決めてあるブランチか既定ブランチ。
    pub branch: String,
    /// ブランチ専用の作業ツリーで動かすか（review の依頼と、ブランチを決めてある issue の依頼）。
    #[serde(default)]
    pub on_branch: bool,
    /// review のときの、比べる相手のブランチ。
    #[serde(default)]
    pub target: Option<String>,
    /// issue の依頼か（review の依頼でなければ）。
    #[serde(default)]
    pub on_issue: bool,
    /// `#3` や `!1`
    #[serde(default)]
    pub reference: String,
    /// スレッドの番号。ログに出す。
    #[serde(default)]
    pub thread: i64,
    pub work: Work,
    pub prompt: String,
    #[serde(default)]
    pub notes: LocalNotes,
    pub answer: AnswerShape,
    /// 作業するリポジトリの、許可済みの環境づくりのスクリプト。
    #[serde(default)]
    pub setup: Option<SetupSpec>,
}

/// ジョブの結果（`POST jobs/<queue>/<id>/complete`）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JobResult {
    /// うまくいかなかったときの原因。あれば、ジョブは error になる。
    #[serde(default)]
    pub error: Option<String>,
    /// 回答（[`AnswerShape`] のとおりに切ったもの）。
    #[serde(default)]
    pub answer: String,
    /// 環境づくりのスクリプトの終了コード。
    #[serde(default)]
    pub exit_code: Option<i64>,
}

/// CLI（Claude Code・Codex・GitHub CLI）1 つ分の状態。ワーカーが調べて報告する。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CliStatus {
    /// "claude" / "codex" / "gh"
    pub name: String,
    /// 画面に出す名前。
    pub title: String,
    /// "logged_in" / "logged_out" / "not_installed" / "unknown"
    pub state: String,
    #[serde(default)]
    pub account: Option<String>,
    /// ログインの方法（"claude.ai"、"ChatGPT" など）。
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

/// ワーカーが報告する、自分の状態。サーバーは、そのまま DB に置いて、画面に出す。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkerStatus {
    #[serde(default)]
    pub clis: Vec<CliStatus>,
    /// 調べた時刻（UNIX 秒）。
    #[serde(default)]
    pub checked_at: i64,
    /// エージェントのコマンドを、OS のサンドボックスの中で動かすか。
    #[serde(default)]
    pub sandbox: bool,
    /// 作業場所（clone とログイン情報の置き場）。
    #[serde(default)]
    pub home: String,
    /// 環境づくりのスクリプトを実行できるか（コンテナの中で動いているワーカーだけ）。
    #[serde(default)]
    pub setup: bool,
    /// ワーカーが動いているコンテナ（Docker が受け付ける名前か ID）。コンテナの中でなければ空。
    #[serde(default)]
    pub container: String,
}
