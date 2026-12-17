mod agents;
mod api;
mod cli;
mod clis;
mod config;
mod db;
mod diff;
mod discuss;
mod dispatch;
mod git;
mod github;
mod gitrepo;
mod markdown;
mod model;
mod models;
mod prompts;
mod pulls;
mod search;
mod service;
mod setups;
mod timefmt;
mod tracker;
mod uploads;
mod upstream;
mod users;
mod web;
mod workers;

use gitant_protocol as protocol;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "gitant",
    version,
    about = "Tiny localhost-only git hosting",
    long_about = "Tiny localhost-only git hosting.\n\n`gitant serve` runs the server. The other commands talk to a running server:\nrun them inside a clone of a gitant repository, or pass -R <group>/<repo>."
)]
struct Cli {
    /// Data directory (default: ~/.gitant, or $GITANT_DATA_DIR)
    #[arg(long, global = true, env = "GITANT_DATA_DIR")]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start the web server on 127.0.0.1
    Serve {
        /// Port to listen on (default: 7300, or `port` in config.toml)
        #[arg(long, short)]
        port: Option<u16>,
        /// Address to listen on (default: 127.0.0.1, or `bind` in config.toml). Requests that do not come
        /// from this computer are only let in with the token of a worker
        #[arg(long, value_name = "ADDRESS")]
        bind: Option<std::net::IpAddr>,
    },
    #[command(flatten)]
    Client(cli::Command),
    /// Look at the agent jobs (they are run by `gitant-worker`)
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// Register the workers that run the agent jobs (`gitant-worker`)
    Worker {
        #[command(subcommand)]
        command: WorkerCommand,
    },
    /// Print a shell completion script
    Completion {
        /// bash, zsh, fish, elvish or powershell
        shell: clap_complete::Shell,
    },
    /// Start gitant automatically at login (launchd)
    #[cfg(target_os = "macos")]
    Service {
        #[command(subcommand)]
        action: ServiceAction,
        /// launchd job label
        #[arg(long, global = true, default_value = service::DEFAULT_LABEL, hide = true)]
        label: String,
    },
}

#[derive(Subcommand)]
enum AgentCommand {
    /// List agent jobs, newest first
    Jobs {
        /// How many to show
        #[arg(long, short, default_value_t = 20)]
        limit: usize,
    },
    /// Put a finished job (done or error) back in the queue
    Retry {
        /// Job id, as shown by `gitant agent jobs`
        id: i64,
    },
}

#[derive(Subcommand)]
enum WorkerCommand {
    /// List the registered workers
    List,
    /// Register a worker and print its token (shown only this once)
    Add {
        /// Name of the worker: letters, digits, `-`, `_` or `.`
        name: String,
    },
    /// Remove a worker
    Remove {
        name: String,
        /// The worker that takes over the groups and repositories set to this one (and the default, if it was)
        #[arg(long, value_name = "NAME")]
        replace_with: Option<String>,
    },
    /// Make a worker the default: it handles every repository that does not choose another
    Default { name: String },
    /// Make a new token for a worker (the old one stops working)
    Token { name: String },
}

#[cfg(target_os = "macos")]
#[derive(Subcommand)]
enum ServiceAction {
    /// Register this binary with launchd and start it now
    Install {
        /// Port to listen on (default: 7300, or `port` in config.toml)
        #[arg(long, short)]
        port: Option<u16>,
    },
    /// Stop the server and remove it from launchd (data is kept)
    Uninstall,
    /// Show whether the launchd job is installed and running
    Status,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Serve { port, bind } => serve(cli.data_dir, port, bind),
        Command::Client(command) => {
            quiet_on_closed_pipe();
            cli::run(cli.data_dir, command).map_err(|e| BoxError::from(e.0))
        }
        Command::Agent { command } => {
            quiet_on_closed_pipe();
            agent_command(cli.data_dir, command)
        }
        Command::Worker { command } => {
            quiet_on_closed_pipe();
            worker_command(cli.data_dir, command)
        }
        Command::Completion { shell } => {
            use clap::CommandFactory;
            quiet_on_closed_pipe();
            clap_complete::generate(shell, &mut Cli::command(), "gitant", &mut std::io::stdout());
            Ok(())
        }
        #[cfg(target_os = "macos")]
        Command::Service { action, label } => match action {
            ServiceAction::Install { port } => config::Config::load(cli.data_dir, port).map_err(BoxError::from).and_then(|config| {
                let mut arguments = vec!["serve".to_string()];
                if let Some(port) = port {
                    arguments.extend(["--port".to_string(), port.to_string()]);
                }
                let ready = format!(
                    "gitant now starts at login: http://localhost:{}\n\
                     Agent jobs are run by gitant-worker: add a worker in Settings → Workers.",
                    port.unwrap_or(config.port)
                );
                service::install(&config, &service::Job { label: &label, name: "gitant", arguments, ready })
            }),
            ServiceAction::Uninstall => service::uninstall(&label),
            ServiceAction::Status => service::status(&label, "gitant"),
        },
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("gitant: {e}");
            ExitCode::FAILURE
        }
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// ワーカーの登録。DB を直接読み書きするので、サーバーが止まっていても使える。
fn worker_command(data_dir: Option<PathBuf>, command: WorkerCommand) -> Result<(), BoxError> {
    use crate::workers;
    let config = config::Config::load(data_dir, None)?;
    let path = config.db_path();
    let conn = db::open_current(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let said = |error: model::StoreError| -> BoxError {
        match error {
            model::StoreError::Invalid(message) => message.into(),
            model::StoreError::Db(e) => e.into(),
        }
    };
    let named = |name: &str| -> Result<workers::Worker, BoxError> {
        workers::by_name(&conn, name)?.ok_or_else(|| format!("there is no worker called `{name}`").into())
    };
    let how_to_start = |token: &str| {
        eprintln!("Start the worker with this token. It is shown only this once:\n");
        println!("{token}");
        eprintln!(
            "\n  docker run -d --name gitant-worker -e GITANT_URL=http://host.docker.internal:{port} \\\n    \
             -e GITANT_WORKER_TOKEN=<token> -v gitant-worker-home:/home/worker gitant-worker\n\n\
             or, without Docker: GITANT_URL=http://localhost:{port} GITANT_WORKER_TOKEN=<token> gitant-worker serve",
            port = config.port
        );
    };
    match command {
        WorkerCommand::List => {
            let now = timefmt::now();
            for worker in workers::list(&conn)? {
                let state = match (worker.online(now), worker.last_seen_at) {
                    (true, _) => "connected".to_string(),
                    (false, Some(seen)) => format!("last seen {}", timefmt::ago(now, seen)),
                    (false, None) => "never connected".to_string(),
                };
                println!(
                    "{}\t{}\t{}\t{}{}",
                    worker.name,
                    state,
                    worker.hostname.as_deref().unwrap_or("-"),
                    worker.version.as_deref().unwrap_or("-"),
                    if worker.is_default { "\tdefault" } else { "" }
                );
            }
        }
        WorkerCommand::Add { name } => {
            let (worker, token) = workers::add(&conn, &name).map_err(said)?;
            eprintln!("Added the worker `{}`{}.", worker.name, if worker.is_default { " (the default worker)" } else { "" });
            how_to_start(&token);
        }
        WorkerCommand::Remove { name, replace_with } => {
            let worker = named(&name)?;
            let replacement = replace_with.as_deref().map(named).transpose()?.map(|worker| worker.id);
            workers::remove(&conn, worker.id, replacement).map_err(said)?;
            eprintln!("Removed the worker `{name}`.");
        }
        WorkerCommand::Default { name } => {
            workers::set_default(&conn, named(&name)?.id)?;
            eprintln!("`{name}` is now the default worker.");
        }
        WorkerCommand::Token { name } => {
            let token = workers::renew_token(&conn, named(&name)?.id).map_err(said)?;
            eprintln!("The old token of `{name}` no longer works.");
            how_to_start(&token);
        }
    }
    Ok(())
}

/// エージェントへの依頼を見る、戻す。処理するのは `gitant-worker` で、ここは DB を読むだけなので、
/// サーバーが止まっていても使える。
fn agent_command(data_dir: Option<PathBuf>, command: AgentCommand) -> Result<(), BoxError> {
    let (limit, retry) = match command {
        AgentCommand::Jobs { limit } => (limit, None),
        AgentCommand::Retry { id } => (0, Some(id)),
    };
    let config = config::Config::load(data_dir, None)?;
    let path = config.db_path();
    let conn = db::open_current(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if let Some(id) = retry {
        return if agents::requeue(&conn, id)? {
            eprintln!("Job {id} is queued again.");
            Ok(())
        } else {
            Err(format!("job {id} cannot be queued again (it does not exist, or is still queued or running)").into())
        };
    }
    let now = timefmt::now();
    for job in agents::list(&conn, limit)? {
        let error = job.error.map(|e| format!("\t{}", e.lines().next().unwrap_or(""))).unwrap_or_default();
        println!(
            "{}\t{}\t{}\t{}\t{}{error}",
            job.id,
            job.state,
            job.agent,
            job.subject,
            timefmt::ago(now, job.created_at)
        );
    }
    Ok(())
}

fn serve(data_dir: Option<PathBuf>, port: Option<u16>, bind: Option<std::net::IpAddr>) -> Result<(), BoxError> {
    let mut config = config::Config::load(data_dir, port)?;
    if let Some(bind) = bind {
        config.bind = bind;
    }
    std::fs::create_dir_all(config.repos_dir())?;
    let conn = db::open(&config.db_path())?;

    // 単一ユーザー・ローカル専用なのでスレッドは1本で足りる。メモリも最小になる。
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        // 仕事を待つワーカーの要求を、時間で区切るのに使う。
        .enable_time()
        .build()?;

    runtime.block_on(async move {
        // ローカル専用のサービス。ふつうは loopback だけで待ち受ける。ほかのアドレスにしたときも、この
        // コンピューター以外から来た要求は、トークンを持つワーカーのものしか通さない（`web::guard`）。
        let addr = SocketAddr::from((config.bind, config.port));
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|e| format!("cannot listen on {addr}: {e}"))?;
        eprintln!(
            "gitant: listening on http://localhost:{} (data: {})",
            config.port,
            config.data_dir.display()
        );
        if !config.bind.is_loopback() {
            eprintln!("gitant: also reachable at {addr}, for workers only (they need their token)");
        }
        // 投稿されなかった下書きや、消されたコメントの画像を片付ける。
        match uploads::sweep(&config.data_dir, &conn, false, false) {
            Ok(removed) if removed.is_empty() => {}
            Ok(removed) => eprintln!("gitant: removed {} attached image(s) that nothing refers to", removed.len()),
            Err(e) => eprintln!("gitant: could not clean up attached images: {e}"),
        }
        let state = web::AppState::new(config, conn);
        // 返ってこないジョブの後始末。
        tokio::spawn(web::worker_api::housekeeping(state.clone()));
        let app = web::router(state);
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
            .with_graceful_shutdown(shutdown_signal())
            .await?;
        Ok(())
    })
}

/// Ctrl-C か、launchd などが送る SIGTERM を待つ。
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// `gitant pr diff | head` のように出力先が先に閉じたら、エラーを出さずに黙って終わる
/// （Rust の既定では SIGPIPE が無視され、書き込みの失敗が異常終了になる）。サーバーでは呼ばない。
fn quiet_on_closed_pipe() {
    #[cfg(unix)]
    // SAFETY: シグナルの扱いを OS の既定に戻すだけで、ハンドラは登録しない。ほかのスレッドを作る前に呼んでいる。
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}
