//! bare リポジトリの読み取り（ツリー、ファイル、履歴、diff）。
//!
//! すべて `git` の子プロセスで行い、結果を保持しない。メモリを使うのはリクエスト中だけで、
//! 大きくなりうる出力（ファイル本体、diff）は呼び出し側がサイズを確かめるか上限付きで読む。

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{ChildStdout, Command};

pub struct GitRepo {
    dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RefKind {
    Branch,
    Tag,
    /// 取り込み元のブランチ。名前は `origin/<ブランチ>`。
    Remote,
}

#[derive(Debug, Clone)]
pub struct RefInfo {
    pub kind: RefKind,
    pub name: String,
    pub sha: String,
    pub when: String,
    pub subject: String,
}

#[derive(Debug, PartialEq)]
pub enum EntryKind {
    Tree,
    Blob,
    /// サブモジュール（gitlink）。中身は持たない。
    Commit,
}

#[derive(Debug)]
pub struct TreeEntry {
    pub kind: EntryKind,
    pub name: String,
    pub size: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct CommitSummary {
    pub sha: String,
    pub author: String,
    pub when: String,
    pub subject: String,
}

impl CommitSummary {
    pub fn short(&self) -> &str {
        short_sha(&self.sha)
    }
}

#[derive(Debug)]
pub struct CommitDetail {
    pub sha: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    pub date: String,
    pub subject: String,
    pub body: String,
}

pub fn short_sha(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

const FIELD: char = '\x1f';

impl GitRepo {
    pub fn new(repos_dir: &Path, full_path: &str) -> Self {
        GitRepo {
            dir: crate::git::repo_dir(repos_dir, full_path),
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new("git");
        command
            .arg("--git-dir")
            .arg(&self.dir)
            // 非 ASCII のパスを 8 進エスケープせずそのまま出力させる。
            .args(["-c", "core.quotePath=false", "--no-pager"])
            .stdin(Stdio::null());
        command
    }

    /// 成功時の標準出力。git が非ゼロで終われば `None`（「存在しない」を表すのに使う）。
    async fn try_output(&self, args: &[&str]) -> io::Result<Option<Vec<u8>>> {
        let output = self.command().args(args).stderr(Stdio::null()).output().await?;
        Ok(output.status.success().then_some(output.stdout))
    }

    async fn output(&self, args: &[&str]) -> io::Result<Vec<u8>> {
        let output = self.command().args(args).output().await?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(io::Error::other(format!(
                "git {}: {}",
                args.first().unwrap_or(&""),
                String::from_utf8_lossy(&output.stderr).trim()
            )))
        }
    }

    /// 差分を読む。大きすぎるファイルは中身だけを落とし（見出しは残す）、全体が `cap` を超えたあとの
    /// ファイルも見出しだけにする。中身を落としたファイルがあれば `true` を返す。
    async fn diff_output(&self, args: &[&str], cap: usize) -> io::Result<(String, bool)> {
        /// 1ファイルの差分として載せる上限。
        const PER_FILE: usize = 256 * 1024;
        /// これ以上は読まない（途方もなく大きな差分で待たせ続けないため）。
        const READ_LIMIT: usize = 512 * 1024 * 1024;

        let mut child = self
            .command()
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut reader = BufReader::with_capacity(64 * 1024, child.stdout.take().expect("stdout is piped"));
        let mut splitter = crate::diff::Splitter::new(PER_FILE, cap);
        let (mut read, mut cut) = (0usize, false);
        loop {
            let chunk = reader.fill_buf().await?;
            if chunk.is_empty() {
                break;
            }
            let length = chunk.len();
            splitter.feed(chunk);
            reader.consume(length);
            read += length;
            if read > READ_LIMIT {
                cut = true;
                let _ = child.start_kill();
                break;
            }
        }
        let _ = child.wait().await;
        let (bytes, limited) = splitter.finish();
        Ok((String::from_utf8_lossy(&bytes).into_owned(), limited || cut))
    }

    /// ブランチとタグ。ブランチが先、それぞれ名前順。
    pub async fn refs(&self) -> io::Result<Vec<RefInfo>> {
        self.refs_in(&["refs/heads", "refs/tags"]).await
    }

    /// ブランチ、タグ、取り込み元のブランチ（`origin/...`）。
    pub async fn refs_with_remotes(&self) -> io::Result<Vec<RefInfo>> {
        self.refs_in(&["refs/heads", "refs/tags", "refs/remotes/origin"]).await
    }

    async fn refs_in(&self, places: &[&str]) -> io::Result<Vec<RefInfo>> {
        let mut args = vec!["for-each-ref", "--format=%(refname)%1f%(objectname)%1f%(creatordate:relative)%1f%(subject)"];
        args.extend(places);
        let out = self.output(&args).await?;
        Ok(String::from_utf8_lossy(&out)
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(4, FIELD);
                let refname = fields.next()?;
                let (kind, name) = if let Some(name) = refname.strip_prefix("refs/heads/") {
                    (RefKind::Branch, name)
                } else if let Some(name) = refname.strip_prefix("refs/remotes/") {
                    (RefKind::Remote, name)
                } else {
                    (RefKind::Tag, refname.strip_prefix("refs/tags/")?)
                };
                Some(RefInfo {
                    kind,
                    name: name.to_string(),
                    sha: fields.next()?.to_string(),
                    when: fields.next()?.to_string(),
                    subject: fields.next().unwrap_or("").to_string(),
                })
            })
            .collect())
    }

    /// `ours` にだけあるコミットの数と、`theirs` にだけあるコミットの数。どちらも SHA で渡す。
    pub async fn ahead_behind(&self, ours: &str, theirs: &str) -> io::Result<Option<(u32, u32)>> {
        let range = format!("{ours}...{theirs}");
        let out = self.try_output(&["rev-list", "--left-right", "--count", &range]).await?;
        Ok(out.and_then(|bytes| {
            let text = String::from_utf8_lossy(&bytes);
            let mut numbers = text.split_whitespace().map(str::parse::<u32>);
            Some((numbers.next()?.ok()?, numbers.next()?.ok()?))
        }))
    }

    /// ブランチ名・タグ名・SHA などをコミットの SHA に解決する。
    pub async fn resolve(&self, rev: &str) -> io::Result<Option<String>> {
        // `--end-of-options` により、`-` で始まる入力もオプションとして解釈されない。
        let spec = format!("{rev}^{{commit}}");
        let out = self
            .try_output(&["rev-parse", "--verify", "--quiet", "--end-of-options", &spec])
            .await?;
        Ok(out.map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string()))
    }

    /// `sha:path` の種類（"blob" / "tree" など）。存在しなければ `None`。
    /// `sha` は `resolve` 済みの 16 進文字列であること（引数が `-` で始まらない保証になる）。
    pub async fn object_type(&self, sha: &str, path: &str) -> io::Result<Option<String>> {
        let spec = format!("{sha}:{path}");
        let out = self.try_output(&["cat-file", "-t", &spec]).await?;
        Ok(out.map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string()))
    }

    pub async fn blob_size(&self, sha: &str, path: &str) -> io::Result<u64> {
        let spec = format!("{sha}:{path}");
        let out = self.output(&["cat-file", "-s", &spec]).await?;
        String::from_utf8_lossy(&out)
            .trim()
            .parse()
            .map_err(|_| io::Error::other("unexpected cat-file -s output"))
    }

    /// ファイル全体を読む。事前に `blob_size` で大きさを確かめること。
    pub async fn blob(&self, sha: &str, path: &str) -> io::Result<Vec<u8>> {
        let spec = format!("{sha}:{path}");
        self.output(&["cat-file", "blob", &spec]).await
    }

    /// ファイル内容をストリームで読む。子プロセスは読み終わり（または切断）後に回収される。
    pub fn blob_stream(&self, sha: &str, path: &str) -> io::Result<ChildStdout> {
        let mut child = self
            .command()
            .args(["cat-file", "blob", &format!("{sha}:{path}")])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdout = child.stdout.take().expect("stdout is piped");
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        Ok(stdout)
    }

    /// ディレクトリの中身。ディレクトリが先、それぞれ名前順。
    pub async fn tree(&self, sha: &str, path: &str) -> io::Result<Vec<TreeEntry>> {
        let spec = format!("{sha}:{path}");
        let out = self.output(&["ls-tree", "-z", "-l", &spec]).await?;
        let mut entries: Vec<TreeEntry> = String::from_utf8_lossy(&out)
            .split('\0')
            .filter_map(parse_tree_entry)
            .collect();
        entries.sort_by(|a, b| {
            let rank = |e: &TreeEntry| e.kind == EntryKind::Blob;
            rank(a).cmp(&rank(b)).then_with(|| a.name.cmp(&b.name))
        });
        Ok(entries)
    }

    /// `spec` はコミット（そこから遡る）か `base..head` 形式の範囲。新しい順。
    pub async fn log(&self, spec: &str, skip: usize, count: usize) -> io::Result<Vec<CommitSummary>> {
        let out = self
            .output(&[
                "log",
                "-z",
                "--format=%H%x1f%an%x1f%ar%x1f%s",
                &format!("--skip={skip}"),
                &format!("--max-count={count}"),
                spec,
            ])
            .await?;
        Ok(String::from_utf8_lossy(&out)
            .split('\0')
            .filter_map(|record| {
                let mut fields = record.splitn(4, FIELD);
                Some(CommitSummary {
                    sha: fields.next().filter(|sha| !sha.is_empty())?.to_string(),
                    author: fields.next()?.to_string(),
                    when: fields.next()?.to_string(),
                    subject: fields.next().unwrap_or("").to_string(),
                })
            })
            .collect())
    }

    pub async fn commit(&self, sha: &str) -> io::Result<CommitDetail> {
        let out = self
            .output(&[
                "show",
                "-s",
                "--date=format-local:%Y-%m-%d %H:%M",
                "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%ad%x1f%s%x1f%b",
                sha,
            ])
            .await?;
        let text = String::from_utf8_lossy(&out);
        let mut fields = text.splitn(7, FIELD);
        let mut next = || fields.next().unwrap_or("").to_string();
        Ok(CommitDetail {
            sha: next(),
            parents: next().split_whitespace().map(str::to_string).collect(),
            author: next(),
            email: next(),
            date: next(),
            subject: next(),
            body: next().trim_end().to_string(),
        })
    }

    /// コミットが持ち込んだ変更の unified diff（マージコミットは第1親との差分）。
    /// 大きすぎるファイルの中身を落としたら、2番目の戻り値が `true` になる。
    pub async fn commit_diff(&self, commit: &CommitDetail, cap: usize) -> io::Result<(String, bool)> {
        match commit.parents.first() {
            Some(parent) => self.diff(parent, &commit.sha, cap).await,
            None => {
                let mut args = vec!["diff-tree", "-p", "--root", "--no-commit-id"];
                args.extend(DIFF_FLAGS);
                args.push(commit.sha.as_str());
                self.diff_output(&args, cap).await
            }
        }
    }

    /// `rev` から辿れるコミットの数。
    pub async fn commit_count(&self, rev: &str) -> io::Result<usize> {
        let out = self.output(&["rev-list", "--count", "--end-of-options", rev]).await?;
        Ok(String::from_utf8_lossy(&out).trim().parse().unwrap_or(0))
    }

    /// 2つのコミット間で変更のあったファイルの数。
    /// 2つのコミットの間で変わったファイルの数と、追加・削除された行数の合計。
    pub async fn diff_totals(&self, base: &str, head: &str) -> io::Result<(usize, usize, usize)> {
        let out = self.output(&["diff", "--numstat", "-M", base, head]).await?;
        let (mut files, mut additions, mut deletions) = (0, 0, 0);
        for line in String::from_utf8_lossy(&out).lines() {
            let mut columns = line.split('\t');
            let (Some(added), Some(deleted)) = (columns.next(), columns.next()) else { continue };
            files += 1;
            // バイナリは `-` と出る。行数には数えない。
            additions += added.parse::<usize>().unwrap_or(0);
            deletions += deleted.parse::<usize>().unwrap_or(0);
        }
        Ok((files, additions, deletions))
    }

    /// 2つのコミット間の unified diff。
    pub async fn diff(&self, base: &str, head: &str, cap: usize) -> io::Result<(String, bool)> {
        let mut args = vec!["diff"];
        args.extend(DIFF_FLAGS);
        args.extend([base, head]);
        self.diff_output(&args, cap).await
    }

    /// いちばん新しいブランチ先端のコミット時刻。空のリポジトリなら `None`。
    pub async fn last_commit_time(&self) -> io::Result<Option<i64>> {
        let out = self
            .try_output(&[
                "for-each-ref",
                "--sort=-committerdate",
                "--count=1",
                "--format=%(committerdate:unix)",
                "refs/heads",
            ])
            .await?;
        Ok(out.and_then(|bytes| String::from_utf8_lossy(&bytes).trim().parse().ok()))
    }

    // ---- ブランチ間の関係とマージ ----

    /// ブランチの先端。`origin/<名前>` は取り込み元のブランチを指す。
    pub async fn branch_sha(&self, branch: &str) -> io::Result<Option<String>> {
        let place = if crate::pulls::is_origin(branch) { "refs/remotes" } else { "refs/heads" };
        self.resolve(&format!("{place}/{branch}")).await
    }

    pub async fn merge_base(&self, a: &str, b: &str) -> io::Result<Option<String>> {
        let out = self.try_output(&["merge-base", a, b]).await?;
        Ok(out
            .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
            .filter(|sha| !sha.is_empty()))
    }

    /// `base..head` に含まれるコミット数。
    pub async fn count_commits(&self, base: &str, head: &str) -> io::Result<usize> {
        let out = self.output(&["rev-list", "--count", &format!("{base}..{head}")]).await?;
        Ok(String::from_utf8_lossy(&out).trim().parse().unwrap_or(0))
    }

    /// 作業ツリーを使わずに `source` を `target` へマージした結果を求める（参照は動かさない）。
    pub async fn merge_tree(&self, target: &str, source: &str) -> io::Result<MergeCheck> {
        let output = self
            .command()
            .args(["merge-tree", "--write-tree", "--name-only", "--no-messages", target, source])
            .stderr(Stdio::piped())
            .output()
            .await?;
        let text = String::from_utf8_lossy(&output.stdout);
        let mut lines = text.lines();
        let tree = lines.next().unwrap_or("").to_string();
        match output.status.code() {
            Some(0) => Ok(MergeCheck::Clean { tree }),
            // 終了コード 1 は「コンフリクトあり」。2行目以降が該当ファイル。
            Some(1) => Ok(MergeCheck::Conflicts(
                lines.filter(|line| !line.is_empty()).map(str::to_string).collect(),
            )),
            _ => Err(io::Error::other(format!(
                "git merge-tree: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))),
        }
    }

    /// ツリーからコミットを作り、その SHA を返す（参照は動かさない）。
    pub async fn commit_tree(
        &self,
        tree: &str,
        parents: &[&str],
        message: &str,
        name: &str,
        email: &str,
    ) -> io::Result<String> {
        let mut command = self.command();
        command.args(["commit-tree", tree]);
        for parent in parents {
            command.args(["-p", parent]);
        }
        let output = command
            .args(["-m", message])
            .env("GIT_AUTHOR_NAME", name)
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_COMMITTER_NAME", name)
            .env("GIT_COMMITTER_EMAIL", email)
            .output()
            .await?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git commit-tree: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// ブランチを `old` から `new` へ進める。その間に誰かが push して `old` でなくなっていれば
    /// 何もせず `false` を返す（上書きで他人のコミットを消さない）。
    pub async fn move_branch(&self, branch: &str, new: &str, old: &str) -> io::Result<bool> {
        let refname = format!("refs/heads/{branch}");
        Ok(self.try_output(&["update-ref", &refname, new, old]).await?.is_some())
    }

    /// ブランチが `old` を指している場合に限り削除する。
    pub async fn delete_branch(&self, branch: &str, old: &str) -> io::Result<bool> {
        let refname = format!("refs/heads/{branch}");
        Ok(self.try_output(&["update-ref", "-d", &refname, old]).await?.is_some())
    }
}

const DIFF_FLAGS: [&str; 4] = ["--no-color", "--no-ext-diff", "--no-textconv", "-M"];

#[derive(Debug, PartialEq)]
pub enum MergeCheck {
    Clean { tree: String },
    /// コンフリクトしたファイルのパス。
    Conflicts(Vec<String>),
}

/// `ls-tree -l` の1レコード: `<mode> <type> <oid> <size>\t<name>`
fn parse_tree_entry(record: &str) -> Option<TreeEntry> {
    let (meta, name) = record.split_once('\t')?;
    let mut meta = meta.split_whitespace();
    let _mode = meta.next()?;
    let kind = match meta.next()? {
        "tree" => EntryKind::Tree,
        "blob" => EntryKind::Blob,
        _ => EntryKind::Commit,
    };
    let _oid = meta.next()?;
    Some(TreeEntry {
        kind,
        name: name.to_string(),
        size: meta.next().and_then(|size| size.parse().ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ls_tree_records() {
        let file = parse_tree_entry("100644 blob 3b18e512dba79e4c8300dd08aeb37f8e728b8dad      12\tREAD ME.md").unwrap();
        assert_eq!(file.kind, EntryKind::Blob);
        assert_eq!(file.name, "READ ME.md");
        assert_eq!(file.size, Some(12));

        let dir = parse_tree_entry("040000 tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904       -\tsrc").unwrap();
        assert_eq!(dir.kind, EntryKind::Tree);
        assert_eq!(dir.size, None);

        let sub = parse_tree_entry("160000 commit 4b825dc642cb6eb9a060e54bf8d69288fbee4904       -\tvendor").unwrap();
        assert_eq!(sub.kind, EntryKind::Commit);
        assert!(parse_tree_entry("").is_none());
    }

    #[test]
    fn short_sha_is_safe_on_short_input() {
        assert_eq!(short_sha("0123456789abcdef"), "01234567");
        assert_eq!(short_sha("abc"), "abc");
    }
}
