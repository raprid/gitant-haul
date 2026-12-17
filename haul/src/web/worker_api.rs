//! Worker API（`/-/worker/v1/`）: ワーカー（gitant-worker）が、仕事を取りに来て、結果を返す。
//!
//! 接続は、いつもワーカーから始まる。サーバーからワーカーに伝えたいこと（ログインを始める、など）は、
//! 仕事を待つ要求（`jobs/request`）の返事に載せる。その要求は、渡すものができるまで保留するので、
//! ワーカーは短い間隔で聞き直さなくてよく、依頼は投稿と同時に始まる。
//!
//! どの呼び出しにも、ワーカーのトークンが要る（`Authorization: Bearer ...`）。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use crate::protocol::{
    self, CheckoutProgress, Hello, HelloReply, HeartbeatReply, Instruction, JobResult, LoginProgress, Poll, PollReply, RepoSpec, StatusReport,
};
use crate::workers::{self, Worker};
use crate::dispatch;

use super::AppState;

/// 仕事を待つ要求を、渡すものが無いまま保留しておく長さ。
const HOLD: Duration = Duration::from_secs(50);

/// 保留している間に、合図が無くても DB を見直す間隔（`gitant agent retry` のように、サーバーを通さずに
/// キューが変わることがある）。
const RECHECK: Duration = Duration::from_secs(5);

/// ワーカーとのやり取りのうち、DB に置かないもの。
#[derive(Default)]
pub struct Hub {
    /// 仕事を待っている要求を起こす合図。
    wake: tokio::sync::Notify,
    /// ワーカーごとの、まだ渡していない指示。
    instructions: Mutex<HashMap<i64, Vec<Instruction>>>,
    /// ワーカーごとの、CLI のログインの進み具合。認可の URL とコードを含むので、DB には置かない。
    logins: Mutex<HashMap<i64, Vec<LoginProgress>>>,
    /// ワーカーごとの、人が読むための作業ツリーの用意の進み具合。サーバーを起動し直すと忘れる
    /// （作業ツリーはワーカーに残っているので、もう一度頼めば、すぐ済む）。
    checkouts: Mutex<HashMap<i64, Vec<CheckoutProgress>>>,
}

/// 用意を頼んでから、これだけ経っても返事が無ければ、届かなかったとみなす（最初の clone は時間がかかる）。
const CHECKOUT_PATIENCE_SECS: i64 = 15 * 60;

impl Hub {
    /// 仕事を待っている要求を、全部起こす。キューが変わったかもしれないときに呼ぶ。
    pub fn wake(&self) {
        self.wake.notify_waiters();
    }

    /// ワーカーへの指示を積む。次に仕事を聞きに来たときに渡る。
    pub fn instruct(&self, worker_id: i64, instruction: Instruction) {
        self.instructions.lock().unwrap_or_else(|e| e.into_inner()).entry(worker_id).or_default().push(instruction);
        self.wake();
    }

    fn take_instructions(&self, worker_id: i64) -> Vec<Instruction> {
        self.instructions.lock().unwrap_or_else(|e| e.into_inner()).remove(&worker_id).unwrap_or_default()
    }

    pub fn logins(&self, worker_id: i64) -> Vec<LoginProgress> {
        self.logins.lock().unwrap_or_else(|e| e.into_inner()).get(&worker_id).cloned().unwrap_or_default()
    }

    fn set_logins(&self, worker_id: i64, logins: Vec<LoginProgress>) {
        self.logins.lock().unwrap_or_else(|e| e.into_inner()).insert(worker_id, logins);
    }

    /// review のブランチを、人が読めるように用意させる。
    pub fn checkout(&self, worker_id: i64, repo: RepoSpec, branch: &str) {
        let asked = CheckoutProgress {
            repo: repo.path.clone(),
            branch: branch.to_string(),
            state: "running".to_string(),
            at: crate::workers::now(),
            ..CheckoutProgress::default()
        };
        self.note_checkouts(worker_id, vec![asked]);
        self.instruct(worker_id, Instruction::Checkout { repo, branch: branch.to_string() });
    }

    /// 用意の進み具合。頼んでいなければ `None`。
    pub fn checkout_of(&self, worker_id: i64, repo: &str, branch: &str) -> Option<CheckoutProgress> {
        let checkouts = self.checkouts.lock().unwrap_or_else(|e| e.into_inner());
        let mut found = checkouts.get(&worker_id)?.iter().find(|known| known.repo == repo && known.branch == branch)?.clone();
        if found.state == "running" && crate::workers::now() - found.at > CHECKOUT_PATIENCE_SECS {
            found.state = "error".to_string();
            found.error = "The worker did not answer. Check that it is connected, and try again.".to_string();
        }
        Some(found)
    }

    /// 新しく分かった進み具合で、同じリポジトリとブランチのものを置き換える。
    fn note_checkouts(&self, worker_id: i64, reported: Vec<CheckoutProgress>) {
        let mut checkouts = self.checkouts.lock().unwrap_or_else(|e| e.into_inner());
        let known = checkouts.entry(worker_id).or_default();
        for progress in reported {
            match known.iter_mut().find(|old| old.repo == progress.repo && old.branch == progress.branch) {
                // 頼み直したあとに届いた、前の結果は取らない。
                Some(old) if old.at > progress.at && old.state == "running" && progress.state != "running" => {}
                Some(old) => *old = progress,
                None => known.push(progress),
            }
        }
    }

    /// 終わったログインの結果を、画面から消す。
    pub fn clear_login(&self, worker_id: i64, cli: &str) {
        if let Some(logins) = self.logins.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&worker_id) {
            logins.retain(|login| login.cli != cli || login.state == "running");
        }
    }

    /// ワーカーを削除したので、覚えていたものを捨てる。
    pub fn forget(&self, worker_id: i64) {
        self.instructions.lock().unwrap_or_else(|e| e.into_inner()).remove(&worker_id);
        self.logins.lock().unwrap_or_else(|e| e.into_inner()).remove(&worker_id);
        self.checkouts.lock().unwrap_or_else(|e| e.into_inner()).remove(&worker_id);
    }

    async fn changed(&self, within: Duration) {
        let notified = self.wake.notified();
        tokio::select! {
            _ = notified => {}
            _ = tokio::time::sleep(within) => {}
        }
    }
}

/// `Authorization: Bearer <トークン>` のトークン。
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim()).filter(|token| !token.is_empty())
}

fn refuse(status: StatusCode, message: &str) -> Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

fn failed(error: impl std::fmt::Display) -> Response {
    eprintln!("gitant: worker api: {error}");
    refuse(StatusCode::INTERNAL_SERVER_ERROR, "the server could not handle this request")
}

/// トークンから、呼んでいるワーカーを決める。
fn worker(state: &AppState, headers: &HeaderMap) -> Result<Worker, Response> {
    let token = bearer(headers).ok_or_else(|| refuse(StatusCode::UNAUTHORIZED, "a worker token is required"))?;
    workers::by_token(&state.db(), token)
        .map_err(failed)?
        .ok_or_else(|| refuse(StatusCode::UNAUTHORIZED, "this token does not belong to a registered worker"))
}

pub async fn hello(State(state): State<AppState>, headers: HeaderMap, Json(hello): Json<Hello>) -> Response {
    let worker = match worker(&state, &headers) {
        Ok(worker) => worker,
        Err(response) => return response,
    };
    if hello.api != protocol::API_VERSION {
        return refuse(
            StatusCode::CONFLICT,
            &format!(
                "this server speaks version {} of the worker API, and the worker speaks version {}. Update the older of the two.",
                protocol::API_VERSION,
                hello.api
            ),
        );
    }
    let status = hello.status.as_ref().map(|status| status.to_string());
    let result = {
        let db = state.db();
        // 起動し直したワーカーは、前に渡したジョブをもう処理していない。
        dispatch::fail_held_by(&db, worker.id, false)
            .and_then(|_| workers::hello(&db, worker.id, &hello.version, &hello.hostname, &hello.os, hello.jobs, status.as_deref()))
    };
    if let Err(error) = result {
        return failed(error);
    }
    state.hub().set_logins(worker.id, Vec::new());
    eprintln!("gitant: worker `{}` connected ({} on {}, {} job(s) at a time)", worker.name, hello.version, hello.hostname, hello.jobs.max(1));
    Json(HelloReply { name: worker.name, server_version: env!("CARGO_PKG_VERSION").to_string() }).into_response()
}

/// 仕事を待つ。渡すジョブか指示ができるまで、保留する。
pub async fn request(State(state): State<AppState>, headers: HeaderMap, Json(_poll): Json<Poll>) -> Response {
    let worker = match worker(&state, &headers) {
        Ok(worker) => worker,
        Err(response) => return response,
    };
    let deadline = Instant::now() + HOLD;
    loop {
        // 見ている間に来た合図を取りこぼさないよう、DB を見る前に待ち始める。
        let changed = state.hub().changed(RECHECK.min(deadline.saturating_duration_since(Instant::now())));
        tokio::pin!(changed);
        let found = {
            let db = state.db();
            let instructions = state.hub().take_instructions(worker.id);
            workers::seen(&db, worker.id).map_err(|e| e.to_string()).and_then(|()| {
                // 名前や同時実行数は、待っている間に変わっていることがある。
                let Some(worker) = workers::get(&db, worker.id).map_err(|e| e.to_string())? else {
                    return Err("this worker was removed".to_string());
                };
                // 空きがあるかどうかは、DB にある実行中の数で決める（待っている間に、前のジョブが終わることがある）。
                let job = if instructions.is_empty() { dispatch::next_for(state.config(), &db, &worker)? } else { None };
                Ok(PollReply { job, instructions })
            })
        };
        match found {
            Ok(reply) if reply.job.is_some() || !reply.instructions.is_empty() || Instant::now() >= deadline => {
                if let Some(job) = &reply.job {
                    eprintln!("gitant: {} job {} ({}) went to worker `{}`", job.queue, job.id, job.kind, worker.name);
                }
                return Json(reply).into_response();
            }
            Ok(_) => changed.await,
            Err(error) => return failed(error),
        }
    }
}

pub async fn heartbeat(State(state): State<AppState>, headers: HeaderMap, Path((queue, id)): Path<(String, i64)>) -> Response {
    let worker = match worker(&state, &headers) {
        Ok(worker) => worker,
        Err(response) => return response,
    };
    let db = state.db();
    let held = workers::seen(&db, worker.id).and_then(|()| dispatch::heartbeat(&db, worker.id, &queue, id));
    match held {
        Ok(held) => Json(HeartbeatReply { cancel: !held }).into_response(),
        Err(error) => failed(error),
    }
}

pub async fn complete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((queue, id)): Path<(String, i64)>,
    Json(result): Json<JobResult>,
) -> Response {
    let worker = match worker(&state, &headers) {
        Ok(worker) => worker,
        Err(response) => return response,
    };
    let saved = {
        let db = state.db();
        workers::seen(&db, worker.id).map_err(|e| e.to_string()).and_then(|()| dispatch::complete(&db, worker.id, &queue, id, &result))
    };
    // 場所が空いたので、待っていた依頼を始められるかもしれない。
    state.hub().wake();
    match saved {
        Ok(true) => {
            match &result.error {
                Some(error) => eprintln!("gitant: {queue} job {id} ended in error on worker `{}`: {}", worker.name, error.lines().next().unwrap_or("")),
                None => eprintln!("gitant: {queue} job {id} is done on worker `{}`", worker.name),
            }
            StatusCode::NO_CONTENT.into_response()
        }
        // 渡したジョブではない（時間切れで error にした、消された、など）。結果は受け取らない。
        Ok(false) => refuse(StatusCode::GONE, "this job is no longer held by this worker"),
        Err(error) => failed(error),
    }
}

pub async fn status(State(state): State<AppState>, headers: HeaderMap, Json(report): Json<StatusReport>) -> Response {
    let worker = match worker(&state, &headers) {
        Ok(worker) => worker,
        Err(response) => return response,
    };
    let stored = {
        let db = state.db();
        match &report.status {
            Some(status) => workers::set_status(&db, worker.id, &status.to_string()),
            None => workers::seen(&db, worker.id),
        }
    };
    if let Err(error) = stored {
        return failed(error);
    }
    state.hub().set_logins(worker.id, report.logins);
    state.hub().note_checkouts(worker.id, report.checkouts);
    StatusCode::NO_CONTENT.into_response()
}

/// ワーカーが止まる。渡してあったジョブは、もう返ってこない。
pub async fn bye(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let worker = match worker(&state, &headers) {
        Ok(worker) => worker,
        Err(response) => return response,
    };
    let left = {
        let db = state.db();
        dispatch::fail_held_by(&db, worker.id, true).and_then(|_| workers::left(&db, worker.id))
    };
    state.hub().set_logins(worker.id, Vec::new());
    eprintln!("gitant: worker `{}` disconnected", worker.name);
    match left {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => failed(error),
    }
}

/// 返ってこないジョブの後始末と、却下の処理。サーバーが動いている間、合図があるたびと、一定の間隔で動く。
pub async fn housekeeping(state: AppState) {
    loop {
        let changed = state.hub().changed(Duration::from_secs(30));
        tokio::pin!(changed);
        {
            let db = state.db();
            match dispatch::fail_lost(&db) {
                Ok(0) => {}
                Ok(count) => {
                    eprintln!("gitant: marked {count} job(s) as error: their worker stopped responding");
                }
                Err(error) => eprintln!("gitant: {error}"),
            }
        }
        changed.await;
    }
}
