//! ディスク上の bare リポジトリの操作。すべてシステムの `git` を子プロセスで呼ぶ。

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// `full_path` は検証済み（`model::is_valid_path`）であること。
pub fn repo_dir(repos_dir: &Path, full_path: &str) -> PathBuf {
    repos_dir.join(format!("{full_path}.git"))
}

/// ブランチ名として妥当か。先頭 `-` はコマンドラインオプションと紛れるので別途弾く。
pub fn is_valid_branch_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('-') || name.len() > 200 {
        return false;
    }
    Command::new("git")
        .args(["check-ref-format", "--branch", name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// 空の bare リポジトリを作り、HTTP 経由の push を許可する。
pub fn init_bare(dir: &Path, default_branch: &str) -> io::Result<()> {
    if dir.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", dir.display()),
        ));
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    run(Command::new("git")
        .args(["init", "--quiet", "--bare"])
        .arg(format!("--initial-branch={default_branch}"))
        .arg(dir))?;
    // 認証なしの http-backend は既定で push を拒否するため、明示的に有効化する。
    run(Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "http.receivepack", "true"]))
}

/// 既定ブランチ（bare リポジトリの HEAD）を付け替える。
pub fn set_head(dir: &Path, branch: &str) -> io::Result<()> {
    run(Command::new("git")
        .arg("--git-dir")
        .arg(dir)
        .args(["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")]))
}

/// ブランチがあるか。
pub fn has_branch(dir: &Path, branch: &str) -> bool {
    Command::new("git")
        .arg("--git-dir")
        .arg(dir)
        .args(["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")])
        .status()
        .is_ok_and(|status| status.success())
}

/// ブランチが1つでもあるか（空のリポジトリではない）。
pub fn has_any_branch(dir: &Path) -> bool {
    Command::new("git")
        .arg("--git-dir")
        .arg(dir)
        .args(["for-each-ref", "--count=1", "refs/heads"])
        .output()
        .is_ok_and(|out| out.status.success() && !out.stdout.is_empty())
}

fn run(command: &mut Command) -> io::Result<()> {
    let output = command.stdin(Stdio::null()).output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(String::from_utf8_lossy(&output.stderr).trim().to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names() {
        assert!(is_valid_branch_name("main"));
        assert!(is_valid_branch_name("feature/x"));
        for bad in ["", "-b", "--upload-pack=x", "a b", "a..b", "x.lock", "a~1"] {
            assert!(!is_valid_branch_name(bad), "{bad}");
        }
    }

    #[test]
    fn init_bare_creates_a_pushable_repo_once() {
        let root = std::env::temp_dir().join(format!("gitant-git-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = repo_dir(&root, "acme/tools/cli");
        assert!(dir.ends_with("acme/tools/cli.git"));

        init_bare(&dir, "trunk").unwrap();
        let head = std::fs::read_to_string(dir.join("HEAD")).unwrap();
        assert_eq!(head.trim(), "ref: refs/heads/trunk");
        let config = std::fs::read_to_string(dir.join("config")).unwrap();
        assert!(config.contains("receivepack = true"));

        // 既存ディレクトリは上書きしない。
        assert!(init_bare(&dir, "trunk").is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
