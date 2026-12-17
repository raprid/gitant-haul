//! エージェントの CLI を動かして、最後の回答を受け取る。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::agentcfg::{AgentCommand, AnswerFormat};

type Result<T = ()> = std::result::Result<T, String>;

/// CLI の出力として読む量の上限。超えた分は捨てる。
const MAX_OUTPUT: usize = 1024 * 1024;

/// CLI の出力から、最後の回答（スレッドに投稿する本文）だけを取り出す。
pub fn final_answer(format: AnswerFormat, output: &str) -> Result<String> {
    let answer = match format {
        AnswerFormat::Text => output.trim().to_string(),
        AnswerFormat::ClaudeJson | AnswerFormat::ClaudeStream => {
            // 流れてくる形式では、`result` の行だけを見る（最初のものが、依頼への回答）。
            let line = match format {
                AnswerFormat::ClaudeStream => output.lines().find(|line| is_result_line(line)).unwrap_or(""),
                _ => output,
            };
            let value: serde_json::Value = serde_json::from_str(line)
                .map_err(|e| format!("the agent's output was not the JSON that was asked for: {e}"))?;
            let result = value.get("result").and_then(|result| result.as_str()).unwrap_or("").trim().to_string();
            if value.get("is_error").and_then(|flag| flag.as_bool()).unwrap_or(false) {
                // 回数や金額の上限に達した、API がエラーを返した、など。
                let kind = value.get("subtype").and_then(|kind| kind.as_str()).unwrap_or("error");
                return Err(if result.is_empty() {
                    format!("the agent stopped with an error ({kind})")
                } else {
                    format!("the agent stopped with an error ({kind}): {result}")
                });
            }
            result
        }
    };
    if answer.is_empty() {
        return Err("the agent returned an empty answer".to_string());
    }
    Ok(answer)
}

/// Claude Code の流れてくる出力で、回答を載せた行に必ず含まれる文字列。
const RESULT_MARK: &str = "\"type\":\"result\"";

/// Claude Code の流れてくる出力のうち、回答を載せた行か。
fn is_result_line(line: &str) -> bool {
    line.contains(RESULT_MARK)
        && serde_json::from_str::<serde_json::Value>(line)
            .is_ok_and(|value| value.get("type").and_then(|kind| kind.as_str()) == Some("result"))
}

/// エラーで終わった Claude Code の `result` の行から、止まった理由を読む。
fn stop_reason(line: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    let subtype = value.get("subtype").and_then(|subtype| subtype.as_str()).unwrap_or("");
    let said = value.get("result").and_then(|result| result.as_str()).unwrap_or("").trim();
    let reason = match subtype {
        "error_max_turns" => "Claude Code reached its turn limit (`--max-turns`) before it finished.".to_string(),
        "error_max_budget_usd" => "Claude Code reached its budget limit (`--max-budget-usd`) before it finished.".to_string(),
        "" | "success" if said.is_empty() => return None,
        "" | "success" => String::new(),
        other => format!("Claude Code stopped: {other}."),
    };
    let said: String = said.chars().take(500).collect();
    Some([reason, said].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n"))
}

/// 回答が出てから、CLI が自分で終わるのを待つ時間。過ぎたら止める。
const AFTER_ANSWER: Duration = Duration::from_secs(5);

/// あるプロセスの子孫を、(PID, 起動時刻) の組で返す。
///
/// エージェントが起動したサーバーなどは、CLI とは別のプロセスグループで動くので、グループごと
/// 止めても残る。後で止められるよう、動いている間に覚えておく。起動時刻は、PID が別のプロセスに
/// 使い回されていないかを確かめるためのもの。
fn descendants(root: u32) -> Vec<(u32, String)> {
    let Ok(out) = Command::new("ps").args(["-eo", "pid=,ppid=,lstart="]).output() else {
        return Vec::new();
    };
    let rows: Vec<(u32, u32, String)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let (pid, parent) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
            Some((pid, parent, parts.collect::<Vec<_>>().join(" ")))
        })
        .collect();
    let mut found: Vec<(u32, String)> = Vec::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        for (pid, _, started) in rows.iter().filter(|(_, of, _)| *of == parent) {
            if !found.iter().any(|(seen, _)| seen == pid) {
                found.push((*pid, started.clone()));
                frontier.push(*pid);
            }
        }
    }
    found
}

/// 覚えておいたプロセスのうち、まだ動いているものを止める。
fn stop_leftovers(seen: &[(u32, String)]) {
    if seen.is_empty() {
        return;
    }
    let Ok(out) = Command::new("ps").args(["-eo", "pid=,lstart="]).output() else {
        return;
    };
    let alive: Vec<u32> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, started) = line.trim().split_once(char::is_whitespace)?;
            let started = started.split_whitespace().collect::<Vec<_>>().join(" ");
            let pid: u32 = pid.parse().ok()?;
            seen.iter().any(|(known, at)| *known == pid && *at == started).then_some(pid)
        })
        .collect();
    if alive.is_empty() {
        return;
    }
    eprintln!("cleanup:   stopping {} process(es) the agent left running", alive.len());
    #[cfg(unix)]
    for signal in [libc::SIGTERM, libc::SIGKILL] {
        for pid in &alive {
            // SAFETY: このジョブのエージェントが起動したと確かめたプロセスに、シグナルを送るだけ。
            unsafe {
                libc::kill(*pid as i32, signal);
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// 流れてくる形式の出力で、1行として覚えておく長さの上限。回答の行は、これよりずっと短い。
const MAX_STREAM_LINE: usize = 512 * 1024;

/// 出力を最後まで読む（上限を超えた分は読み捨てる）。
///
/// `only` があれば、その文字列を含む行だけを残す。Claude Code の流れてくる形式では、エージェントが
/// 読んだファイルや画像の中身も1行ずつ流れてくる（画像1枚で数百 KB）。全部を残すと上限に達して、
/// 最後に出る回答の行が捨てられてしまうので、回答の行だけを残す。
fn drain(
    mut source: impl Read + Send + 'static,
    kept: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    only: Option<&'static str>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let keep = |bytes: &[u8]| {
            let mut kept = kept.lock().unwrap_or_else(|e| e.into_inner());
            let room = MAX_OUTPUT.saturating_sub(kept.len());
            kept.extend_from_slice(&bytes[..bytes.len().min(room)]);
        };
        let mut buffer = [0u8; 8192];
        // 読みかけの行と、その行が長すぎて捨てている最中か。
        let (mut line, mut skipping) = (Vec::new(), false);
        while let Ok(count) = source.read(&mut buffer) {
            if count == 0 {
                break;
            }
            let Some(marker) = only else {
                keep(&buffer[..count]);
                continue;
            };
            for &byte in &buffer[..count] {
                if byte != b'\n' {
                    if !skipping {
                        line.push(byte);
                        skipping = line.len() > MAX_STREAM_LINE;
                    }
                    continue;
                }
                if !skipping && String::from_utf8_lossy(&line).contains(marker) {
                    line.push(b'\n');
                    keep(&line);
                }
                line.clear();
                skipping = false;
            }
        }
        // 改行で終わっていない最後の行。
        if let Some(marker) = only {
            if !skipping && String::from_utf8_lossy(&line).contains(marker) {
                keep(&line);
            }
        }
    })
}

/// CLI を `directory` で実行し、標準入力に質問文を渡して、標準出力（回答）を返す。
///
/// `identity`（名前, メールアドレス）があれば、その CLI が作るコミットの作者と、コミットした人にする。
/// 1回の依頼でエージェントに見せる添付画像の数の上限。超えた分は、新しいものを優先して残す。
const MAX_ATTACHED_IMAGES: usize = 20;

/// 質問文の中で参照されている添付画像（`/-/uploads/<名前>`）を、エージェントが開ける形にして実行する。
///
/// 画像は、この実行だけの置き場に写しを作り、質問文の最後にその場所を書き足す。既定の呼び出し方なら、
/// Claude Code にはその置き場を読める場所として渡し（`--add-dir`）、Codex には画像そのものを
/// 質問に添える（`-i`）。自分で書いたコマンドには何も足さないが、場所は質問文で伝わる。
/// 写しにするのは、元の画像を書き換えさせないためと、ほかの画像を見せないため。終わったら消す。
pub fn run_agent(
    home: &Path,
    agent: &AgentCommand,
    directory: &Path,
    prompt: &str,
    identity: Option<(&str, &str)>,
) -> Result<String> {
    let Some((agent, prompt, attached)) = attach_images(home, agent, prompt) else {
        return execute(agent, directory, prompt, identity);
    };
    let output = execute(&agent, directory, &prompt, identity);
    let _ = std::fs::remove_dir_all(&attached);
    output
}

/// 添付画像があれば、(画像を渡すようにしたコマンド, 場所を書き足した質問文, 写しの置き場) を返す。
fn attach_images(home: &Path, agent: &AgentCommand, prompt: &str) -> Option<(AgentCommand, String, PathBuf)> {
    let data_dir = home;
    // サーバーから取ってきた画像の置き場（[`uploads_dir`]）。
    let uploads = uploads_dir(home);
    let mut names: Vec<String> =
        referenced_uploads(prompt).into_iter().filter(|name| uploads.join(name).is_file()).collect();
    if names.is_empty() {
        return None;
    }
    // 質問文は古いコメントから並ぶので、後ろにあるものほど新しい。
    let skipped = names.len().saturating_sub(MAX_ATTACHED_IMAGES);
    names.drain(..skipped);
    let target = data_dir.join("agents").join("attachments").join(format!("run-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&target);
    if let Err(error) = std::fs::create_dir_all(&target) {
        eprintln!("images:    not attached: {}: {error}", target.display());
        return None;
    }
    let mut copied = Vec::new();
    for name in &names {
        match std::fs::copy(uploads.join(name), target.join(name)) {
            Ok(_) => copied.push((name.as_str(), target.join(name))),
            Err(error) => eprintln!("images:    {name} not attached: {error}"),
        }
    }
    if copied.is_empty() {
        let _ = std::fs::remove_dir_all(&target);
        return None;
    }
    eprintln!("images:    {} attached from {}", copied.len(), target.display());

    let mut agent = agent.clone();
    let program = Path::new(&agent.command[0]).file_name().and_then(|name| name.to_str()).unwrap_or("").to_string();
    let passed = match program.as_str() {
        "claude" => {
            agent.command.extend(["--add-dir".to_string(), target.display().to_string()]);
            "Open the ones that matter for your task with your file-reading tool (it shows you the picture); that \
             directory is readable for you."
        }
        "codex" if agent.command.get(1).is_some_and(|word| word == "exec") => {
            // `-i` は続く語をいくつでも取るので、別のオプションの前に入れる。
            let images: Vec<String> = copied.iter().flat_map(|(_, path)| ["-i".to_string(), path.display().to_string()]).collect();
            agent.command.splice(2..2, images);
            "They are also attached to this message, in the order listed."
        }
        _ => "Open the ones that matter for your task, if you can view image files.",
    };
    let mut text = prompt.to_string();
    text.push_str(
        "\n# Attached images\n\n\
         The text above refers to images by URLs that start with `/-/uploads/`. Copies of them are on this computer:\n\n",
    );
    for (name, path) in &copied {
        text.push_str(&format!("- `/-/uploads/{name}` is `{}`\n", path.display()));
    }
    if skipped > 0 {
        text.push_str(&format!("\n({skipped} older image(s) are not included.)\n"));
    }
    text.push_str(&format!("\n{passed} Do not change or copy them elsewhere.\n"));
    Some((agent, text, target))
}

fn execute(agent: &AgentCommand, directory: &Path, prompt: &str, identity: Option<(&str, &str)>) -> Result<String> {
    let program = &agent.command[0];
    let mut command = Command::new(program);
    if let Some((name, email)) = identity {
        command
            .env("GIT_AUTHOR_NAME", name)
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_COMMITTER_NAME", name)
            .env("GIT_COMMITTER_EMAIL", email);
    }
    let mut child = command
        .args(&agent.command[1..])
        .current_dir(directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start `{program}`: {e}"))?;

    // 入力と出力を別々のスレッドで扱う（片方が詰まって互いに待ち続けるのを避ける）。
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let input = prompt.to_string();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let shared = || std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (out, err) = (shared(), shared());
    // 流れてくる形式では、回答の行（`result`）しか使わない。
    let only = (agent.format == AnswerFormat::ClaudeStream).then_some(RESULT_MARK);
    let stdout = drain(child.stdout.take().expect("stdout is piped"), out.clone(), only);
    let stderr = drain(child.stderr.take().expect("stderr is piped"), err.clone(), None);
    let text = |kept: &std::sync::Arc<std::sync::Mutex<Vec<u8>>>| {
        String::from_utf8_lossy(&kept.lock().unwrap_or_else(|e| e.into_inner())).trim().to_string()
    };

    let deadline = Instant::now() + Duration::from_secs(agent.timeout_secs);
    // エージェントが起動したプロセス。終わったあとに残っていたら止める。
    let mut started: Vec<(u32, String)> = Vec::new();
    let mut looked = Instant::now() - Duration::from_secs(60);
    // 回答が出た時刻（流れてくる形式のときだけ分かる）。
    let mut answered: Option<Instant> = None;
    let status = loop {
        if looked.elapsed() >= Duration::from_secs(2) {
            for process in descendants(child.id()) {
                if !started.contains(&process) {
                    started.push(process);
                }
            }
            looked = Instant::now();
        }
        if answered.is_none() && agent.format == AnswerFormat::ClaudeStream && text(&out).lines().any(is_result_line) {
            answered = Some(Instant::now());
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            // 回答は出たのに終わらない。起動したままの処理（サーバーなど）の終了を待っている。
            // 回答は受け取れているので、止めて先へ進む。
            Ok(None) if answered.is_some_and(|at| at.elapsed() >= AFTER_ANSWER) => {
                eprintln!("cleanup:   the agent answered but did not exit; stopping it");
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                stop_leftovers(&started);
                return Err(format!("`{program}` did not finish within {} seconds and was stopped", agent.timeout_secs));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                stop_leftovers(&started);
                return Err(format!("waiting for `{program}`: {e}"));
            }
        }
    };
    stop_leftovers(&started);
    let _ = writer.join();
    // 止めたプロセスの出力が閉じるのを待つ。孫が出力を握ったままでも、ここでは待ち続けない。
    for reader in [stdout, stderr] {
        let waited = Instant::now();
        while !reader.is_finished() && waited.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let (answer, errors) = (text(&out), text(&err));
    let Some(status) = status else {
        return Ok(answer);
    };

    if !status.success() {
        // 理由は末尾にあることが多いので、最後の数行だけ残す。
        let lines: Vec<&str> = errors.lines().collect();
        let mut tail = lines[lines.len().saturating_sub(5)..].join("\n");
        // Claude Code は、上限に達したときなどの理由を、エラー出力ではなく最後の `result` の行に書く。
        if agent.format == AnswerFormat::ClaudeStream {
            if let Some(reason) = answer.lines().rev().find(|line| is_result_line(line)).and_then(stop_reason) {
                tail = if tail.is_empty() { reason } else { format!("{reason}\n{tail}") };
            }
        }
        return Err(format!("`{program}` exited with {status}{}", if tail.is_empty() { String::new() } else { format!(":\n{tail}") }));
    }
    Ok(answer)
}

/// サーバーから取ってきた添付画像の置き場。
pub fn uploads_dir(home: &Path) -> PathBuf {
    home.join("uploads")
}

const UPLOAD_MARK: &str = "/-/uploads/";

/// 添付画像の名前として正しいか（32 桁の 16 進数と、画像の拡張子）。
fn valid_upload(name: &str) -> bool {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    stem.len() == 32 && stem.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) && matches!(extension, "png" | "jpg" | "gif" | "webp")
}

/// 文の中で参照されている添付画像の名前を、出てきた順に重複なく。
pub fn referenced_uploads(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (at, _) in text.match_indices(UPLOAD_MARK) {
        let rest = &text[at + UPLOAD_MARK.len()..];
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.')).unwrap_or(rest.len());
        let name = rest[..end].trim_end_matches('.');
        if valid_upload(name) && !names.iter().any(|seen| seen == name) {
            names.push(name.to_string());
        }
    }
    names
}
