//! Markdown の中の図（コードブロック）を描くための口。
//!
//! mermaid はブラウザの中で描くので、ここでは本体の JavaScript を配るだけ。PlantUML は Java の
//! プログラムなので、このマシンの `plantuml` コマンドに渡して SVG にしてもらう。
//!
//! 図の元の文は、コメントやリポジトリのファイルで、信頼できない。PlantUML には、ファイルや URL を
//! 読み込む書き方（`!include` など）があるので、それを止める設定（`SANDBOX`）で動かす。返した SVG は、
//! 画面では `<img>` として出す（その中のスクリプトは動かない）。

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use axum::Form;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Semaphore;

/// 図の元の文の、長さの上限。
const MAX_SOURCE: usize = 64 * 1024;
/// 1 枚を描くのに待つ時間。
const TIMEOUT: Duration = Duration::from_secs(30);
/// 覚えておく図の数。同じ図は、画面を開くたびに描き直さない。
const KEPT: usize = 128;

/// Java を同時にいくつも起こさない。
static RUNNING: Semaphore = Semaphore::const_new(2);
static DRAWN: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

pub async fn mermaid_script() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        include_bytes!("../../assets/vendor/mermaid.min.js").as_slice(),
    )
}

#[derive(Deserialize)]
pub struct DiagramForm {
    #[serde(default)]
    body: String,
}

/// PlantUML の文を SVG にして返す。描けないときは、理由を文字で返す。
pub async fn plantuml(Form(form): Form<DiagramForm>) -> Response {
    let source = form.body.replace("\r\n", "\n");
    if source.trim().is_empty() {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "The diagram is empty.");
    }
    if source.len() > MAX_SOURCE {
        return refuse(StatusCode::PAYLOAD_TOO_LARGE, "The diagram is too long.");
    }
    if let Some(svg) = remembered(&source) {
        return picture(svg);
    }
    let Ok(_slot) = RUNNING.acquire().await else {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "PlantUML could not be run.");
    };
    // 待っているあいだに、同じ図が描き上がっていることがある。
    if let Some(svg) = remembered(&source) {
        return picture(svg);
    }
    match draw(&source).await {
        Ok(svg) => {
            remember(source, svg.clone());
            picture(svg)
        }
        Err((status, message)) => refuse(status, &message),
    }
}

/// `plantuml` の呼び出し方。`GITANT_PLANTUML` で、コマンドの場所を変えられる。
fn command() -> String {
    std::env::var("GITANT_PLANTUML").ok().filter(|value| !value.trim().is_empty()).unwrap_or_else(|| "plantuml".to_string())
}

async fn draw(source: &str) -> Result<String, (StatusCode, String)> {
    let mut child = Command::new(command())
        .args(["-tsvg", "-pipe", "-charset", "UTF-8", "-headless"])
        // ファイルや URL の読み込みを止める。
        .env("PLANTUML_SECURITY_PROFILE", "SANDBOX")
        .env("PLANTUML_LIMIT_SIZE", "8192")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            let message = if error.kind() == std::io::ErrorKind::NotFound {
                "PlantUML is not installed on the machine that runs gitant (the plantuml command was not found).".to_string()
            } else {
                format!("PlantUML could not be run: {error}")
            };
            (StatusCode::NOT_IMPLEMENTED, message)
        })?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let text = source.to_string();
    // 書き込みと読み出しを同時に進める（どちらかが詰まって止まらないように）。
    let feed = tokio::spawn(async move {
        let _ = stdin.write_all(text.as_bytes()).await;
        let _ = stdin.shutdown().await;
    });
    let output = tokio::time::timeout(TIMEOUT, child.wait_with_output()).await;
    feed.abort();
    let output = match output {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("PlantUML could not be run: {error}"))),
        Err(_) => return Err((StatusCode::GATEWAY_TIMEOUT, "PlantUML took too long to draw this diagram.".to_string())),
    };
    // 文に誤りがあるとき、PlantUML は誤りの場所を描いた SVG を出して、失敗として終わる。その絵はそのまま見せる。
    let svg = String::from_utf8_lossy(&output.stdout).into_owned();
    if is_svg(&svg) {
        return Ok(svg);
    }
    let reason = String::from_utf8_lossy(&output.stderr);
    let reason = reason.lines().find(|line| !line.trim().is_empty()).unwrap_or("PlantUML drew nothing.");
    Err((StatusCode::UNPROCESSABLE_ENTITY, reason.chars().take(300).collect()))
}

fn is_svg(text: &str) -> bool {
    let start = text.trim_start();
    start.starts_with("<svg") || (start.starts_with("<?xml") && start.contains("<svg"))
}

fn remembered(source: &str) -> Option<String> {
    DRAWN.lock().unwrap().as_ref()?.get(source).cloned()
}

fn remember(source: String, svg: String) {
    let mut drawn = DRAWN.lock().unwrap();
    let drawn = drawn.get_or_insert_with(HashMap::new);
    if drawn.len() >= KEPT {
        drawn.clear();
    }
    drawn.insert(source, svg);
}

fn picture(svg: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "no-store"),
            // 直接開かれても、中のスクリプトを動かさない。
            (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; sandbox"),
        ],
        svg,
    )
        .into_response()
}

fn refuse(status: StatusCode, message: &str) -> Response {
    (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], message.to_string()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_drawing_is_passed_on() {
        assert!(is_svg("<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"));
        assert!(is_svg("\n<?xml version=\"1.0\"?><svg></svg>"));
        assert!(!is_svg(""));
        assert!(!is_svg("Error: no diagram"));
        assert!(!is_svg("<html><svg></svg></html>"));
    }

    #[test]
    fn a_drawing_is_remembered_by_its_source() {
        remember("A -> B".to_string(), "<svg>1</svg>".to_string());
        assert_eq!(remembered("A -> B").as_deref(), Some("<svg>1</svg>"));
        assert_eq!(remembered("A -> C"), None);
    }
}
