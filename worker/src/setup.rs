//! リポジトリの環境づくり: 利用者が許可したスクリプトを、このワーカーの上で流す。
//!
//! 流すのは、コンテナの中で動いているワーカーだけ（`GITANT_WORKER_SETUP=allow`。イメージが設定している）。
//! スクリプトはエージェントが書いたもので、root にもなれる形で動く。利用者のコンピューターの上で直接
//! 動いているワーカーでは、流さない。
//!
//! 流したスクリプトは、コンテナの中（ボリュームの外）に控えておく。コンテナを作り直すと控えも消えるので、
//! 入れたものが消えたコンテナでは、次のジョブの前にもう一度流れる。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::protocol::{RepoSpec, SetupSpec};

/// 覚えておく出力の長さの上限（末尾を残す）。
const MAX_OUTPUT: usize = 64 * 1024;

/// このワーカーで、スクリプトを流してよいか。
pub fn allowed() -> bool {
    std::env::var("GITANT_WORKER_SETUP").is_ok_and(|value| matches!(value.trim(), "allow" | "on" | "1" | "true" | "yes"))
}

/// 流したスクリプトの控えの置き場。コンテナと一緒に消える場所にする。
fn state_dir() -> PathBuf {
    std::env::var_os("GITANT_WORKER_SETUP_STATE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/var/lib/gitant-worker/setups"))
}

fn marker(repo: &RepoSpec) -> PathBuf {
    state_dir().join(repo.path.replace('/', "__"))
}

/// そのスクリプトを、このコンテナでもう流したか。
pub fn applied(repo: &RepoSpec, hash: &str) -> bool {
    std::fs::read_to_string(marker(repo)).is_ok_and(|kept| kept.trim() == hash)
}

/// 流したことを控える。
pub fn mark_applied(repo: &RepoSpec, hash: &str) {
    let file = marker(repo);
    let written = std::fs::create_dir_all(state_dir()).and_then(|()| std::fs::write(&file, hash));
    if let Err(error) = written {
        eprintln!("setup:     could not note that the script ran ({}: {error}); it will run again before the next job", file.display());
    }
}

/// スクリプトを `directory` で流して、(終了コード, 出力) を返す。時間切れなら、終了コードは `None`。
pub fn run(home: &Path, directory: &Path, script: &str, timeout_secs: u64) -> Result<(Option<i64>, String), String> {
    let runs = home.join("agents").join("runs");
    std::fs::create_dir_all(&runs).map_err(|e| format!("{}: {e}", runs.display()))?;
    let file = runs.join(format!("setup-{}.sh", std::process::id()));
    std::fs::write(&file, script).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut command = Command::new("bash");
    command
        .arg(&file)
        .current_dir(directory)
        // 誰も答えられないので、尋ねさせない。
        .env("DEBIAN_FRONTEND", "noninteractive")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|e| format!("could not start bash: {e}"))?;
    let kept = Arc::new(Mutex::new(Vec::<u8>::new()));
    let drain = |mut source: Box<dyn Read + Send>| {
        let kept = kept.clone();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            while let Ok(count) = source.read(&mut buffer) {
                if count == 0 {
                    break;
                }
                let mut kept = kept.lock().unwrap_or_else(|e| e.into_inner());
                kept.extend_from_slice(&buffer[..count]);
                // 末尾だけを残す。
                if kept.len() > MAX_OUTPUT * 2 {
                    let cut = kept.len() - MAX_OUTPUT;
                    kept.drain(..cut);
                }
            }
        })
    };
    let readers = [drain(Box::new(child.stdout.take().expect("stdout is piped"))), drain(Box::new(child.stderr.take().expect("stderr is piped")))];
    let deadline = Instant::now() + Duration::from_secs(timeout_secs.max(1));
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(i64::from(status.code().unwrap_or(-1))),
            Ok(None) if Instant::now() >= deadline => {
                #[cfg(unix)]
                // SAFETY: 自分が起動した子プロセスのグループにシグナルを送るだけ。
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(error) => {
                let _ = std::fs::remove_file(&file);
                return Err(format!("waiting for the script: {error}"));
            }
        }
    };
    let _ = std::fs::remove_file(&file);
    // 残ったプロセスが出力を握ったままでも、ここでは待ち続けない。
    for reader in readers {
        let waited = Instant::now();
        while !reader.is_finished() && waited.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let bytes = kept.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let start = bytes.len().saturating_sub(MAX_OUTPUT);
    let mut output = String::from_utf8_lossy(&bytes[start..]).into_owned();
    if code.is_none() {
        output.push_str(&format!("\n(stopped: the script did not finish within {timeout_secs} seconds)\n"));
    }
    Ok((code, output))
}

/// ジョブの前に、そのリポジトリの環境ができているようにする。まだ流していないコンテナでは、ここで流す。
pub fn ensure(home: &Path, directory: &Path, repo: &RepoSpec, setup: &SetupSpec) -> Result<(), String> {
    if !allowed() || applied(repo, &setup.hash) {
        return Ok(());
    }
    eprintln!("setup:     running the setup script of {} (this container has not run it yet)", repo.path);
    let (code, output) = run(home, directory, &setup.script, setup.timeout_secs)?;
    if code == Some(0) {
        mark_applied(repo, &setup.hash);
        eprintln!("setup:     done");
        return Ok(());
    }
    let tail: String = output.chars().rev().take(1500).collect::<Vec<_>>().into_iter().rev().collect();
    Err(format!(
        "The environment of `{}` could not be set up on this worker: its setup script {}. Run it from the repository's settings to see all of its output.\n\n```\n{}\n```",
        repo.path,
        match code {
            Some(code) => format!("ended with exit code {code}"),
            None => "did not finish in time".to_string(),
        },
        tail.trim()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_runs_in_the_directory_and_its_output_and_exit_code_come_back() {
        let home = std::env::temp_dir().join(format!("gitant-worker-setup-{}", std::process::id()));
        let directory = home.join("checkout");
        std::fs::create_dir_all(&directory).unwrap();
        let (code, output) = run(&home, &directory, "set -euo pipefail\necho \"in $(basename \"$PWD\")\"\necho warn >&2\n", 30).unwrap();
        assert_eq!(code, Some(0));
        assert!(output.contains("in checkout") && output.contains("warn"));
        let (code, output) = run(&home, &directory, "echo before\nexit 7\necho after\n", 30).unwrap();
        assert_eq!((code, output.trim()), (Some(7), "before"));
        // 時間切れは、止めて、そう書き添える。
        let (code, output) = run(&home, &directory, "echo started\nsleep 30\n", 1).unwrap();
        assert_eq!(code, None);
        assert!(output.contains("started") && output.contains("did not finish within 1 seconds"));
        std::fs::remove_dir_all(&home).unwrap();
    }
}
