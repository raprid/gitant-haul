//! 取り込み元（upstream）のリポジトリからの取り込みと追従。
//!
//! GitHub などの URL から、ブランチとタグを bare リポジトリへ `git fetch` する。認証は、サーバーを
//! 動かしているユーザーのもの（SSH の鍵や credential helper）をそのまま使う。人に尋ねる手段が無い
//! ので、パスフレーズやホスト鍵の確認が要る場面では、待たずに失敗させる。

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

/// 1回の取り込みにかけてよい時間。
const TIMEOUT: Duration = Duration::from_secs(600);

/// 取り込み元のブランチを置く場所。`refs/remotes/origin/<名前>`。
pub const ORIGIN: &str = "refs/remotes/origin/";

/// fetch の結果。
#[derive(Debug, Default, PartialEq)]
pub struct Summary {
    /// origin 側に新しくできたブランチと、新しいタグの数。
    pub created: usize,
    /// origin 側で動いたブランチの数。
    pub updated: usize,
    /// 取り込み元から消えたので、origin 側から消したブランチの数。
    pub removed: usize,
    /// 同じ名前の origin のブランチまで進めた、こちらのブランチ。
    pub forwarded: Vec<String>,
    /// origin と食い違っていて、そのままにしたこちらのブランチ（と、食い違っているタグ）。
    pub kept: Vec<String>,
}

/// 受け付ける URL か。`ssh` と `https` だけを通す。
///
/// git は URL の形でコマンドを走らせることができる（`ext::`）し、ローカルのパスも読めるので、
/// ここで形を絞り、実行時にも `protocol.allow` で絞る。
pub fn check_url(url: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("'{url}' cannot be used as an upstream: {why}."));
    if url.is_empty() || url.len() > 500 {
        return bad("it is empty or too long");
    }
    if url.starts_with('-') || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return bad("it must not start with '-' or contain spaces");
    }
    if url.contains("::") {
        return bad("only ssh and https are allowed");
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        return if matches!(scheme, "ssh" | "https") && !rest.is_empty() && !rest.starts_with('-') {
            Ok(())
        } else {
            bad("only ssh and https are allowed")
        };
    }
    // `git@github.com:owner/name.git` の形（ssh）。
    match url.split_once(':') {
        Some((host, path)) if host.contains('@') && !host.contains('/') && !path.is_empty() => Ok(()),
        _ => bad("give an ssh URL such as git@github.com:owner/name.git, or an https URL"),
    }
}

fn git(dir: Option<&Path>) -> Command {
    let mut command = Command::new("git");
    if let Some(dir) = dir {
        command.arg("--git-dir").arg(dir);
    }
    command
        .args(["-c", "protocol.allow=never", "-c", "protocol.ssh.allow=always", "-c", "protocol.https.allow=always"])
        // 尋ねられても答えられないので、尋ねさせない。
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
        // 出力を読むので、言語を固定する。
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

async fn run(mut command: Command) -> Result<std::process::Output, String> {
    match tokio::time::timeout(TIMEOUT, command.output()).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(e)) => Err(format!("could not run git: {e}")),
        Err(_) => Err(format!("the upstream did not finish answering in {} seconds", TIMEOUT.as_secs())),
    }
}

/// git のエラー出力から、人に見せる部分を取り出す。
fn reason(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let picked: Vec<&str> = lines
        .iter()
        .filter(|l| l.starts_with("fatal:") || l.starts_with("ERROR:") || l.contains("Permission denied") || l.contains("verification failed"))
        .copied()
        .collect();
    let shown = if picked.is_empty() { lines } else { picked };
    let mut message = shown.join(" ");
    if message.len() > 400 {
        let mut end = 400;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
        message.push('…');
    }
    if message.is_empty() { "git failed without a message".to_string() } else { message }
}

/// 取り込み元の既定ブランチ。空のリポジトリなど、分からなければ `None`。
/// 取り込み元に届かなければエラーになるので、URL と認証の確認も兼ねる。
pub async fn default_branch(url: &str) -> Result<Option<String>, String> {
    check_url(url)?;
    let mut command = git(None);
    command.args(["ls-remote", "--symref", "--", url, "HEAD"]);
    let output = run(command).await?;
    if !output.status.success() {
        return Err(format!("Could not reach {url}: {}", reason(&output.stderr)));
    }
    Ok(parse_symref(&String::from_utf8_lossy(&output.stdout)))
}

fn parse_symref(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let rest = line.strip_prefix("ref: refs/heads/")?;
        let (branch, name) = rest.split_once('\t')?;
        (name == "HEAD").then(|| branch.to_string())
    })
}

async fn refs(dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut command = git(Some(dir));
    command.args(["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads", "refs/tags", "refs/remotes/origin"]);
    let output = run(command).await?;
    if !output.status.success() {
        return Err(reason(&output.stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(name, sha)| (name.to_string(), sha.to_string()))
        .collect())
}

/// `ancestor` が `descendant` の祖先か（同じコミットも含む）。
async fn is_ancestor(dir: &Path, ancestor: &str, descendant: &str) -> bool {
    let mut command = git(Some(dir));
    command.args(["merge-base", "--is-ancestor", ancestor, descendant]);
    run(command).await.is_ok_and(|output| output.status.success())
}

/// 取り込み元のブランチとタグを取り込む。`git fetch` と同じ考え方で動く。
///
/// - 取り込み元のブランチは `origin/<名前>` として、取り込み元とまったく同じ状態にする
///   （消えたものは消す）。
/// - こちらのブランチは新しく作らない。同じ名前の origin のブランチより遅れているだけのものは、
///   そこまで進める。こちらにしか無いコミットを持つものには触らない。
/// - タグは新しいものだけを足す。
pub async fn fetch(dir: &Path, url: &str) -> Result<Summary, String> {
    check_url(url)?;
    let before = refs(dir).await?;
    let mut command = git(Some(dir));
    // タグは `--tags` で取る。refspec に書くと、取り込み元に無いタグが `--prune` で消されてしまう。
    command.args(["fetch", "--prune", "--tags", "--no-write-fetch-head", "--", url, "+refs/heads/*:refs/remotes/origin/*"]);
    let output = run(command).await?;
    let mut kept = rejected(&String::from_utf8_lossy(&output.stderr));
    // 食い違うタグを断ると git は失敗で終わるが、ほかは取り込めている。
    if !output.status.success() && kept.is_empty() {
        return Err(format!("Could not fetch from {url}: {}", reason(&output.stderr)));
    }
    let after = refs(dir).await?;

    let mut summary = Summary::default();
    for (name, sha) in &after {
        if name.starts_with("refs/heads/") {
            continue;
        }
        match before.get(name) {
            None => summary.created += 1,
            Some(old) if old != sha && name.starts_with(ORIGIN) => summary.updated += 1,
            Some(_) => {}
        }
    }
    summary.removed = before.keys().filter(|name| name.starts_with(ORIGIN) && !after.contains_key(*name)).count();

    for (name, local) in &after {
        let Some(branch) = name.strip_prefix("refs/heads/") else { continue };
        let Some(origin) = after.get(&format!("{ORIGIN}{branch}")) else { continue };
        if origin == local {
            continue;
        }
        if is_ancestor(dir, local, origin).await {
            // 読んだときの値のままであることを条件に進める（その間に push されていたら、やめる）。
            let mut command = git(Some(dir));
            command.args(["update-ref", name, origin, local]);
            if run(command).await.is_ok_and(|output| output.status.success()) {
                summary.forwarded.push(branch.to_string());
            }
        } else if !is_ancestor(dir, origin, local).await {
            kept.push(branch.to_string());
        }
    }
    summary.kept = kept;
    Ok(summary)
}

/// 1つのブランチを pull した結果。
#[derive(Debug, PartialEq)]
pub enum Pulled {
    /// 取り込み元のコミットを、この数だけ取り込んだ（早送り）。
    Forwarded(usize),
    /// 取り込み元と同じだった。
    UpToDate,
    /// こちらが進んでいるだけで、取り込むものが無かった。
    Ahead(usize),
    /// どちらにも相手に無いコミットがあり、早送りできなかった（こちらの数、取り込み元の数）。
    Diverged(usize, usize),
}

impl Pulled {
    /// 画面に出す文。うまくいった（困ることが無い）かどうかも返す。
    pub fn sentence(&self, branch: &str) -> (String, bool) {
        let commits = |n: usize| if n == 1 { "1 commit".to_string() } else { format!("{n} commits") };
        match self {
            Pulled::Forwarded(n) => (format!("Pulled {} into '{branch}' from origin.", commits(*n)), true),
            Pulled::UpToDate => (format!("'{branch}' is already up to date with origin."), true),
            Pulled::Ahead(n) => (format!("Nothing to pull: '{branch}' is {} ahead of origin.", commits(*n)), true),
            Pulled::Diverged(ahead, behind) => (
                format!(
                    "'{branch}' was not changed: it has {} of its own and origin has {} it lacks, so it cannot be \
                     fast-forwarded. Merge or rebase it in a clone and push.",
                    commits(*ahead),
                    commits(*behind)
                ),
                false,
            ),
        }
    }
}

/// こちらのブランチ1つを、取り込み元の同じ名前のブランチから pull する: そのブランチだけを取り込んで
/// （`origin/<名前>` を合わせて）、遅れているだけなら、そこまで進める。こちらにしか無いコミットが
/// あるときは、何も変えない（マージはしない）。
pub async fn pull(dir: &Path, url: &str, branch: &str) -> Result<Pulled, String> {
    check_url(url)?;
    if !crate::git::is_valid_branch_name(branch) {
        return Err(format!("'{branch}' is not a valid branch name."));
    }
    let mut command = git(Some(dir));
    let refspec = format!("+refs/heads/{branch}:{ORIGIN}{branch}");
    command.args(["fetch", "--no-tags", "--no-write-fetch-head", "--", url, &refspec]);
    let output = run(command).await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("couldn't find remote ref") {
            return Err(format!("The upstream has no branch '{branch}', so there is nothing to pull."));
        }
        return Err(format!("Could not fetch '{branch}' from {url}: {}", reason(&output.stderr)));
    }
    forward(dir, branch).await
}

/// こちらのブランチを、同じ名前の origin のブランチまで早送りする（できるときだけ）。
async fn forward(dir: &Path, branch: &str) -> Result<Pulled, String> {
    let all = refs(dir).await?;
    let name = format!("refs/heads/{branch}");
    let Some(local) = all.get(&name) else {
        return Err(format!("There is no local branch '{branch}'."));
    };
    let Some(origin) = all.get(&format!("{ORIGIN}{branch}")) else {
        return Err(format!("There is no branch '{branch}' on origin. Fetch first."));
    };
    if local == origin {
        return Ok(Pulled::UpToDate);
    }
    let (ahead, behind) = (count(dir, origin, local).await?, count(dir, local, origin).await?);
    if ahead > 0 {
        return Ok(if behind == 0 { Pulled::Ahead(ahead) } else { Pulled::Diverged(ahead, behind) });
    }
    // 読んだときの値のままであることを条件に進める（その間に push されていたら、やめる）。
    let mut command = git(Some(dir));
    command.args(["update-ref", &name, origin, local]);
    let output = run(command).await?;
    if !output.status.success() {
        return Err(format!("'{branch}' changed while it was being pulled. Try again."));
    }
    Ok(Pulled::Forwarded(behind))
}

/// `to` にあって `from` に無いコミットの数。
async fn count(dir: &Path, from: &str, to: &str) -> Result<usize, String> {
    let mut command = git(Some(dir));
    command.args(["rev-list", "--count", &format!("{from}..{to}")]);
    let output = run(command).await?;
    if !output.status.success() {
        return Err(reason(&output.stderr));
    }
    String::from_utf8_lossy(&output.stdout).trim().parse().map_err(|_| "git did not count the commits".to_string())
}

/// origin のブランチから、同じ名前のこちらのブランチを作る。
pub async fn track(dir: &Path, branch: &str) -> Result<(), String> {
    if !crate::git::is_valid_branch_name(branch) {
        return Err(format!("'{branch}' is not a valid branch name."));
    }
    let all = refs(dir).await?;
    let Some(sha) = all.get(&format!("{ORIGIN}{branch}")) else {
        return Err(format!("There is no branch '{branch}' on origin. Fetch first."));
    };
    let local = format!("refs/heads/{branch}");
    if all.contains_key(&local) {
        return Err(format!("The branch '{branch}' already exists."));
    }
    let mut command = git(Some(dir));
    // 無いことを条件に作る。
    command.args(["update-ref", &local, sha, ""]);
    let output = run(command).await?;
    if output.status.success() { Ok(()) } else { Err(reason(&output.stderr)) }
}

/// fetch の出力から、書き換えを断った参照の名前を拾う。
/// 行の形は ` ! [rejected]        v1         -> v1  (would clobber existing tag)`。
fn rejected(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("! [rejected]"))
        .filter_map(|rest| rest.split_whitespace().next().map(str::to_string))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ssh_and_https_urls_are_accepted() {
        for good in [
            "git@github.com:owner/name.git",
            "ssh://git@github.com/owner/name.git",
            "https://github.com/owner/name.git",
        ] {
            assert!(check_url(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "-oProxyCommand=x",
            "--upload-pack=x",
            "ext::sh -c x",
            "ext::sh",
            "file:///etc",
            "/tmp/repo",
            "../repo",
            "http://example.com/x.git",
            "git://example.com/x.git",
            "git@github.com:owner/name with space",
            "ssh://-oProxyCommand=x/y",
            "C:/repo",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_default_branch_is_read_from_ls_remote() {
        let output = "ref: refs/heads/dev-research\tHEAD\n0123456789abcdef\tHEAD\n";
        assert_eq!(parse_symref(output).as_deref(), Some("dev-research"));
        assert_eq!(parse_symref(""), None);
    }

    /// コミットを1つ作って、その ID を返す。
    fn commit(dir: &Path, parent: Option<&str>, message: &str) -> String {
        let run = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("--git-dir")
                .arg(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        let tree = run(&["hash-object", "-t", "tree", "-w", "--stdin"]);
        let mut args = vec!["commit-tree", tree.as_str(), "-m", message];
        if let Some(parent) = parent {
            args.extend(["-p", parent]);
        }
        run(&args)
    }

    fn point(dir: &Path, name: &str, sha: &str) {
        assert!(std::process::Command::new("git").arg("--git-dir").arg(dir).args(["update-ref", name, sha]).status().unwrap().success());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_pull_fast_forwards_and_never_merges() {
        let dir = std::env::temp_dir().join(format!("gitant-pull-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::git::init_bare(&dir, "main").unwrap();
        let first = commit(&dir, None, "one");
        let second = commit(&dir, Some(&first), "two");
        let third = commit(&dir, Some(&second), "three");
        let own = commit(&dir, Some(&first), "mine");
        let tip = |name: &str| {
            let output = std::process::Command::new("git").arg("--git-dir").arg(&dir).args(["rev-parse", name]).output().unwrap();
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };

        // origin に無いブランチ、こちらに無いブランチ。
        point(&dir, "refs/heads/main", &first);
        assert!(forward(&dir, "main").await.unwrap_err().contains("on origin"));
        assert!(forward(&dir, "nope").await.unwrap_err().contains("no local branch"));
        // 遅れているだけ → 進める。
        point(&dir, "refs/remotes/origin/main", &third);
        assert_eq!(forward(&dir, "main").await.unwrap(), Pulled::Forwarded(2));
        assert_eq!(tip("refs/heads/main"), third);
        assert_eq!(forward(&dir, "main").await.unwrap(), Pulled::UpToDate);
        // こちらが進んでいるだけ → そのまま。
        point(&dir, "refs/remotes/origin/main", &second);
        assert_eq!(forward(&dir, "main").await.unwrap(), Pulled::Ahead(1));
        assert_eq!(tip("refs/heads/main"), third);
        // 食い違っている → そのまま。
        point(&dir, "refs/heads/main", &own);
        assert_eq!(forward(&dir, "main").await.unwrap(), Pulled::Diverged(1, 1));
        assert_eq!(tip("refs/heads/main"), own);
        assert!(!Pulled::Diverged(1, 1).sentence("main").1);
        assert_eq!(Pulled::Forwarded(2).sentence("main"), ("Pulled 2 commits into 'main' from origin.".to_string(), true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejected_refs_are_picked_from_the_fetch_output() {
        let stderr = "From github.com:owner/name\n   1111111..2222222  main       -> main\n ! [rejected]        topic      -> topic  (non-fast-forward)\n ! [rejected]        v1         -> v1  (would clobber existing tag)\n";
        assert_eq!(rejected(stderr), ["topic", "v1"]);
    }
}
