//! 認証を持たないローカル専用サービスを、ブラウザ経由の攻撃から守る。
//!
//! 127.0.0.1 に bind していても、ユーザーが開いた悪意ある Web ページは
//! `http://localhost:7300` にリクエストを送れる。そこで次の2点を検証する。
//!
//! - `Host` が loopback 名であること（DNS rebinding 対策）
//! - 状態を変更するリクエストが他サイト発でないこと（CSRF 対策）
//!
//! git クライアントは `Origin` も `Sec-Fetch-Site` も送らないので影響を受けない。
//!
//! ワーカー（gitant-worker）は、コンテナの中からホストの名前（`host.docker.internal` など）で接続してくる。
//! その要求は、トークンを持っているときだけ、決まった場所（Worker API、添付画像、git）に限って通す。

use axum::extract::{Request, State};

use super::AppState;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// スクリプトは、gitant が配るものだけ。スタイルは、要素に直接書いたものも通す: mermaid が、描いた図の
/// 色や大きさを SVG の中の `<style>` と `style` 属性で付けるため。Markdown の中の生の HTML は文字として
/// 出すので、投稿からスタイルを差し込まれることはない。
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

pub async fn local_only(State(state): State<AppState>, req: Request, next: Next) -> Response {
    // このコンピューターの外から来た要求か。`Host` は送る側が好きに書けるので、つないできた相手の
    // アドレスで決める（loopback 以外で待ち受けているときにだけ、起こりうる）。
    let outside = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .is_some_and(|peer| !peer.0.ip().is_loopback());
    let checked = {
        // （要求を借りたままにしないよう、ここで決めてしまう。）
        let as_worker = || token_route(req.uri().path()) && holds_token(&state, req.headers());
        match check(req.method(), req.headers()) {
            // 外から来た要求は、ワーカーのものだけを通す。
            _ if outside => as_worker().then_some(()).ok_or("only workers may connect from another address, with their token"),
            // loopback の名前で来なかった要求（コンテナの中から、ホストの名前で来る）も、同じ。
            Err(_) if as_worker() => Ok(()),
            other => other,
        }
    };
    match checked {
        Ok(()) => {
            let mut response = next.run(req).await;
            // 多層防御: 万一 HTML に何か紛れ込んでも、インラインや外部のスクリプトは実行させない。
            // （raw 配信のように、より厳しい値を自分で付けたレスポンスはそのまま。）
            response
                .headers_mut()
                .entry(header::CONTENT_SECURITY_POLICY)
                .or_insert(HeaderValue::from_static(CONTENT_SECURITY_POLICY));
            response
        }
        Err(reason) => (StatusCode::FORBIDDEN, format!("Forbidden: {reason}\n")).into_response(),
    }
}

/// トークンを持っていれば、loopback でない名前（コンテナの中から見たホストの名前など）でも使える場所か。
/// Worker API、添付画像の取得、git の smart HTTP だけ。画面と REST API は、どんなトークンでも通さない。
fn token_route(path: &str) -> bool {
    path.starts_with("/-/worker/v1/")
        || path.starts_with("/-/uploads/")
        || path.ends_with(".git/info/refs")
        || path.ends_with(".git/git-upload-pack")
        || path.ends_with(".git/git-receive-pack")
}

/// 登録されたワーカーのトークンか、実行中のジョブのトークンを持っているか。
fn holds_token(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(token) = super::worker_api::bearer(headers) else {
        return false;
    };
    let db = state.db();
    crate::workers::by_token(&db, token).is_ok_and(|worker| worker.is_some())
        || crate::dispatch::grant(&db, token).is_ok_and(|grant| grant.is_some())
}

fn check(method: &Method, headers: &HeaderMap) -> Result<(), &'static str> {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or("missing Host header")?;
    if !is_loopback_host(host) {
        return Err("Host is not a loopback name");
    }

    let read_only = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if read_only {
        return Ok(());
    }

    if let Some(site) = headers.get("sec-fetch-site") {
        if site != "same-origin" && site != "none" {
            return Err("cross-site request");
        }
    }
    if let Some(origin) = headers.get(header::ORIGIN) {
        let same = origin
            .to_str()
            .ok()
            .and_then(|o| o.strip_prefix("http://"))
            .is_some_and(|o| o.eq_ignore_ascii_case(host));
        if !same {
            return Err("cross-origin request");
        }
    }
    Ok(())
}

/// `localhost[:port]` / `127.0.0.1[:port]` / `[::1][:port]` だけを許可する。
fn is_loopback_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((addr, tail)) if is_port_suffix(tail) => addr,
            _ => return false,
        }
    } else {
        match host.rsplit_once(':') {
            Some((name, port)) if is_port(port) => name,
            Some(_) => return false,
            None => host,
        }
    };
    name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1" || name == "::1"
}

fn is_port_suffix(tail: &str) -> bool {
    tail.is_empty() || tail.strip_prefix(':').is_some_and(is_port)
}

fn is_port(s: &str) -> bool {
    s.parse::<u16>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, value.parse().unwrap());
        }
        map
    }

    #[test]
    fn a_token_opens_only_the_worker_routes() {
        for open in ["/-/worker/v1/hello", "/-/uploads/abc.png", "/acme/cli.git/info/refs", "/acme/cli.git/git-upload-pack", "/acme/cli.git/git-receive-pack"] {
            assert!(token_route(open), "{open}");
        }
        for closed in ["/", "/acme/cli", "/-/api/v1/repos", "/-/settings", "/acme/cli/-/issues/1", "/-/uploads"] {
            assert!(!token_route(closed), "{closed}");
        }
    }

    #[test]
    fn loopback_hosts() {
        for ok in ["localhost", "localhost:7300", "LOCALHOST:7300", "127.0.0.1:7300", "[::1]:7300", "[::1]"] {
            assert!(is_loopback_host(ok), "{ok}");
        }
        for bad in [
            "evil.example",
            "evil.example:7300",
            "localhost.evil.example",
            "127.0.0.1.evil.example:7300",
            "localhost:abc",
            "[::1]evil",
            "192.168.1.10:7300",
            "",
        ] {
            assert!(!is_loopback_host(bad), "{bad}");
        }
    }

    #[test]
    fn rebinding_host_is_rejected_even_for_get() {
        assert!(check(&Method::GET, &headers(&[("host", "evil.example:7300")])).is_err());
        assert!(check(&Method::GET, &headers(&[])).is_err());
        assert!(check(&Method::GET, &headers(&[("host", "localhost:7300")])).is_ok());
    }

    #[test]
    fn cross_site_writes_are_rejected() {
        let cross_origin = headers(&[("host", "localhost:7300"), ("origin", "https://evil.example")]);
        assert!(check(&Method::POST, &cross_origin).is_err());

        let cross_site = headers(&[("host", "localhost:7300"), ("sec-fetch-site", "cross-site")]);
        assert!(check(&Method::POST, &cross_site).is_err());

        // 別ポートの localhost も別オリジンとして拒否する。
        let other_port = headers(&[("host", "localhost:7300"), ("origin", "http://localhost:3000")]);
        assert!(check(&Method::POST, &other_port).is_err());
    }

    #[test]
    fn same_origin_and_git_client_writes_pass() {
        let browser = headers(&[
            ("host", "localhost:7300"),
            ("origin", "http://localhost:7300"),
            ("sec-fetch-site", "same-origin"),
        ]);
        assert!(check(&Method::POST, &browser).is_ok());

        // git push は Origin / Sec-Fetch-Site を送らない。
        let git = headers(&[("host", "localhost:7300")]);
        assert!(check(&Method::POST, &git).is_ok());
    }
}
