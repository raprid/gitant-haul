//! GitHub の Pull request を、`gh` コマンドで読む。
//!
//! 認証は、この PC の `gh` のログインをそのまま使う（gitant はトークンを持たない）。読むのは、
//! review を作るのに要るもの（タイトル、説明、ブランチの名前）だけで、GitHub へは何も書かない。

use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

const TIMEOUT: Duration = Duration::from_secs(30);

/// review を作るのに使う、Pull request の中身。
#[derive(Debug, PartialEq)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub body: String,
    /// 変更のあるブランチと、取り込む先のブランチ。
    pub head: String,
    pub base: String,
    /// 別のリポジトリ（fork）からの Pull request。
    pub cross_repository: bool,
}

/// `git@github.com:owner/name.git` や `https://github.com/owner/name` から `owner/name` を取り出す。
/// GitHub のものでなければ `None`。大文字と小文字は区別しない（小文字に揃える）。
pub fn repository(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("git@github.com:")
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))
        .or_else(|| url.strip_prefix("https://github.com/"))?;
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let (owner, name) = rest.split_once('/')?;
    let plain = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    (plain(owner) && plain(name)).then(|| format!("{owner}/{name}").to_ascii_lowercase())
}

/// Pull request の指定を読む。URL（`https://github.com/owner/name/pull/133`）なら (リポジトリ, 番号)、
/// 番号だけ（`133` や `#133`）ならリポジトリは `None`。
pub fn parse_reference(reference: &str) -> Result<(Option<String>, u64), String> {
    let reference = reference.trim();
    let wrong = || {
        format!("'{reference}' is not a pull request: give its address (https://github.com/<owner>/<name>/pull/<number>) or its number")
    };
    if let Ok(number) = reference.trim_start_matches('#').parse::<u64>() {
        return Ok((None, number));
    }
    let rest = reference.strip_prefix("https://github.com/").ok_or_else(wrong)?;
    // 後ろに `/files` などが付いていても、番号までを読む。
    let mut parts = rest.split(['/', '?', '#']);
    let (owner, name, kind, number) = (parts.next(), parts.next(), parts.next(), parts.next());
    match (owner, name, kind, number.and_then(|number| number.parse::<u64>().ok())) {
        (Some(owner), Some(name), Some("pull"), Some(number)) => {
            let repo = repository(&format!("https://github.com/{owner}/{name}")).ok_or_else(wrong)?;
            Ok((Some(repo), number))
        }
        _ => Err(wrong()),
    }
}

/// `gh pr view` で Pull request を読む。`repo` は `owner/name`。
pub async fn pull_request(repo: &str, number: u64) -> Result<PullRequest, String> {
    let mut command = Command::new("gh");
    command
        .args(["pr", "view", &number.to_string(), "--repo", repo])
        .args(["--json", "number,title,body,headRefName,baseRefName,isCrossRepository"])
        // 尋ねられても答えられないので、尋ねさせない。
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(TIMEOUT, command.output()).await {
        Err(_) => return Err("GitHub did not answer in time.".to_string()),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("The `gh` command was not found. Install the GitHub CLI and log in with `gh auth login`.".to_string());
        }
        Ok(Err(e)) => return Err(format!("could not run gh: {e}")),
        Ok(Ok(output)) => output,
    };
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        let said: Vec<&str> = said.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
        return Err(format!(
            "Could not read pull request #{number} of {repo}: {}",
            if said.is_empty() { "gh failed".to_string() } else { said.join(" ") }
        ));
    }
    read(&String::from_utf8_lossy(&output.stdout)).ok_or_else(|| "gh returned something that could not be read".to_string())
}

fn read(json: &str) -> Option<PullRequest> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let text = |key: &str| value.get(key).and_then(|v| v.as_str()).map(str::to_string);
    Some(PullRequest {
        number: value.get("number")?.as_u64()?,
        title: text("title")?,
        body: text("body").unwrap_or_default(),
        head: text("headRefName")?,
        base: text("baseRefName")?,
        cross_repository: value.get("isCrossRepository").and_then(|v| v.as_bool()).unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repositories_are_read_from_remote_urls() {
        for url in [
            "git@github.com:Acme/backend.git",
            "https://github.com/acme/backend",
            "https://github.com/acme/backend.git/",
            "ssh://git@github.com/acme/backend.git",
        ] {
            assert_eq!(repository(url).as_deref(), Some("acme/backend"), "{url}");
        }
        for url in ["git@gitlab.com:a/b.git", "https://github.com/only", "https://github.com/a/b/c", "https://github.com/a b/c", ""] {
            assert_eq!(repository(url), None, "{url}");
        }
    }

    #[test]
    fn pull_requests_are_given_by_address_or_number() {
        let repo = Some("acme/backend".to_string());
        assert_eq!(parse_reference("https://github.com/acme/backend/pull/133"), Ok((repo.clone(), 133)));
        assert_eq!(parse_reference(" https://github.com/Acme/backend/pull/133/files#diff-1 "), Ok((repo.clone(), 133)));
        assert_eq!(parse_reference("https://github.com/acme/backend/pull/133?w=1"), Ok((repo, 133)));
        assert_eq!(parse_reference("133"), Ok((None, 133)));
        assert_eq!(parse_reference("#133"), Ok((None, 133)));
        for bad in ["", "abc", "https://github.com/a/b/issues/3", "https://example.com/a/b/pull/3", "--repo x", "https://github.com/a/b/pull/x"] {
            assert!(parse_reference(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_answer_of_gh_is_read() {
        let json = r#"{"baseRefName":"release/2.0.0","body":"Why.","headRefName":"feat/132","isCrossRepository":false,"number":133,"title":"Consent"}"#;
        assert_eq!(
            read(json),
            Some(PullRequest {
                number: 133,
                title: "Consent".into(),
                body: "Why.".into(),
                head: "feat/132".into(),
                base: "release/2.0.0".into(),
                cross_repository: false,
            })
        );
        assert_eq!(read("{}"), None);
        assert_eq!(read("not json"), None);
    }
}
