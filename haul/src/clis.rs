//! エージェントの CLI（Claude Code と Codex）が、この PC で使える状態かを調べる。
//!
//! 設定画面で「どの CLI が、どのアカウントで使えるか」を見られるようにするためのもの。認証情報
//! そのものには触れず、各 CLI が用意している状態表示のコマンドの出力だけを読む。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

/// 状態表示のコマンドを待つ時間。
const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum State {
    LoggedIn,
    LoggedOut,
    /// コマンドが見つからない。
    NotInstalled,
    /// 調べられなかった（時間切れ、読めない出力など）。
    Unknown,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::LoggedIn => "logged_in",
            State::LoggedOut => "logged_out",
            State::NotInstalled => "not_installed",
            State::Unknown => "unknown",
        }
    }
}

/// サーバーの PATH から、実行ファイルを探す。
fn find(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        return Path::new(program).is_file().then(|| PathBuf::from(program));
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).map(|dir| dir.join(program)).find(|candidate| candidate.is_file())
    })
}

/// コマンドを実行して、(終了コード, 出力) を返す。起動できない、時間切れなどは `None`。
async fn run(program: &Path, args: &[&str]) -> Option<(Option<i32>, String)> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(TIMEOUT, command.output()).await.ok()?.ok()?;
    let text = format!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    Some((output.status.code(), text.trim().to_string()))
}

/// `gh`（GitHub CLI）にログインしているアカウント1つ。
#[derive(Debug, Clone, PartialEq)]
pub struct GithubAccount {
    pub host: String,
    pub login: String,
    /// そのホストで、いま使われるアカウント。
    pub active: bool,
    /// ログインが有効か（トークンが失効しているなどで無効なことがある）。
    pub ok: bool,
    /// トークンの置き場所（"keyring" など）。トークンそのものは読まない。
    pub token_source: Option<String>,
    pub scopes: Option<String>,
    /// git の通信に使う方法（"ssh" / "https"）。
    pub git_protocol: Option<String>,
    pub error: Option<String>,
}

/// `gh` の状態。
#[derive(Debug, Clone, PartialEq)]
pub struct Github {
    pub state: State,
    pub path: Option<String>,
    pub version: Option<String>,
    pub accounts: Vec<GithubAccount>,
    /// `gh` が返したそのままの説明（読めなかったときなど）。
    pub message: Option<String>,
}

/// `gh` がこの PC で使える状態かを調べる。
pub async fn github(program: &str) -> Github {
    let mut status = Github { state: State::Unknown, path: None, version: None, accounts: Vec::new(), message: None };
    let Some(path) = find(program) else {
        status.state = State::NotInstalled;
        return status;
    };
    status.path = Some(path.display().to_string());
    let (version, checked) = tokio::join!(run(&path, &["--version"]), run(&path, &["auth", "status", "--json", "hosts"]));
    status.version = version
        .filter(|(code, _)| *code == Some(0))
        .and_then(|(_, text)| text.lines().next().map(|line| line.trim().to_string()))
        .filter(|line| !line.is_empty());
    let Some((_, output)) = checked else {
        status.message = Some("The command did not answer in time.".to_string());
        return status;
    };
    match read_github(&output) {
        Some(accounts) => {
            // そのホストでいま使われるアカウントが有効なら、使える。
            status.state = if accounts.iter().any(|account| account.active && account.ok) { State::LoggedIn } else { State::LoggedOut };
            status.accounts = accounts;
        }
        // 古い `gh` は JSON で答えられない。分からないままにして、そのまま見せる。
        None => status.message = Some(output).filter(|text| !text.is_empty()),
    }
    status
}

/// `gh auth status --json hosts` の出力を読む。
fn read_github(output: &str) -> Option<Vec<GithubAccount>> {
    let start = output.find('{')?;
    let value: serde_json::Value = serde_json::from_str(output.get(start..)?.trim()).ok()?;
    let hosts = value.get("hosts")?.as_object()?;
    let mut accounts = Vec::new();
    for (host, entries) in hosts {
        for entry in entries.as_array().into_iter().flatten() {
            let text = |key: &str| entry.get(key).and_then(|v| v.as_str()).map(str::to_string).filter(|s| !s.is_empty());
            accounts.push(GithubAccount {
                host: host.clone(),
                login: text("login").unwrap_or_default(),
                active: entry.get("active").and_then(|v| v.as_bool()).unwrap_or(false),
                ok: text("state").as_deref() == Some("success"),
                token_source: text("tokenSource"),
                scopes: text("scopes"),
                git_protocol: text("gitProtocol"),
                error: text("error"),
            });
        }
    }
    Some(accounts)
}

/// `gh` の、公開されている最新のバージョン。ログインしていれば、`gh` 自身に尋ねる。
pub async fn latest_github(program: &str) -> Option<String> {
    if let Some((at, version)) = remembered().lock().unwrap_or_else(|e| e.into_inner()).get("gh") {
        if at.elapsed() < LATEST_TTL {
            return version.clone();
        }
    }
    let path = find(program)?;
    let version = run(&path, &["api", "repos/cli/cli/releases/latest", "--jq", ".tag_name"])
        .await
        .filter(|(code, _)| *code == Some(0))
        .map(|(_, text)| text.trim().trim_start_matches('v').to_string())
        .filter(|version| version_numbers(version).is_some());
    remembered().lock().unwrap_or_else(|e| e.into_inner()).insert("gh".to_string(), (std::time::Instant::now(), version.clone()));
    version
}

/// 公開されている最新版を覚えておく時間。画面を開くたびに外へ問い合わせないようにする。
const LATEST_TTL: Duration = Duration::from_secs(30 * 60);

type Remembered = std::collections::HashMap<String, (std::time::Instant, Option<String>)>;

fn remembered() -> &'static std::sync::Mutex<Remembered> {
    static LATEST: std::sync::OnceLock<std::sync::Mutex<Remembered>> = std::sync::OnceLock::new();
    LATEST.get_or_init(Default::default)
}

/// 覚えている最新版を忘れる（更新したあとや、調べ直したいとき）。
pub fn forget_latest(agent: &str) {
    remembered().lock().unwrap_or_else(|e| e.into_inner()).remove(agent);
}

/// `2.1.336 (Claude Code)` や `codex-cli 0.174.0` から、数の並び（2, 1, 336）を取り出す。
pub fn version_numbers(text: &str) -> Option<Vec<u32>> {
    text.split(|c: char| c.is_whitespace() || c == 'v')
        .filter(|word| word.contains('.'))
        .find_map(|word| word.split('.').map(|part| part.parse::<u32>().ok()).collect::<Option<Vec<u32>>>())
}

/// `latest` が `installed` より新しいか。どちらかが読めなければ、新しいとは言わない。
pub fn is_newer(latest: &str, installed: &str) -> bool {
    match (version_numbers(latest), version_numbers(installed)) {
        (Some(latest), Some(installed)) => latest > installed,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gh_lists_its_accounts_as_json() {
        let output = r#"{"hosts":{"github.com":[
            {"state":"success","active":true,"host":"github.com","login":"ant","tokenSource":"keyring","scopes":"gist, repo","gitProtocol":"ssh"},
            {"state":"error","active":false,"host":"github.com","login":"old","tokenSource":"keyring","error":"token expired"}]}}"#;
        let accounts = read_github(output).unwrap();
        assert_eq!(accounts.len(), 2);
        assert_eq!((accounts[0].login.as_str(), accounts[0].active, accounts[0].ok), ("ant", true, true));
        assert_eq!((accounts[0].scopes.as_deref(), accounts[0].git_protocol.as_deref()), (Some("gist, repo"), Some("ssh")));
        assert_eq!((accounts[1].ok, accounts[1].error.as_deref()), (false, Some("token expired")));
        // どこにもログインしていない。
        assert_eq!(read_github(r#"{"hosts":{}}"#), Some(Vec::new()));
        // JSON で答えない古い版。
        assert_eq!(read_github("unknown flag: --json"), None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_missing_gh_is_not_installed() {
        let status = github("/nonexistent/gitant-test-gh").await;
        assert_eq!((status.state, status.accounts.len()), (State::NotInstalled, 0));
    }

    #[test]
    fn versions_are_compared_as_numbers() {
        assert_eq!(version_numbers("2.1.336 (Claude Code)"), Some(vec![2, 1, 336]));
        assert_eq!(version_numbers("codex-cli 0.174.0"), Some(vec![0, 174, 0]));
        assert_eq!(version_numbers("v1.2"), Some(vec![1, 2]));
        assert_eq!(version_numbers("gh version 2.100.0 (2026-09-03)"), Some(vec![2, 100, 0]));
        assert_eq!(version_numbers("unknown"), None);
        assert!(is_newer("2.1.337", "2.1.336 (Claude Code)"));
        assert!(is_newer("0.175.0", "codex-cli 0.174.9"));
        assert!(is_newer("2.1.100", "2.1.99"));
        assert!(!is_newer("2.1.336", "2.1.336 (Claude Code)"));
        assert!(!is_newer("2.1.335", "2.1.336"));
        assert!(!is_newer("2.1.337", "unknown"));
    }

}
