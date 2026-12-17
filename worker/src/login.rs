//! CLI（Claude Code・Codex・GitHub CLI）のログインとログアウトを、サーバーの画面から行えるようにする。
//!
//! このワーカーが CLI のログインコマンドを起動し、出力から認可のページの URL（とコード）を拾って、
//! サーバーに伝える。利用者は、その URL を自分のブラウザーで開いて認可する。ページがコードを表示する
//! CLI では、画面で入力されたコードを、CLI の標準入力に渡す。
//!
//! 認証情報には触れない。保存するのも消すのも CLI 自身。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::protocol::LoginProgress;
use crate::status::program_of;

/// 認可を待つ上限。過ぎたら CLI を止める。
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(30);

/// ログインのコマンド。ブラウザーを自分で開けない所（コンテナの中）でも進められる形にする。
fn login_args(cli: &str) -> &'static [&'static str] {
    match cli {
        "claude" => &["auth", "login"],
        // 既定の方式は、この CLI が動いている所の `localhost` で戻りを待つ。利用者のブラウザーからは
        // 届かないことがあるので、コードを入力する方式にする。
        "codex" => &["login", "--device-auth"],
        _ => &["auth", "login", "--web", "-h", "github.com", "-p", "https"],
    }
}

fn logout_args(cli: &str) -> &'static [&'static str] {
    match cli {
        "claude" => &["auth", "logout"],
        "codex" => &["logout"],
        _ => &["auth", "logout", "-h", "github.com"],
    }
}

struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    output: Arc<Mutex<String>>,
    started: Instant,
    progress: LoginProgress,
}

/// 進行中か、終わったばかりのログイン。CLI ごとに 1 つ。
#[derive(Default)]
pub struct Logins {
    sessions: HashMap<String, Session>,
    /// 終わったログインの結果。次に同じ CLI のログインを始めるまで残す。
    finished: HashMap<String, LoginProgress>,
}

/// ログインのコマンドと、それが起動したものを、まとめて止める。
fn stop(child: &mut Child) {
    #[cfg(unix)]
    // SAFETY: 自分が起動した子プロセスのグループにシグナルを送るだけ。既に終わっていても害は無い。
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// 端末の色付けなどの制御文字を落とす。
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // ESC [ ... 英字 までを読み飛ばす。
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// 出力から、認可のページの URL を拾う。
fn find_url(output: &str) -> Option<String> {
    output.split_whitespace().find(|word| word.starts_with("https://")).map(|url| url.trim_end_matches(['.', ',', ')', '"', '\'']).to_string())
}

/// 出力から、認可のページで入力するコード（`ABCD-1234` の形）を拾う。
fn find_code(output: &str) -> Option<String> {
    output.split_whitespace().map(|word| word.trim_matches(|c: char| !c.is_ascii_alphanumeric())).find(|word| {
        let parts: Vec<&str> = word.split('-').collect();
        parts.len() == 2
            && parts.iter().all(|part| (4..=5).contains(&part.len()) && part.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
            // 英字だけ・数字だけの語（`HTTP-1234` のような偶然）を、なるべく拾わない。
            && word.chars().any(|c| c.is_ascii_uppercase())
    }).map(str::to_string)
}

/// 画面に出す分だけ残す。認可の URL とコードは一度きりの値なので、文面からは落とす。
fn tail(output: &str) -> Option<String> {
    let text: Vec<&str> = output.lines().map(str::trim).filter(|line| !line.is_empty() && !line.contains("https://") && find_code(line).is_none()).collect();
    let text = text.join("\n");
    let kept: String = text.chars().rev().take(600).collect::<Vec<_>>().into_iter().rev().collect();
    Some(kept).filter(|text| !text.is_empty())
}

fn drain(mut source: impl Read + Send + 'static, kept: Arc<Mutex<String>>) {
    std::thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        while let Ok(count) = source.read(&mut buffer) {
            if count == 0 {
                break;
            }
            let mut kept = kept.lock().unwrap_or_else(|e| e.into_inner());
            // 認可のページの URL とコードは、最初のほうに出る。溜めすぎない。
            if kept.len() < 64 * 1024 {
                kept.push_str(&plain(&String::from_utf8_lossy(&buffer[..count])));
            }
        }
    });
}

impl Logins {
    /// ログインを始める。すでに進行中なら、何もしない（ボタンの連打で CLI を重ねて起動しない）。
    pub fn start(&mut self, cli: &str) {
        if self.sessions.contains_key(cli) {
            return;
        }
        self.finished.remove(cli);
        let Some(program) = program_of(cli) else {
            return;
        };
        let mut command = Command::new(program);
        // CLI が別のプログラムを起動していることがある（Node の入口から本体を呼ぶ、など）。まとめて止められるよう、
        // 自分だけのプロセスグループで起動する。
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let spawned = command
            .args(login_args(cli))
            // ブラウザーを開こうとしても、URL を出すだけにさせる。
            .env("BROWSER", "echo")
            .env("GH_BROWSER", "echo")
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                let message = if error.kind() == std::io::ErrorKind::NotFound { format!("`{program}` was not found on this worker.") } else { error.to_string() };
                self.finished.insert(cli.to_string(), LoginProgress { cli: cli.to_string(), state: "failed".to_string(), url: None, code: None, wants_code: false, message: Some(message) });
                return;
            }
        };
        let output = Arc::new(Mutex::new(String::new()));
        if let Some(stdout) = child.stdout.take() {
            drain(stdout, output.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            drain(stderr, output.clone());
        }
        let mut stdin = child.stdin.take();
        if cli == "gh" {
            // GitHub CLI は、コードを見せたあと、Enter を待ってからブラウザーを開く。先に押しておく。
            if let Some(stdin) = stdin.as_mut() {
                let _ = stdin.write_all(b"\n");
                let _ = stdin.flush();
            }
        }
        let progress = LoginProgress {
            cli: cli.to_string(),
            state: "running".to_string(),
            url: None,
            code: None,
            // Claude Code は、認可のページが表示したコードを貼り付けさせることがある。
            wants_code: cli == "claude",
            message: None,
        };
        self.sessions.insert(cli.to_string(), Session { child, stdin, output, started: Instant::now(), progress });
    }

    /// 認可のページが表示したコードを、CLI に渡す。
    pub fn submit_code(&mut self, cli: &str, code: &str) {
        if let Some(stdin) = self.sessions.get_mut(cli).and_then(|session| session.stdin.as_mut()) {
            let _ = stdin.write_all(format!("{}\n", code.trim()).as_bytes());
            let _ = stdin.flush();
        }
    }

    pub fn cancel(&mut self, cli: &str) {
        if let Some(mut session) = self.sessions.remove(cli) {
            stop(&mut session.child);
            session.progress.state = "cancelled".to_string();
            session.progress.url = None;
            session.progress.code = None;
            self.finished.insert(cli.to_string(), session.progress);
        }
    }

    /// ログアウトする。進行中のログインがあれば、先に止める。
    pub fn logout(&mut self, cli: &str) {
        self.cancel(cli);
        self.finished.remove(cli);
        let Some(program) = program_of(cli) else {
            return;
        };
        let spawned = Command::new(program).args(logout_args(cli)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        if let Ok(mut child) = spawned {
            let started = Instant::now();
            while matches!(child.try_wait(), Ok(None)) {
                if started.elapsed() >= LOGOUT_TIMEOUT {
                    let _ = child.kill();
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.wait();
        }
    }

    /// 進行中のログインの様子を見直す。何か変わったら（URL が出た、終わった）`true`。
    /// 2 つめは、いま終わったログインがあるか（CLI の状態を調べ直すきっかけ）。
    pub fn refresh(&mut self) -> (bool, bool) {
        let (mut changed, mut ended) = (false, Vec::new());
        for (cli, session) in &mut self.sessions {
            let output = session.output.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let (url, code) = (find_url(&output), find_code(&output));
            if session.progress.url.is_none() && url.is_some() || session.progress.code.is_none() && code.is_some() {
                session.progress.url = session.progress.url.take().or(url);
                session.progress.code = session.progress.code.take().or(code);
                changed = true;
            }
            let state = match session.child.try_wait() {
                Ok(Some(status)) if status.success() => Some(("succeeded", None)),
                Ok(Some(_)) => Some(("failed", tail(&output))),
                Ok(None) if session.started.elapsed() >= LOGIN_TIMEOUT => {
                    stop(&mut session.child);
                    Some(("failed", Some("The authorization was not finished in time. Start again.".to_string())))
                }
                Ok(None) => None,
                Err(error) => Some(("failed", Some(error.to_string()))),
            };
            if let Some((state, message)) = state {
                session.progress.state = state.to_string();
                session.progress.message = message;
                // 一度きりの値は、終わったら持たない。
                session.progress.url = None;
                session.progress.code = None;
                ended.push(cli.clone());
            }
        }
        for cli in &ended {
            if let Some(session) = self.sessions.remove(cli) {
                self.finished.insert(cli.clone(), session.progress);
            }
        }
        (changed || !ended.is_empty(), !ended.is_empty())
    }

    /// 進行中のログインを、全部止める（このワーカーを止めるとき）。
    pub fn stop_all(&mut self) {
        for session in self.sessions.values_mut() {
            stop(&mut session.child);
        }
        self.sessions.clear();
    }

    /// 進行中か。
    pub fn busy(&self) -> bool {
        !self.sessions.is_empty()
    }

    /// サーバーに伝える、いまの様子。
    pub fn progress(&self) -> Vec<LoginProgress> {
        let mut all: Vec<LoginProgress> = self.sessions.values().map(|session| session.progress.clone()).chain(self.finished.values().cloned()).collect();
        all.sort_by(|a, b| a.cli.cmp(&b.cli));
        all
    }
}

impl Drop for Logins {
    fn drop(&mut self) {
        for session in self.sessions.values_mut() {
            stop(&mut session.child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_page_and_the_code_in_what_a_cli_prints() {
        let gh = "! First copy your one-time code: 1A2B-3C4D\nPress Enter to open https://github.com/login/device in your browser...";
        assert_eq!(find_url(gh).as_deref(), Some("https://github.com/login/device"));
        assert_eq!(find_code(gh).as_deref(), Some("1A2B-3C4D"));
        let codex = "Open this link:\n  https://auth.example.com/codex/device\nand enter the code ABCD-EFGH9.";
        assert_eq!(find_code(codex).as_deref(), Some("ABCD-EFGH9"));
        let claude = "Browser didn't open? Use the url below to sign in:\n\nhttps://claude.example/oauth/authorize?code=true&client_id=abc\n\nPaste code here if prompted >";
        assert_eq!(find_url(claude).as_deref(), Some("https://claude.example/oauth/authorize?code=true&client_id=abc"));
        assert_eq!(find_code(claude), None);
        // 色付けの制御文字は落とす。
        assert_eq!(plain("\u{1b}[1;32mok\u{1b}[0m done"), "ok done");
        // 画面に出す文面からは、一度きりの値を落とす。
        assert_eq!(tail(gh), None);
        assert_eq!(tail("error: device flow failed\nsee https://example.com/help").as_deref(), Some("error: device flow failed"));
    }

    #[test]
    fn a_cli_that_is_not_there_fails_at_once() {
        let mut logins = Logins::default();
        logins.start("nothing");
        assert_eq!(logins.progress(), []);
        assert!(!logins.busy());
    }
}
