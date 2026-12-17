//! エージェントの CLI の呼び出し方。
//!
//! サーバーの設定ファイルにコマンドが書かれていれば、それを使う。無ければ、ここにある既定の呼び出し方を使う。
//! 既定の Claude Code の呼び出しは、このワーカーの置き場（`<home>/agents/claude/`）にある設定ファイルで
//! 権限を決める。

use std::path::{Path, PathBuf};

use crate::protocol::JobSpec;

/// エージェント1つ分の、CLI の呼び出し方。
#[derive(Debug, Clone, PartialEq)]
pub struct AgentCommand {
    /// 実行するプログラムと引数。質問文は標準入力から渡す。
    pub command: Vec<String>,
    /// これより長くかかったら打ち切る。
    pub timeout_secs: u64,
    /// CLI の出力から、最後の回答をどう取り出すか。
    pub format: AnswerFormat,
}

/// CLI の出力の形。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnswerFormat {
    /// 標準出力の全体が回答（Codex の `exec` は、最後の回答だけを標準出力に出す）。
    Text,
    /// Claude Code の `--output-format json`。`result` が最後の回答。
    ClaudeJson,
    /// Claude Code の `--output-format stream-json`。途中経過が1行ずつ流れ、`result` の行が回答。
    /// 回答が出た時点で受け取れるので、CLI が後始末（起動したままの処理の終了待ち）で終わらなくても、
    /// 回答を失わない。
    ClaudeStream,
}

impl AnswerFormat {
    pub fn parse(name: &str) -> Option<AnswerFormat> {
        match name {
            "text" => Some(AnswerFormat::Text),
            "claude-json" => Some(AnswerFormat::ClaudeJson),
            "claude-stream" => Some(AnswerFormat::ClaudeStream),
            _ => None,
        }
    }
}

/// 設定が無いときの呼び出し方。対話なしで1回だけ動き、確認を求めない。
///
/// エージェントは読むだけ: ファイルを書き換える道具を渡さない。コマンドは動かせる（ビルドやテスト、`git diff`）。
/// Web の検索は使える。リポジトリに入っている設定ファイルは読まない。
fn default_agent_command(name: &str, data_dir: &Path) -> Option<Vec<String>> {
    let words: Vec<String> = match name {
        "claude" => {
            let settings = claude_settings_path(data_dir).display().to_string();
            [
                "claude", "-p",
                // モデルは系統の名前で渡す（Claude Code が最新版にする）。サーバーが指定してくれば差し替える。
                "--model", crate::models::default_family("claude").unwrap_or("sonnet"), "--effort", crate::models::EFFORT,
                // リポジトリ内の設定や .mcp.json は読ませず、権限はワークスペースの外に置いた設定で決める。
                "--setting-sources", "user", "--settings", &settings, "--strict-mcp-config",
                // 許可していない操作は、確認を待たずに拒否する。
                "--permission-mode", "dontAsk", "--permission-prompts", "none",
                "--tools", "Bash,Read,Glob,Grep,WebSearch,WebFetch",
                "--no-session-persistence",
                // 回答が出た時点で受け取れる形で出力させる（`--verbose` は、この形式に必要）。
                "--output-format", "stream-json", "--verbose",
                "--max-turns", "40", "--max-budget-usd", "5",
            ]
            .iter()
            .map(|word| word.to_string())
            .collect()
        }
        // `-` は「質問文を標準入力から読む」。
        "codex" => {
            let mut words: Vec<String> = ["codex", "exec", "-s"].iter().map(|word| word.to_string()).collect();
            // サンドボックスを切ってあるとき（コンテナの中）は、Codex の囲いも使わない。
            words.push(if sandboxed() { "read-only" } else { "danger-full-access" }.to_string());
            words.extend(["-c", "approval_policy=\"never\""].map(String::from));
            // 既定の系統の、最新のモデル。サーバーが指定してくれば差し替える。
            let family = crate::models::default_family("codex").unwrap_or("luna");
            words.extend(["-m".to_string(), crate::models::resolve(data_dir, "codex", family)]);
            words.extend(["-c".to_string(), format!("model_reasoning_effort={:?}", crate::models::EFFORT)]);
            words.extend(["-c", "sandbox_workspace_write.network_access=false"].map(String::from));
            words.extend(["-c", "web_search=\"live\"", "--ephemeral", "--ignore-rules", "--color", "never", "-"].map(String::from));
            words
        }
        _ => return None,
    };
    Some(words)
}

/// Claude Code に `--settings` で渡す設定ファイルの場所。
pub fn claude_settings_path(data_dir: &Path) -> PathBuf {
    // サンドボックスを切ったとき（コンテナの中）は、許可の中身が違うので、別のファイルにする。
    let mode = if sandboxed() { "" } else { ".container" };
    data_dir.join("agents").join("claude").join(format!("ask{mode}.json"))
}

/// Claude Code 用の設定ファイルの、既定の中身。
fn claude_settings(data_dir: &Path) -> String {
    let secrets = ["~/.ssh", "~/.aws", "~/.gnupg"];
    let mut allow = vec!["Read", "Glob", "Grep", "WebSearch", "WebFetch(domain:*)", "Bash(curl *)"];
    if !sandboxed() {
        // サンドボックスの中なら、コマンドは自動で許可される。切ってあるとき（コンテナそのものが囲い）は、
        // ここで許可しないと、ビルドもテストも `git diff` も動かせない。
        allow.push("Bash");
    }
    // 書き換えさせない。道具を渡さず、コマンド経由の書き込みもサンドボックスで止める。
    let deny = ["Read(~/.ssh/**)", "Read(~/.aws/**)", "Read(~/.gnupg/**)", "Read(**/.env)", "Read(**/.env.*)", "Edit", "Write", "NotebookEdit"];
    let workspaces = data_dir.join("workspaces").display().to_string();
    let settings = serde_json::json!({
        "permissions": {
            "defaultMode": "dontAsk",
            "allow": allow,
            "deny": deny,
            "blockReadsOutsideWorkingDirectories": true,
            "blockWritesOutsideWorkingDirectories": true
        },
        "sandbox": {
            "enabled": sandboxed(),
            "failIfUnavailable": sandboxed(),
            "allowUnsandboxedCommands": false,
            "autoAllowBashIfSandboxed": true,
            "filesystem": { "denyRead": secrets, "denyWrite": [workspaces] },
            "network": { "allowedDomains": [], "allowLocalBinding": true }
        }
    });
    serde_json::to_string_pretty(&settings).unwrap_or_default() + "\n"
}

/// エージェント用の設定ファイルを、まだ無ければ既定の内容で作る。作ったファイルを返す。
/// 既にあるファイルには触らない（手で調整した内容を上書きしない）。
pub fn install_agent_settings(data_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let path = claude_settings_path(data_dir);
    if path.exists() {
        return Ok(Vec::new());
    }
    let directory = data_dir.join("agents").join("claude");
    std::fs::create_dir_all(&directory).map_err(|e| format!("{}: {e}", directory.display()))?;
    std::fs::write(&path, claude_settings(data_dir)).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(vec![path])
}

/// OS のサンドボックスを使うか。コンテナの中では使えないことがあるので、環境変数で切れるようにしてある
/// （`GITANT_WORKER_SANDBOX=off`）。切ったときは、コンテナそのものが囲いになる。
pub fn sandboxed() -> bool {
    !std::env::var("GITANT_WORKER_SANDBOX").is_ok_and(|value| matches!(value.trim(), "off" | "0" | "false" | "no"))
}

/// このジョブで使う呼び出し方。
pub fn command_for(home: &Path, spec: &JobSpec) -> Result<AgentCommand, String> {
    let own = spec.run.command.clone().filter(|command| command.first().is_some_and(|program| !program.is_empty()));
    // コマンドを自分で書いたら出力は素のテキストとして読む。既定の claude は、流れてくる JSON で出す。
    let default_format = match (spec.agent.as_str(), &own) {
        ("claude", None) => AnswerFormat::ClaudeStream,
        _ => AnswerFormat::Text,
    };
    let mut command = own.or_else(|| default_agent_command(&spec.agent, home)).ok_or_else(|| {
        format!(
            "no command is configured for '{}'. Add one to the server's config.toml:\n[agents.{}]\ncommand = [\"program\", \"arg\"]",
            spec.agent, spec.agent
        )
    })?;
    // モデル: サーバーが指定してくればそれ、無ければそのエージェントの既定。どちらも系統の最新版。
    if let Some(family) = spec.model.as_deref().or(crate::models::default_family(&spec.agent)) {
        crate::models::apply(&mut command, &crate::models::resolve(home, &spec.agent, family));
    }
    Ok(AgentCommand {
        command,
        timeout_secs: spec.run.timeout_secs.max(1),
        format: spec.run.format.as_deref().and_then(AnswerFormat::parse).unwrap_or(default_format),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{AnswerShape, LocalNotes, RunSpec, Work};

    fn spec(agent: &str, kind: &str, command: Option<Vec<String>>) -> JobSpec {
        JobSpec {
            queue: "agent".to_string(),
            id: 1,
            kind: kind.to_string(),
            agent: agent.to_string(),
            display_name: agent.to_string(),
            model: None,
            token: String::new(),
            run: RunSpec { command, timeout_secs: 60, format: None },
            repo: None,
            branch: "main".to_string(),
            on_branch: false,
            target: None,
            on_issue: true,
            reference: "#1".to_string(),
            thread: 1,
            work: Work::Read,
            prompt: String::new(),
            notes: LocalNotes::default(),
            answer: AnswerShape::Text { cut: 100 },
            setup: None,
        }
    }

    fn has(command: &AgentCommand, word: &str) -> bool {
        command.command.iter().any(|w| w == word)
    }

    #[test]
    fn the_built_in_commands_only_read() {
        let home = Path::new("/tmp/gitant-worker-test-home");
        let ask = command_for(home, &spec("claude", "ask", None)).unwrap();
        // 書き換える道具を渡さない。ターン数と予算に上限がある。
        assert!(has(&ask, "Bash,Read,Glob,Grep,WebSearch,WebFetch") && has(&ask, "--max-turns"));
        assert!(has(&ask, &claude_settings_path(home).display().to_string()));
        assert_eq!(ask.format, AnswerFormat::ClaudeStream);
        // 環境づくりのスクリプトの提案も、同じ呼び出し方。
        assert_eq!(command_for(home, &spec("claude", "setup propose", None)).unwrap(), ask);
        // サーバーがモデルを指定してきたら、差し替える。
        let mut fable = spec("claude", "ask", None);
        fable.model = Some("fable".to_string());
        assert!(command_for(home, &fable).unwrap().command.windows(2).any(|pair| pair == ["--model", "fable"]));
        let codex = command_for(home, &spec("codex", "ask", None)).unwrap();
        assert!(has(&codex, "exec") && codex.format == AnswerFormat::Text);
    }

    #[test]
    fn a_command_from_the_server_replaces_the_built_in_one() {
        let home = Path::new("/tmp/gitant-worker-test-home");
        let own = command_for(home, &spec("claude", "ask", Some(vec!["mine".to_string(), "--flag".to_string()]))).unwrap();
        assert_eq!((own.command.as_slice(), own.format, own.timeout_secs), (&["mine".to_string(), "--flag".to_string()][..], AnswerFormat::Text, 60));
        // 既定の呼び出し方が無いエージェントは、コマンドが無ければ動かせない。
        assert!(command_for(home, &spec("local", "ask", None)).unwrap_err().contains("no command is configured"));
        let mut stream = spec("local", "ask", Some(vec!["ollama".to_string()]));
        stream.run.format = Some("claude-json".to_string());
        assert_eq!(command_for(home, &stream).unwrap().format, AnswerFormat::ClaudeJson);
    }

    #[test]
    fn agent_settings_are_installed_once_and_never_overwritten() {
        let home = std::env::temp_dir().join(format!("gitant-worker-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let created = install_agent_settings(&home).unwrap();
        assert_eq!(created, [claude_settings_path(&home)]);
        let path = claude_settings_path(&home);
        std::fs::write(&path, "{\"mine\": true}").unwrap();
        // 2 回目は何も作らず、手で書いた内容もそのまま。
        assert_eq!(install_agent_settings(&home).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"mine\": true}");
        std::fs::remove_dir_all(&home).unwrap();
    }
}
