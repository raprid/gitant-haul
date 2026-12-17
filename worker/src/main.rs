//! gitant-worker: gitant のエージェントへの依頼を処理する。
//!
//! サーバー（gitant）に登録して使う。サーバーの DB もディスクも見ない: HTTP で仕事を取りに行き、
//! リポジトリは git で clone し、結果は API で返す。Docker コンテナの中で動かす（`worker/Dockerfile`）。
//!
//! コンテナの外でそのまま起動するのは、開発のときだけ。そのときは、エージェントを OS のサンドボックスの中で
//! 動かし、環境づくりのスクリプトは流さない（どちらも、イメージが環境変数で切り替えている）。

mod agentcfg;
mod checkout;
mod client;
mod job;
mod login;
mod models;
mod run;
mod serve;
mod setup;
mod status;
mod tokens;

use gitant_protocol as protocol;

use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Runs the agent jobs of gitant.
///
/// Register a worker in gitant (Settings → Workers) to get its token, then start
/// `gitant-worker serve` with the address of the server and that token. The worker
/// asks the server for work, runs the agents (Claude Code, Codex), and returns the results.
#[derive(Parser)]
#[command(name = "gitant-worker", version)]
struct Cli {
    /// Where this worker keeps its clones and the agents' settings (default: ~/.gitant-worker)
    #[arg(long, global = true, env = "GITANT_WORKER_HOME")]
    home: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Ask the server for work and run agent jobs until stopped
    Serve {
        /// Address of the gitant server, such as http://host.docker.internal:7300
        #[arg(long, env = "GITANT_URL")]
        url: String,
        /// Token of this worker, shown once when it is added in Settings → Workers
        #[arg(long, env = "GITANT_WORKER_TOKEN", hide_env_values = true)]
        token: String,
        /// How many jobs to run at a time
        #[arg(long, env = "GITANT_WORKER_JOBS", default_value_t = 2)]
        jobs: usize,
    },
    /// Show the state of the agents' CLIs on this worker (installed, logged in)
    Status,
    /// Run one job given on standard input and print its result (used by `serve`)
    #[command(hide = true)]
    Job {
        #[arg(long)]
        url: String,
    },
    /// 人が読むための作業ツリーを用意して、その場所を出力する。`serve` が起動する。
    #[command(hide = true)]
    Checkout {
        #[arg(long)]
        url: String,
        #[arg(long)]
        repo: String,
        #[arg(long)]
        default_branch: String,
        #[arg(long)]
        branch: String,
    },
}

fn home(given: Option<PathBuf>) -> Result<PathBuf, String> {
    match given {
        Some(home) => Ok(home),
        None => std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".gitant-worker")).ok_or_else(|| "cannot tell the home directory; pass --home".to_string()),
    }
}

/// review のブランチの作業ツリー（エージェントが読むのと同じもの）を用意して、その場所を出力する。
///
/// サーバーの git には、このワーカーのトークンで名乗る（環境変数 `GITANT_TOKEN` で受け取る）。
/// サーバーは、このワーカーが担当するリポジトリの読み取りだけを許す。
fn checkout_for_reading(home: PathBuf, url: String, repo: String, default_branch: String, branch: String) -> Result<(), String> {
    let token = std::env::var("GITANT_TOKEN").map_err(|_| "the token of this worker was not passed".to_string())?;
    checkout::authorize(&token);
    watch_parent();
    let cache = checkout::Cache::new(&home, &url);
    let repo = protocol::RepoSpec { path: repo, default_branch };
    let _lock = checkout::RepoLock::take(&cache, &repo)?;
    let directory = checkout::ensure_branch(&cache, &repo, &branch)?;
    println!("{}", directory.display());
    Ok(())
}

/// ジョブを 1 件処理する。渡されるものは標準入力に、結果は標準出力に、どちらも JSON で。
fn job(home: PathBuf, url: String) -> Result<(), String> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).map_err(|e| format!("could not read the job: {e}"))?;
    let spec: protocol::JobSpec = serde_json::from_str(&input).map_err(|e| format!("could not read the job: {e}"))?;
    // サーバーの git に、このジョブのトークンで名乗る。ほかのスレッドを作る前に済ませる。
    checkout::authorize(&spec.token);
    watch_parent();
    // 質問文が指している添付画像を、サーバーから取ってくる。
    let uploads = run::uploads_dir(&home);
    let names = run::referenced_uploads(&spec.prompt);
    if !names.is_empty() {
        let client = client::Client::new(&url, &spec.token);
        let _ = std::fs::create_dir_all(&uploads);
        for name in names {
            let target = uploads.join(&name);
            if !target.is_file() {
                if let Err(error) = client.download(&name, &target) {
                    eprintln!("images:    {error}");
                }
            }
        }
    }
    let result = job::run(&home, &url, &spec);
    println!("{}", serde_json::to_string(&result).map_err(|e| e.to_string())?);
    Ok(())
}

/// 親（`gitant-worker serve`）が居なくなったら、このジョブも止める。結果を返す相手がもう居ないので、
/// エージェントを動かし続けても無駄になる。自分のプロセスグループごと止めるので、エージェントの CLI も止まる。
fn watch_parent() {
    #[cfg(unix)]
    {
        // SAFETY: 親のプロセス ID を読むだけ。
        let parent = unsafe { libc::getppid() };
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(2));
                // SAFETY: 親のプロセス ID を読み、変わっていたら自分のグループにシグナルを送るだけ。
                unsafe {
                    if libc::getppid() != parent {
                        eprintln!("gitant-worker: the worker is gone; stopping this job");
                        libc::kill(0, libc::SIGKILL);
                    }
                }
            }
        });
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = home(cli.home).and_then(|home| match cli.command {
        Command::Serve { url, token, jobs } => serve::serve(serve::Options { url, token, home, jobs }),
        Command::Status => {
            for cli in status::check(&home).clis {
                let detail: Vec<String> = [cli.account, cli.method, cli.version, cli.message].into_iter().flatten().collect();
                println!("{:<12} {:<14} {}", cli.title, cli.state.replace('_', " "), detail.join(" · "));
            }
            Ok(())
        }
        Command::Job { url } => job(home, url),
        Command::Checkout { url, repo, default_branch, branch } => checkout_for_reading(home, url, repo, default_branch, branch),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("gitant-worker: {error}");
            ExitCode::FAILURE
        }
    }
}
