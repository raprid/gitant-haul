//! コメントに貼られた画像の、名前の決まりと片付け。
//!
//! 画像は `<data_dir>/uploads/` に、推測できない名前で置かれ、本文には `![名前](/-/uploads/<名前>)` という
//! 普通の Markdown として残る。受け取りと配信は、Web サーバーの側にある。ここには、本文から画像を
//! 見つける（エージェントに渡すのに使う）ことと、どこからも指されていない画像を消すことを置く。

use std::collections::HashSet;
use std::path::Path as FsPath;
use std::time::{Duration, SystemTime};

use rusqlite::Connection;

fn content_type(extension: &str) -> Option<&'static str> {
    match extension {
        "png" => Some("image/png"),
        "jpg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// 置き場の中のファイル名として正しいか（`<16進32桁>.<拡張子>`）。パスの区切りなどは通さない。
pub fn valid_name(name: &str) -> Option<&'static str> {
    let (stem, extension) = name.split_once('.')?;
    let hex = stem.len() == 32 && stem.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if hex { content_type(extension) } else { None }
}

/// 送られてからこの時間が経つまでは、指されていなくても消さない。
/// 入力欄に貼っただけで、まだ投稿していない画像を守るため。
const GRACE: Duration = Duration::from_secs(24 * 60 * 60);

/// どの本文からも指されていない画像を消す。戻り値は消した（`dry_run` なら、消すはずの）画像の名前。
///
/// 指されているかどうかは、データベースの文字列の列すべてから `/-/uploads/<名前>` を探して決める
/// （本文を持つ表が増えても、ここを直さずに済む）。調べきれなかったときは何も消さない。
///
/// `all` でなければ、送られてから [`GRACE`] が経っていない画像は残す。
pub fn sweep(data_dir: &FsPath, conn: &Connection, all: bool, dry_run: bool) -> Result<Vec<String>, String> {
    sweep_older_than(data_dir, conn, if all { Duration::ZERO } else { GRACE }, dry_run)
}

fn sweep_older_than(data_dir: &FsPath, conn: &Connection, grace: Duration, dry_run: bool) -> Result<Vec<String>, String> {
    let directory = data_dir.join("uploads");
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", directory.display())),
    };
    let used = referenced(conn).map_err(|e| e.to_string())?;
    let now = SystemTime::now();
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else { continue };
        // このモジュールが置いたものにだけ触る。
        if valid_name(&name).is_none() || used.contains(&name) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|age| age >= grace);
        if old && (dry_run || std::fs::remove_file(entry.path()).is_ok()) {
            removed.push(name);
        }
    }
    removed.sort();
    Ok(removed)
}

const MARK: &str = "/-/uploads/";

/// データベースのどこかの文字列に書かれている画像の名前。
fn referenced(conn: &Connection) -> rusqlite::Result<HashSet<String>> {
    let mut columns = conn.prepare(
        "SELECT m.name, p.name FROM sqlite_master m, pragma_table_info(m.name) p
         WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite_%' AND p.type LIKE '%TEXT%'",
    )?;
    let columns: Vec<(String, String)> =
        columns.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
    let mut used = HashSet::new();
    for (table, column) in columns {
        let sql = format!("SELECT \"{column}\" FROM \"{table}\" WHERE instr(\"{column}\", ?1) > 0");
        let mut rows = conn.prepare(&sql)?;
        let mut rows = rows.query([MARK])?;
        while let Some(row) = rows.next()? {
            // 文字列でない値が入っている行は飛ばす。
            if let Ok(text) = row.get::<_, String>(0) {
                names_in(&text, &mut used);
            }
        }
    }
    Ok(used)
}

fn names_in(text: &str, used: &mut HashSet<String>) {
    for (at, _) in text.match_indices(MARK) {
        let rest = &text[at + MARK.len()..];
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.'))
            .unwrap_or(rest.len());
        let name = rest[..end].trim_end_matches('.');
        if valid_name(name).is_some() {
            used.insert(name.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_no_text_points_at_are_swept() {
        let conn = crate::db::open_in_memory();
        let data = std::env::temp_dir().join(format!("gitant-sweep-{}", std::process::id()));
        let uploads = data.join("uploads");
        std::fs::create_dir_all(&uploads).unwrap();
        let name = |c: char, ext: &str| format!("{}.{ext}", c.to_string().repeat(32));
        let (kept, second, orphan, foreign) = (name('a', "png"), name('b', "jpg"), name('c', "png"), "notes.txt".to_string());
        for file in [&kept, &second, &orphan, &foreign] {
            std::fs::write(uploads.join(file), b"x").unwrap();
        }
        conn.execute(
            "INSERT INTO groups (slug, full_path, name, description) VALUES ('g', 'g', 'G', ?1)",
            [format!("see ![a](/-/uploads/{kept}) and ![b](/-/uploads/{second}).")],
        )
        .unwrap();

        // 送られたばかりのものは、指されていなくても残す。
        assert!(sweep(&data, &conn, false, false).unwrap().is_empty());
        assert!(uploads.join(&orphan).exists());

        // 確かめるだけなら、名前は返すが消さない。
        assert_eq!(sweep(&data, &conn, true, true).unwrap(), vec![orphan.clone()]);
        assert!(uploads.join(&orphan).exists());

        assert_eq!(sweep(&data, &conn, true, false).unwrap(), vec![orphan.clone()]);
        assert!(uploads.join(&kept).exists());
        assert!(uploads.join(&second).exists());
        assert!(!uploads.join(&orphan).exists());
        // 自分で置いたものでないファイルには触らない。
        assert!(uploads.join(&foreign).exists());

        std::fs::remove_dir_all(&data).unwrap();
        // 置き場がまだ無くても失敗しない。
        assert!(sweep(&data, &conn, false, false).unwrap().is_empty());
    }
}
