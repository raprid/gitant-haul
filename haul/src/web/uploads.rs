//! コメントに貼る画像の置き場。
//!
//! 画像は `<data_dir>/uploads/` に、推測できない名前で置く。本文には
//! `![名前](/-/uploads/<名前>)` という普通の Markdown として残るので、コメントの保存や
//! 表示の側は画像のことを知らなくてよい。
//!
//! 受け付けるのは、中身の先頭で種類を確かめられた PNG / JPEG / GIF / WebP だけ。
//! SVG はスクリプトを含められるので受け付けない。
//!
//! 画像は本文より先に送られるので、投稿されなかった下書きや、消されたコメントの画像が
//! 残っていく。起動のたびに [`crate::uploads::sweep`] が、どこからも指されていない画像を片付ける。
//!
//! ここは HTTP の受け渡しだけ。名前の決まりと片付けは、中核（[`crate::uploads`]）にある。

use std::io::Read;
use std::path::PathBuf;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

use super::AppState;
use crate::uploads::valid_name;

/// 1枚の上限。画面の写しなら十分に収まる大きさ。
pub const MAX_BYTES: usize = 10 * 1024 * 1024;

/// 中身の先頭から画像の種類を見分ける。戻り値は（拡張子, Content-Type）。
fn kind(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("png", "image/png"))
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some(("jpg", "image/jpeg"))
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(("gif", "image/gif"))
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(("webp", "image/webp"))
    } else {
        None
    }
}

fn random_name() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn directory(state: &AppState) -> PathBuf {
    state.config().data_dir.join("uploads")
}

/// 画像を1枚受け取って置き、その URL を本文として返す。
pub async fn create(State(state): State<AppState>, body: Bytes) -> Response {
    let Some((extension, _)) = kind(&body) else {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Only PNG, JPEG, GIF and WebP images can be attached.\n",
        )
            .into_response();
    };
    let saved = (|| -> std::io::Result<String> {
        let directory = directory(&state);
        std::fs::create_dir_all(&directory)?;
        let name = format!("{}.{extension}", random_name()?);
        std::fs::write(directory.join(&name), &body)?;
        Ok(name)
    })();
    match saved {
        Ok(name) => (StatusCode::CREATED, format!("/-/uploads/{name}")).into_response(),
        Err(e) => {
            eprintln!("gitant: could not save an uploaded image: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "The image could not be saved.\n").into_response()
        }
    }
}

pub async fn show(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let Some(content_type) = valid_name(&name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match std::fs::read(directory(&state).join(&name)) {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, content_type),
                // 名前ごとに中身は変わらない。
                (header::CACHE_CONTROL, "private, max-age=31536000, immutable"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::CONTENT_SECURITY_POLICY, "default-src 'none'; sandbox"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_are_told_apart_by_their_first_bytes() {
        assert_eq!(kind(b"\x89PNG\r\n\x1a\n....").map(|k| k.0), Some("png"));
        assert_eq!(kind(b"\xff\xd8\xff\xe0..").map(|k| k.0), Some("jpg"));
        assert_eq!(kind(b"GIF89a....").map(|k| k.0), Some("gif"));
        assert_eq!(kind(b"RIFF\0\0\0\0WEBPVP8 ").map(|k| k.0), Some("webp"));
        // 画像を名乗っていても、中身が違えば受け付けない。
        assert_eq!(kind(b"<svg xmlns=\"http://www.w3.org/2000/svg\">"), None);
        assert_eq!(kind(b"<html><script>alert(1)</script>"), None);
        assert_eq!(kind(b""), None);
    }

    #[test]
    fn only_names_this_module_made_are_served() {
        assert_eq!(valid_name("0123456789abcdef0123456789abcdef.png"), Some("image/png"));
        for bad in [
            "0123456789abcdef0123456789abcdef.svg",
            "0123456789abcdef0123456789abcdef",
            "../../config.toml",
            "0123456789ABCDEF0123456789abcdef.png",
            "0123456789abcdef0123456789abcdef.png/..",
            "short.png",
        ] {
            assert_eq!(valid_name(bad), None, "{bad}");
        }
        let name = random_name().unwrap();
        assert!(valid_name(&format!("{name}.jpg")).is_some());
        assert_ne!(name, random_name().unwrap());
    }
}
