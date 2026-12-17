//! ジョブを 1 件処理する: 作業場所を用意し、エージェントの CLI を動かして、結果をまとめる。
//!
//! エージェントは、読んで答えるだけ（質問、環境づくりのスクリプトの提案）: 書き込めない設定で
//! CLI を起動し、何か変わっていても元に戻す。環境づくりのスクリプトの実行だけは、エージェントを動かさずに、
//! 利用者が許可したスクリプトを流す。
//!
//! 質問文はサーバーが作る。ここで足すのは、このワーカーのディスクの上の場所（ほかのブランチの作業ツリー、
//! グループの issue のほかのリポジトリ、添付画像）だけ。
//!
//! うまくいかなかったとき（CLI が起動できない、時間切れ、回答が無い、など）は、原因を返す。サーバーは
//! スレッドには何も投稿せず、ジョブを `error` にする。

use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::agentcfg::{self, AgentCommand};
use crate::checkout::{self as workspace, Cache, RepoLock};
use crate::protocol::{self, AnswerShape, JobResult, JobSpec, RepoSpec, TargetSpec, Work};
use crate::run::{final_answer, run_agent};
use crate::tokens;

type Result<T = ()> = std::result::Result<T, String>;

/// ジョブを処理する。うまくいかなければ、原因を入れた結果を返す。
pub fn run(home: &Path, url: &str, spec: &JobSpec) -> JobResult {
    match work(home, url, spec) {
        Ok(result) => result,
        Err(error) => JobResult { error: Some(error), ..JobResult::default() },
    }
}

fn describe(spec: &JobSpec, command: &AgentCommand, directory: &Path) {
    eprintln!("job:       {} {} ({}, thread {})", spec.queue, spec.id, spec.reference, spec.thread);
    eprintln!("agent:     {} ({})", spec.agent, spec.display_name);
    eprintln!("kind:      {}", spec.kind);
    if let Some(repo) = &spec.repo {
        eprintln!("repo:      {} at {}", repo.path, spec.branch);
    }
    eprintln!("directory: {}", directory.display());
    eprintln!("command:   {}", command.command.join(" "));
    eprintln!("timeout:   {}s", command.timeout_secs);
    eprintln!("prompt:    {} bytes", spec.prompt.len());
}

/// 回答を、決められた長さに収める。
fn shape(answer: &str, shape: &AnswerShape) -> String {
    let AnswerShape::Text { cut } = shape;
    let (kept, was_cut) = tokens::limit(answer, *cut);
    if was_cut {
        eprintln!("answer:    cut to {cut} tokens");
    }
    kept
}

fn work(home: &Path, url: &str, spec: &JobSpec) -> Result<JobResult> {
    // 既定のコマンドが参照する設定ファイルが、まだ無ければ作っておく。
    agentcfg::install_agent_settings(home)?;
    let cache = Cache::new(home, url);
    let mut command = match &spec.work {
        // 環境づくりのスクリプトの実行では、エージェントを動かさない。
        Work::Setup { .. } => AgentCommand { command: Vec::new(), timeout_secs: 1, format: agentcfg::AnswerFormat::Text },
        _ => agentcfg::command_for(home, spec)?,
    };
    let identity = (spec.display_name.as_str(), format!("{}@gitant.localhost", spec.agent));
    let identity = (identity.0, identity.1.as_str());

    let Some(repo) = &spec.repo else {
        // 作業するリポジトリが無い。空の置き場で動かす。
        let empty = cache.root().join(".empty");
        std::fs::create_dir_all(&empty).map_err(|e| format!("{}: {e}", empty.display()))?;
        describe(spec, &command, &empty);
        let answer = run_agent(home, &command, &empty, &spec.prompt, Some(identity)).and_then(|output| final_answer(command.format, &output))?;
        return Ok(JobResult { answer: shape(&answer, &spec.answer), ..JobResult::default() });
    };
    if let Work::Setup { script, hash, timeout_secs } = &spec.work {
        // 環境づくり: 利用者が許可したスクリプトを流す。エージェントは動かさない。
        if !crate::setup::allowed() {
            return Err("This worker does not run setup scripts: it runs on a computer of its own, not in a container. \
                        Install what the repository needs on that computer yourself."
                .to_string());
        }
        let _lock = RepoLock::take(&cache, repo)?;
        let directory = workspace::ensure_repo(&cache, repo)?;
        eprintln!("setup:     running the script of {} in {}", repo.path, directory.display());
        let started = Instant::now();
        let (code, output) = crate::setup::run(home, &directory, script, *timeout_secs)?;
        eprintln!("setup:     ended with {code:?} after {:.1}s", started.elapsed().as_secs_f32());
        if code == Some(0) {
            crate::setup::mark_applied(repo, hash);
        }
        // 作業ツリーに残ったもの（ビルドの成果など）は、次の依頼の前に片付く。
        return Ok(JobResult { answer: output, exit_code: code, ..JobResult::default() });
    }
    if let Some(setup) = &spec.setup {
        // 新しいコンテナでは、入れてあったものが消えている。先に、許可済みのスクリプトを流し直す。
        // 同じリポジトリの依頼が並んで始まっても、流すのは 1 回だけになるよう、鍵を持って行う。
        let _lock = RepoLock::take(&cache, repo)?;
        if crate::setup::allowed() && !crate::setup::applied(repo, &setup.hash) {
            let directory = workspace::ensure_repo(&cache, repo)?;
            crate::setup::ensure(home, &directory, repo, setup)?;
        }
    }
    // ブランチを決めてある依頼（review の質問、ブランチを決めた issue の質問）は、そのブランチの作業ツリーで動かす。
    let lock = RepoLock::take(&cache, repo)?;
    let directory = if spec.on_branch {
        workspace::ensure_branch(&cache, repo, &spec.branch).map_err(|error| {
            if spec.on_issue {
                // 黙って既定ブランチを読むと、違う内容について答えることになる。
                format!(
                    "This issue is set to the branch `{}`, but it could not be checked out ({error}).                      Edit the issue to choose another branch, or the default one.",
                    spec.branch
                )
            } else {
                error
            }
        })?
    } else {
        workspace::ensure_repo(&cache, repo)?
    };
    // このワーカーのディスクの上の場所を、質問文に書き足す。作業ツリーを先端に合わせるので、鍵を持っている間に済ませる。
    let mut prompt = spec.prompt.clone();
    let (note, _run_dir) = local_notes(home, &cache, spec, repo, &directory, &mut command)?;
    prompt = prompt.replacen(protocol::LOCAL_NOTES, &note, 1);
    drop(lock);
    describe(spec, &command, &directory);
    // エージェントは読むだけ。編集の道具は渡していないが、コマンドで何か書き換えたりコミットしたりしていたら、
    // あとで始める前の状態に戻す（サンドボックスの無い所では、コマンドを止めるものが無い）。
    let before = workspace::snapshot(&directory)?;
    let started_at = workspace::head(&directory).ok();

    let started = Instant::now();
    let output = run_agent(home, &command, &directory, &prompt, Some(identity));
    eprintln!("took:      {:.1}s", started.elapsed().as_secs_f32());
    let answer = output.and_then(|output| final_answer(command.format, &output));

    if let Some(commit) = started_at.filter(|commit| workspace::head(&directory).is_ok_and(|now| now != *commit)) {
        eprintln!("changes:   the agent made a commit; taking it back");
        workspace::uncommit(&directory, &commit)?;
    }
    if workspace::snapshot(&directory)? != before {
        eprintln!("changes:   undone (an agent may not leave changes behind)");
        workspace::restore(&directory, &before)?;
    }
    Ok(JobResult { answer: shape(&answer?, &spec.answer), ..JobResult::default() })
}

/// この実行のためだけに作った設定ファイルの置き場。捨てると消える。
struct RunDir(Option<PathBuf>);

impl Drop for RunDir {
    fn drop(&mut self) {
        if let Some(directory) = &self.0 {
            let _ = std::fs::remove_dir_all(directory);
        }
    }
}

fn branch_name(target: &TargetSpec) -> &str {
    target.branch.as_deref().unwrap_or(&target.repo.default_branch)
}

/// このワーカーのディスクの上の場所を、質問文に書き足す文にする。あわせて、エージェントが読んでよい範囲を
/// 決める。
///
/// issue の質問:
///
/// - ふつう: 作業ディレクトリ（issue のブランチの作業ツリー、または既定ブランチ）だけ。ほかの作業ツリーは読ませない
/// - ほかのブランチも読ませる質問（入力欄のチェックボックス）: ほかのブランチの作業ツリーを
///   サーバーの先端に合わせて、読ませる
///
/// グループの issue: 対象のほかのリポジトリも用意して、読ませる。
///
/// 既定の Claude Code の呼び出しなら、設定でも読めない場所を決める（ファイルを読む道具と、コマンドの
/// サンドボックスの両方）。ほかのコマンド（Codex や自分で書いたもの）は、質問文で伝えるだけになる。
/// 同じ clone を共有しているので、git でほかのブランチを読むことは設定では止められない。
fn local_notes(home: &Path, cache: &Cache, spec: &JobSpec, repo: &RepoSpec, directory: &Path, command: &mut AgentCommand) -> Result<(String, RunDir)> {
    let notes = &spec.notes;
    if notes.ask.is_none() && notes.group.is_none() {
        return Ok((String::new(), RunDir(None)));
    }
    let (mut readable, mut denied): (Vec<(String, PathBuf)>, Vec<PathBuf>) = (Vec::new(), Vec::new());
    let mut note = String::new();
    let all = notes.ask == Some(true);
    // `path` 以外の、そのリポジトリの作業ツリーを、読ませるもの（ブランチの作業ツリー）と読ませないものに分ける。
    // 読ませるものは、先にサーバーの先端に合わせる。
    type Sorted = (Vec<(String, PathBuf)>, Vec<PathBuf>);
    let sort_out = |repo: &RepoSpec, path: &Path, label: &dyn Fn(&str) -> String| -> Result<Sorted> {
        let (mut readable, mut denied) = (Vec::new(), Vec::new());
        let here = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        for (other, branch) in workspace::managed_worktrees(cache, repo)? {
            if other == here {
                continue;
            }
            match branch {
                Some(branch) if all => {
                    if workspace::pull_index(&other, &branch) {
                        eprintln!("pulled:    {} at {branch}", repo.path);
                    }
                    readable.push((label(&branch), other));
                }
                _ => denied.push(other),
            }
        }
        Ok((readable, denied))
    };
    if notes.ask.is_some() {
        let (more, shut) = sort_out(repo, directory, &|branch| branch.to_string())?;
        readable.extend(more);
        denied.extend(shut);
        eprintln!("reads:     {}", if all { "the other branches too" } else { "this branch only" });
    }
    let branches: Vec<(String, PathBuf)> = readable.clone();
    // グループの issue: 対象のほかのリポジトリも読ませる。そこでも、頼まれていなければ、対象のブランチ以外の
    // 作業ツリーは読ませない。
    let mut group_text = String::new();
    if let Some((group, targets)) = &notes.group {
        let others = group_dirs(cache, repo, targets)?;
        for (target, path) in &others {
            if notes.ask.is_some() {
                let (more, shut) = sort_out(&target.repo, path, &|branch| format!("{} at {branch}", target.repo.path))?;
                readable.extend(more);
                denied.extend(shut);
            }
        }
        for (target, path) in &others {
            readable.push((target.repo.path.clone(), path.clone()));
        }
        group_text = group_note(spec, repo, group, targets.len(), &others);
    }
    if notes.ask.is_some() {
        note = if all {
            let mut note = format!(
                "The person allowed this question to read the other branches of this repository too, not only \
                 `{branch}`. In this checkout, a branch of gitant is the ref `origin/<name>`, and a branch of the \
                 upstream repository (shown in gitant as `origin/<name>`) is the ref `upstream/<name>`; list them with \
                 `git branch -r`, and read them with git (`git show origin/<name>:<path>`, `git diff origin/<a> \
                 origin/<b>`, `git log origin/<name>`).",
                branch = spec.branch
            );
            if branches.is_empty() {
                note.push(' ');
            } else {
                note.push_str(" These branches are also checked out, up to date, and you may read their files directly:\n\n");
                for (branch, path) in &branches {
                    note.push_str(&format!("- `{branch}`: `{}`\n", path.display()));
                }
                note.push('\n');
            }
            note.push_str("Do not read any other directory under `.worktrees`, and say which branch each thing you report comes from.\n\n");
            note
        } else if notes.group.is_some() {
            format!(
                "Answer from the branches this issue names: `{branch}` here, and the ones listed below for the other \
                 repositories. Do not look at other branches, with git or otherwise, and do not read anything else under \
                 `.worktrees`. If the question cannot be answered without another branch, say so: the person can allow \
                 it with the box under the comment field.\n\n",
                branch = spec.branch
            )
        } else {
            format!(
                "Answer from this checkout alone, the branch `{branch}`. Do not look at other branches, with git or \
                 otherwise, and do not read anything under `.worktrees`. If the question cannot be answered without \
                 another branch, say so: the person can allow it with the box under the comment field.\n\n",
                branch = spec.branch
            )
        };
    }
    note.push_str(&group_text);
    Ok((note, restrict_reads(home, command, &denied, &readable)))
}

/// グループの issue で、作業ディレクトリ以外の対象のリポジトリの作業ツリーを用意して、その場所を返す。
/// ブランチを決めてあるものはその本流の作業ツリー、無ければ既定ブランチの clone。
///
/// 呼び出し側は、作業するリポジトリの鍵を持っている。ここで取る鍵は、いつもパスの順（作業ディレクトリは
/// 対象の先頭）なので、グループの依頼同士で取り合いにならない。
fn group_dirs<'a>(cache: &Cache, repo: &RepoSpec, targets: &'a [TargetSpec]) -> Result<Vec<(&'a TargetSpec, PathBuf)>> {
    let mut found = Vec::new();
    for target in targets.iter().filter(|target| target.repo.path != repo.path) {
        let _lock = RepoLock::take(cache, &target.repo)?;
        let directory = match &target.branch {
            Some(branch) => workspace::ensure_branch(cache, &target.repo, branch).map_err(|error| {
                format!(
                    "This issue reads `{}` at the branch `{branch}`, but it could not be checked out ({error}). \
                     Edit the issue to choose another branch for that repository.",
                    target.repo.path
                )
            })?,
            None => workspace::ensure_repo(cache, &target.repo)?,
        };
        eprintln!("also:      {} at {} in {}", target.repo.path, branch_name(target), directory.display());
        found.push((target, directory));
    }
    Ok(found)
}

/// グループの issue の質問文に書き足す、対象のリポジトリの案内。
fn group_note(spec: &JobSpec, repo: &RepoSpec, group: &str, count: usize, others: &[(&TargetSpec, PathBuf)]) -> String {
    let mut note = format!(
        "This issue belongs to the group `{group}`, not to one repository. It is about {} of the group's repositories; \
         your working directory is `{}` at the branch `{}`.",
        match count {
            1 => "one".to_string(),
            count => count.to_string(),
        },
        repo.path,
        spec.branch
    );
    if others.is_empty() {
        note.push_str("\n\n");
    } else {
        note.push_str(" The others are checked out too, at the branch the issue names for each, and you may read their files:\n\n");
        for (target, path) in others {
            note.push_str(&format!("- `{}` at `{}`: `{}`\n", target.repo.path, branch_name(target), path.display()));
        }
        note.push_str("\nSay which repository each thing you report is in.\n\n");
    }
    note
}

/// 既定の Claude Code の呼び出しに、読めない場所（`denied`）と、作業ディレクトリの外で読める場所
/// （`readable`）を伝える。設定ファイルは、元のものに書き足した写しを、この実行のために作る。
fn restrict_reads(home: &Path, agent: &mut AgentCommand, denied: &[PathBuf], readable: &[(String, PathBuf)]) -> RunDir {
    let is_claude = Path::new(&agent.command[0]).file_name().and_then(|name| name.to_str()) == Some("claude");
    let settings_at = agent.command.iter().position(|word| word == "--settings").map(|at| at + 1);
    let (true, Some(at)) = (is_claude, settings_at.filter(|at| *at < agent.command.len())) else {
        return RunDir(None);
    };
    let mut created = RunDir(None);
    if !denied.is_empty() {
        let base = std::fs::read_to_string(&agent.command[at]).ok().and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
        let Some(mut settings) = base else {
            eprintln!("reads:     the settings file could not be read; the limits are given in the prompt only");
            return created;
        };
        let rules: Vec<serde_json::Value> = denied.iter().map(|path| format!("Read(/{}/**)", path.display()).into()).collect();
        let paths: Vec<serde_json::Value> = denied.iter().map(|path| path.display().to_string().into()).collect();
        let list = |value: &mut serde_json::Value, extra: Vec<serde_json::Value>| {
            if !value.is_array() {
                *value = serde_json::json!([]);
            }
            value.as_array_mut().expect("just made an array").extend(extra);
        };
        list(&mut settings["permissions"]["deny"], rules);
        list(&mut settings["sandbox"]["filesystem"]["denyRead"], paths);
        let directory = home.join("agents").join("runs").join(format!("run-{}", std::process::id()));
        let file = directory.join("settings.json");
        let written = std::fs::create_dir_all(&directory)
            .and_then(|()| std::fs::write(&file, serde_json::to_string_pretty(&settings).unwrap_or_default()));
        match written {
            Ok(()) => {
                agent.command[at] = file.display().to_string();
                created = RunDir(Some(directory));
            }
            Err(error) => eprintln!("reads:     {}: {error}; the limits are given in the prompt only", file.display()),
        }
    }
    for (_, path) in readable {
        agent.command.extend(["--add-dir".to_string(), path.display().to_string()]);
    }
    created
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_cut_to_the_length_that_was_asked_for() {
        assert_eq!(shape("  short  ", &AnswerShape::Text { cut: 100 }), "  short  ");
        let long = "word ".repeat(400);
        assert!(shape(&long, &AnswerShape::Text { cut: 50 }).contains("The answer was cut here"));
    }
}
