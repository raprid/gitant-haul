//! このワーカーで使える CLI（Claude Code・Codex・GitHub CLI）の状態を調べる。
//!
//! 調べた結果は、サーバーに報告して、Settings の Workers に出る。認証情報そのものには触れない:
//! 各 CLI に「ログインしているか」を尋ねるだけ。

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::protocol::{CliStatus, WorkerStatus};

/// CLI が答えるのを待つ上限。
const TIMEOUT: Duration = Duration::from_secs(15);

/// 調べる CLI。(名前, 画面に出す名前, プログラム)
pub const CLIS: [(&str, &str, &str); 3] = [("claude", "Claude Code", "claude"), ("codex", "Codex", "codex"), ("gh", "GitHub CLI", "gh")];

/// CLI のプログラムの名前。知らない名前なら `None`。
pub fn program_of(cli: &str) -> Option<&'static str> {
    CLIS.iter().find(|(name, _, _)| *name == cli).map(|(_, _, program)| *program)
}

fn find(program: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| std::env::split_paths(&paths).map(|dir| dir.join(program)).find(|candidate| candidate.is_file()))
}

/// コマンドを実行して、(終了コード, 出力) を返す。起動できない、時間切れなどは `None`。
fn run(program: &Path, args: &[&str]) -> Option<(Option<i32>, String)> {
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() >= TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return None,
        }
    }
    let output = child.wait_with_output().ok()?;
    let text = format!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    Some((output.status.code(), text.trim().to_string()))
}

/// `claude auth status` は JSON を返す。
fn read_claude(status: &mut CliStatus, output: &str) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(output) else {
        status.message = Some(output.to_string()).filter(|text| !text.is_empty());
        return;
    };
    let text = |key: &str| value.get(key).and_then(|v| v.as_str()).map(str::to_string).filter(|s| !s.is_empty());
    if value.get("loggedIn").and_then(|v| v.as_bool()) != Some(true) {
        status.state = "logged_out".to_string();
        return;
    }
    status.state = "logged_in".to_string();
    status.method = text("authMethod");
    status.account = text("email");
    status.plan = text("subscriptionType");
}

/// `codex login status` は 1 行の文を返す（例: "Logged in using ChatGPT"）。
fn read_codex(status: &mut CliStatus, code: Option<i32>, output: &str) {
    let method = output.lines().find_map(|line| line.trim().strip_prefix("Logged in using ")).map(str::trim);
    match (code, method) {
        (Some(0), Some(method)) if !method.is_empty() => {
            status.state = "logged_in".to_string();
            status.method = Some(method.to_string());
        }
        (Some(_), _) if output.to_ascii_lowercase().contains("not logged in") => status.state = "logged_out".to_string(),
        _ => status.message = Some(output.lines().next().unwrap_or("").to_string()).filter(|text| !text.is_empty()),
    }
}

/// `gh auth status --json hosts` は、ホストごとのアカウントを返す。
fn read_gh(status: &mut CliStatus, output: &str) {
    let start = output.find('{');
    let parsed = start.and_then(|start| serde_json::from_str::<serde_json::Value>(&output[start..]).ok());
    let Some(value) = parsed else {
        // ログインしていないときは、JSON を出さずに案内の文を出す。
        status.state = if output.contains("not logged in") || output.contains("gh auth login") { "logged_out" } else { "unknown" }.to_string();
        return;
    };
    read_gh_hosts(status, &value);
}

/// 古い GitHub CLI は `--json` を知らない。そのときは、文で出る状態を読む
/// （「Logged in to github.com account NAME」、古いものは「as NAME」）。
fn read_gh_text(status: &mut CliStatus, code: Option<i32>, output: &str) {
    let account = output.lines().find_map(|line| {
        let rest = line.trim().trim_start_matches(['✓', ' ']).strip_prefix("Logged in to ")?;
        let (host, who) = rest.split_once(" account ").or_else(|| rest.split_once(" as "))?;
        Some((host.to_string(), who.split_whitespace().next()?.to_string()))
    });
    match (code, account) {
        (Some(0), Some((host, login))) => {
            status.state = "logged_in".to_string();
            status.account = Some(login);
            status.method = Some(host);
        }
        (Some(0), None) => status.state = "logged_in".to_string(),
        (_, _) if output.contains("not logged in") || output.contains("gh auth login") => status.state = "logged_out".to_string(),
        _ => status.message = Some(output.lines().next().unwrap_or("").to_string()).filter(|text| !text.is_empty()),
    }
}

fn read_gh_hosts(status: &mut CliStatus, value: &serde_json::Value) {
    let accounts: Vec<&serde_json::Value> =
        value.get("hosts").and_then(|hosts| hosts.as_object()).into_iter().flat_map(|hosts| hosts.values()).filter_map(|list| list.as_array()).flatten().collect();
    let working: Vec<&serde_json::Value> =
        accounts.into_iter().filter(|account| account.get("state").and_then(|state| state.as_str()) == Some("success")).collect();
    let active = working.iter().find(|account| account.get("active").and_then(|active| active.as_bool()) == Some(true));
    match active.or(working.first()) {
        Some(account) => {
            status.state = "logged_in".to_string();
            status.account = account.get("login").and_then(|login| login.as_str()).map(str::to_string);
            status.method = account.get("host").and_then(|host| host.as_str()).map(str::to_string);
        }
        None => status.state = "logged_out".to_string(),
    }
}

fn probe(name: &str, title: &str, program: &str) -> CliStatus {
    let mut status = CliStatus { name: name.to_string(), title: title.to_string(), state: "unknown".to_string(), ..CliStatus::default() };
    let Some(path) = find(program) else {
        status.state = "not_installed".to_string();
        return status;
    };
    status.path = Some(path.display().to_string());
    status.version = run(&path, &["--version"])
        .filter(|(code, _)| *code == Some(0))
        .and_then(|(_, text)| text.lines().next().map(|line| line.trim().to_string()))
        .filter(|line| !line.is_empty());
    let check: &[&str] = match name {
        "claude" => &["auth", "status"],
        "codex" => &["login", "status"],
        _ => &["auth", "status", "--json", "hosts"],
    };
    let Some((code, output)) = run(&path, check) else {
        status.message = Some("The command did not answer in time.".to_string());
        return status;
    };
    match name {
        "claude" => read_claude(&mut status, &output),
        "codex" => read_codex(&mut status, code, &output),
        _ if output.contains("unknown flag") => match run(&path, &["auth", "status"]) {
            Some((code, output)) => read_gh_text(&mut status, code, &output),
            None => status.message = Some("The command did not answer in time.".to_string()),
        },
        _ => read_gh(&mut status, &output),
    }
    status
}

/// CLI を全部調べる。並べて調べるので、いちばん遅いもの 1 つ分の時間で済む。
pub fn check(home: &Path) -> WorkerStatus {
    let probes: Vec<_> = CLIS.iter().map(|(name, title, program)| std::thread::spawn(move || probe(name, title, program))).collect();
    WorkerStatus {
        clis: probes.into_iter().filter_map(|probe| probe.join().ok()).collect(),
        checked_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64),
        sandbox: crate::agentcfg::sandboxed(),
        home: home.display().to_string(),
        setup: crate::setup::allowed(),
        container: container(),
    }
}

/// このワーカーが動いているコンテナ。`docker exec` やエディターが、これで中に入る。
///
/// コンテナの中では、ホスト名がコンテナの ID になっている。ホスト名を変えて起動しているなら、
/// `GITANT_WORKER_CONTAINER` にコンテナの名前を入れておく。
fn container() -> String {
    if let Ok(name) = std::env::var("GITANT_WORKER_CONTAINER") {
        return name.trim().to_string();
    }
    if !Path::new("/.dockerenv").exists() {
        return String::new();
    }
    std::fs::read_to_string("/etc/hostname").map(|name| name.trim().to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty() -> CliStatus {
        CliStatus { state: "unknown".to_string(), ..CliStatus::default() }
    }

    #[test]
    fn reads_what_each_cli_says_about_its_login() {
        let mut claude = empty();
        read_claude(&mut claude, r#"{"loggedIn": true, "authMethod": "claude.ai", "email": "a@example.com", "subscriptionType": "max"}"#);
        assert_eq!((claude.state.as_str(), claude.account.as_deref(), claude.plan.as_deref()), ("logged_in", Some("a@example.com"), Some("max")));
        let mut out = empty();
        read_claude(&mut out, r#"{"loggedIn": false}"#);
        assert_eq!(out.state, "logged_out");

        let mut codex = empty();
        read_codex(&mut codex, Some(0), "Logged in using ChatGPT");
        assert_eq!((codex.state.as_str(), codex.method.as_deref()), ("logged_in", Some("ChatGPT")));
        let mut out = empty();
        read_codex(&mut out, Some(1), "Not logged in");
        assert_eq!(out.state, "logged_out");

        let mut gh = empty();
        read_gh(&mut gh, r#"{"hosts":{"github.com":[{"state":"success","active":false,"host":"github.com","login":"old"},{"state":"success","active":true,"host":"github.com","login":"me"}]}}"#);
        assert_eq!((gh.state.as_str(), gh.account.as_deref()), ("logged_in", Some("me")));
        let mut out = empty();
        read_gh(&mut out, "You are not logged into any GitHub hosts. To log in, run: gh auth login");
        assert_eq!(out.state, "logged_out");

        // 古い GitHub CLI は、文で答える。
        let mut old = empty();
        read_gh_text(&mut old, Some(0), "github.com\n  ✓ Logged in to github.com account me (/home/worker/.config/gh/hosts.yml)\n  - Active account: true");
        assert_eq!((old.state.as_str(), old.account.as_deref(), old.method.as_deref()), ("logged_in", Some("me"), Some("github.com")));
        let mut out = empty();
        read_gh_text(&mut out, Some(1), "You are not logged into any GitHub hosts. To log in, run: gh auth login");
        assert_eq!(out.state, "logged_out");
    }
}
