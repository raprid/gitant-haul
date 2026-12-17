//! Markdown を安全な HTML に変換する。
//!
//! 入力はリポジトリ内のファイルやコメントで、信頼できない。gitant には認証がないため、
//! ここでスクリプトが通ると何でもできてしまう。そこで
//!
//! - 生の HTML はタグとして解釈せず、文字として表示する
//! - リンク先は http / https / mailto と相対 URL だけを許可する
//!
//! の2点を守る。出力はテンプレートで `|safe` として埋め込む前提。

use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, html};

/// 相対リンクの解決先。どちらも URL エンコード済みで `/` で終わること。
pub struct LinkBase<'a> {
    /// 相対リンク（`docs/guide.md`）の基点。ファイル表示ページ。
    pub blob: &'a str,
    /// 相対画像（`img/logo.png`）の基点。生ファイル配信。
    pub raw: &'a str,
}

/// 表示と、チェックボックスの位置探しで、同じ読み方をする。
const OPTIONS: Options = Options::ENABLE_TABLES.union(Options::ENABLE_STRIKETHROUGH).union(Options::ENABLE_TASKLISTS);

/// 画面でチェックボックスを押したときの、本文の書き換え。
///
/// `index` は表示されているチェックボックスの順番（0 始まり）、`count` は画面にあった個数。
/// 画面が古い（個数が違う、もうその状態になっている）ときは `None` を返し、何も書き換えない。
pub fn set_task(source: &str, index: usize, count: usize, checked: bool) -> Option<String> {
    let markers: Vec<_> = Parser::new_ext(source, OPTIONS)
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::TaskListMarker(done) => Some((done, range)),
            _ => None,
        })
        .collect();
    let (done, range) = markers.get(index)?.clone();
    let marker = source.get(range.clone())?;
    if markers.len() != count || done == checked || marker.len() != 3 || !marker.starts_with('[') || !marker.ends_with(']') {
        return None;
    }
    let mut out = String::with_capacity(source.len());
    out.push_str(&source[..range.start]);
    out.push_str(if checked { "[x]" } else { "[ ]" });
    out.push_str(&source[range.end..]);
    Some(out)
}

pub fn render(source: &str, base: Option<&LinkBase>) -> String {
    let events = Parser::new_ext(source, OPTIONS).map(|event| match event {
        Event::Html(raw) | Event::InlineHtml(raw) => Event::Text(raw),
        Event::Start(Tag::Link { link_type, dest_url, title, id }) => Event::Start(Tag::Link {
            link_type,
            dest_url: safe_url(&dest_url, base.map(|b| b.blob)),
            title,
            id,
        }),
        Event::Start(Tag::Image { link_type, dest_url, title, id }) => Event::Start(Tag::Image {
            link_type,
            dest_url: safe_url(&dest_url, base.map(|b| b.raw)),
            title,
            id,
        }),
        other => other,
    });
    let mut out = String::with_capacity(source.len() * 3 / 2);
    html::push_html(&mut out, events);
    out
}

/// Markdown ではないテキストを、そのまま整形済みテキストとして表示する HTML にする。
pub fn render_plain(source: &str) -> String {
    format!("<pre>{}</pre>", escape_html(source))
}

pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn safe_url<'a>(url: &str, base: Option<&str>) -> CowStr<'a> {
    let url = url.trim();
    let rewritten = match scheme(url) {
        Some(scheme) => {
            let allowed = ["http", "https", "mailto"].iter().any(|ok| scheme.eq_ignore_ascii_case(ok));
            if allowed { url.to_string() } else { "#".to_string() }
        }
        None if url.starts_with('#') || url.starts_with('/') => url.to_string(),
        None => match base {
            Some(base) => format!("{base}{url}"),
            None => url.to_string(),
        },
    };
    CowStr::from(rewritten)
}

/// URL のスキーム部分。`:` が `/` `?` `#` より前にあるときだけスキームとみなす。
/// ブラウザはスキーム中の制御文字や空白を無視して解釈することがあるので、
/// 英数字以外を含む「スキームらしきもの」も（許可リストに一致しない値として）返す。
fn scheme(url: &str) -> Option<&str> {
    let end = url.find([':', '/', '?', '#'])?;
    url[end..].starts_with(':').then(|| &url[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_common_markdown() {
        let html = render("# Title\n\n- [x] done\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n~~old~~", None);
        assert!(html.contains("<h1>Title</h1>"));
        assert!(html.contains("<table>"));
        assert!(html.contains("<del>old</del>"));
        assert!(html.contains("type=\"checkbox\""));
    }

    #[test]
    fn a_task_is_checked_where_it_is_written() {
        let source = "intro [ ] not a task\n\n- [ ] one\n- [x] two\n  - [ ] nested\n\n```\n- [ ] code\n```\n\n1. [X] last\n";
        assert_eq!(set_task(source, 0, 4, true).unwrap(), source.replacen("- [ ] one", "- [x] one", 1));
        assert_eq!(set_task(source, 1, 4, false).unwrap(), source.replacen("- [x] two", "- [ ] two", 1));
        assert_eq!(set_task(source, 2, 4, true).unwrap(), source.replacen("- [ ] nested", "- [x] nested", 1));
        assert_eq!(set_task(source, 3, 4, false).unwrap(), source.replacen("1. [X] last", "1. [ ] last", 1));
        // 画面に出るチェックボックスの数と、書き換えの対象は一致する。
        assert_eq!(render(source, None).matches("type=\"checkbox\"").count(), 4);
    }

    #[test]
    fn a_stale_page_changes_nothing() {
        let source = "- [ ] one\n- [x] two\n";
        assert_eq!(set_task(source, 0, 3, true), None, "the number of tasks changed");
        assert_eq!(set_task(source, 1, 2, true), None, "already checked");
        assert_eq!(set_task(source, 2, 2, true), None, "no such task");
    }

    #[test]
    fn raw_html_is_shown_as_text() {
        let html = render("<script>alert(1)</script>\n\nhi <img src=x onerror=alert(1)> there", None);
        assert!(!html.contains("<script"));
        assert!(!html.contains("<img"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("&lt;img src=x onerror=alert(1)&gt;"));
    }

    #[test]
    fn dangerous_link_schemes_are_neutralised() {
        for bad in [
            "javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            "data:text/html,alert(1)",
            "vbscript:x",
            "java\tscript:alert(1)",
        ] {
            let html = render(&format!("[x](<{bad}>) ![y](<{bad}>)"), None);
            assert!(html.contains("href=\"#\""), "{bad}: {html}");
            assert!(html.contains("src=\"#\""), "{bad}: {html}");
        }
    }

    #[test]
    fn attribute_values_are_escaped() {
        let html = render("[x](http://a/\"onmouseover=\"alert(1))", None);
        assert!(!html.contains("\"onmouseover=\""), "{html}");
    }

    #[test]
    fn safe_links_pass_through() {
        let html = render("[a](https://example.com/x?y=1) [b](mailto:a@b.c) [c](#top) [d](/acme)", None);
        assert!(html.contains("href=\"https://example.com/x?y=1\""));
        assert!(html.contains("href=\"mailto:a@b.c\""));
        assert!(html.contains("href=\"#top\""));
        assert!(html.contains("href=\"/acme\""));
    }

    #[test]
    fn relative_links_resolve_against_the_repository() {
        let base = LinkBase {
            blob: "/acme/cli/-/blob/main/",
            raw: "/acme/cli/-/raw/main/",
        };
        let html = render("[guide](docs/guide.md) ![logo](img/logo.png) [abs](https://x.test/)", Some(&base));
        assert!(html.contains("href=\"/acme/cli/-/blob/main/docs/guide.md\""));
        assert!(html.contains("src=\"/acme/cli/-/raw/main/img/logo.png\""));
        assert!(html.contains("href=\"https://x.test/\""));
        // 基点がなければ相対のまま。
        assert!(render("[guide](docs/guide.md)", None).contains("href=\"docs/guide.md\""));
    }

    #[test]
    fn plain_text_is_escaped() {
        assert_eq!(render_plain("a <b> & 'c'"), "<pre>a &lt;b&gt; &amp; &#39;c&#39;</pre>");
    }
}
