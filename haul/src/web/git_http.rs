//! git の smart HTTP（clone / fetch / push）。プロトコル処理は `git http-backend` に CGI として委ねる。
//!
//! リクエスト本文もレスポンス本文もストリームで受け渡すので、
//! 大きな pack を push / clone してもサーバーのメモリには載らない。

use std::process::Stdio;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio_util::io::ReaderStream;

use super::{AppError, AppState};
use crate::model;

/// `/<repo_path>.git/<rest>` へのリクエストを処理する。`repo_path` は検証済みであること。
pub async fn serve(state: &AppState, repo_path: &str, rest: &str, req: Request) -> Result<Response, AppError> {
    let method = req.method().clone();
    let query = req.uri().query().unwrap_or("").to_string();

    // smart HTTP の3エンドポイントだけを通す（dumb プロトコルのファイル配信は提供しない）。
    let allowed = match (&method, rest) {
        (&Method::GET, "info/refs") => {
            matches!(query.as_str(), "service=git-upload-pack" | "service=git-receive-pack")
        }
        (&Method::POST, "git-upload-pack" | "git-receive-pack") => true,
        _ => false,
    };
    if !allowed {
        return Err(AppError::NotFound);
    }
    let Some(repo) = model::repo_by_path(&state.db(), repo_path)? else {
        return Err(AppError::NotFound);
    };
    let pushing = rest == "git-receive-pack" || query == "service=git-receive-pack";
    // トークンを付けてきたら、ワーカーか、そのジョブ。許されたリポジトリを読むことだけを通す（push はさせない）。
    if let Some(token) = super::worker_api::bearer(req.headers()) {
        let grant = crate::dispatch::grant(&state.db(), token)?;
        let Some(grant) = grant else {
            return Ok(refuse(StatusCode::UNAUTHORIZED, "this token does not belong to a running job"));
        };
        if !grant.read.contains(&repo.id) {
            return Ok(refuse(StatusCode::FORBIDDEN, "this job does not use this repository"));
        }
        if pushing {
            return Ok(refuse(StatusCode::FORBIDDEN, "a job may not push"));
        }
    }

    let mut command = Command::new("git");
    command
        .arg("http-backend")
        .env("GIT_PROJECT_ROOT", state.config().repos_dir())
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", method.as_str())
        .env("PATH_INFO", format!("/{repo_path}.git/{rest}"))
        .env("QUERY_STRING", &query)
        .env("REMOTE_ADDR", "127.0.0.1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    pass_header(&mut command, req.headers(), header::CONTENT_TYPE.as_str(), "CONTENT_TYPE");
    pass_header(&mut command, req.headers(), header::CONTENT_LENGTH.as_str(), "CONTENT_LENGTH");
    pass_header(&mut command, req.headers(), header::CONTENT_ENCODING.as_str(), "HTTP_CONTENT_ENCODING");
    pass_header(&mut command, req.headers(), "git-protocol", "GIT_PROTOCOL");
    // gitant が前に内部で使っていた ref（エージェントの提案）は、見せず、書かせない。
    command.env("GIT_CONFIG_COUNT", "1").env("GIT_CONFIG_KEY_0", "transfer.hideRefs").env("GIT_CONFIG_VALUE_0", "refs/gitant");

    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let stdout = child.stdout.take().expect("stdout is piped");

    // リクエスト本文を git に流し込み、終わったら子プロセスを回収する。
    // クライアントが途中で切れた場合は stdin / stdout が閉じて git 側が自然に終了する。
    let mut body = req.into_body();
    tokio::spawn(async move {
        while let Some(Ok(frame)) = body.frame().await {
            if let Ok(data) = frame.into_data() {
                if stdin.write_all(&data).await.is_err() {
                    break;
                }
            }
        }
        drop(stdin);
        let _ = child.wait().await;
    });

    // CGI レスポンス: ヘッダ行、空行、本文。
    let mut reader = BufReader::new(stdout);
    let mut response = Response::builder();
    let mut status = StatusCode::OK;
    let mut saw_header = false;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).await? == 0 {
            break;
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        let Some((name, value)) = trimmed.split_once(':') else {
            continue;
        };
        saw_header = true;
        let value = value.trim();
        if name.eq_ignore_ascii_case("status") {
            status = value
                .split(' ')
                .next()
                .and_then(|code| code.parse().ok())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        } else {
            response = response.header(name.trim(), value);
        }
    }
    if !saw_header {
        return Err(AppError::Internal("git http-backend produced no response".into()));
    }
    Ok(response.status(status).body(Body::from_stream(ReaderStream::new(reader)))?)
}

fn refuse(status: StatusCode, message: &str) -> Response {
    Response::builder().status(status).header(header::CONTENT_TYPE, "text/plain; charset=utf-8").body(Body::from(format!("{message}\n"))).expect("a plain response")
}

/// リクエストヘッダを CGI 環境変数として渡す。無ければサーバー自身の環境から漏れないよう消す。
fn pass_header(command: &mut Command, headers: &HeaderMap, name: &str, env: &str) {
    match headers.get(name).and_then(|value| value.to_str().ok()) {
        Some(value) => command.env(env, value),
        None => command.env_remove(env),
    };
}
