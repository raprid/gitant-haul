//! サーバーの JSON API を呼ぶ。

use std::path::PathBuf;

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::CliError;
use crate::api::ErrorBody;
use crate::config;

pub struct Client {
    /// `http://localhost:<port>`
    pub origin: String,
    pub port: u16,
    agent: ureq::Agent,
}

/// クエリ文字列の値として埋め込めるようにする。
pub fn query_value(text: &str) -> String {
    utf8_percent_encode(text, NON_ALPHANUMERIC).to_string()
}

impl Client {
    /// 接続先は、サーバーと同じ設定ファイルのポートから決める。
    pub fn new(data_dir: Option<PathBuf>) -> Result<Self, CliError> {
        let port = config::port(data_dir).map_err(CliError)?;
        let agent = ureq::Agent::config_builder()
            // 4xx / 5xx でも本文（エラーの説明）を読みたいので、エラー扱いにしない。
            .http_status_as_error(false)
            // 環境変数のプロキシ設定に関係なく、この PC のサーバーへ直接つなぐ。
            .proxy(None)
            .build()
            .into();
        Ok(Client {
            origin: format!("http://localhost:{port}"),
            port,
            agent,
        })
    }

    /// `/-/api/v1/<rest>`
    pub fn global(rest: &str) -> String {
        if rest.is_empty() { "/-/api/v1".to_string() } else { format!("/-/api/v1/{rest}") }
    }

    /// `/<path>/-/api/v1/<rest>`（`path` はグループかリポジトリ）
    pub fn scoped(path: &str, rest: &str) -> String {
        if rest.is_empty() { format!("/{path}/-/api/v1") } else { format!("/{path}/-/api/v1/{rest}") }
    }

    fn not_running(&self) -> CliError {
        CliError(format!(
            "gitant is not running on {}.\nStart it with `gitant serve`, or `gitant service install` to start it at login.",
            self.origin
        ))
    }

    /// GET して、状態コードと本文を返す。
    pub fn get_raw(&self, path: &str) -> Result<(u16, String), CliError> {
        self.request("GET", path, None)
    }

    /// リクエストを送り、状態コードと本文を返す。`body` があれば JSON として送る。
    pub fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, String), CliError> {
        let url = format!("{}{path}", self.origin);
        let json = body.map(Value::to_string).unwrap_or_default();
        let with_body = |builder: ureq::RequestBuilder<ureq::typestate::WithBody>| {
            builder.header("Content-Type", "application/json").send(json.as_str())
        };
        let sent = match (method, body.is_some()) {
            ("GET", _) => self.agent.get(&url).call(),
            ("DELETE", false) => self.agent.delete(&url).call(),
            ("DELETE", true) => with_body(self.agent.delete(&url).force_send_body()),
            ("POST", _) => with_body(self.agent.post(&url)),
            ("PATCH", _) => with_body(self.agent.patch(&url)),
            ("PUT", _) => with_body(self.agent.put(&url)),
            (other, _) => return Err(CliError(format!("unsupported method '{other}'"))),
        };
        let mut response = match sent {
            Ok(response) => response,
            Err(ureq::Error::Io(_) | ureq::Error::ConnectionFailed) => return Err(self.not_running()),
            Err(e) => return Err(CliError(format!("request to {url} failed: {e}"))),
        };
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| CliError(format!("reading the response from {url} failed: {e}")))?;
        Ok((status, body))
    }

    /// 成功なら本文を返す。失敗ならサーバーの説明をエラーにする。
    fn checked(result: (u16, String)) -> Result<String, CliError> {
        let (status, body) = result;
        if (200..300).contains(&status) {
            return Ok(body);
        }
        let message = serde_json::from_str::<ErrorBody>(&body)
            .map(|error| error.error)
            .unwrap_or_else(|_| format!("the server answered {status}"));
        Err(CliError(message))
    }

    pub fn get_text(&self, path: &str) -> Result<String, CliError> {
        Self::checked(self.get_raw(path)?)
    }

    /// JSON を送って、JSON の応答を受け取る。本文の無い応答（削除など）は `Value::Null`。
    pub fn send<T: serde::Serialize>(&self, method: &str, path: &str, body: &T) -> Result<Value, CliError> {
        let body = serde_json::to_value(body).map_err(|e| CliError(format!("could not encode the request: {e}")))?;
        let text = Self::checked(self.request(method, path, Some(&body))?)?;
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| CliError(format!("unexpected response from the server: {e}")))
    }

    /// 本文なしの DELETE。
    pub fn delete(&self, path: &str) -> Result<(), CliError> {
        Self::checked(self.request("DELETE", path, None)?).map(|_| ())
    }

    pub fn get_value(&self, path: &str) -> Result<Value, CliError> {
        let body = self.get_text(path)?;
        serde_json::from_str(&body).map_err(|e| CliError(format!("unexpected response from the server: {e}")))
    }
}

/// API の応答を型に読む。サーバーと版が食い違っていると失敗しうる。
pub fn parse<T: DeserializeOwned>(value: Value) -> Result<T, CliError> {
    serde_json::from_value(value)
        .map_err(|e| CliError(format!("unexpected response from the server (is it a different version?): {e}")))
}
