use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

use serde::Deserialize;


pub const DEFAULT_PORT: u16 = 7300;
pub const DEFAULT_NICKNAME: &str = "Me";

/// 実行時設定。優先順位は CLI 引数 > `<data_dir>/config.toml` > 既定値。
#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub port: u16,
    /// 待ち受けるアドレス。ふつうは loopback（`127.0.0.1`）。コンテナの中のワーカーが、ホストの loopback に
    /// 届かない環境（Linux の Docker）では、コンテナから見えるアドレス（Docker のブリッジなど）にする。
    /// loopback 以外から来た要求は、トークンを持つワーカーのものだけを通す。
    pub bind: std::net::IpAddr,
    /// 画面に出す自分の呼び名。使うのは1人なので、過去の投稿も含めて常に今の値で表示する。
    pub nickname: String,
    /// 投稿の作者として記録する名前。gitant が作るコミットの作者名にも使う。
    pub user_name: String,
    /// gitant が作るコミット（マージコミットなど）に使うメールアドレス。
    pub user_email: String,
    /// review の Changes タブ（差分全体を1ページで出す）を表示するか。大きな review ではメモリを
    /// 食うので、既定では出さない。動いているサーバーでは設定画面から切り替えられる
    /// （いまの値は `AppState::show_changes`）。
    pub show_changes_tab: bool,
    /// 設定ファイルの `[agents.<名前>]`。ワーカーに渡す形は [`Config::agent_run`] で得る。
    agents: HashMap<String, AgentFile>,
}

/// エージェントの呼び出し方のうち、サーバーの設定ファイルから決まる分。ワーカーに渡す。
#[derive(Debug, Clone, PartialEq)]
pub struct AgentRun {
    /// 設定ファイルに書かれたコマンド。無ければ、ワーカーが既定の呼び出し方を使う。
    pub command: Option<Vec<String>>,
    pub timeout_secs: u64,
    /// 設定ファイルに書かれた出力の形（"text" など）。
    pub format: Option<String>,
    pub max_output_tokens: usize,
    pub cut_output_tokens: usize,
}

pub const DEFAULT_MAX_OUTPUT_TOKENS: usize = 600;
/// 回答を切る長さの既定値は、目安のこの倍数。
const CUT_FACTOR: usize = 4;

/// 設定ファイルの `[agents.<名前>]` に書ける項目。
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentFile {
    /// エージェントを呼ぶコマンド。
    command: Option<Vec<String>>,
    /// 質問のときのコマンド。`command` より優先される。
    ask_command: Option<Vec<String>>,
    timeout_secs: Option<u64>,
    /// 前は、修正・承認・却下・レビュー・issue からの実装のための項目だった。いまは質問だけなので使わない。
    /// 古い設定ファイルを読めるよう、受け付けて、使わない。
    #[allow(dead_code)]
    fix_command: Option<Vec<String>>,
    #[allow(dead_code)]
    approve_command: Option<Vec<String>>,
    #[allow(dead_code)]
    reject_command: Option<Vec<String>>,
    #[allow(dead_code)]
    review_command: Option<Vec<String>>,
    #[allow(dead_code)]
    review_timeout_secs: Option<u64>,
    #[allow(dead_code)]
    exec_timeout_secs: Option<u64>,
    /// "text" / "claude-json" / "claude-stream"
    format: Option<String>,
    max_output_tokens: Option<usize>,
    /// 省略時は `max_output_tokens` の 4 倍。
    cut_output_tokens: Option<usize>,
}

pub const DEFAULT_AGENT_TIMEOUT_SECS: u64 = 600;
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    port: Option<u16>,
    bind: Option<String>,
    nickname: Option<String>,
    user_name: Option<String>,
    user_email: Option<String>,
    /// 前は、同時に動かすジョブの数だった。いまはワーカーごとに決める（`GITANT_WORKER_JOBS`）。古い設定ファイルを
    /// 読めるよう、受け付けて、使わない。
    #[allow(dead_code)]
    max_agent_jobs: Option<usize>,
    show_changes_tab: Option<bool>,
    #[serde(default)]
    agents: HashMap<String, AgentFile>,
}

impl Config {
    pub fn load(data_dir: Option<PathBuf>, port: Option<u16>) -> Result<Self, String> {
        let data_dir = match data_dir {
            Some(dir) => dir,
            None => default_data_dir()?,
        };
        // git http-backend に絶対パスで渡すため、作成したうえで正規化する。
        std::fs::create_dir_all(&data_dir).map_err(|e| format!("{}: {e}", data_dir.display()))?;
        let data_dir = data_dir.canonicalize().map_err(|e| format!("{}: {e}", data_dir.display()))?;
        let path = data_dir.join("config.toml");
        let file = match std::fs::read_to_string(&path) {
            Ok(text) => parse_file(&text).map_err(|e| format!("{}: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileConfig::default(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let user_name = file
            .user_name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(default_user_name);
        let user_email = file
            .user_email
            .filter(|email| !email.trim().is_empty())
            .or_else(|| git_config("user.email"))
            .unwrap_or_else(|| "gitant@localhost".to_string());
        let nickname = file
            .nickname
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| DEFAULT_NICKNAME.to_string());
        Ok(Config {
            data_dir,
            nickname,
            port: port.or(file.port).unwrap_or(DEFAULT_PORT),
            bind: match file.bind.as_deref().map(str::trim).filter(|bind| !bind.is_empty()) {
                Some(bind) => bind.parse().map_err(|_| format!("{}: `bind` must be an IP address, such as \"127.0.0.1\" or \"172.17.0.1\"", path.display()))?,
                None => std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            },
            user_name,
            user_email,
            show_changes_tab: file.show_changes_tab.unwrap_or(false),
            agents: file.agents,
        })
    }

    /// `name` のエージェントの、設定ファイルから決まる呼び出し方。コマンドが書かれていなければ、
    /// `command` は `None`（ワーカーが、自分の既定の呼び出し方を使う）。
    pub fn agent_run(&self, name: &str) -> AgentRun {
        let file = self.agents.get(name);
        let command = file
            .and_then(|agent| agent.ask_command.as_ref().or(agent.command.as_ref()))
            .filter(|command| command.first().is_some_and(|program| !program.is_empty()))
            .cloned();
        let max_output_tokens = file.and_then(|agent| agent.max_output_tokens).unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS).max(1);
        AgentRun {
            command,
            timeout_secs: file.and_then(|agent| agent.timeout_secs).unwrap_or(DEFAULT_AGENT_TIMEOUT_SECS).max(1),
            format: file.and_then(|agent| agent.format.clone()).filter(|name| matches!(name.as_str(), "text" | "claude-json" | "claude-stream")),
            max_output_tokens,
            cut_output_tokens: file
                .and_then(|agent| agent.cut_output_tokens)
                .unwrap_or(max_output_tokens.saturating_mul(CUT_FACTOR))
                .max(max_output_tokens),
        }
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("gitant.db")
    }

    pub fn repos_dir(&self) -> PathBuf {
        self.data_dir.join("repos")
    }
}

/// サーバーが待ち受けているはずのポート。コマンドラインがつなぎ先を決めるのに使う。
/// [`Config::load`] と違い、ディレクトリを作らず、git の設定も調べない。
pub fn port(data_dir: Option<PathBuf>) -> Result<u16, String> {
    let data_dir = match data_dir {
        Some(dir) => dir,
        None => default_data_dir()?,
    };
    let path = data_dir.join("config.toml");
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let file = parse_file(&text).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(file.port.unwrap_or(DEFAULT_PORT))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DEFAULT_PORT),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// 設定ファイルに書ける項目。
pub const KEYS: [&str; 5] = ["port", "nickname", "user_name", "user_email", "show_changes_tab"];

/// 設定ファイルの `key` を書き換える（無ければ足す）。ほかの行やコメントはそのまま残す。
/// 書いたファイルのパスを返す。
pub fn set(data_dir: Option<PathBuf>, key: &str, value: &str) -> Result<PathBuf, String> {
    let data_dir = match data_dir {
        Some(dir) => dir,
        None => default_data_dir()?,
    };
    std::fs::create_dir_all(&data_dir).map_err(|e| format!("{}: {e}", data_dir.display()))?;
    let path = data_dir.join("config.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let updated = set_in_text(&text, key, value)?;
    std::fs::write(&path, updated).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

fn set_in_text(text: &str, key: &str, value: &str) -> Result<String, String> {
    if !KEYS.contains(&key) {
        return Err(format!("unknown setting '{key}': use {}", KEYS.join(", ")));
    }
    let literal = if key == "port" {
        let port: u16 = value.parse().map_err(|_| format!("'{value}' is not a port number (1-65535)"))?;
        if port == 0 {
            return Err("the port must not be 0".to_string());
        }
        port.to_string()
    } else if key == "show_changes_tab" {
        match value {
            "true" | "false" => value.to_string(),
            _ => return Err(format!("'{value}' is not true or false")),
        }
    } else {
        // TOML の文字列として正しく引用する。
        toml::Value::String(value.to_string()).to_string()
    };
    let line = format!("{key} = {literal}");
    let is_this_key = |candidate: &str| {
        candidate
            .trim_start()
            .strip_prefix(key)
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    };
    let mut replaced = false;
    let mut out: Vec<String> = text
        .lines()
        .map(|existing| {
            if !replaced && is_this_key(existing) {
                replaced = true;
                line.clone()
            } else {
                existing.to_string()
            }
        })
        .collect();
    if !replaced {
        // 末尾に足すと `[agents.claude]` などのテーブルの中の項目になってしまうので、その手前に入れる。
        let first_table = out.iter().position(|existing| existing.trim_start().starts_with('['));
        out.insert(first_table.unwrap_or(out.len()), line);
    }
    let updated = out.join("\n") + "\n";
    // 書く前に、結果が設定ファイルとして読めることを確かめる。
    parse_file(&updated).map_err(|e| format!("the result would not be a valid config file: {e}"))?;
    Ok(updated)
}

fn parse_file(text: &str) -> Result<FileConfig, toml::de::Error> {
    toml::from_str(text)
}

fn default_data_dir() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".gitant"))
        .ok_or_else(|| "HOME is not set; pass --data-dir".to_string())
}

fn git_config(key: &str) -> Option<String> {
    Command::new("git")
        .args(["config", "--global", key])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|value| !value.is_empty())
}

/// `git config user.name` → `$USER` → "me" の順で決める。
fn default_user_name() -> String {
    git_config("user.name")
        .or_else(|| std::env::var("USER").ok().filter(|u| !u.is_empty()))
        .unwrap_or_else(|| "me".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_keys() {
        let file = parse_file("port = 8123\nuser_name = \"ant\"\nuser_email = \"ant@example.com\"\n").unwrap();
        assert_eq!(file.user_email.as_deref(), Some("ant@example.com"));
        assert_eq!(file.port, Some(8123));
        assert_eq!(file.user_name.as_deref(), Some("ant"));
    }

    #[test]
    fn setting_a_key_keeps_the_rest_of_the_file() {
        let before = "# my settings\nport = 7300   # default\nuser_name = \"ant\"\n";
        let after = set_in_text(before, "port", "7400").unwrap();
        assert_eq!(after, "# my settings\nport = 7400\nuser_name = \"ant\"\n");

        let added = set_in_text(&after, "nickname", "An \"ant\"").unwrap();
        // 引用符を含む値も、TOML として正しく書かれて元どおりに読める（書き方は toml クレートに任せる）。
        assert!(added.starts_with(&after), "{added}");
        assert_eq!(parse_file(&added).unwrap().nickname.as_deref(), Some("An \"ant\""));

        assert_eq!(set_in_text("", "nickname", "Ant").unwrap(), "nickname = \"Ant\"\n");
    }

    #[test]
    fn setting_rejects_unknown_keys_and_bad_ports() {
        assert!(set_in_text("", "prot", "1").is_err());
        assert!(set_in_text("", "port", "http").is_err());
        assert!(set_in_text("", "port", "0").is_err());
        assert!(set_in_text("", "port", "70000").is_err());
        // user_name は port の接頭辞ではないが、似た名前の行を取り違えないこと。
        let text = set_in_text("user_name = \"a\"\n", "user_email", "a@example.com").unwrap();
        assert_eq!(text, "user_name = \"a\"\nuser_email = \"a@example.com\"\n");
    }

    fn load(text: &str) -> Config {
        let dir = std::env::temp_dir().join(format!("gitant-config-agents-{}-{}", std::process::id(), text.len()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), text).unwrap();
        let config = Config::load(Some(dir.clone()), None).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        config
    }

    #[test]
    fn setting_a_key_does_not_fall_into_a_table() {
        let before = "port = 7300\n\n[agents.claude]\ntimeout_secs = 30\n";
        let after = set_in_text(before, "nickname", "Ant").unwrap();
        assert_eq!(after, "port = 7300\n\nnickname = \"Ant\"\n[agents.claude]\ntimeout_secs = 30\n");
        assert_eq!(parse_file(&after).unwrap().nickname.as_deref(), Some("Ant"));
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(parse_file("prot = 8123\n").is_err());
    }

    #[test]
    fn cli_port_wins_and_defaults_apply() {
        let dir = std::env::temp_dir().join(format!("gitant-config-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), "port = 8000\nuser_name = \"ant\"\n").unwrap();

        let from_file = Config::load(Some(dir.clone()), None).unwrap();
        assert_eq!(from_file.port, 8000);
        assert_eq!(from_file.user_name, "ant");
        assert_eq!(from_file.nickname, "Me");

        std::fs::write(dir.join("config.toml"), "nickname = \"  Ant  \"\n").unwrap();
        assert_eq!(Config::load(Some(dir.clone()), None).unwrap().nickname, "Ant");
        std::fs::write(dir.join("config.toml"), "port = 8000\nnickname = \" \"\n").unwrap();
        assert_eq!(Config::load(Some(dir.clone()), None).unwrap().nickname, "Me");

        let from_cli = Config::load(Some(dir.clone()), Some(9000)).unwrap();
        assert_eq!(from_cli.port, 9000);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_file_decides_what_the_worker_is_told_about_running_an_agent() {
        // 何も書かなければ、コマンドは渡さない（ワーカーが既定の呼び出し方を使う）。
        let config = load("");
        let ask = config.agent_run("claude");
        assert_eq!((ask.command.clone(), ask.format.clone(), ask.timeout_secs), (None, None, DEFAULT_AGENT_TIMEOUT_SECS));
        assert_eq!((ask.max_output_tokens, ask.cut_output_tokens), (DEFAULT_MAX_OUTPUT_TOKENS, DEFAULT_MAX_OUTPUT_TOKENS * CUT_FACTOR));

        // 書けば、そのコマンド。`ask_command` があれば、そちら。前にあった項目（`fix_command` など）は、
        // 書いてあっても読めて、使わない。
        let config = load(
            "[agents.claude]\ncommand = [\"mine\"]\nfix_command = [\"mine\", \"--write\"]\nreview_timeout_secs = 5\ntimeout_secs = 30\nformat = \"text\"\nmax_output_tokens = 100\n\n[agents.codex]\ncommand = [\"other\"]\nask_command = [\"other\", \"--read\"]\n\n[agents.local]\ncommand = [\"ollama\", \"run\"]\nformat = \"nonsense\"\n",
        );
        let ask = config.agent_run("claude");
        assert_eq!((ask.command.clone().unwrap(), ask.format.as_deref(), ask.timeout_secs), (vec!["mine".to_string()], Some("text"), 30));
        assert_eq!(config.agent_run("codex").command.unwrap(), ["other", "--read"]);
        assert_eq!((ask.max_output_tokens, ask.cut_output_tokens), (100, 400));
        // 知らない形の名前は、渡さない。
        let local = config.agent_run("local");
        assert_eq!((local.command.unwrap(), local.format), (vec!["ollama".to_string(), "run".to_string()], None));
    }
}
