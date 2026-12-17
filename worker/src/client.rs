//! サーバーの Worker API（`/-/worker/v1/`）を呼ぶ。

use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::protocol::{Hello, HelloReply, HeartbeatReply, JobResult, Poll, PollReply, StatusReport};

/// サーバーが、仕事を待つ要求を保留しておく長さより、少し長く待つ。
const LONG: Duration = Duration::from_secs(90);
const SHORT: Duration = Duration::from_secs(30);

/// 呼び出しが失敗した理由。
#[derive(Debug)]
pub enum Failure {
    /// サーバーに届かなかった（止まっている、名前を引けない、など）。待って、やり直せる。
    Unreachable(String),
    /// サーバーが断った。状態コードと、その説明。
    Refused(u16, String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Failure::Unreachable(why) => write!(f, "{why}"),
            Failure::Refused(status, why) => write!(f, "the server answered {status}: {why}"),
        }
    }
}

#[derive(Clone)]
pub struct Client {
    /// `http://host.docker.internal:7300` など（末尾の `/` は無し）。
    pub url: String,
    token: String,
    long: ureq::Agent,
    short: ureq::Agent,
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        // 4xx / 5xx でも本文（エラーの説明）を読みたいので、エラー扱いにしない。
        .http_status_as_error(false)
        // 環境変数のプロキシ設定に関係なく、サーバーへ直接つなぐ。
        .proxy(None)
        .timeout_global(Some(timeout))
        .build()
        .into()
}

impl Client {
    pub fn new(url: &str, token: &str) -> Client {
        Client { url: url.trim_end_matches('/').to_string(), token: token.to_string(), long: agent(LONG), short: agent(SHORT) }
    }

    fn post<B: Serialize>(&self, agent: &ureq::Agent, path: &str, body: &B) -> Result<String, Failure> {
        let url = format!("{}/-/worker/v1/{path}", self.url);
        let json = serde_json::to_string(body).map_err(|e| Failure::Unreachable(format!("could not encode the request: {e}")))?;
        let sent = agent
            .post(&url)
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("Content-Type", "application/json")
            .send(json.as_str());
        let mut response = sent.map_err(|e| Failure::Unreachable(format!("{url}: {e}")))?;
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| Failure::Unreachable(format!("reading the response from {url} failed: {e}")))?;
        if (200..300).contains(&status) {
            return Ok(text);
        }
        let why = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| value.get("error").and_then(|error| error.as_str()).map(str::to_string))
            .unwrap_or_else(|| text.lines().next().unwrap_or("").trim().to_string());
        Err(Failure::Refused(status, why))
    }

    fn read<T: DeserializeOwned>(text: &str) -> Result<T, Failure> {
        serde_json::from_str(text).map_err(|e| Failure::Unreachable(format!("unexpected response from the server (is it a different version?): {e}")))
    }

    pub fn hello(&self, hello: &Hello) -> Result<HelloReply, Failure> {
        Self::read(&self.post(&self.short, "hello", hello)?)
    }

    /// 仕事を待つ。渡すものができるまで、サーバーが保留する。
    pub fn poll(&self, free: usize) -> Result<PollReply, Failure> {
        Self::read(&self.post(&self.long, "jobs/request", &Poll { free })?)
    }

    pub fn heartbeat(&self, queue: &str, id: i64) -> Result<HeartbeatReply, Failure> {
        Self::read(&self.post(&self.short, &format!("jobs/{queue}/{id}/heartbeat"), &serde_json::json!({}))?)
    }

    pub fn complete(&self, queue: &str, id: i64, result: &JobResult) -> Result<(), Failure> {
        self.post(&self.short, &format!("jobs/{queue}/{id}/complete"), result).map(|_| ())
    }

    pub fn status(&self, report: &StatusReport) -> Result<(), Failure> {
        self.post(&self.short, "status", report).map(|_| ())
    }

    /// 止まることを知らせる。
    pub fn bye(&self) -> Result<(), Failure> {
        self.post(&self.short, "bye", &serde_json::json!({})).map(|_| ())
    }

    /// 添付画像を取ってきて、`target` に置く。
    pub fn download(&self, name: &str, target: &Path) -> Result<(), String> {
        let url = format!("{}/-/uploads/{name}", self.url);
        let mut response =
            self.short.get(&url).header("Authorization", &format!("Bearer {}", self.token)).call().map_err(|e| format!("{url}: {e}"))?;
        if response.status().as_u16() != 200 {
            return Err(format!("{url}: the server answered {}", response.status().as_u16()));
        }
        let bytes = response.body_mut().with_config().limit(32 * 1024 * 1024).read_to_vec().map_err(|e| format!("{url}: {e}"))?;
        std::fs::write(target, bytes).map_err(|e| format!("{}: {e}", target.display()))
    }
}
