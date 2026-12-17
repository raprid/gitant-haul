//! 端末への出力: 色、表、JSON。

use std::io::IsTerminal;

use serde_json::Value;

pub struct Style {
    /// 標準出力が端末か。端末でなければ（パイプやファイル）、機械で読みやすい形にする。
    pub tty: bool,
    color: bool,
}

impl Style {
    pub fn detect() -> Self {
        let tty = std::io::stdout().is_terminal();
        Style {
            tty,
            color: tty && std::env::var_os("NO_COLOR").is_none(),
        }
    }

    #[cfg(test)]
    pub fn plain(tty: bool) -> Self {
        Style { tty, color: false }
    }

    fn paint(&self, code: &str, text: &str) -> String {
        if self.color { format!("\x1b[{code}m{text}\x1b[0m") } else { text.to_string() }
    }

    pub fn bold(&self, text: &str) -> String {
        self.paint("1", text)
    }

    pub fn dim(&self, text: &str) -> String {
        self.paint("2", text)
    }

    /// スレッドが解決済みかどうかの印。
    pub fn resolved(&self, resolved: bool) -> String {
        if resolved { self.paint("35", "resolved") } else { self.paint("32", "unresolved") }
    }

    /// open は緑、merged は紫、closed は赤。
    pub fn state(&self, state: &str) -> String {
        let code = match state {
            "open" | "ready" => "32",
            "merged" => "35",
            "closed" | "conflict" | "missing" => "31",
            _ => "0",
        };
        self.paint(code, state)
    }
}

/// 端末で占める桁数。日本語などの全角文字は 2 桁として数える（おおよその判定）。
pub fn width(text: &str) -> usize {
    text.chars()
        .map(|c| match c as u32 {
            0x1100..=0x115F
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD => 2,
            _ => 1,
        })
        .sum()
}

/// 表を文字列にする。端末では見出し付きで桁を揃え、そうでなければタブ区切りで行だけを出す。
///
/// `paint` は、桁を揃えたあとでセルに色を付ける（列番号とセルの文字列を受け取る）。
pub fn table(style: &Style, headers: &[&str], rows: &[Vec<String>], paint: impl Fn(usize, &str) -> String) -> String {
    let mut out = String::new();
    if !style.tty {
        for row in rows {
            out.push_str(&row.join("\t"));
            out.push('\n');
        }
        return out;
    }
    let mut widths: Vec<usize> = headers.iter().map(|h| width(h)).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(width(cell));
        }
    }
    let line = |cells: &[String], paint: &dyn Fn(usize, &str) -> String| {
        let mut line = String::new();
        for (i, cell) in cells.iter().enumerate() {
            line.push_str(&paint(i, cell));
            if i + 1 < cells.len() {
                line.push_str(&" ".repeat(widths[i] - width(cell) + 2));
            }
        }
        line.push('\n');
        line
    };
    let head: Vec<String> = headers.iter().map(|h| h.to_string()).collect();
    out.push_str(&line(&head, &|_, cell| style.dim(cell)));
    for row in rows {
        out.push_str(&line(row, &paint));
    }
    out
}

/// 本文などを字下げして出す。
pub fn indent(text: &str, by: &str) -> String {
    text.lines().map(|line| format!("{by}{line}\n")).collect()
}

pub fn print_json(value: &Value) {
    println!("{}", serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()));
}

/// 「1 issue」「2 issues」「2 repositories」
pub fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        return format!("1 {noun}");
    }
    match noun.strip_suffix('y') {
        Some(stem) => format!("{n} {stem}ies"),
        None => format!("{n} {noun}s"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_characters_take_two_columns() {
        assert_eq!(width("abc"), 3);
        assert_eq!(width("期限"), 4);
        assert_eq!(width("a期（b）"), 8);
    }

    #[test]
    fn counts_are_pluralised() {
        assert_eq!(count(1, "issue"), "1 issue");
        assert_eq!(count(0, "issue"), "0 issues");
        assert_eq!(count(1, "repository"), "1 repository");
        assert_eq!(count(3, "repository"), "3 repositories");
    }

    #[test]
    fn tables_align_on_display_width_in_a_terminal() {
        let rows = vec![
            vec!["#1".to_string(), "期限".to_string(), "open".to_string()],
            vec!["#12".to_string(), "abcdef".to_string(), "closed".to_string()],
        ];
        let text = table(&Style::plain(true), &["ID", "TITLE", "STATE"], &rows, |_, cell| cell.to_string());
        assert_eq!(text, "ID   TITLE   STATE\n#1   期限    open\n#12  abcdef  closed\n");
    }

    #[test]
    fn tables_are_tab_separated_without_a_header_when_piped() {
        let rows = vec![vec!["#1".to_string(), "Title".to_string()]];
        let text = table(&Style::plain(false), &["ID", "TITLE"], &rows, |_, cell| cell.to_string());
        assert_eq!(text, "#1\tTitle\n");
    }
}
