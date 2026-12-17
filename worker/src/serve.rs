//! 仕事を待って、処理する（`gitant-worker serve`）。
//!
//! サーバーとは、HTTP でだけつながっている。接続は、いつもこちらから始める: 仕事を待つ要求を出し、
//! サーバーが渡すものができるまで保留する。返ってきたジョブは、1 件ごとに別プロセス
//! （`gitant-worker job`）に処理させて、終わったら結果を返す。別プロセスにしているのは、ここを小さく
//! 保つため: 回答の長さを数える辞書などは、ジョブを処理するプロセスだけが読み込み、終われば一緒に解放される。
//!
//! サーバーからの指示（CLI のログインを始める、など）も、仕事を待つ要求の返事で届く。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::client::{Client, Failure};
use crate::login::Logins;
use crate::protocol::{self, CheckoutProgress, Hello, Instruction, JobResult, JobSpec, RepoSpec, StatusReport};
use crate::status;

/// 実行中のジョブの生存報告の間隔。
const HEARTBEAT: Duration = Duration::from_secs(20);

/// サーバーに届かなかったとき、次に試すまで待つ時間。
const RETRY: Duration = Duration::from_secs(5);

/// 止めるよう言われたか（Ctrl-C、SIGTERM）。
static STOPPING: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_signal: libc::c_int) {
    STOPPING.store(true, Ordering::SeqCst);
}

fn stopping() -> bool {
    STOPPING.load(Ordering::SeqCst)
}

pub struct Options {
    pub url: String,
    pub token: String,
    pub home: PathBuf,
    /// 同時に動かすジョブの数。
    pub jobs: usize,
}

fn hostname() -> String {
    std::env::var("GITANT_WORKER_HOSTNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .or_else(|| Command::new("hostname").output().ok().map(|out| String::from_utf8_lossy(&out.stdout).into_owned()))
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// ログインの様子と CLI の状態を、サーバーに伝える。
/// 用意を頼まれた作業ツリーの進み具合。同じリポジトリとブランチのものは、新しい状態で置き換える。
static CHECKOUTS: Mutex<Vec<CheckoutProgress>> = Mutex::new(Vec::new());

fn set_checkout(repo: &RepoSpec, branch: &str, state: &str, path: String, error: String) {
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64);
    let mut checkouts = CHECKOUTS.lock().unwrap_or_else(|e| e.into_inner());
    checkouts.retain(|known| known.repo != repo.path || known.branch != branch);
    checkouts.push(CheckoutProgress { repo: repo.path.clone(), branch: branch.to_string(), state: state.to_string(), path, error, at });
}

/// 人が読むための作業ツリーを、別のプロセスで用意する。そのプロセスだけが、このワーカーのトークンで git に名乗る。
fn checkout(program: &Path, home: &Path, url: &str, token: &str, repo: &RepoSpec, branch: &str) -> Result<String, String> {
    let output = Command::new(program)
        .arg("checkout")
        .arg("--home")
        .arg(home)
        .args(["--url", url, "--repo", &repo.path, "--default-branch", &repo.default_branch, "--branch", branch])
        .env("GITANT_TOKEN", token)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("The worker could not start the process for this: {error}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    Err(error.trim().trim_start_matches("gitant-worker: ").to_string())
}

fn report(client: &Client, home: &Path, logins: &Mutex<Logins>, with_status: bool) {
    let status = with_status.then(|| serde_json::to_value(status::check(home)).unwrap_or_default());
    let logins = logins.lock().unwrap_or_else(|e| e.into_inner()).progress();
    let checkouts = CHECKOUTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Err(error) = client.status(&StatusReport { status, logins, checkouts }) {
        eprintln!("gitant-worker: could not report the status: {error}");
    }
}

/// 止められるまで、仕事を待って処理する。
pub fn serve(options: Options) -> Result<(), String> {
    std::fs::create_dir_all(&options.home).map_err(|e| format!("{}: {e}", options.home.display()))?;
    let home = options.home.canonicalize().map_err(|e| format!("{}: {e}", options.home.display()))?;
    crate::agentcfg::install_agent_settings(&home)?;
    // SAFETY: フラグを立てるだけのハンドラを登録する。ほかのスレッドを作る前に呼んでいる。
    unsafe {
        libc::signal(libc::SIGINT, stop as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGTERM, stop as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    let client = Client::new(&options.url, &options.token);
    let program = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    let logins = Arc::new(Mutex::new(Logins::default()));
    let running = Arc::new(AtomicUsize::new(0));

    // 起動を知らせる。サーバーがまだ動いていなければ、動くまで待つ。断られたら、やめる。
    let mut told = false;
    let name = loop {
        if stopping() {
            return Ok(());
        }
        let hello = Hello {
            api: protocol::API_VERSION,
            version: env!("CARGO_PKG_VERSION").to_string(),
            hostname: hostname(),
            os: std::env::consts::OS.to_string(),
            jobs: options.jobs.max(1),
            status: Some(serde_json::to_value(status::check(&home)).unwrap_or_default()),
        };
        match client.hello(&hello) {
            Ok(reply) => break reply.name,
            Err(Failure::Refused(status, why)) => return Err(format!("{} refused this worker ({status}): {why}", client.url)),
            Err(Failure::Unreachable(why)) => {
                if !told {
                    eprintln!("gitant-worker: waiting for the server: {why}");
                    told = true;
                }
                std::thread::sleep(RETRY);
            }
        }
    };
    eprintln!("gitant-worker: connected to {} as `{name}` (up to {} job(s) at a time, working in {})", client.url, options.jobs.max(1), home.display());

    stop_when_asked(client.clone(), logins.clone());

    // ログインの様子を見て、変わったら伝える。
    {
        let (client, home, logins) = (client.clone(), home.clone(), logins.clone());
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let (changed, ended) = {
                    let mut logins = logins.lock().unwrap_or_else(|e| e.into_inner());
                    if !logins.busy() {
                        continue;
                    }
                    logins.refresh()
                };
                if changed {
                    report(&client, &home, &logins, ended);
                }
            }
        });
    }

    let mut workers: Vec<std::thread::JoinHandle<()>> = Vec::new();
    while !stopping() {
        workers.retain(|worker| !worker.is_finished());
        let free = options.jobs.max(1).saturating_sub(running.load(Ordering::SeqCst));
        let reply = match client.poll(free) {
            Ok(reply) => reply,
            Err(Failure::Refused(401 | 409, why)) => return Err(format!("{} refused this worker: {why}", client.url)),
            Err(error) => {
                if !stopping() {
                    eprintln!("gitant-worker: {error}");
                    std::thread::sleep(RETRY);
                }
                continue;
            }
        };
        if !reply.instructions.is_empty() {
            let mut check = false;
            for instruction in &reply.instructions {
                let Instruction::Checkout { repo, branch } = instruction else { continue };
                set_checkout(repo, branch, "running", String::new(), String::new());
                let (client, home, program, url, token) = (client.clone(), home.clone(), program.clone(), options.url.clone(), options.token.clone());
                let (logins, repo, branch) = (logins.clone(), repo.clone(), branch.clone());
                std::thread::spawn(move || {
                    match checkout(&program, &home, &url, &token, &repo, &branch) {
                        Ok(path) => set_checkout(&repo, &branch, "done", path, String::new()),
                        Err(error) => set_checkout(&repo, &branch, "error", String::new(), error),
                    }
                    report(&client, &home, &logins, false);
                });
            }
            {
                let mut logins = logins.lock().unwrap_or_else(|e| e.into_inner());
                for instruction in &reply.instructions {
                    match instruction {
                        Instruction::Login { cli } => logins.start(cli),
                        Instruction::LoginCode { cli, code } => logins.submit_code(cli, code),
                        Instruction::LoginCancel { cli } => logins.cancel(cli),
                        Instruction::Logout { cli } => {
                            logins.logout(cli);
                            check = true;
                        }
                        Instruction::Check => check = true,
                        // 上で、別のスレッドに任せた。
                        Instruction::Checkout { .. } => {}
                    }
                }
            }
            report(&client, &home, &logins, check);
        }
        if let Some(spec) = reply.job {
            running.fetch_add(1, Ordering::SeqCst);
            let (client, home, program, url, running) = (client.clone(), home.clone(), program.clone(), options.url.clone(), running.clone());
            workers.push(std::thread::spawn(move || {
                let result = run_job(&client, &home, &program, &url, &spec);
                deliver(&client, &spec, &result);
                running.fetch_sub(1, Ordering::SeqCst);
            }));
        }
    }
    // 止めるのは、見張りのスレッド（[`stop_when_asked`]）。ここには来ない。
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// 動いているジョブのプロセスグループ。このワーカーを止めるときに、まとめて止める。
static JOB_GROUPS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

fn stop_group(pid: u32) {
    #[cfg(unix)]
    // SAFETY: 自分が起動した子プロセスのグループにシグナルを送るだけ。
    // 既に終わっていれば、該当するプロセスが無いというエラーになるだけで害は無い。
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

/// ジョブを処理するプロセスと、それが起動したエージェントの CLI（とその子プロセス）をまとめて止めるための見張り。
///
/// ジョブを処理するプロセスは自分だけのプロセスグループで起動するので、グループごと止めれば全部止まる。
struct StopGroup(Option<u32>);

impl Drop for StopGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            stop_group(pid);
        }
    }
}

/// 止めるよう言われたら（Ctrl-C、SIGTERM）、動いているものを止め、サーバーに知らせて、終わる。
///
/// 仕事を待つ要求は、サーバーが長く保留するので、それが返るのを待たずに終わるために、別のスレッドで見張る。
/// 動いていたジョブの結果は返らないので、サーバーは、知らせを受けて、それらを error にする。
fn stop_when_asked(client: Client, logins: Arc<Mutex<Logins>>) {
    std::thread::spawn(move || {
        while !stopping() {
            std::thread::sleep(Duration::from_millis(200));
        }
        eprintln!("gitant-worker: stopping");
        for pid in JOB_GROUPS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            stop_group(*pid);
        }
        logins.lock().unwrap_or_else(|e| e.into_inner()).stop_all();
        let _ = client.bye();
        std::process::exit(0);
    });
}

/// ジョブ 1 件を、別プロセスに処理させる。動いている間、サーバーに生存を報告する。
fn run_job(client: &Client, home: &Path, program: &Path, url: &str, spec: &JobSpec) -> JobResult {
    let failed = |error: String| JobResult { error: Some(error), ..JobResult::default() };
    eprintln!("gitant-worker: {} job {} ({}) started", spec.queue, spec.id, spec.kind);
    let mut command = Command::new(program);
    command.arg("job").arg("--home").arg(home).arg("--url").arg(url).stdin(Stdio::piped()).stdout(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return failed(format!("The worker could not start the process for this job: {error}")),
    };
    let mut guard = StopGroup(Some(child.id()));
    let group = child.id();
    JOB_GROUPS.lock().unwrap_or_else(|e| e.into_inner()).push(group);
    // （どこから戻っても、覚えた分を外す。）
    struct Forget(u32);
    impl Drop for Forget {
        fn drop(&mut self) {
            JOB_GROUPS.lock().unwrap_or_else(|e| e.into_inner()).retain(|pid| *pid != self.0);
        }
    }
    let _forget = Forget(group);
    let input = serde_json::to_vec(spec).unwrap_or_default();
    if let Some(mut stdin) = child.stdin.take() {
        // 渡すものは大きいことがある（質問文）。読む側と詰まらないよう、別のスレッドで書く。
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut stdout) = stdout {
            use std::io::Read;
            let _ = stdout.read_to_string(&mut text);
        }
        text
    });
    let mut reported = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => return failed(format!("The worker could not watch the process for this job: {error}")),
        }
        if reported.elapsed() >= HEARTBEAT {
            reported = Instant::now();
            // サーバー側で、もうこのジョブが実行中でなければ（消された、時間切れにされた）、止める。
            if client.heartbeat(&spec.queue, spec.id).is_ok_and(|reply| reply.cancel) {
                eprintln!("gitant-worker: {} job {} is no longer wanted; stopping it", spec.queue, spec.id);
                drop(guard);
                let _ = child.wait();
                return failed("The server no longer wanted this job.".to_string());
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    // 最後まで待てたなら、もう止めるものは無い。
    guard.0 = None;
    let output = reader.join().unwrap_or_default();
    match serde_json::from_str::<JobResult>(output.trim()) {
        Ok(result) => result,
        Err(_) => failed(format!("The worker stopped before finishing this job ({status}).")),
    }
}

/// 結果をサーバーに返す。届かなければ、しばらく試す。
fn deliver(client: &Client, spec: &JobSpec, result: &JobResult) {
    for attempt in 0..12 {
        match client.complete(&spec.queue, spec.id, result) {
            Ok(()) => {
                match &result.error {
                    Some(error) => eprintln!("gitant-worker: {} job {} ended in error: {}", spec.queue, spec.id, error.lines().next().unwrap_or("")),
                    None => eprintln!("gitant-worker: {} job {} is done", spec.queue, spec.id),
                }
                return;
            }
            // 受け取ってもらえない（もうこのワーカーのジョブではない）。やり直しても同じ。
            Err(Failure::Refused(status, why)) => {
                eprintln!("gitant-worker: the result of {} job {} was not accepted ({status}): {why}", spec.queue, spec.id);
                return;
            }
            Err(Failure::Unreachable(why)) => {
                if attempt == 0 {
                    eprintln!("gitant-worker: could not return the result of {} job {}: {why}; trying again", spec.queue, spec.id);
                }
                std::thread::sleep(RETRY);
            }
        }
    }
    eprintln!("gitant-worker: gave up returning the result of {} job {}", spec.queue, spec.id);
}
