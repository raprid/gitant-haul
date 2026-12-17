//! コマンドライン（`gitant issue list` など）。サーバーの JSON API を呼んで結果を表示する。
//!
//! 引数の組み立ては GitHub の `gh` に倣っている。

mod client;
mod context;
mod input;
mod output;

use std::path::PathBuf;
use std::process::Command as Process;

use clap::{Args, Subcommand};
use serde_json::Value;

use self::client::{Client, parse, query_value};
use self::input::{BodyArgs, confirm_by_typing, confirm_twice, interactive, prompt};
use self::output::{Style, count, indent, print_json, table};
use crate::api;
use crate::timefmt::{ago, now};

/// 利用者に見せるエラー。1行目が要約。
pub struct CliError(pub String);

type Result<T = ()> = std::result::Result<T, CliError>;

/// サーバーの「not found」を、何が無かったのか分かる文にする。
fn found<T>(result: Result<T>, what: impl FnOnce() -> String) -> Result<T> {
    result.map_err(|e| if e.0 == "not found" { CliError(format!("{} was not found", what())) } else { e })
}

// ---- 引数 ----

#[derive(Subcommand)]
pub enum Command {
    /// Work with groups
    Group {
        #[command(subcommand)]
        command: GroupCommand,
    },
    /// Work with repositories
    Repo {
        #[command(subcommand)]
        command: RepoCommand,
    },
    /// Work with issues
    Issue {
        #[command(subcommand)]
        command: IssueCommand,
    },
    /// Work with reviews
    #[command(name = "review", visible_alias = "pr")]
    Pr {
        #[command(subcommand)]
        command: PrCommand,
    },
    /// Search groups, repositories, issues and reviews
    Search {
        /// Words to look for; every word must match
        #[arg(required = true)]
        query: Vec<String>,
        #[command(flatten)]
        format: Format,
    },
    /// Open a repository in the browser
    Browse {
        #[command(flatten)]
        target: RepoTarget,
        /// Print the URL instead of opening it
        #[arg(long, short = 'n')]
        no_browser: bool,
    },
    /// Show whether the server is running and what is open
    Status {
        #[command(flatten)]
        format: Format,
    },
    /// Work with accounts for other authors, such as AI agents
    User {
        #[command(subcommand)]
        command: UserCommand,
    },
    /// Work with the threads of an issue or review
    Thread {
        #[command(subcommand)]
        command: ThreadCommand,
    },
    /// Work with the images attached to comments
    Uploads {
        #[command(subcommand)]
        command: UploadsCommand,
    },
    /// Read and change settings in config.toml
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Make a request to the JSON API and print the response
    Api {
        /// Path below /-/api/v1/ (for example `repos`), or a full path starting with `/`
        path: String,
        /// HTTP method (default: GET, or POST when fields are given)
        #[arg(long, short = 'X', value_name = "METHOD")]
        method: Option<String>,
        /// Add a string field to the JSON body, as key=value
        #[arg(long = "field", short = 'f', value_name = "KEY=VALUE")]
        fields: Vec<String>,
        /// Add a typed field (true, false, null or a number), as key=value
        #[arg(long = "raw-field", short = 'F', value_name = "KEY=VALUE")]
        raw_fields: Vec<String>,
    },
}

#[derive(Subcommand)]
pub enum UploadsCommand {
    /// Remove attached images that no comment or description refers to
    ///
    /// The server does this each time it starts. Images sent within the last
    /// day are kept, since they may belong to a comment still being written.
    Sweep {
        /// Also remove images sent within the last day
        #[arg(long)]
        all: bool,
        /// Only list what would be removed
        #[arg(long, short = 'n')]
        dry_run: bool,
        #[command(flatten)]
        format: Format,
    },
}

#[derive(Subcommand)]
pub enum UserCommand {
    /// List accounts
    List {
        #[command(flatten)]
        format: Format,
    },
    /// Create an account
    Create {
        /// Identifier: lowercase letters, digits, '-' and '_'
        name: String,
        /// Name to show (default: the identifier, capitalised)
        #[arg(long, short = 'n', value_name = "NAME")]
        display_name: Option<String>,
        /// ai or human
        #[arg(long, default_value = "ai")]
        kind: String,
    },
}

#[derive(Subcommand)]
pub enum ThreadCommand {
    /// List the threads of an issue or review
    List {
        #[command(flatten)]
        subject: SubjectArgs,
        #[command(flatten)]
        target: RepoTarget,
        #[command(flatten)]
        format: Format,
    },
    /// Show one thread
    View {
        /// Thread id, as shown by `thread list`, `issue view` or `pr view`
        id: i64,
        #[command(flatten)]
        target: RepoTarget,
        #[command(flatten)]
        format: Format,
    },
    /// Reply to a thread
    Reply {
        id: i64,
        /// On an issue: give an agent mentioned in the reply every other thread of the issue too
        #[arg(long)]
        all_threads: bool,
        /// On an issue: let an agent mentioned in the reply read the other branches too
        #[arg(long)]
        all_branches: bool,
        #[command(flatten)]
        text: BodyArgs,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Mark a thread as resolved
    Resolve {
        id: i64,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Mark a thread as unresolved again
    Unresolve {
        id: i64,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Delete a whole thread, with all of its comments
    Delete {
        /// Thread id
        id: i64,
        /// Do not ask for confirmation
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Delete one comment (the first comment of a thread takes the whole thread with it)
    DeleteComment {
        /// Comment id: the number shown as `note N` by `thread view`, or in the page address (`#note-N`)
        id: i64,
        /// Do not ask for confirmation
        #[arg(long, short)]
        yes: bool,
        #[command(flatten)]
        target: RepoTarget,
    },
}

/// スレッドの持ち主。どちらか一方を指定する。
#[derive(Args)]
#[group(required = true, multiple = false)]
pub struct SubjectArgs {
    /// Issue number
    #[arg(long, value_name = "NUMBER")]
    issue: Option<i64>,
    /// Review number
    #[arg(long, value_name = "NUMBER")]
    pr: Option<i64>,
}

#[derive(Subcommand)]
pub enum ConfigCommand {
    /// Show every setting
    List,
    /// Show one setting
    Get {
        /// port, nickname, user_name, user_email or show_changes_tab
        key: String,
    },
    /// Change a setting (restart the server for it to take effect)
    Set {
        /// port, nickname, user_name, user_email or show_changes_tab
        key: String,
        value: String,
    },
}

/// どのリポジトリを対象にするか。
#[derive(Args)]
pub struct RepoTarget {
    /// Repository to use, as <group>/<repo> (default: the one this directory was cloned from)
    #[arg(long, short = 'R', value_name = "PATH")]
    repo: Option<String>,
}

#[derive(Args)]
pub struct Format {
    /// Print the API response as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
pub enum GroupCommand {
    /// List top-level groups
    List {
        #[command(flatten)]
        format: Format,
    },
    /// Show a group with its subgroups and repositories
    View {
        /// Group path, such as `acme/tools`
        path: String,
        #[command(flatten)]
        format: Format,
        /// Open it in the browser
        #[arg(long, short)]
        web: bool,
    },
    /// Create a group, or a subgroup when the path has more than one part
    Create {
        /// Path of the new group, such as `acme` or `acme/tools`
        path: String,
        /// Display name (default: the last part of the path)
        #[arg(long, short)]
        name: Option<String>,
        #[arg(long, short)]
        description: Option<String>,
    },
    /// Change the name or description of a group
    Edit {
        path: String,
        #[arg(long, short)]
        name: Option<String>,
        #[arg(long, short)]
        description: Option<String>,
    },
    /// Delete an empty group
    Delete {
        path: String,
        /// Do not ask for confirmation
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Subcommand)]
pub enum RepoCommand {
    /// List repositories
    List {
        /// Only the repositories directly in this group
        group: Option<String>,
        #[command(flatten)]
        format: Format,
    },
    /// Show a repository
    View {
        /// Repository path (default: the one this directory was cloned from)
        path: Option<String>,
        #[command(flatten)]
        format: Format,
        /// Open it in the browser
        #[arg(long, short)]
        web: bool,
    },
    /// Clone a repository with git
    Clone {
        /// Repository path, such as `acme/tools/cli`
        path: String,
        /// Directory to clone into (default: the repository name)
        directory: Option<String>,
    },
    /// Create an empty repository in a group
    Create {
        /// Path of the new repository, such as `acme/tools/cli`
        path: String,
        #[arg(long, short)]
        description: Option<String>,
        /// Default branch (default: main)
        #[arg(long, value_name = "BRANCH")]
        default_branch: Option<String>,
        /// Clone the new repository into the current directory
        #[arg(long, short)]
        clone: bool,
    },
    /// Create a repository from one hosted elsewhere, and keep that as its upstream
    Import {
        /// ssh or https URL, such as `git@github.com:owner/name.git`
        url: String,
        /// Path of the new repository, such as `acme/tools/cli`
        path: String,
        #[arg(long, short)]
        description: Option<String>,
        /// Default branch (default: the upstream's)
        #[arg(long, value_name = "BRANCH")]
        default_branch: Option<String>,
    },
    /// Fetch branches and tags from the upstream of a repository
    Sync {
        /// Repository path (default: the one this directory was cloned from)
        path: Option<String>,
        #[command(flatten)]
        format: Format,
    },
    /// Change the description, default branch or upstream of a repository
    Edit {
        /// Repository path (default: the one this directory was cloned from)
        path: Option<String>,
        #[arg(long, short)]
        description: Option<String>,
        /// Branch shown first and targeted by new reviews
        #[arg(long, value_name = "BRANCH")]
        default_branch: Option<String>,
        /// ssh or https URL to fetch from with `gitant repo sync`; empty for none
        #[arg(long, value_name = "URL")]
        upstream: Option<String>,
    },
    /// Delete a repository with its git data, issues and reviews
    Delete {
        path: String,
        /// Do not ask for confirmation
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Subcommand)]
pub enum IssueCommand {
    /// List issues
    List {
        #[command(flatten)]
        target: RepoTarget,
        /// open, closed or all
        #[arg(long, short, default_value = "open")]
        state: String,
        #[command(flatten)]
        format: Format,
        /// Open the list in the browser
        #[arg(long, short)]
        web: bool,
    },
    /// Show an issue and its threads
    View {
        number: i64,
        #[command(flatten)]
        target: RepoTarget,
        #[command(flatten)]
        format: Format,
        /// Open it in the browser
        #[arg(long, short)]
        web: bool,
    },
    /// Create an issue
    Create {
        #[arg(long, short)]
        title: Option<String>,
        /// Branch the issue is about, such as feat/x or origin/main: agents answer from it (default: the default branch)
        #[arg(long, value_name = "NAME")]
        branch: Option<String>,
        /// What the issue is for: investigation or requirements
        #[arg(long, value_name = "PURPOSE")]
        purpose: Option<String>,
        #[command(flatten)]
        text: BodyArgs,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Change the title, description, branch or purpose of an issue
    Edit {
        number: i64,
        #[arg(long, short)]
        title: Option<String>,
        /// Branch the issue is about; pass an empty value ("") to go back to the default branch
        #[arg(long, value_name = "NAME")]
        branch: Option<String>,
        /// What the issue is for: investigation or requirements; pass an empty value ("") to clear it
        #[arg(long, value_name = "PURPOSE")]
        purpose: Option<String>,
        #[command(flatten)]
        text: BodyArgs,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Close an issue
    Close {
        number: i64,
        /// Leave a comment (a new thread) before closing
        #[arg(long, short)]
        comment: Option<String>,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Reopen a closed issue
    Reopen {
        number: i64,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Start a new thread on an issue (use `thread reply` to answer an existing one)
    Comment {
        number: i64,
        /// Give an agent mentioned in the comment every other thread of the issue too
        #[arg(long)]
        all_threads: bool,
        /// Let an agent mentioned in the comment read the other branches too, not only the issue's
        #[arg(long)]
        all_branches: bool,
        #[command(flatten)]
        text: BodyArgs,
        #[command(flatten)]
        target: RepoTarget,
    },
}

#[derive(Subcommand)]
pub enum PrCommand {
    /// List reviews
    List {
        #[command(flatten)]
        target: RepoTarget,
        /// open, merged, closed or all
        #[arg(long, short, default_value = "open")]
        state: String,
        #[command(flatten)]
        format: Format,
        /// Open the list in the browser
        #[arg(long, short)]
        web: bool,
    },
    /// Show a review and its threads
    View {
        /// Review number (default: the open one for the current branch)
        number: Option<i64>,
        #[command(flatten)]
        target: RepoTarget,
        #[command(flatten)]
        format: Format,
        /// Open it in the browser
        #[arg(long, short)]
        web: bool,
    },
    /// Print the changes of a review as a diff
    Diff {
        /// Review number (default: the open one for the current branch)
        number: Option<i64>,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Create a review
    Create {
        #[arg(long, short)]
        title: Option<String>,
        #[command(flatten)]
        text: BodyArgs,
        /// Branch with the changes (default: the current branch)
        #[arg(long, short = 'H', value_name = "BRANCH")]
        head: Option<String>,
        /// Branch to merge into (default: the default branch of the repository)
        #[arg(long, short = 'B', value_name = "BRANCH")]
        base: Option<String>,
        /// Use the subject of the latest commit as the title
        #[arg(long, conflicts_with = "title")]
        fill: bool,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Create a review from a GitHub pull request (its title, description and branches)
    Import {
        /// Address of the pull request, or its number in the upstream of the repository
        pull_request: String,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Change the title or description of a review
    Edit {
        /// Review number (default: the open one for the current branch)
        number: Option<i64>,
        #[arg(long, short)]
        title: Option<String>,
        #[command(flatten)]
        text: BodyArgs,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Close a review without merging
    Close {
        number: Option<i64>,
        /// Leave a comment (a new thread) before closing
        #[arg(long, short)]
        comment: Option<String>,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Reopen a closed review
    Reopen {
        number: i64,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Start a new thread on a review (use `thread reply` to answer an existing one)
    Comment {
        number: Option<i64>,
        #[command(flatten)]
        text: BodyArgs,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Merge a review
    Merge {
        /// Review number (default: the open one for the current branch)
        number: Option<i64>,
        /// Keep all commits and add a merge commit (default)
        #[arg(long, short, group = "how")]
        merge: bool,
        /// Combine all changes into one commit
        #[arg(long, short, group = "how")]
        squash: bool,
        /// Move the branch without a merge commit; fails if the target has moved on
        #[arg(long, group = "how")]
        ff: bool,
        /// Delete the source branch on the server after merging
        #[arg(long, short)]
        delete_branch: bool,
        #[command(flatten)]
        target: RepoTarget,
    },
    /// Fetch the branch of a review and check it out
    Checkout {
        number: i64,
        #[command(flatten)]
        target: RepoTarget,
    },
}

// ---- 実行 ----

pub fn run(data_dir: Option<PathBuf>, command: Command) -> Result {
    // 設定の読み書きは、サーバーが動いていなくてもできる。
    let command = match command {
        Command::Config { command } => return config(data_dir, command),
        other => other,
    };
    let client = Client::new(data_dir)?;
    let style = Style::detect();
    match command {
        Command::Group { command } => group(&client, &style, command),
        Command::Repo { command } => repo(&client, &style, command),
        Command::Issue { command } => issue(&client, &style, command),
        Command::Pr { command } => pr(&client, &style, command),
        Command::Search { query, format } => search(&client, &style, &query.join(" "), &format),
        Command::Browse { target, no_browser } => {
            // リポジトリの外で -R も無ければ、トップを開く。
            let url = match context::repo(target.repo.as_deref(), client.port) {
                Ok(path) => {
                    let value = found(client.get_value(&Client::scoped(&path, "")), || format!("'{path}'"))?;
                    let repo: api::Repo = parse(value)?;
                    repo.url
                }
                Err(_) if target.repo.is_none() => client.origin.clone(),
                Err(e) => return Err(e),
            };
            if no_browser {
                println!("{url}");
                Ok(())
            } else {
                open_in_browser(&url)
            }
        }
        Command::Status { format } => status(&client, &style, &format),
        Command::Thread { command } => thread(&client, &style, command),
        Command::Uploads { command: UploadsCommand::Sweep { all, dry_run, format } } => {
            let value = client.send("POST", &Client::global("uploads/sweep"), &api::SweepUploads { all, dry_run })?;
            if format.json {
                print_json(&value);
                return Ok(());
            }
            let swept: api::SweptUploads = parse(value)?;
            if swept.removed.is_empty() {
                println!("No attached image is unused.");
                return Ok(());
            }
            for name in &swept.removed {
                println!("{name}");
            }
            let images = count(swept.removed.len(), "image");
            println!("{}", if swept.dry_run { format!("{images} would be removed.") } else { format!("Removed {images}.") });
            Ok(())
        }
        Command::User { command } => user(&client, &style, command),
        Command::Config { .. } => unreachable!("handled above"),
        Command::Api { path, method, fields, raw_fields } => {
            let path = if path.starts_with('/') { path } else { Client::global(&path) };
            let mut object = serde_json::Map::new();
            for field in &fields {
                let (key, value) = split_field(field)?;
                object.insert(key.to_string(), Value::String(value.to_string()));
            }
            for field in &raw_fields {
                let (key, value) = split_field(field)?;
                let value = serde_json::from_str(value)
                    .map_err(|_| CliError(format!("'{value}' is not true, false, null or a number; use -f for text")))?;
                object.insert(key.to_string(), value);
            }
            let has_body = !object.is_empty();
            let method = method.map(|m| m.to_uppercase()).unwrap_or_else(|| if has_body { "POST" } else { "GET" }.to_string());
            let payload = Value::Object(object);
            let (status, body) = client.request(&method, &path, has_body.then_some(&payload))?;
            if !(200..300).contains(&status) {
                let message = serde_json::from_str::<api::ErrorBody>(&body)
                    .map(|error| error.error)
                    .unwrap_or_else(|_| format!("the server answered {status}"));
                return Err(CliError(message));
            }
            // JSON なら整形し、そうでなければ（差分など）そのまま出す。
            match serde_json::from_str::<Value>(&body) {
                Ok(value) => print_json(&value),
                Err(_) => print!("{body}"),
            }
            Ok(())
        }
    }
}

fn open_in_browser(url: &str) -> Result {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let status = Process::new(opener)
        .arg(url)
        .status()
        .map_err(|e| CliError(format!("could not run `{opener}`: {e}\n{url}")))?;
    if status.success() {
        println!("Opening {url} in your browser.");
        Ok(())
    } else {
        Err(CliError(format!("`{opener}` failed. The page is at {url}")))
    }
}

/// `--web` ならページを開き、`--json` なら応答をそのまま出す。どちらでもなければ `None` で値を返す。
fn web_or_json(value: Value, url: Option<&str>, web: bool, format: &Format) -> Result<Option<Value>> {
    if web {
        let url = url
            .map(str::to_string)
            .or_else(|| value.get("url").and_then(Value::as_str).map(str::to_string))
            .ok_or_else(|| CliError("there is no page to open for this".to_string()))?;
        open_in_browser(&url)?;
        return Ok(None);
    }
    if format.json {
        print_json(&value);
        return Ok(None);
    }
    Ok(Some(value))
}

// ---- グループ ----

fn group_rows(groups: &[api::Group]) -> Vec<Vec<String>> {
    groups
        .iter()
        .map(|g| {
            vec![
                g.path.clone(),
                g.name.clone(),
                count(g.subgroup_count as usize, "subgroup"),
                count(g.repo_count as usize, "repo"),
            ]
        })
        .collect()
}

fn repo_rows(repos: &[api::Repo]) -> Vec<Vec<String>> {
    repos
        .iter()
        .map(|r| {
            vec![
                r.path.clone(),
                count(r.open_issues as usize, "issue"),
                count(r.open_pulls as usize, "review"),
                r.description.clone(),
            ]
        })
        .collect()
}

const GROUP_HEADERS: [&str; 4] = ["PATH", "NAME", "SUBGROUPS", "REPOSITORIES"];
const REPO_HEADERS: [&str; 4] = ["PATH", "ISSUES", "REVIEWS", "DESCRIPTION"];

fn group(client: &Client, style: &Style, command: GroupCommand) -> Result {
    match command {
        GroupCommand::List { format } => {
            let Some(value) = web_or_json(client.get_value(&Client::global("groups"))?, None, false, &format)? else {
                return Ok(());
            };
            let groups: Vec<api::Group> = parse(value)?;
            if groups.is_empty() && style.tty {
                println!("No groups yet.");
                return Ok(());
            }
            print!("{}", table(style, &GROUP_HEADERS, &group_rows(&groups), |i, cell| {
                if i == 0 { style.bold(cell) } else { cell.to_string() }
            }));
            Ok(())
        }
        GroupCommand::View { path, format, web } => {
            let path = path.trim_matches('/');
            let value = found(client.get_value(&Client::scoped(path, "")), || format!("the group '{path}'"))?;
            let Some(value) = web_or_json(value, None, web, &format)? else {
                return Ok(());
            };
            let detail: api::GroupDetail = parse(value)?;
            println!("{} {}", style.bold(&detail.group.name), style.dim(&detail.group.path));
            if !detail.group.description.is_empty() {
                println!("{}", detail.group.description);
            }
            if !detail.subgroups.is_empty() {
                println!("\n{}", style.bold("Subgroups"));
                print!("{}", table(style, &GROUP_HEADERS, &group_rows(&detail.subgroups), |_, cell| cell.to_string()));
            }
            if !detail.repos.is_empty() {
                println!("\n{}", style.bold("Repositories"));
                print!("{}", table(style, &REPO_HEADERS, &repo_rows(&detail.repos), |_, cell| cell.to_string()));
            }
            if detail.subgroups.is_empty() && detail.repos.is_empty() {
                println!("\nThis group is empty.");
            }
            println!("\n{}", style.dim(&detail.group.url));
            Ok(())
        }
        GroupCommand::Create { path, name, description } => {
            let path = path.trim_matches('/');
            let (parent, slug) = match path.rsplit_once('/') {
                Some((parent, slug)) => (Some(parent), slug),
                None => (None, path),
            };
            let new = api::NewGroup {
                path: slug.to_string(),
                name: name.unwrap_or_default(),
                description: description.unwrap_or_default(),
            };
            let url = match parent {
                Some(parent) => Client::scoped(parent, "groups"),
                None => Client::global("groups"),
            };
            let value = found(client.send("POST", &url, &new), || {
                format!("the parent group '{}'", parent.unwrap_or_default())
            })?;
            let group: api::Group = parse(value)?;
            done(&format!("Created group {}", group.path), &group.url);
            Ok(())
        }
        GroupCommand::Edit { path, name, description } => {
            let path = path.trim_matches('/');
            if name.is_none() && description.is_none() {
                return Err(CliError("nothing to change: pass --name or --description".to_string()));
            }
            let edit = api::EditPlace { name, description, ..api::EditPlace::default() };
            let value = found(client.send("PATCH", &Client::scoped(path, ""), &edit), || format!("the group '{path}'"))?;
            let detail: api::GroupDetail = parse(value)?;
            done(&format!("Updated group {}", detail.group.path), &detail.group.url);
            Ok(())
        }
        GroupCommand::Delete { path, yes } => {
            let path = path.trim_matches('/');
            // 取り違えてリポジトリを消さないよう、グループであることを先に確かめる。
            let value = found(client.get_value(&Client::scoped(path, "")), || format!("the group '{path}'"))?;
            if value.get("clone_url").is_some() {
                return Err(CliError(format!("'{path}' is a repository; use `gitant repo delete`")));
            }
            confirm_by_typing(yes, path, &format!("This deletes the group {path}."))?;
            client.delete(&Client::scoped(path, ""))?;
            eprintln!("Deleted group {path}");
            Ok(())
        }
    }
}

// ---- リポジトリ ----

fn repo(client: &Client, style: &Style, command: RepoCommand) -> Result {
    match command {
        RepoCommand::List { group, format } => {
            let value = match &group {
                // グループの詳細から、リポジトリの一覧だけを取り出す。
                Some(group) => found(client.get_value(&Client::scoped(group.trim_matches('/'), "")), || {
                    format!("the group '{group}'")
                })?
                    .get("repos")
                    .cloned()
                    .ok_or_else(|| CliError(format!("'{group}' is a repository, not a group")))?,
                None => client.get_value(&Client::global("repos"))?,
            };
            let Some(value) = web_or_json(value, None, false, &format)? else {
                return Ok(());
            };
            let repos: Vec<api::Repo> = parse(value)?;
            if repos.is_empty() && style.tty {
                println!("No repositories.");
                return Ok(());
            }
            print!("{}", table(style, &REPO_HEADERS, &repo_rows(&repos), |i, cell| {
                if i == 0 { style.bold(cell) } else { cell.to_string() }
            }));
            Ok(())
        }
        RepoCommand::View { path, format, web } => {
            let path = context::repo(path.as_deref(), client.port)?;
            let value = found(client.get_value(&Client::scoped(&path, "")), || format!("the repository '{path}'"))?;
            if value.get("clone_url").is_none() {
                return Err(CliError(format!("'{path}' is a group, not a repository")));
            }
            let Some(value) = web_or_json(value, None, web, &format)? else {
                return Ok(());
            };
            let repo: api::Repo = parse(value)?;
            let refs: Vec<api::Ref> = parse(client.get_value(&Client::scoped(&path, "refs"))?)?;
            println!("{}", style.bold(&repo.path));
            if !repo.description.is_empty() {
                println!("{}", repo.description);
            }
            println!();
            println!("Default branch:  {}", repo.default_branch);
            println!("Open issues:     {}", repo.open_issues);
            println!("Open pulls:      {}", repo.open_pulls);
            println!("Clone:           git clone {}", repo.clone_url);
            if !repo.upstream_url.is_empty() {
                println!("Upstream:        {}", repo.upstream_url);
            }
            let names = |kind: &str| -> Vec<&str> {
                refs.iter().filter(|r| r.kind == kind).map(|r| r.name.as_str()).collect()
            };
            let (branches, tags) = (names("branch"), names("tag"));
            if branches.is_empty() {
                println!("\nThis repository is empty.");
            } else {
                println!("Branches:        {}", branches.join(", "));
            }
            if !tags.is_empty() {
                println!("Tags:            {}", tags.join(", "));
            }
            println!("\n{}", style.dim(&repo.url));
            Ok(())
        }
        RepoCommand::Clone { path, directory } => {
            let path = context::repo(Some(&path), client.port)?;
            let value = found(client.get_value(&Client::scoped(&path, "")), || format!("the repository '{path}'"))?;
            let url = value
                .get("clone_url")
                .and_then(Value::as_str)
                .ok_or_else(|| CliError(format!("'{path}' is a group, not a repository")))?;
            let mut git = Process::new("git");
            git.arg("clone").arg(url);
            if let Some(directory) = &directory {
                git.arg(directory);
            }
            let status = git.status().map_err(|e| CliError(format!("could not run git: {e}")))?;
            if status.success() { Ok(()) } else { Err(CliError("git clone failed".to_string())) }
        }
        RepoCommand::Create { path, description, default_branch, clone } => {
            let path = path.trim_matches('/');
            let Some((group, slug)) = path.rsplit_once('/') else {
                return Err(CliError(format!(
                    "a repository lives in a group: give the path as <group>/{path}"
                )));
            };
            let new = api::NewRepo {
                path: slug.to_string(),
                description: description.unwrap_or_default(),
                default_branch: default_branch.unwrap_or_default(),
                import_url: String::new(),
            };
            let value = found(client.send("POST", &Client::scoped(group, "repos"), &new), || {
                format!("the group '{group}' (create it with `gitant group create {group}`)")
            })?;
            let repo: api::Repo = parse(value)?;
            done(&format!("Created repository {}", repo.path), &repo.url);
            if clone {
                let status = Process::new("git")
                    .args(["clone", &repo.clone_url])
                    .status()
                    .map_err(|e| CliError(format!("could not run git: {e}")))?;
                if !status.success() {
                    return Err(CliError("the repository was created, but git clone failed".to_string()));
                }
            } else {
                eprintln!("\nPush an existing repository:\n  git remote add origin {}\n  git push -u origin {}", repo.clone_url, repo.default_branch);
            }
            Ok(())
        }
        RepoCommand::Import { url, path, description, default_branch } => {
            let path = path.trim_matches('/');
            let Some((group, slug)) = path.rsplit_once('/') else {
                return Err(CliError(format!(
                    "a repository lives in a group: give the path as <group>/{path}"
                )));
            };
            let new = api::NewRepo {
                path: slug.to_string(),
                description: description.unwrap_or_default(),
                default_branch: default_branch.unwrap_or_default(),
                import_url: url,
            };
            let value = found(client.send("POST", &Client::scoped(group, "repos"), &new), || {
                format!("the group '{group}' (create it with `gitant group create {group}`)")
            })?;
            let repo: api::Repo = parse(value)?;
            done(&format!("Imported {} into {}", repo.upstream_url, repo.path), &repo.url);
            Ok(())
        }
        RepoCommand::Sync { path, format } => {
            let path = context::repo(path.as_deref(), client.port)?;
            let value = found(client.send("POST", &Client::scoped(&path, "sync"), &serde_json::json!({})), || {
                format!("the repository '{path}'")
            })?;
            let Some(value) = web_or_json(value, None, false, &format)? else {
                return Ok(());
            };
            let result: api::SyncResult = parse(value)?;
            eprintln!("Fetched {path} from {}", result.upstream_url);
            println!("{}", result.sentence());
            Ok(())
        }
        RepoCommand::Edit { path, description, default_branch, upstream } => {
            if description.is_none() && default_branch.is_none() && upstream.is_none() {
                return Err(CliError("nothing to change: give --description, --default-branch or --upstream".to_string()));
            }
            let path = context::repo(path.as_deref(), client.port)?;
            let edit = api::EditPlace {
                name: None,
                description,
                default_branch,
                upstream_url: upstream,
            };
            let value = found(client.send("PATCH", &Client::scoped(&path, ""), &edit), || format!("the repository '{path}'"))?;
            if value.get("clone_url").is_none() {
                return Err(CliError(format!("'{path}' is a group; use `gitant group edit`")));
            }
            let repo: api::Repo = parse(value)?;
            done(&format!("Updated repository {}", repo.path), &repo.url);
            Ok(())
        }
        RepoCommand::Delete { path, yes } => {
            let path = path.trim_matches('/');
            let value = found(client.get_value(&Client::scoped(path, "")), || format!("the repository '{path}'"))?;
            if value.get("clone_url").is_none() {
                return Err(CliError(format!("'{path}' is a group; use `gitant group delete`")));
            }
            confirm_by_typing(
                yes,
                path,
                &format!("This permanently deletes {path} with all of its git data, issues and reviews."),
            )?;
            client.send("DELETE", &Client::scoped(path, ""), &api::DeleteRepo { confirm: path.to_string() })?;
            eprintln!("Deleted repository {path}");
            Ok(())
        }
    }
}

// ---- 会話の表示 ----

fn print_conversation(style: &Style, threads: &[api::Thread], events: &[api::Event], now: i64) {
    if !threads.is_empty() {
        let open = threads.iter().filter(|t| !t.resolved).count();
        println!(
            "\n{} {}",
            style.bold("Threads"),
            style.dim(&format!("({} unresolved of {})", open, threads.len()))
        );
    }
    for thread in threads {
        let mut head = format!("thread {}", thread.id);
        if let Some(position) = &thread.position {
            head.push_str(&format!(" on {} {}", position.path, position.lines_label()));
        }
        println!("\n  {} {}", style.bold(&head), style.resolved(thread.resolved));
        for (i, note) in thread.notes.iter().enumerate() {
            let by = if i == 0 { "  " } else { "    ↳ " };
            let pad = if i == 0 { "    " } else { "      " };
            let edited = if note.edited { " · edited" } else { "" };
            println!("{by}{} {}", note.author, style.dim(&format!("{}{edited} · note {}", ago(now, note.created_at), note.id)));
            print!("{}", indent(&note.body, pad));
            for job in &note.agent_jobs {
                println!("{pad}{}", style.dim(&format!("→ {}: {}", job.display_name, job.state)));
                if let Some(error) = &job.error {
                    print!("{}", indent(error, &format!("{pad}  ")));
                }
            }
        }
    }
    if !events.is_empty() {
        println!("\n{}", style.bold("Activity"));
        for event in events {
            println!("  {} {} {}", event.author, event.text, style.dim(&ago(now, event.created_at)));
        }
    }
}

fn print_body(body: &str) {
    if body.is_empty() {
        println!("\n  No description.");
    } else {
        print!("\n{}", indent(body, "  "));
    }
}

// ---- Issue ----

fn issue(client: &Client, style: &Style, command: IssueCommand) -> Result {
    let now = now();
    match command {
        IssueCommand::List { target, state, format, web } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let page = format!("{}/{path}/-/issues", client.origin);
            let value = found(
                client.get_value(&Client::scoped(&path, &format!("issues?state={}", query_value(&state)))),
                || format!("the repository '{path}'"),
            )?;
            let Some(value) = web_or_json(value, Some(&page), web, &format)? else {
                return Ok(());
            };
            let issues: Vec<api::Issue> = parse(value)?;
            if style.tty {
                let which = if state == "all" { String::new() } else { format!("{state} ") };
                if issues.is_empty() {
                    println!("No {which}issues in {path}.");
                    return Ok(());
                }
                println!("{}\n", style.dim(&format!("Showing {} in {path}", count(issues.len(), &format!("{which}issue")))));
            }
            let rows: Vec<Vec<String>> = issues
                .iter()
                .map(|i| vec![format!("#{}", i.number), i.title.clone(), i.state.clone(), i.comments.to_string(), ago(now, i.updated_at)])
                .collect();
            print!("{}", table(style, &["ID", "TITLE", "STATE", "COMMENTS", "UPDATED"], &rows, |col, cell| match col {
                0 => style.bold(cell),
                2 => style.state(cell),
                4 => style.dim(cell),
                _ => cell.to_string(),
            }));
            Ok(())
        }
        IssueCommand::View { number, target, format, web } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let value = found(client.get_value(&Client::scoped(&path, &format!("issues/{number}"))), || {
                format!("issue #{number} in '{path}'")
            })?;
            let Some(value) = web_or_json(value, None, web, &format)? else {
                return Ok(());
            };
            let issue: api::IssueDetail = parse(value)?;
            println!("{} {}", style.bold(&issue.title), style.dim(&format!("{path}#{}", issue.number)));
            println!("{} · {} opened {}", style.state(&issue.state), issue.author, ago(now, issue.created_at));
            if let Some(branch) = &issue.branch {
                println!("Branch: {branch}");
            }
            if let Some(purpose) = &issue.purpose {
                println!("Purpose: {purpose}");
            }
            print_body(&issue.body);
            print_conversation(style, &issue.threads, &issue.events, now);
            println!("\n{}", style.dim(&issue.url));
            Ok(())
        }
        IssueCommand::Create { title, branch, purpose, text, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let title = title_or_prompt(title)?;
            let new = api::NewIssue {
                title,
                body: text.read("")?.unwrap_or_default(),
                branch,
                purpose,
            };
            let value = found(client.send("POST", &Client::scoped(&path, "issues"), &new), || format!("the repository '{path}'"))?;
            let issue: api::IssueDetail = parse(value)?;
            done(&format!("Created issue #{} in {path}", issue.number), &issue.url);
            Ok(())
        }
        IssueCommand::Edit { number, title, branch, purpose, text, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let url = Client::scoped(&path, &format!("issues/{number}"));
            let missing = || format!("issue #{number} in '{path}'");
            // エディタで直すときは、いまの本文から始める。
            let current = if text.editor {
                parse::<api::IssueDetail>(found(client.get_value(&url), missing)?)?.body
            } else {
                String::new()
            };
            let edit = api::EditItem {
                title,
                body: text.read(&current)?,
                state: None,
                branch,
                purpose,
            };
            if edit.title.is_none() && edit.body.is_none() && edit.branch.is_none() && edit.purpose.is_none() {
                return Err(CliError(
                    "nothing to change: pass --title, --branch, --purpose, --body, --body-file or --editor".to_string(),
                ));
            }
            let issue: api::IssueDetail = parse(found(client.send("PATCH", &url, &edit), missing)?)?;
            done(&format!("Updated issue #{}", issue.number), &issue.url);
            Ok(())
        }
        IssueCommand::Close { number, comment, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let issue = set_state(client, &path, "issues", number, "closed", comment.as_deref())?;
            done(&format!("Closed issue #{number}"), &issue);
            Ok(())
        }
        IssueCommand::Reopen { number, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let issue = set_state(client, &path, "issues", number, "open", None)?;
            done(&format!("Reopened issue #{number}"), &issue);
            Ok(())
        }
        IssueCommand::Comment { number, all_threads, all_branches, text, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let thread = start_thread(client, &path, "issues", number, &text.require("comment")?, (all_threads, all_branches))?;
            done(
                &format!("Started thread {} on issue #{number}", thread.id),
                &format!("{}/{path}/-/issues/{number}#thread-{}", client.origin, thread.id),
            );
            Ok(())
        }
    }
}

// ---- Pull request ----

/// 番号が省かれたら、いまのブランチを source とする open の PR を探す。
fn pull_number(client: &Client, path: &str, number: Option<i64>) -> Result<i64> {
    if let Some(number) = number {
        return Ok(number);
    }
    let branch = context::current_branch()
        .ok_or_else(|| CliError("give a review number (the current directory is not on a branch)".to_string()))?;
    let pulls: Vec<api::Pull> = parse(found(client.get_value(&Client::scoped(path, "reviews?state=open")), || {
        format!("the repository '{path}'")
    })?)?;
    pulls
        .iter()
        .find(|pull| pull.source_branch == branch)
        .map(|pull| pull.number)
        .ok_or_else(|| CliError(format!("no open review for the branch '{branch}' in {path}; give a number")))
}

fn merge_line(merge: &api::MergeStatus) -> String {
    match merge.status.as_str() {
        "ready" if merge.can_fast_forward => "Ready to merge (fast-forward possible)".to_string(),
        "ready" => "Ready to merge".to_string(),
        "conflict" => format!("Merge conflicts in: {}", merge.conflicts.join(", ")),
        "nothing" => "Nothing to merge".to_string(),
        "missing" => "Cannot be merged: the source or target branch no longer exists".to_string(),
        "review_only" => "Review only: it involves a branch on the upstream, and is merged there".to_string(),
        "merged" => "Merged".to_string(),
        "closed" => "Closed without merging".to_string(),
        other => other.to_string(),
    }
}

fn pr(client: &Client, style: &Style, command: PrCommand) -> Result {
    let now = now();
    match command {
        PrCommand::List { target, state, format, web } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let page = format!("{}/{path}/-/reviews", client.origin);
            let value = found(
                client.get_value(&Client::scoped(&path, &format!("reviews?state={}", query_value(&state)))),
                || format!("the repository '{path}'"),
            )?;
            let Some(value) = web_or_json(value, Some(&page), web, &format)? else {
                return Ok(());
            };
            let pulls: Vec<api::Pull> = parse(value)?;
            if style.tty {
                let which = if state == "all" { String::new() } else { format!("{state} ") };
                if pulls.is_empty() {
                    println!("No {which}reviews in {path}.");
                    return Ok(());
                }
                println!("{}\n", style.dim(&format!("Showing {} in {path}", count(pulls.len(), &format!("{which}review")))));
            }
            let rows: Vec<Vec<String>> = pulls
                .iter()
                .map(|p| {
                    vec![
                        format!("!{}", p.number),
                        p.title.clone(),
                        format!("{} → {}", p.source_branch, p.target_branch),
                        p.state.clone(),
                        ago(now, p.updated_at),
                    ]
                })
                .collect();
            print!("{}", table(style, &["ID", "TITLE", "BRANCHES", "STATE", "UPDATED"], &rows, |col, cell| match col {
                0 => style.bold(cell),
                3 => style.state(cell),
                4 => style.dim(cell),
                _ => cell.to_string(),
            }));
            Ok(())
        }
        PrCommand::View { number, target, format, web } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let number = pull_number(client, &path, number)?;
            let value = found(client.get_value(&Client::scoped(&path, &format!("reviews/{number}"))), || {
                format!("review !{number} in '{path}'")
            })?;
            let Some(value) = web_or_json(value, None, web, &format)? else {
                return Ok(());
            };
            let pull: api::PullDetail = parse(value)?;
            println!("{} {}", style.bold(&pull.title), style.dim(&format!("{path}!{}", pull.number)));
            println!(
                "{} · {} opened {} · {} → {}",
                style.state(&pull.state),
                pull.author,
                ago(now, pull.created_at),
                pull.source_branch,
                pull.target_branch
            );
            if let (Some(commits), Some(files)) = (pull.commit_count, pull.changed_files) {
                println!("{}, {}", count(commits, "commit"), count(files, "changed file"));
            }
            println!("{}", merge_line(&pull.merge));
            print_body(&pull.body);
            print_conversation(style, &pull.threads, &pull.events, now);
            println!("\n{}", style.dim(&pull.url));
            Ok(())
        }
        PrCommand::Diff { number, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let number = pull_number(client, &path, number)?;
            let diff = found(client.get_text(&Client::scoped(&path, &format!("reviews/{number}/diff"))), || {
                format!("review !{number} in '{path}'")
            })?;
            print!("{diff}");
            Ok(())
        }
        PrCommand::Import { pull_request, target } => {
            // リポジトリの指定が無く、URL が渡されたら、その GitHub のリポジトリを取り込み元にしているものを探す。
            let named = crate::github::parse_reference(&pull_request).map_err(CliError)?.0;
            let path = match (context::repo(target.repo.as_deref(), client.port), named) {
                (Ok(path), _) => path,
                (Err(_), Some(named)) => {
                    let repos: Vec<api::Repo> = parse(client.get_value(&Client::global("repos"))?)?;
                    repos
                        .into_iter()
                        .find(|repo| crate::github::repository(&repo.upstream_url).as_deref() == Some(named.as_str()))
                        .map(|repo| repo.path)
                        .ok_or_else(|| CliError(format!("no repository here follows {named}; import it first with `gitant repo import`")))?
                }
                (Err(e), None) => return Err(e),
            };
            let pull: api::PullDetail = parse(client.send(
                "POST",
                &Client::scoped(&path, "reviews/import"),
                &api::ImportPull { pull_request },
            )?)?;
            done(
                &format!("Created review !{} in {path} ({} → {})", pull.number, pull.source_branch, pull.target_branch),
                &pull.url,
            );
            Ok(())
        }
        PrCommand::Create { title, text, head, base, fill, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let repo: api::Repo = parse(found(client.get_value(&Client::scoped(&path, "")), || format!("the repository '{path}'"))?)?;
            let source = head.or_else(context::current_branch).ok_or_else(|| {
                CliError("give the branch with the changes with --head (the current directory is not on a branch)".to_string())
            })?;
            let target_branch = base.unwrap_or(repo.default_branch);
            // push し忘れは多いので、サーバーに問い合わせる前に分かる形で伝える。
            let refs: Vec<api::Ref> = parse(client.get_value(&Client::scoped(&path, "refs"))?)?;
            if !refs.iter().any(|r| r.kind == "branch" && r.name == source) {
                return Err(CliError(format!(
                    "the branch '{source}' is not on the server yet. Push it first:\n  git push -u origin {source}"
                )));
            }
            let title = if fill {
                context::last_subject(&source)
                    .ok_or_else(|| CliError(format!("could not read the latest commit of '{source}'; pass --title")))?
            } else {
                title_or_prompt(title)?
            };
            let new = api::NewPull {
                title,
                body: text.read("")?.unwrap_or_default(),
                source_branch: source,
                target_branch,
            };
            let pull: api::PullDetail = parse(client.send("POST", &Client::scoped(&path, "reviews"), &new)?)?;
            done(
                &format!("Created review !{} in {path} ({} → {})", pull.number, pull.source_branch, pull.target_branch),
                &pull.url,
            );
            Ok(())
        }
        PrCommand::Edit { number, title, text, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let number = pull_number(client, &path, number)?;
            let url = Client::scoped(&path, &format!("reviews/{number}"));
            let missing = || format!("review !{number} in '{path}'");
            let current = if text.editor {
                parse::<api::PullDetail>(found(client.get_value(&url), missing)?)?.body
            } else {
                String::new()
            };
            let edit = api::EditItem {
                title,
                body: text.read(&current)?,
                state: None,
                branch: None,
                purpose: None,
            };
            if edit.title.is_none() && edit.body.is_none() {
                return Err(CliError("nothing to change: pass --title, --body, --body-file or --editor".to_string()));
            }
            let pull: api::PullDetail = parse(found(client.send("PATCH", &url, &edit), missing)?)?;
            done(&format!("Updated review !{}", pull.number), &pull.url);
            Ok(())
        }
        PrCommand::Close { number, comment, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let number = pull_number(client, &path, number)?;
            let url = set_state(client, &path, "reviews", number, "closed", comment.as_deref())?;
            done(&format!("Closed review !{number}"), &url);
            Ok(())
        }
        PrCommand::Reopen { number, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let url = set_state(client, &path, "reviews", number, "open", None)?;
            done(&format!("Reopened review !{number}"), &url);
            Ok(())
        }
        PrCommand::Comment { number, text, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let number = pull_number(client, &path, number)?;
            let thread = start_thread(client, &path, "reviews", number, &text.require("comment")?, (false, false))?;
            done(
                &format!("Started thread {} on review !{number}", thread.id),
                &format!("{}/{path}/-/reviews/{number}#thread-{}", client.origin, thread.id),
            );
            Ok(())
        }
        PrCommand::Merge { number, merge: _, squash, ff, delete_branch, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let number = pull_number(client, &path, number)?;
            let method = if squash { "squash" } else if ff { "ff" } else { "merge" };
            let request = api::Merge {
                method: method.to_string(),
                delete_branch,
            };
            let url = Client::scoped(&path, &format!("reviews/{number}/merge"));
            let pull: api::PullDetail = parse(found(client.send("POST", &url, &request), || {
                format!("review !{number} in '{path}'")
            })?)?;
            let how = match method {
                "squash" => "Squashed and merged",
                "ff" => "Fast-forwarded",
                _ => "Merged",
            };
            let mut message = format!("{how} review !{number} into {}", pull.target_branch);
            if delete_branch {
                message.push_str(&format!(" and deleted {}", pull.source_branch));
            }
            done(&message, &pull.url);
            Ok(())
        }
        PrCommand::Checkout { number, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let pull: api::PullDetail = parse(found(client.get_value(&Client::scoped(&path, &format!("reviews/{number}"))), || {
                format!("review !{number} in '{path}'")
            })?)?;
            let remote = context::remote_for(&path, client.port).ok_or_else(|| {
                CliError(format!("this directory is not a clone of {path}; run `gitant repo clone {path}` first"))
            })?;
            let branch = &pull.source_branch;
            let run = |args: &[&str]| -> Result<bool> {
                Process::new("git")
                    .args(args)
                    .status()
                    .map(|status| status.success())
                    .map_err(|e| CliError(format!("could not run git: {e}")))
            };
            let refspec = format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}");
            if !run(&["fetch", &remote, &refspec])? {
                return Err(CliError(format!(
                    "could not fetch '{branch}' (it may have been deleted after the review was merged or closed)"
                )));
            }
            // 手元に同名のブランチがあればそれに切り替えて早送りし、無ければ追跡ブランチとして作る。
            let local_exists = Process::new("git")
                .args(["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")])
                .status()
                .is_ok_and(|status| status.success());
            let ok = if local_exists {
                run(&["checkout", branch])? && run(&["merge", "--ff-only", &format!("{remote}/{branch}")])?
            } else {
                run(&["checkout", "--track", "-b", branch, &format!("{remote}/{branch}")])?
            };
            if !ok {
                return Err(CliError(format!("could not check out '{branch}'")));
            }
            Ok(())
        }
    }
}

// ---- 検索と状況 ----

fn search(client: &Client, style: &Style, query: &str, format: &Format) -> Result {
    let value = client.get_value(&Client::global(&format!("search?q={}", query_value(query))))?;
    let Some(value) = web_or_json(value, None, false, format)? else {
        return Ok(());
    };
    let found: api::SearchResults = parse(value)?;
    let now = now();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let place = |kind: &str, hit: &api::SearchPlace| vec![kind.to_string(), hit.path.clone(), hit.description.clone(), String::new()];
    rows.extend(found.groups.iter().map(|hit| place("group", hit)));
    rows.extend(found.repos.iter().map(|hit| place("repo", hit)));
    let item = |kind: &str, sigil: char, hit: &api::SearchItem| {
        vec![kind.to_string(), format!("{}{sigil}{}", hit.repo, hit.number), hit.title.clone(), format!("{} · {}", hit.state, ago(now, hit.created_at))]
    };
    rows.extend(found.issues.iter().map(|hit| item("issue", '#', hit)));
    rows.extend(found.pulls.iter().map(|hit| item("pr", '!', hit)));
    if rows.is_empty() {
        if style.tty {
            println!("Nothing matches “{query}”.");
        }
        return Ok(());
    }
    print!("{}", table(style, &["KIND", "WHERE", "WHAT", ""], &rows, |col, cell| match col {
        1 => style.bold(cell),
        3 => style.dim(cell),
        _ => cell.to_string(),
    }));
    if found.truncated && style.tty {
        println!("\n{}", style.dim("Some results were left out. Add a word to narrow the search."));
    }
    Ok(())
}

fn status(client: &Client, style: &Style, format: &Format) -> Result {
    let info_value = client.get_value(&Client::global(""))?;
    let repos_value = client.get_value(&Client::global("repos"))?;
    if format.json {
        print_json(&serde_json::json!({ "server": info_value, "repos": repos_value }));
        return Ok(());
    }
    let info: api::Info = parse(info_value)?;
    let repos: Vec<api::Repo> = parse(repos_value)?;
    println!("gitant {} is running at {}", info.version, style.bold(&info.url));
    println!("You are shown as {}.", info.nickname);
    let busy: Vec<&api::Repo> = repos.iter().filter(|r| r.open_issues + r.open_pulls > 0).collect();
    println!(
        "\n{}, {} open, {} open",
        count(repos.len(), "repository"),
        count(repos.iter().map(|r| r.open_issues as usize).sum(), "issue"),
        count(repos.iter().map(|r| r.open_pulls as usize).sum(), "review"),
    );
    if !busy.is_empty() {
        println!();
        let rows: Vec<Vec<String>> = busy
            .iter()
            .map(|r| vec![r.path.clone(), count(r.open_issues as usize, "issue"), count(r.open_pulls as usize, "review")])
            .collect();
        print!("{}", table(style, &["REPOSITORY", "ISSUES", "REVIEWS"], &rows, |i, cell| {
            if i == 0 { style.bold(cell) } else { cell.to_string() }
        }));
    }
    Ok(())
}

// ---- 書き込みの共通部分 ----

/// 結果を伝える。説明は標準エラーへ、URL は標準出力へ（スクリプトが URL だけを受け取れるように）。
fn done(message: &str, url: &str) {
    eprintln!("{message}");
    println!("{url}");
}

fn title_or_prompt(title: Option<String>) -> Result<String> {
    let title = match title {
        Some(title) => title,
        None => prompt("Title:").ok_or_else(|| CliError("give a title with --title".to_string()))?,
    };
    if title.trim().is_empty() {
        return Err(CliError("the title is empty; nothing was created".to_string()));
    }
    Ok(title)
}

fn split_field(field: &str) -> Result<(&str, &str)> {
    field
        .split_once('=')
        .filter(|(key, _)| !key.is_empty())
        .ok_or_else(|| CliError(format!("'{field}' is not in the form key=value")))
}

/// `kind` は "issues" か "reviews"。
fn start_thread(client: &Client, path: &str, kind: &str, number: i64, body: &str, (all_threads, all_branches): (bool, bool)) -> Result<api::Thread> {
    let url = Client::scoped(path, &format!("{kind}/{number}/threads"));
    let comment = api::Comment { body: body.to_string(), all_threads, all_branches };
    parse(found(client.send("POST", &url, &comment), || {
        format!("{} {number} in '{path}'", if kind == "issues" { "issue" } else { "review" })
    })?)
}

/// クローズ（必要ならコメントを先に残す）または再オープンして、ページの URL を返す。
fn set_state(client: &Client, path: &str, kind: &str, number: i64, state: &str, comment: Option<&str>) -> Result<String> {
    let what = || format!("{} {number} in '{path}'", if kind == "issues" { "issue" } else { "review" });
    let url = Client::scoped(path, &format!("{kind}/{number}"));
    // 先に存在を確かめる（無い番号にコメントだけ残そうとして失敗する、という順序を避ける）。
    let before = found(client.get_value(&url), what)?;
    if before.get("state").and_then(Value::as_str) == Some(state) {
        return Err(CliError(format!("it is already {state}")));
    }
    if let Some(comment) = comment {
        start_thread(client, path, kind, number, comment, (false, false))?;
    }
    let edit = api::EditItem {
        title: None,
        body: None,
        state: Some(state.to_string()),
        branch: None,
        purpose: None,
    };
    let after = client.send("PATCH", &url, &edit)?;
    Ok(after.get("url").and_then(Value::as_str).unwrap_or_default().to_string())
}

// ---- スレッド ----

fn thread(client: &Client, style: &Style, command: ThreadCommand) -> Result {
    let now = now();
    match command {
        ThreadCommand::List { subject, target, format } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let (kind, number, what) = match (subject.issue, subject.pr) {
                (Some(number), _) => ("issues", number, "issue"),
                (_, Some(number)) => ("reviews", number, "review"),
                (None, None) => unreachable!("clap requires one of them"),
            };
            let value = found(client.get_value(&Client::scoped(&path, &format!("{kind}/{number}"))), || {
                format!("{what} {number} in '{path}'")
            })?;
            let threads = value.get("threads").cloned().unwrap_or(Value::Array(Vec::new()));
            let Some(threads) = web_or_json(threads, None, false, &format)? else {
                return Ok(());
            };
            let threads: Vec<api::Thread> = parse(threads)?;
            if threads.is_empty() {
                println!("No threads on {what} {number}.");
            } else {
                print_conversation(style, &threads, &[], now);
            }
            Ok(())
        }
        ThreadCommand::View { id, target, format } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let value = found(client.get_value(&Client::scoped(&path, &format!("threads/{id}"))), || {
                format!("thread {id} in '{path}'")
            })?;
            let Some(value) = web_or_json(value, None, false, &format)? else {
                return Ok(());
            };
            print_conversation(style, &[parse(value)?], &[], now);
            Ok(())
        }
        ThreadCommand::Reply { id, all_threads, all_branches, text, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let comment = api::Comment { body: text.require("reply")?, all_threads, all_branches };
            let url = Client::scoped(&path, &format!("threads/{id}/replies"));
            let _: api::Thread = parse(found(client.send("POST", &url, &comment), || format!("thread {id} in '{path}'"))?)?;
            eprintln!("Replied to thread {id}");
            Ok(())
        }
        ThreadCommand::Resolve { id, target } => resolve(client, &target, id, true),
        ThreadCommand::Unresolve { id, target } => resolve(client, &target, id, false),
        ThreadCommand::Delete { id, yes, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let url = Client::scoped(&path, &format!("threads/{id}"));
            let thread: api::Thread = parse(found(client.get_value(&url), || format!("thread {id} in '{path}'"))?)?;
            confirm_twice(yes, &format!("This deletes thread {id} with its {}.", count(thread.notes.len(), "comment")))?;
            client.send("DELETE", &url, &api::DeleteComment { confirm: id })?;
            eprintln!("Deleted thread {id}");
            Ok(())
        }
        ThreadCommand::DeleteComment { id, yes, target } => {
            let path = context::repo(target.repo.as_deref(), client.port)?;
            let url = Client::scoped(&path, &format!("notes/{id}"));
            confirm_twice(yes, &format!("This deletes comment {id}. If it is the first comment of its thread, the whole thread goes with it."))?;
            found(client.send("DELETE", &url, &api::DeleteComment { confirm: id }), || format!("comment {id} in '{path}'"))?;
            eprintln!("Deleted comment {id}");
            Ok(())
        }
    }
}

fn resolve(client: &Client, target: &RepoTarget, id: i64, resolved: bool) -> Result {
    let path = context::repo(target.repo.as_deref(), client.port)?;
    let url = Client::scoped(&path, &format!("threads/{id}"));
    let _: api::Thread = parse(found(client.send("PATCH", &url, &api::EditThread { resolved }), || {
        format!("thread {id} in '{path}'")
    })?)?;
    eprintln!("{} thread {id}", if resolved { "Resolved" } else { "Reopened" });
    Ok(())
}

// ---- 設定 ----

fn config(data_dir: Option<PathBuf>, command: ConfigCommand) -> Result {
    let show = |key: &str| -> Result<String> {
        let config = crate::config::Config::load(data_dir.clone(), None).map_err(CliError)?;
        Ok(match key {
            "port" => config.port.to_string(),
            "nickname" => config.nickname,
            "user_name" => config.user_name,
            "user_email" => config.user_email,
            "show_changes_tab" => config.show_changes_tab.to_string(),
            other => return Err(CliError(format!("unknown setting '{other}': use {}", crate::config::KEYS.join(", ")))),
        })
    };
    match command {
        ConfigCommand::List => {
            for key in crate::config::KEYS {
                println!("{key}={}", show(key)?);
            }
            Ok(())
        }
        ConfigCommand::Get { key } => {
            println!("{}", show(&key)?);
            Ok(())
        }
        ConfigCommand::Set { key, value } => {
            let path = crate::config::set(data_dir.clone(), &key, &value).map_err(CliError)?;
            eprintln!("Set {key} in {}", path.display());
            if interactive() {
                eprintln!("Restart the server for the change to take effect.");
            }
            Ok(())
        }
    }
}

// ---- アカウント ----

fn user(client: &Client, style: &Style, command: UserCommand) -> Result {
    match command {
        UserCommand::List { format } => {
            let Some(value) = web_or_json(client.get_value(&Client::global("users"))?, None, false, &format)? else {
                return Ok(());
            };
            let users: Vec<api::User> = parse(value)?;
            if users.is_empty() && style.tty {
                println!("No accounts yet. Create one with `gitant user create <name>`.");
                return Ok(());
            }
            let now = now();
            let rows: Vec<Vec<String>> = users
                .iter()
                .map(|u| vec![u.name.clone(), u.display_name.clone(), u.kind.clone(), ago(now, u.created_at)])
                .collect();
            print!("{}", table(style, &["NAME", "DISPLAY NAME", "KIND", "CREATED"], &rows, |col, cell| match col {
                0 => style.bold(cell),
                3 => style.dim(cell),
                _ => cell.to_string(),
            }));
            Ok(())
        }
        UserCommand::Create { name, display_name, kind } => {
            let new = api::NewUser {
                name,
                display_name: display_name.unwrap_or_default(),
                kind,
            };
            let user: api::User = parse(client.send("POST", &Client::global("users"), &new)?)?;
            eprintln!("Created {} user {} ({})", user.kind, user.name, user.display_name);
            println!("{}", user.name);
            Ok(())
        }
    }
}
