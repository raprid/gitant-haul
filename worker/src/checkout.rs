//! エージェントが作業する場所。サーバーのリポジトリを、このワーカーのディスクに clone して持つ。
//!
//! ```text
//! <home>/workspaces/
//! └── demo/apps/todo-cli/        リポジトリ（サーバーから clone した作業ツリー）
//!     └── .worktrees/<ブランチ>/  ブランチごとの作業ツリー（`feat/x` なら `.worktrees/feat/x/`）
//! ```
//!
//! 中身は、いつでも作り直せる写し。エージェントは読むだけなので、ここにしか無いものは生まれない。
//!
//! サーバーとのやり取りに要るトークンは、git の設定として環境変数で渡してある（[`authorize`]）。

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::protocol::RepoSpec;

/// このワーカーの作業場所と、サーバーの場所。
pub struct Cache {
    root: PathBuf,
    /// サーバーの URL（末尾の `/` は無し）。
    url: String,
}

impl Cache {
    pub fn new(home: &Path, url: &str) -> Cache {
        Cache { root: home.join("workspaces"), url: url.trim_end_matches('/').to_string() }
    }

    pub fn root(&self) -> PathBuf {
        self.root.clone()
    }

    /// リポジトリのパス（`demo/apps/todo-cli`）に対応するディレクトリ。
    pub fn dir(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    /// clone する URL。
    pub fn remote(&self, repo: &RepoSpec) -> String {
        format!("{}/{}.git", self.url, repo.path)
    }
}

/// このプロセスと、ここから起動するもの（git、エージェントの CLI が動かす git）が、サーバーの git に
/// ジョブのトークンで名乗るようにする。設定ファイルには書かず、環境変数で渡す。
///
/// ほかのスレッドを作る前に呼ぶこと。
pub fn authorize(token: &str) {
    // SAFETY: ジョブを処理するプロセスの最初に、ほかのスレッドを作る前に呼んでいる。
    unsafe {
        std::env::set_var("GIT_CONFIG_COUNT", "1");
        std::env::set_var("GIT_CONFIG_KEY_0", "http.extraHeader");
        std::env::set_var("GIT_CONFIG_VALUE_0", format!("Authorization: Bearer {token}"));
        // 認証を求められても、端末で尋ねない（誰も答えられない）。
        std::env::set_var("GIT_TERMINAL_PROMPT", "0");
    }
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// 同じリポジトリの作業場所を、別のジョブと同時に組み替えないための鍵。
///
/// ジョブは並んで動くが、clone の更新や作業ツリーの追加・削除、本流へのコミットは、同じ
/// リポジトリの中で重なると git が失敗する。その間だけ、これを持つ。捨てると外れる。
pub struct RepoLock {
    _file: std::fs::File,
}

impl RepoLock {
    pub fn take(cache: &Cache, repo: &RepoSpec) -> Result<RepoLock, String> {
        let directory = cache.root().join(".locks");
        std::fs::create_dir_all(&directory).map_err(|e| format!("{}: {e}", directory.display()))?;
        let path = directory.join(format!("{}.lock", repo.path.replace('/', "__")));
        let file = std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: 開いたばかりの自分のファイルに、排他の鍵を掛けるだけ。ほかのジョブが持っていれば待つ。
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
                return Err(format!("{}: {}", path.display(), std::io::Error::last_os_error()));
            }
        }
        Ok(RepoLock { _file: file })
    }
}

fn git_in(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!(
            "git {} in {}: {}",
            args.first().unwrap_or(&""),
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// リポジトリの作業ツリーを用意して、既定ブランチの最新の状態にする。無ければ clone する。
/// まだ何も push されていないリポジトリでは、空の作業ツリーになる。
///
/// ここはどのブランチにも属さない状態（detached）で持つ。ブランチは、pull request ごとの
/// 作業ツリー（[`ensure_branch`]）のほうで取り出す。残っていた変更は捨てる。
pub fn ensure_repo(cache: &Cache, repo: &RepoSpec) -> Result<PathBuf, String> {
    let remote = cache.remote(repo);
    let target = cache.dir(&repo.path);
    if !target.join(".git").exists() {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let out = Command::new("git")
            .args(["clone", "--quiet"])
            .arg(&remote)
            .arg(&target)
            .output()
            .map_err(|e| format!("could not run git: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git clone {}: {}",
                remote,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    // サーバーの場所が変わっていても、付いていけるようにする。
    git_in(&target, &["remote", "set-url", "origin", &remote])?;
    git_in(&target, &["fetch", "--quiet", "--prune", "origin"])?;
    // 取り込み元（GitHub など）のブランチも、`upstream/<名前>` として見えるようにする。
    // （この clone にとっての `origin` は gitant なので、別の名前にする。）
    let _ = git_in(&target, &["fetch", "--quiet", "--prune", "origin", "+refs/remotes/origin/*:refs/remotes/upstream/*"]);
    // まだ何も push されていないリポジトリには、合わせる先が無い。
    let remote_branch = format!("origin/{}", repo.default_branch);
    if git_in(&target, &["rev-parse", "--verify", "--quiet", &format!("{remote_branch}^{{commit}}")]).is_ok() {
        git_in(&target, &["checkout", "--quiet", "--force", "--detach", &remote_branch])?;
        git_in(&target, &["clean", "--quiet", "-fd"])?;
    }
    Ok(target)
}

/// ブランチの作業ツリーを置く場所。リポジトリの作業ツリーの中の `.worktrees/<ブランチ名>/`。ブランチの名前の
/// `/` は、そのままディレクトリの区切りになる。質問は、ここを読んで答える。
pub fn branch_dir(cache: &Cache, repo: &RepoSpec, branch: &str) -> PathBuf {
    cache.dir(&repo.path).join(".worktrees").join(branch)
}

/// `.worktrees/` の下に登録されている作業ツリーを、実体のパスで。
fn registered(main: &Path) -> Result<Vec<PathBuf>, String> {
    let base = main.join(".worktrees");
    if !base.exists() {
        return Ok(Vec::new());
    }
    // macOS では一時ディレクトリなどが別名（/private/...）で記録されるので、実体のパスで比べる。
    let base = std::fs::canonicalize(&base).unwrap_or(base);
    let listed = git_in(main, &["worktree", "list", "--porcelain"])?;
    Ok(listed
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path)))
        .filter(|path| path.starts_with(&base))
        .collect())
}

fn remove_worktree(main: &Path, path: &Path) {
    if let Some(path) = path.to_str() {
        let _ = git_in(main, &["worktree", "remove", "--force", path]);
    }
}

/// 前の置き方（`.worktrees/<ブランチ名>/index/`、その隣に `review/` と `fix/thread-<番号>/`）の作業ツリーを、
/// いまの置き方に直す。`index/` は 1 段上へ移す（入れてある依存などは、そのまま付いてくる）。レビュー用と
/// 提案用は、もう使わないので外す。直すものが無ければ、何もしない。
fn adopt_old_layout(main: &Path) -> Result<(), String> {
    let base = main.join(".worktrees");
    let old: Vec<PathBuf> = registered(main)?;
    let is_named = |path: &Path, name: &str| path.file_name().is_some_and(|last| last == name);
    let in_fix = |path: &Path| path.parent().is_some_and(|parent| is_named(parent, "fix")) && path.file_name().is_some_and(|last| last.to_string_lossy().starts_with("thread-"));
    for path in old.iter().filter(|path| is_named(path, "review") || in_fix(path)) {
        // `review` という名前のブランチ（`.worktrees/review`）は、作業ツリーそのものなので外さない。
        if path.parent().is_some_and(|parent| std::fs::canonicalize(&base).is_ok_and(|base| parent == base)) {
            continue;
        }
        remove_worktree(main, path);
    }
    for index in old.iter().filter(|path| is_named(path, "index")) {
        let Some(place) = index.parent() else { continue };
        if std::fs::canonicalize(&base).is_ok_and(|base| place == base) {
            // `index` という名前のブランチ。
            continue;
        }
        let moving = place.with_extension("gitant-moving");
        let (Some(from), Some(via), Some(to)) = (index.to_str(), moving.to_str(), place.to_str()) else { continue };
        let moved = git_in(main, &["worktree", "move", from, via]).and_then(|_| {
            std::fs::remove_dir_all(place).map_err(|e| format!("{}: {e}", place.display()))?;
            git_in(main, &["worktree", "move", via, to])
        });
        if let Err(error) = moved {
            // 移せなかったら、外す。次に要るときに、作り直される。
            eprintln!("worktree:  could not move {from} up one level ({error}); it will be created again");
            remove_worktree(main, index);
            remove_worktree(main, &moving);
            let _ = std::fs::remove_dir_all(&moving);
            let _ = std::fs::remove_dir_all(place);
        }
    }
    Ok(())
}

/// 作業ツリーを足す前の、リポジトリ本体の支度。
fn prepare_worktrees(main: &Path, target: &Path) -> Result<(), String> {
    // リポジトリ本体の作業ツリーから見て、`.worktrees` が「未追跡のファイル」に見えないようにする。
    let exclude = main.join(".git").join("info").join("exclude");
    let listed = std::fs::read_to_string(&exclude).unwrap_or_default();
    if !listed.lines().any(|line| line.trim() == "/.worktrees/") {
        let separator = if listed.is_empty() || listed.ends_with('\n') { "" } else { "\n" };
        std::fs::write(&exclude, format!("{listed}{separator}/.worktrees/\n"))
            .map_err(|e| format!("{}: {e}", exclude.display()))?;
    }
    adopt_old_layout(main)?;
    // 作業ツリーの中に、別の作業ツリーを置くことはできない。`feat` と `feat/x` は git では同時に持てないので、
    // 重なる場所にあるのは、もう無いブランチの作業ツリー。外してから作る。
    let place = std::fs::canonicalize(target).unwrap_or_else(|_| {
        // まだ無い場所は、ある所までをたどって、実体のパスに直す。
        let mut known = target.to_path_buf();
        let mut rest = Vec::new();
        while !known.exists() {
            match (known.file_name().map(|name| name.to_os_string()), known.parent().map(Path::to_path_buf)) {
                (Some(name), Some(parent)) => {
                    rest.push(name);
                    known = parent;
                }
                _ => break,
            }
        }
        rest.iter().rev().fold(std::fs::canonicalize(&known).unwrap_or(known), |path, name| path.join(name))
    });
    for other in registered(main)? {
        if other != place && (other.starts_with(&place) || place.starts_with(&other)) {
            eprintln!("worktree:  removing {} (its branch is gone, and it is in the way of {})", other.display(), place.display());
            remove_worktree(main, &other);
        }
    }
    // 手で消された作業ツリーの登録が残っていると作れないので、掃除しておく。
    git_in(main, &["worktree", "prune"])?;
    // 作業ツリーでないのに残っているディレクトリ（前の置き方の入れ物など）は、作る邪魔になる。
    if target.exists() && !target.join(".git").exists() {
        std::fs::remove_dir_all(target).map_err(|e| format!("{}: {e}", target.display()))?;
    }
    Ok(())
}

fn add_detached(main: &Path, target: &Path, commit: &str) -> Result<(), String> {
    let path = target.to_str().ok_or("the workspace path is not valid UTF-8")?;
    git_in(main, &["worktree", "add", "--quiet", "--force", "--detach", path, commit]).map(|_| ())
}

/// ブランチの作業ツリー（`.worktrees/<ブランチ名>/`）を用意して、サーバーの先端に合わせる。無ければ、ブランチの
/// 先端から作る。
///
/// サーバー側のブランチが進んでいたら、進める。作り直されていたら（rebase など）、サーバーのものに合わせ直す
/// （ここにしか無いコミットは無いので、失うものは無い）。人が手で書き換えた未コミットの変更は、ぶつからない
/// かぎり残る。
///
/// 取り込み元のブランチ（`origin/<名前>`）は読むだけなので、いつも取り込み元の先端に合わせる。
pub fn ensure_branch(cache: &Cache, repo: &RepoSpec, branch: &str) -> Result<PathBuf, String> {
    let main = ensure_repo(cache, repo)?;
    let target = branch_dir(cache, repo, branch);
    if let Some(name) = branch.strip_prefix("origin/") {
        let reference = format!("upstream/{name}");
        if git_in(&main, &["rev-parse", "--verify", "--quiet", &format!("{reference}^{{commit}}")]).is_err() {
            return Err(format!("the branch '{branch}' does not exist in {}", repo.path));
        }
        prepare_worktrees(&main, &target)?;
        if target.join(".git").exists() {
            git_in(&target, &["checkout", "--quiet", "--force", "--detach", &reference])?;
        } else {
            add_detached(&main, &target, &reference)?;
        }
        return Ok(target);
    }
    let remote_branch = format!("origin/{branch}");
    if git_in(&main, &["rev-parse", "--verify", "--quiet", &format!("{remote_branch}^{{commit}}")]).is_err() {
        return Err(format!("the branch '{branch}' does not exist in {}", repo.path));
    }
    prepare_worktrees(&main, &target)?;
    // この clone に残っている、もう無いブランチ（`feat` があると、`feat/x` は作れない。その逆も）を消す。
    // その作業ツリーは、上で外してある。
    for stale in git_in(&main, &["for-each-ref", "--format=%(refname:short)", "refs/heads"])?.lines() {
        if stale.starts_with(&format!("{branch}/")) || branch.starts_with(&format!("{stale}/")) {
            let _ = git_in(&main, &["branch", "--quiet", "-D", stale]);
        }
    }
    if target.join(".git").exists() {
        follow(&target, &remote_branch);
    } else {
        let path = target.to_str().ok_or("the workspace path is not valid UTF-8")?;
        // ブランチが残っていれば（作業ツリーだけ消されていた）、それを取り出して、サーバーに合わせる。
        let local = format!("refs/heads/{branch}");
        if git_in(&main, &["rev-parse", "--verify", "--quiet", &local]).is_ok() {
            git_in(&main, &["worktree", "add", "--quiet", "--force", path, branch])?;
            follow(&target, &remote_branch);
        } else {
            git_in(&main, &["worktree", "add", "--quiet", "--force", "-b", branch, path, &remote_branch])?;
        }
    }
    Ok(target)
}

/// 作業ツリーを、サーバーのブランチ（`remote`）の先端に合わせる。そのまま進められるなら進め、サーバーの側で
/// 作り直されていたら（こちらの先端が、もうサーバーの履歴に無い）、サーバーのものに合わせ直す。
fn follow(target: &Path, remote: &str) {
    if git_in(target, &["merge", "--quiet", "--ff-only", remote]).is_ok() {
        return;
    }
    let behind = git_in(target, &["merge-base", "--is-ancestor", "HEAD", remote]).is_ok();
    if !behind {
        let _ = git_in(target, &["reset", "--quiet", "--hard", remote]);
    }
}

/// 既にあるブランチの作業ツリーを、サーバーの先端に合わせる（ほかのブランチも読ませる質問の前に使う）。
/// 取得は済んでいること（[`ensure_repo`]）。先端が動いたら `true`。
pub fn pull_index(index: &Path, branch: &str) -> bool {
    let before = head(index).ok();
    match branch.strip_prefix("origin/") {
        // 取り込み元のブランチは、取り込み元の先端に合わせる。
        Some(name) => {
            let _ = git_in(index, &["checkout", "--quiet", "--force", "--detach", &format!("upstream/{name}")]);
        }
        None => follow(index, &format!("origin/{branch}")),
    }
    head(index).ok() != before
}

/// gitant が `.worktrees/` の下に置いている作業ツリーを、全部。それぞれ、どのブランチのものか（`.worktrees/`
/// からの相対パス）を添える。前の置き方のまま残っているもの（`…/index`、`…/review`、`…/fix/thread-<番号>`）は、
/// どのブランチの作業ツリーとも言えないので `None`。
pub fn managed_worktrees(cache: &Cache, repo: &RepoSpec) -> Result<Vec<(PathBuf, Option<String>)>, String> {
    let main = cache.dir(&repo.path);
    let base = main.join(".worktrees");
    if !main.join(".git").exists() || !base.exists() {
        return Ok(Vec::new());
    }
    let base = std::fs::canonicalize(&base).unwrap_or(base);
    let mut found = Vec::new();
    for path in registered(&main)? {
        let Ok(inside) = path.strip_prefix(&base) else { continue };
        let parts: Vec<String> = inside.components().map(|part| part.as_os_str().to_string_lossy().into_owned()).collect();
        let leftover = match parts.as_slice() {
            [.., last] if parts.len() > 1 && (last == "index" || last == "review") => true,
            [.., fix, thread] if parts.len() > 2 && fix == "fix" && thread.starts_with("thread-") => true,
            [] => true,
            _ => false,
        };
        let branch = (!leftover).then(|| parts.join("/"));
        found.push((path, branch));
    }
    Ok(found)
}

/// いまチェックアウトしているコミット。
pub fn head(directory: &Path) -> Result<String, String> {
    git_in(directory, &["rev-parse", "HEAD"])
}

/// 作業ツリーのいまの中身（コミットされていない変更と新しいファイルを含む）を、git のツリーとして
/// 記録して、その ID を返す。作業ツリーにも、ステージの状態にも触らない。
///
/// エージェントの作業の前後でこれを取り、見比べることで、そのジョブが何を変えたかが分かる。
pub fn snapshot(directory: &Path) -> Result<String, String> {
    // ふだんのステージ（index）を汚さないよう、使い捨ての index で作る。
    // 同じプロセスの中で同時に取っても重ならない名前にする。
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let index = std::env::temp_dir().join(format!("gitant-index-{}-{}-{serial}", std::process::id(), now()));
    let run = |args: &[&str]| -> Result<String, String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(args)
            .env("GIT_INDEX_FILE", &index)
            .output()
            .map_err(|e| format!("could not run git: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            Err(format!(
                "git {} in {}: {}",
                args.first().unwrap_or(&""),
                directory.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    };
    let tree = run(&["read-tree", "HEAD"])
        .and_then(|_| run(&["add", "--all"]))
        .and_then(|_| run(&["write-tree"]));
    let _ = std::fs::remove_file(&index);
    tree
}

/// 作業ツリーの中身を、[`snapshot`] で記録した時点に戻す。コミットやブランチは動かさない。
/// 調査（`ask`）のジョブが、設定をすり抜けて何か書き換えていたときに使う。
pub fn restore(directory: &Path, tree: &str) -> Result<(), String> {
    // 新しく作られたファイルも対象にするため、いったん全部をステージに載せてから、ツリーの内容に合わせる。
    git_in(directory, &["add", "--all"])?;
    git_in(directory, &["read-tree", "--reset", "-u", tree])?;
    // ステージは元（HEAD）に戻す。作業ツリーの中身は、記録した時点のまま残る。
    git_in(directory, &["reset", "--quiet"])?;
    Ok(())
}

/// エージェントが勝手に作ったコミットを取り消して、`commit` に戻す。中身は、コミットされていない変更として残る。
pub fn uncommit(directory: &Path, commit: &str) -> Result<(), String> {
    git_in(directory, &["reset", "--quiet", "--mixed", commit]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "init.defaultBranch=main"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// 「サーバー」の bare リポジトリ（`<root>/server/acme/cli.git`）と、このワーカーの置き場（`<root>/home`）。
    /// main に README.md、そこから切った feature に a.txt がある。
    fn setup(name: &str) -> (PathBuf, Cache, RepoSpec) {
        let root = std::env::temp_dir().join(format!("gitant-worker-checkout-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bare = root.join("server/acme/cli.git");
        std::fs::create_dir_all(&bare).unwrap();
        git(&bare, &["init", "--quiet", "--bare", "."]);
        let seed = root.join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        git(&seed, &["init", "--quiet", "."]);
        std::fs::write(seed.join("README.md"), "hello\n").unwrap();
        git(&seed, &["add", "."]);
        git(&seed, &["commit", "--quiet", "-m", "first"]);
        git(&seed, &["checkout", "--quiet", "-b", "feature"]);
        std::fs::write(seed.join("a.txt"), "one\n").unwrap();
        git(&seed, &["add", "."]);
        git(&seed, &["commit", "--quiet", "-m", "add a"]);
        git(&seed, &["push", "--quiet", bare.to_str().unwrap(), "main", "feature"]);
        // サーバーの場所は、ふつうは URL。テストでは、ディスクの上の場所をそのまま使う。
        let cache = Cache::new(&root.join("home"), root.join("server").to_str().unwrap());
        (root, cache, RepoSpec { path: "acme/cli".to_string(), default_branch: "main".to_string() })
    }

    #[test]
    fn what_an_agent_changed_or_committed_is_undone_and_ignored_files_stay() {
        let (root, cache, repo) = setup("readonly");
        let index = ensure_branch(&cache, &repo, "feature").unwrap();
        assert_eq!(std::fs::read_to_string(index.join("a.txt")).unwrap(), "one\n");
        std::fs::write(index.join(".gitignore"), "node_modules/\n").unwrap();
        git(&index, &["add", ".gitignore"]);
        git(&index, &["commit", "--quiet", "-m", "ignore"]);
        let (before, started_at) = (snapshot(&index).unwrap(), head(&index).unwrap());

        // エージェントが、ファイルを書き換え、新しいファイルを作り、コミットまでした。依存も入れた。
        std::fs::write(index.join("a.txt"), "changed\n").unwrap();
        std::fs::write(index.join("new.txt"), "new\n").unwrap();
        git(&index, &["add", "a.txt"]);
        git(&index, &["commit", "--quiet", "-m", "by the agent"]);
        std::fs::create_dir_all(index.join("node_modules")).unwrap();
        std::fs::write(index.join("node_modules/dep.js"), "x\n").unwrap();

        assert_ne!(head(&index).unwrap(), started_at);
        uncommit(&index, &started_at).unwrap();
        assert_ne!(snapshot(&index).unwrap(), before);
        restore(&index, &before).unwrap();
        assert_eq!(head(&index).unwrap(), started_at);
        assert_eq!(snapshot(&index).unwrap(), before);
        assert_eq!(std::fs::read_to_string(index.join("a.txt")).unwrap(), "one\n");
        assert!(!index.join("new.txt").exists());
        // git が無視するもの（入れた依存）は、次の依頼のために残る。
        assert!(index.join("node_modules/dep.js").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_worktree_of_a_branch_follows_the_server_even_after_a_rebase() {
        let (root, cache, repo) = setup("follow");
        let bare = root.join("server/acme/cli.git");
        let index = ensure_branch(&cache, &repo, "feature").unwrap();
        let first = head(&index).unwrap();

        // サーバーでブランチが進んだ。
        let seed = root.join("seed");
        std::fs::write(seed.join("b.txt"), "two\n").unwrap();
        git(&seed, &["add", "."]);
        git(&seed, &["commit", "--quiet", "-m", "add b"]);
        git(&seed, &["push", "--quiet", bare.to_str().unwrap(), "feature"]);
        let index = ensure_branch(&cache, &repo, "feature").unwrap();
        assert_eq!(head(&index).unwrap(), git(&seed, &["rev-parse", "HEAD"]));
        assert!(index.join("b.txt").exists());

        // サーバーでブランチが作り直された（rebase して force push）。
        git(&seed, &["reset", "--quiet", "--hard", &first]);
        std::fs::write(seed.join("c.txt"), "three\n").unwrap();
        git(&seed, &["add", "."]);
        git(&seed, &["commit", "--quiet", "-m", "add c instead"]);
        git(&seed, &["push", "--quiet", "--force", bare.to_str().unwrap(), "feature"]);
        let index = ensure_branch(&cache, &repo, "feature").unwrap();
        assert_eq!(head(&index).unwrap(), git(&seed, &["rev-parse", "HEAD"]));
        assert!(index.join("c.txt").exists() && !index.join("b.txt").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_branch_has_its_worktree_in_a_directory_of_its_name() {
        let (root, cache, repo) = setup("layout");
        let bare = root.join("server/acme/cli.git");
        let seed = root.join("seed");
        git(&seed, &["push", "--quiet", bare.to_str().unwrap(), "feature:feat/deep/x"]);
        let plain = ensure_branch(&cache, &repo, "feature").unwrap();
        let nested = ensure_branch(&cache, &repo, "feat/deep/x").unwrap();
        assert!(plain.ends_with(".worktrees/feature") && nested.ends_with(".worktrees/feat/deep/x"));
        assert!(plain.join("a.txt").exists() && nested.join("a.txt").exists());
        let mut branches: Vec<String> = managed_worktrees(&cache, &repo).unwrap().into_iter().filter_map(|(_, branch)| branch).collect();
        branches.sort();
        assert_eq!(branches, ["feat/deep/x", "feature"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn worktrees_laid_out_the_old_way_are_moved_up_and_the_others_removed() {
        let (root, cache, repo) = setup("adopt");
        let main = ensure_repo(&cache, &repo).unwrap();
        // 前の置き方: `.worktrees/feature/index`、その隣に `review` と `fix/thread-7`。
        let old = main.join(".worktrees/feature");
        git(&main, &["worktree", "add", "--quiet", "-b", "feature", old.join("index").to_str().unwrap(), "origin/feature"]);
        git(&main, &["worktree", "add", "--quiet", "--detach", old.join("review").to_str().unwrap(), "origin/feature"]);
        git(&main, &["worktree", "add", "--quiet", "--detach", old.join("fix/thread-7").to_str().unwrap(), "origin/feature"]);
        // 入れてあった依存（git が見ないファイル）。
        std::fs::create_dir_all(old.join("index/node_modules")).unwrap();
        std::fs::write(old.join("index/node_modules/dep.js"), "x\n").unwrap();

        let now = ensure_branch(&cache, &repo, "feature").unwrap();
        assert_eq!(now, old);
        assert!(now.join(".git").is_file() && now.join("a.txt").exists());
        assert!(now.join("node_modules/dep.js").exists(), "what was installed moves along");
        assert!(!now.join("index").exists() && !now.join("review").exists() && !now.join("fix").exists());
        assert_eq!(git(&now, &["branch", "--show-current"]), "feature");
        let all = managed_worktrees(&cache, &repo).unwrap();
        assert_eq!(all.iter().map(|(_, branch)| branch.as_deref()).collect::<Vec<_>>(), [Some("feature")]);
        // もう一度呼んでも、そのまま。
        assert_eq!(ensure_branch(&cache, &repo, "feature").unwrap(), old);
        assert!(now.join("node_modules/dep.js").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_worktree_of_a_branch_that_is_gone_makes_way_for_one_inside_or_around_it() {
        let (root, cache, repo) = setup("overlap");
        let bare = root.join("server/acme/cli.git");
        let seed = root.join("seed");
        let outer = ensure_branch(&cache, &repo, "feature").unwrap();
        // サーバーで `feature` が消えて、`feature/x` ができた（git は、この 2 つを同時には持てない）。
        git(&bare, &["update-ref", "-d", "refs/heads/feature"]);
        git(&seed, &["push", "--quiet", bare.to_str().unwrap(), "feature:feature/x"]);
        let inner = ensure_branch(&cache, &repo, "feature/x").unwrap();
        assert!(inner.ends_with(".worktrees/feature/x") && inner.join(".git").is_file() && inner.join("a.txt").exists());
        assert!(!outer.join(".git").exists(), "the old worktree is no longer one");
        // その逆: `feature/x` が消えて、`feature` が戻った。
        git(&bare, &["update-ref", "-d", "refs/heads/feature/x"]);
        git(&seed, &["push", "--quiet", bare.to_str().unwrap(), "feature"]);
        let back = ensure_branch(&cache, &repo, "feature").unwrap();
        assert!(back.join(".git").is_file() && back.join("a.txt").exists() && !back.join("x").exists());
        let all = managed_worktrees(&cache, &repo).unwrap();
        assert_eq!(all.iter().map(|(_, branch)| branch.as_deref()).collect::<Vec<_>>(), [Some("feature")]);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
