//! エージェントに渡す質問文の組み立て。
//!
//! 質問文は、DB にあるもの（issue、スレッド）から作る。ワーカーのディスクの上の場所
//! （ほかのリポジトリの作業ツリーなど）は、ここでは分からないので、印（[`crate::protocol::LOCAL_NOTES`]）を
//! 置いて、ワーカーに書き足してもらう。

use rusqlite::Connection;

use crate::agents::{Claimed, Context};
use crate::discuss::{self, Discussion, Subject};
use crate::model::Repo;

type Result<T = ()> = std::result::Result<T, String>;

/// 「全スレッドを渡す」質問で質問文に足す部分: 質問されたスレッド以外の、その issue の全スレッド。
pub fn whole_issue(conn: &Connection, issue_id: i64, asked_in: i64, shown: impl Fn(&str) -> String) -> Result<String> {
    let mut text = String::from(
        "This question is about the issue as a whole: the person asked for every thread to be given to you, so the other threads of the \
         issue are given below, before the thread you are asked in. Answer from all of them. Where they disagree, \
         later comments win over earlier ones.\n\n",
    );
    let threads = discuss::discussions(conn, Subject::Issue(issue_id)).map_err(|e| e.to_string())?;
    text.push_str(&threads_section(
        "Other threads of this issue",
        "(no other threads)",
        threads.iter().filter(|thread| thread.id != asked_in),
        shown,
    ));
    text.push('\n');
    Ok(text)
}

/// スレッドの並びを、見出し `heading` の節にする。1つも無ければ `none` と書く。
fn threads_section<'a>(
    heading: &str,
    none: &str,
    threads: impl Iterator<Item = &'a Discussion>,
    shown: impl Fn(&str) -> String,
) -> String {
    let mut text = format!("# {heading}\n");
    let mut number = 0;
    for thread in threads.filter(|thread| !thread.is_system()) {
        number += 1;
        text.push_str(&format!("\n## Thread {number}{}\n", if thread.resolved { " (resolved)" } else { "" }));
        for note in thread.notes.iter().filter(|note| !note.system) {
            text.push_str(&format!("\n### {}\n\n{}\n", shown(&note.author), note.body.trim()));
        }
    }
    if number == 0 {
        text.push_str(&format!("\n{none}\n"));
    }
    text
}

/// エージェントに渡す質問文。`branch` は作業ツリーに出ているブランチ。
pub fn prompt(
    job: &Claimed,
    repo: &Repo,
    context: &Context,
    branch: &str,
    whole_issue: Option<&str>,
    (max_tokens, cut_tokens): (usize, usize),
    shown: impl Fn(&str) -> String,
) -> String {
    let mut text = format!(
        "You are {name}, answering in a discussion thread on gitant, a git hosting service that runs on this computer.\n\
         Your working directory is a checkout of the repository `{path}` at the branch `{branch}`.\n\n",
        name = job.display_name,
        path = repo.full_path,
    );
    text.push_str(
        "This is a question for you to look into. Read the files here, and run commands if that helps you \
         answer, but you cannot change anything: the checkout is read-only for you. If you are asked to make \
         a change, explain what you would change instead.\n\n",
    );
    text.push_str(
        "If you start something that keeps running (a server, a database, a watcher), stop it before you \
         finish. Nothing you started may be left running when you give your final message.\n\n",
    );
    text.push_str(&format!(
        "# {kind} {reference}: {title}\n\n",
        kind = context.kind,
        reference = context.reference,
        title = context.title,
    ));
    if let Some((source, target)) = &context.branches {
        // この checkout では、gitant のブランチが `origin/...`、取り込み元のブランチが `upstream/...` に見える。
        let target_ref = match target.strip_prefix("origin/") {
            Some(name) => format!("upstream/{name}"),
            None => format!("origin/{target}"),
        };
        text.push_str(&format!(
            "This review compares `{source}` with `{target}`. `{source}` is what is checked out here; \
             see its committed changes with `git diff {target_ref}...HEAD`, and uncommitted ones with `git status`.\n\n"
        ));
        if crate::pulls::is_origin(source) || crate::pulls::is_origin(target) {
            text.push_str(
                "In this review, a branch written as `origin/<name>` is a copy of a branch on the upstream repository \
                 (GitHub, for example); in this checkout it is the ref `upstream/<name>`.\n\n",
            );
        }
    }
    if context.body.trim().is_empty() {
        text.push_str("(no description)\n\n");
    } else {
        text.push_str(&format!("{}\n\n", context.body.trim()));
    }
    if let Some(whole) = whole_issue {
        text.push_str(whole);
    }
    text.push_str("# Thread\n\n");
    if whole_issue.is_some() {
        text.push_str("This is the thread you are asked in, and the one you reply to.\n\n");
    }
    if let Some(commit) = &context.commit {
        text.push_str(&format!(
            "This thread is about one commit of this review, `{commit}`. See what it changes with \
             `git show {commit}`. Keep to this commit unless you are asked about the rest.\n\n"
        ));
    }
    if let Some(position) = &context.position {
        let lines = discuss::lines_label(position.side, position.line, position.start);
        let about = match position.start {
            Some(_) => "The lines commented on, as they were in the diff when the thread was started",
            None => "The diff around it when the thread was started (the last line is the one commented on)",
        };
        text.push_str(&format!(
            "This thread is attached to `{}`, {lines}. {about}:\n\n```diff\n{}\n```\n\n",
            position.path, position.context
        ));
    }
    for (author, body) in &context.notes {
        text.push_str(&format!("**{}** wrote:\n\n{}\n\n", shown(author), body.trim()));
    }
    text.push_str(
        "The last comment mentions you. Reply to it. Your final message is posted as one Markdown comment \
         in this thread, so make it only the reply itself.\n\n",
    );
    // 長さの決まりは、最後に置く（依頼の中身を読んだあとで、長さを決められるように）。
    // 目安は、英語なら 1 語がおよそ 1.3 トークン、日本語なら 1 文字がおよそ 1 トークン。
    text.push_str(&format!(
        "# Length\n\n\
         If the request above says how long the reply should be, follow that. If it does not, keep the reply \
         within {max_tokens} tokens (roughly {words} English words, or {max_tokens} Japanese characters); \
         that is the default limit here. Plan the reply to fit: say the most important things first and leave \
         out the rest, rather than writing a longer reply and stopping partway. In any case, a reply longer \
         than {cut_tokens} tokens is cut off at that point.\n",
        words = max_tokens * 3 / 4,
    ));
    text
}
