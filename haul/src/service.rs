//! ログイン時に自動で起動するための launchd 登録（macOS）。
//!
//! `~/Library/LaunchAgents` にユーザーエージェントの plist を置き、`launchctl` で読み込む。
//! root 権限は要らない。
//!
//! 登録するのはサーバー（`gitant`）だけ。ワーカー（`gitant-worker`）は、Docker コンテナとして動かす。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::config::Config;

pub const DEFAULT_LABEL: &str = "io.github.gitant-project.gitant";

/// 登録するジョブ。
pub struct Job<'a> {
    /// launchd のラベル。
    pub label: &'a str,
    /// プログラムの名前（案内に出す）: `gitant` / `gitant-worker`。
    pub name: &'a str,
    /// `--data-dir <場所>` の後ろに続ける引数（`serve` など）。
    pub arguments: Vec<String>,
    /// 登録できたあとに出す1行（どこで動いているか、など）。
    pub ready: String,
}

impl Job<'_> {
    /// 出力の書き出し先（データディレクトリの中のファイル名）。
    fn log(&self) -> String {
        format!("{}.log", self.name)
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// launchd に渡すジョブ定義。
///
/// launchd が与える `PATH` は最小限なので、登録時の `PATH` を引き継いで同じ `git` が使われるようにする。
fn plist(job: &Job, program: &Path, data_dir: &Path, path_env: &str) -> String {
    let label = job.label;
    let mut args = vec![program.display().to_string(), "--data-dir".to_string(), data_dir.display().to_string()];
    args.extend(job.arguments.iter().cloned());
    let args: String = args
        .iter()
        .map(|arg| format!("        <string>{}</string>\n", escape_xml(arg)))
        .collect();
    let log = escape_xml(&data_dir.join(job.log()).display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
{args}    </array>
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>{path}</string>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ProcessType</key>
    <string>Background</string>
    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
</dict>
</plist>
"#,
        label = escape_xml(label),
        path = escape_xml(path_env),
    )
}

fn plist_path(label: &str) -> Result<PathBuf, BoxError> {
    if label.is_empty() || !label.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')) {
        return Err(format!("invalid service label: {label:?}").into());
    }
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(PathBuf::from(home).join("Library/LaunchAgents").join(format!("{label}.plist")))
}

/// `gui/<uid>`：ログイン中のユーザーのセッション。
fn domain() -> Result<String, BoxError> {
    let out = Command::new("id").arg("-u").output()?;
    let uid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || uid.is_empty() {
        return Err("cannot determine the user id".into());
    }
    Ok(format!("gui/{uid}"))
}

/// 読み込まれていれば止めて外す。読み込まれていたかを返す。
fn bootout(domain: &str, label: &str) -> Result<bool, BoxError> {
    let out = Command::new("launchctl").args(["bootout", &format!("{domain}/{label}")]).output()?;
    Ok(out.status.success())
}

pub fn install(config: &Config, job: &Job) -> Result<(), BoxError> {
    let label = job.label;
    let path = plist_path(label)?;
    let program = std::env::current_exe()?.canonicalize()?;
    let path_env = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin:/usr/sbin:/sbin".to_string());
    let domain = domain()?;

    std::fs::create_dir_all(path.parent().expect("has a parent"))?;
    let was_loaded = bootout(&domain, label)?;
    std::fs::write(&path, plist(job, &program, &config.data_dir, &path_env))?;

    // bootout の直後は、前のジョブの後始末が終わるまで bootstrap が失敗することがある。
    let mut attempts = 0;
    loop {
        let out = Command::new("launchctl").arg("bootstrap").arg(&domain).arg(&path).output()?;
        if out.status.success() {
            break;
        }
        attempts += 1;
        if !was_loaded || attempts >= 10 {
            let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("launchctl bootstrap failed: {detail}").into());
        }
        std::thread::sleep(Duration::from_millis(300));
    }

    println!("Installed {}", path.display());
    println!("  program: {}", program.display());
    println!("  data:    {}", config.data_dir.display());
    println!("  log:     {}", config.data_dir.join(job.log()).display());
    println!("{}", job.ready);
    println!("Run `{} service install` again after moving or rebuilding the binary elsewhere.", job.name);
    Ok(())
}

pub fn uninstall(label: &str) -> Result<(), BoxError> {
    let path = plist_path(label)?;
    let was_loaded = bootout(&domain()?, label)?;
    let had_file = match std::fs::remove_file(&path) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("{}: {e}", path.display()).into()),
    };
    if was_loaded || had_file {
        println!("Uninstalled {label}. Your data was not touched.");
    } else {
        println!("{label} is not installed.");
    }
    Ok(())
}

pub fn status(label: &str, name: &str) -> Result<(), BoxError> {
    let path = plist_path(label)?;
    if !path.exists() {
        println!("not installed ({} does not exist)", path.display());
        return Ok(());
    }
    let out = Command::new("launchctl").args(["print", &format!("{}/{label}", domain()?)]).output()?;
    if !out.status.success() {
        println!("installed but not loaded; run `{name} service install` to load it");
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    // 入れ子の辞書にも同名のキーがあるので、最上位（タブ1つ）の行だけを見る。
    let field = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix('\t')?.strip_prefix(key)?.strip_prefix(" = "))
            .map(str::to_string)
    };
    let state = field("state").unwrap_or_else(|| "unknown".to_string());
    match field("pid") {
        Some(pid) => println!("{state} (pid {pid})"),
        None => println!("{state}"),
    }
    if let Some(code) = field("last exit code") {
        println!("last exit code: {code}");
    }
    println!("plist: {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(port: Option<u16>) -> Job<'static> {
        let mut arguments = vec!["serve".to_string()];
        if let Some(port) = port {
            arguments.extend(["--port".to_string(), port.to_string()]);
        }
        Job { label: DEFAULT_LABEL, name: "gitant", arguments, ready: String::new() }
    }

    #[test]
    fn plist_runs_serve_with_the_data_dir() {
        let text = plist(&server(Some(7400)), Path::new("/opt/bin/gitant"), Path::new("/Users/ant/R&D <x>/.gitant"), "/opt/homebrew/bin:/usr/bin");
        assert!(text.contains("<string>/opt/bin/gitant</string>\n        <string>--data-dir</string>"));
        assert!(text.contains("<string>/Users/ant/R&amp;D &lt;x&gt;/.gitant</string>\n        <string>serve</string>"));
        assert!(text.contains("<string>--port</string>\n        <string>7400</string>"));
        assert!(text.contains("<string>/Users/ant/R&amp;D &lt;x&gt;/.gitant/gitant.log</string>"));
        assert!(text.contains("<string>/opt/homebrew/bin:/usr/bin</string>"));
    }

    #[test]
    fn plist_leaves_the_port_to_the_config_file_unless_given() {
        let text = plist(&server(None), Path::new("/g"), Path::new("/d"), "/usr/bin");
        assert!(!text.contains("--port"));
    }

    #[test]
    fn labels_cannot_escape_the_launch_agents_directory() {
        assert!(plist_path("../evil").is_err());
        assert!(plist_path("").is_err());
        assert!(plist_path(DEFAULT_LABEL).unwrap().ends_with("Library/LaunchAgents/io.github.gitant-project.gitant.plist"));
    }
}
