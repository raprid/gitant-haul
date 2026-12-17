//! どのリポジトリを対象にするかを決める。

use std::process::Command;

use super::CliError;

/// git のリモート URL が、この PC の gitant（ポート `port`）のリポジトリを指していれば、そのパス。
///
/// `http://localhost:7300/acme/tools/cli.git` → `acme/tools/cli`
pub fn repo_from_remote(url: &str, port: u16) -> Option<String> {
    let rest = url.trim().strip_prefix("http://")?;
    let (host, path) = rest.split_once('/')?;
    // 認証情報付きの URL（user@host）は gitant では使わないが、付いていても読めるようにする。
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    let (name, host_port) = host.rsplit_once(':')?;
    if !matches!(name, "localhost" | "127.0.0.1" | "[::1]") || host_port.parse::<u16>().ok()? != port {
        return None;
    }
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    (!path.is_empty() && !path.split('/').any(|segment| segment.is_empty() || segment == "-")).then(|| path.to_string())
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// カレントディレクトリのリポジトリのリモートから推定する。`origin` を優先する。
fn repo_from_cwd(port: u16) -> Option<String> {
    let remotes = git(&["remote"])?;
    let mut names: Vec<&str> = remotes.lines().collect();
    names.sort_by_key(|name| *name != "origin");
    names
        .into_iter()
        .filter_map(|name| git(&["remote", "get-url", name]))
        .find_map(|url| repo_from_remote(&url, port))
}

/// `-R` の値、無ければカレントディレクトリから。
pub fn repo(explicit: Option<&str>, port: u16) -> Result<String, CliError> {
    if let Some(path) = explicit {
        return Ok(path.trim_matches('/').trim_end_matches(".git").to_string());
    }
    repo_from_cwd(port).ok_or_else(|| {
        CliError(format!(
            "could not tell which repository to use.\nRun this inside a clone of a gitant repository (a remote at http://localhost:{port}/...), or pass -R <group>/<repo>."
        ))
    })
}

/// カレントディレクトリのリポジトリで、`path` を指しているリモートの名前。
pub fn remote_for(path: &str, port: u16) -> Option<String> {
    let remotes = git(&["remote"])?;
    let mut names: Vec<&str> = remotes.lines().collect();
    names.sort_by_key(|name| *name != "origin");
    names
        .into_iter()
        .find(|name| {
            git(&["remote", "get-url", name])
                .and_then(|url| repo_from_remote(&url, port))
                .is_some_and(|found| found == path)
        })
        .map(str::to_string)
}

/// ブランチの最新コミットの件名。
pub fn last_subject(branch: &str) -> Option<String> {
    git(&["log", "-1", "--format=%s", branch, "--"]).filter(|subject| !subject.is_empty())
}

/// いまチェックアウトしているブランチ。ブランチ上でなければ `None`。
pub fn current_branch() -> Option<String> {
    git(&["symbolic-ref", "--quiet", "--short", "HEAD"]).filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_repository_path_from_a_local_remote() {
        let repo = |url| repo_from_remote(url, 7300);
        assert_eq!(repo("http://localhost:7300/acme/tools/cli.git").as_deref(), Some("acme/tools/cli"));
        assert_eq!(repo("http://127.0.0.1:7300/acme/cli").as_deref(), Some("acme/cli"));
        assert_eq!(repo("http://localhost:7300/acme/cli.git/\n").as_deref(), Some("acme/cli"));
        assert_eq!(repo("http://me@localhost:7300/acme/cli.git").as_deref(), Some("acme/cli"));
    }

    #[test]
    fn ignores_remotes_that_are_not_this_server() {
        let repo = |url| repo_from_remote(url, 7300);
        assert_eq!(repo("http://localhost:7301/acme/cli.git"), None);
        assert_eq!(repo("https://github.com/acme/cli.git"), None);
        assert_eq!(repo("git@github.com:acme/cli.git"), None);
        assert_eq!(repo("http://localhost.evil.example:7300/acme/cli.git"), None);
        assert_eq!(repo("http://localhost:7300/"), None);
        assert_eq!(repo("http://localhost:7300/acme/-/issues"), None);
    }
}
