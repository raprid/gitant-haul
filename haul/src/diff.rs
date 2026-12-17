//! `git diff` の unified diff 出力を、画面表示用の構造に分解する。
//!
//! 行ごとに旧・新の行番号を持たせている。コミット表示のほか、PR の行コメントの位置決めにも使う。

use crate::discuss::Side;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum FileStatus {
    Added,
    Deleted,
    Modified,
    Renamed,
}

#[derive(Debug)]
pub struct FileDiff {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub status: FileStatus,
    pub binary: bool,
    /// 差分が大きすぎて、中身を載せていない（[`Splitter`] が落とした）。行数だけは分かる。
    pub too_large: bool,
    pub hunks: Vec<Hunk>,
    pub additions: usize,
    pub deletions: usize,
}

#[derive(Debug)]
pub struct Hunk {
    pub header: String,
    pub lines: Vec<Line>,
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum LineKind {
    Context,
    Add,
    Del,
    /// `\ No newline at end of file`
    Meta,
}

#[derive(Debug)]
pub struct Line {
    pub kind: LineKind,
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
    pub text: String,
}

impl FileDiff {
    /// 見出しに出すパス。リネームは `old → new`。
    pub fn title(&self) -> String {
        match (&self.old_path, &self.new_path) {
            (Some(old), Some(new)) if old != new => format!("{old} → {new}"),
            (_, Some(new)) => new.clone(),
            (Some(old), None) => old.clone(),
            (None, None) => String::new(),
        }
    }

    /// いまのファイルの場所（消されたファイルは、消される前の場所）。
    pub fn path(&self) -> &str {
        self.new_path.as_deref().or(self.old_path.as_deref()).unwrap_or("")
    }

    pub fn status_label(&self) -> &'static str {
        match self.status {
            FileStatus::Added => "added",
            FileStatus::Deleted => "deleted",
            FileStatus::Modified => "",
            FileStatus::Renamed => "renamed",
        }
    }
}

impl Line {
    pub fn class(&self) -> &'static str {
        match self.kind {
            LineKind::Context => "ctx",
            LineKind::Add => "add",
            LineKind::Del => "del",
            LineKind::Meta => "meta",
        }
    }

    pub fn old(&self) -> String {
        self.old_no.map(|n| n.to_string()).unwrap_or_default()
    }

    pub fn new(&self) -> String {
        self.new_no.map(|n| n.to_string()).unwrap_or_default()
    }
}

/// 中身を落としたファイルに、[`Splitter`] が代わりに置く行の先頭。続けて追加・削除の行数が入る。
const TOO_LARGE: &str = "gitant: too large ";

/// `git diff` の出力を読みながら、大きすぎるファイルの中身だけを落とす。
///
/// 生成された HTML のような巨大なファイルが1つあるだけで、ほかの変更まで見えなくなるのを防ぐ。
/// 落としたファイルも見出し（パスや状態）は残すので、何が変わったかの一覧は欠けない。
/// 読んだものを溜め込まないので、差分全体がどれだけ大きくても使うメモリは限られる。
pub struct Splitter {
    /// 1ファイルの差分として載せる上限（バイト）。
    per_file: usize,
    /// 全体として載せる上限。超えたあとのファイルは、見出しだけにする。
    total: usize,
    out: Vec<u8>,
    /// いま読んでいるファイルの、載せる予定の部分。
    file: Vec<u8>,
    /// いま読んでいる行（長すぎる分は捨てる）。
    line: Vec<u8>,
    line_too_long: bool,
    /// 最初の hunk より前（パスや状態の行）にいる。
    in_header: bool,
    /// このファイルの中身は載せない。
    dropped: bool,
    additions: usize,
    deletions: usize,
    /// 中身を落としたファイルが1つでもある。
    limited: bool,
}

impl Splitter {
    pub fn new(per_file: usize, total: usize) -> Self {
        Splitter {
            per_file,
            total,
            out: Vec::new(),
            file: Vec::new(),
            line: Vec::new(),
            line_too_long: false,
            in_header: false,
            dropped: false,
            additions: 0,
            deletions: 0,
            limited: false,
        }
    }

    pub fn feed(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let (part, ended) = match bytes.iter().position(|b| *b == b'\n') {
                Some(at) => (&bytes[..at], true),
                None => (bytes, false),
            };
            let room = self.per_file.saturating_sub(self.line.len());
            if part.len() > room {
                self.line_too_long = true;
            }
            self.line.extend_from_slice(&part[..part.len().min(room)]);
            bytes = &bytes[part.len() + usize::from(ended)..];
            if ended {
                self.end_line();
            }
        }
    }

    fn end_line(&mut self) {
        // hunk の中の行は必ず ' ' '+' '-' '\\' で始まるので、内容がこの見出しと紛れることは無い。
        if self.line.starts_with(b"diff --git ") {
            self.end_file();
            self.in_header = true;
            self.dropped = self.out.len() >= self.total;
        } else if self.in_header && self.line.starts_with(b"@@") {
            self.in_header = false;
        }
        if self.in_header {
            self.file.extend_from_slice(&self.line);
            self.file.push(b'\n');
        } else {
            match self.line.first() {
                Some(b'+') => self.additions += 1,
                Some(b'-') => self.deletions += 1,
                _ => {}
            }
            if !self.dropped {
                self.file.extend_from_slice(&self.line);
                self.file.push(b'\n');
                if self.line_too_long || self.file.len() > self.per_file {
                    self.dropped = true;
                    // 見出しだけを残す。
                    let header = find(&self.file, b"\n@@").map_or(self.file.len(), |at| at + 1);
                    self.file.truncate(header);
                }
            }
        }
        self.line.clear();
        self.line_too_long = false;
    }

    fn end_file(&mut self) {
        self.out.append(&mut self.file);
        if self.dropped {
            self.out.extend_from_slice(format!("{TOO_LARGE}{} {}\n", self.additions, self.deletions).as_bytes());
            self.limited = true;
        }
        (self.dropped, self.additions, self.deletions) = (false, 0, 0);
    }

    /// 載せる差分と、中身を落としたファイルがあったかどうか。
    pub fn finish(mut self) -> (Vec<u8>, bool) {
        if !self.line.is_empty() {
            self.end_line();
        }
        self.end_file();
        (self.out, self.limited)
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// 変更されたファイルを、ディレクトリの木として並べたときの1項目。
///
/// 画面では、`Open` から対応する `Close` までを1つの折りたためるまとまりにする。
#[derive(Debug, PartialEq)]
pub enum TreeItem {
    /// ディレクトリの始まり。途中に分かれ道の無いディレクトリは、`src/web` のように1つにまとめる。
    Open { name: String },
    Close,
    File {
        name: String,
        /// 全体のパス（絞り込み用）。
        path: String,
        /// 差分の中での順番（0 始まり）。本文の該当する場所へ飛ぶのに使う。
        index: usize,
        status: FileStatus,
        additions: usize,
        deletions: usize,
    },
}

/// 変更されたファイルの一覧を、ディレクトリの木にする。
///
/// 各階層で、ディレクトリを先に、それぞれ名前順に並べる（GitHub のファイルの木と同じ並び）。
pub fn file_tree(files: &[FileDiff]) -> Vec<TreeItem> {
    #[derive(Default)]
    struct Dir {
        dirs: std::collections::BTreeMap<String, Dir>,
        files: Vec<(String, usize)>,
    }
    fn emit(dir: Dir, files: &[FileDiff], out: &mut Vec<TreeItem>) {
        for (mut name, mut child) in dir.dirs {
            // ファイルが無く、下のディレクトリが1つだけなら、名前をつなげて1段にする。
            while child.files.is_empty() && child.dirs.len() == 1 {
                let (next, below) = child.dirs.into_iter().next().expect("one entry");
                name = format!("{name}/{next}");
                child = below;
            }
            out.push(TreeItem::Open { name });
            emit(child, files, out);
            out.push(TreeItem::Close);
        }
        let mut names = dir.files;
        names.sort();
        for (name, index) in names {
            let file = &files[index];
            out.push(TreeItem::File {
                name,
                path: tree_path(file).to_string(),
                index,
                status: file.status,
                additions: file.additions,
                deletions: file.deletions,
            });
        }
    }
    let mut root = Dir::default();
    for (index, file) in files.iter().enumerate() {
        let mut parts: Vec<&str> = tree_path(file).split('/').collect();
        let name = parts.pop().unwrap_or_default().to_string();
        let mut dir = &mut root;
        for part in parts {
            dir = dir.dirs.entry(part.to_string()).or_default();
        }
        dir.files.push((name, index));
    }
    let mut out = Vec::new();
    emit(root, files, &mut out);
    out
}

/// 差分のファイルを、[`file_tree`] の順（各階層でディレクトリが先、それぞれ名前順）に並べ替える。
///
/// git の出力は、パス全体の文字コード順で、ディレクトリとファイルを区別しない。そのままだと、
/// 左の木と右の差分とで順番がずれるので、差分のほうを木に合わせる。
pub fn in_tree_order(files: Vec<FileDiff>) -> Vec<FileDiff> {
    let order: Vec<usize> = file_tree(&files)
        .into_iter()
        .filter_map(|item| match item {
            TreeItem::File { index, .. } => Some(index),
            _ => None,
        })
        .collect();
    let mut slots: Vec<Option<FileDiff>> = files.into_iter().map(Some).collect();
    order.into_iter().filter_map(|index| slots.get_mut(index).and_then(Option::take)).collect()
}

/// 木の中での置き場所になるパス。変更後のもの（削除されたファイルは、変更前のもの）。
fn tree_path(file: &FileDiff) -> &str {
    file.new_path.as_deref().or(file.old_path.as_deref()).unwrap_or("")
}

impl FileStatus {
    /// 木に出す印（A / D / M / R）と、その意味。
    pub fn mark(self) -> (&'static str, &'static str) {
        match self {
            FileStatus::Added => ("A", "added"),
            FileStatus::Deleted => ("D", "deleted"),
            FileStatus::Modified => ("M", "modified"),
            FileStatus::Renamed => ("R", "renamed"),
        }
    }
}

/// 行コメントに添えて保存する、対象行より前の行数。
const CONTEXT_BEFORE: usize = 3;

/// diff の1行が、行コメントの位置としてどう表されるか。
pub fn line_key(line: &Line) -> Option<(Side, u32)> {
    match line.kind {
        LineKind::Add | LineKind::Context => line.new_no.map(|n| (Side::New, n)),
        LineKind::Del => line.old_no.map(|n| (Side::Old, n)),
        LineKind::Meta => None,
    }
}

pub fn file_path(file: &FileDiff, side: Side) -> Option<&str> {
    match side {
        Side::New => file.new_path.as_deref(),
        Side::Old => file.old_path.as_deref(),
    }
}

/// 指定の位置が差分の中にあれば、その行と直前数行を `Position::context` の形式で返す。
pub fn locate(files: &[FileDiff], path: &str, side: Side, line: u32) -> Option<String> {
    for file in files.iter().filter(|file| file_path(file, side) == Some(path)) {
        for hunk in &file.hunks {
            let Some(index) = hunk.lines.iter().position(|l| line_key(l) == Some((side, line))) else {
                continue;
            };
            let start = index.saturating_sub(CONTEXT_BEFORE);
            return Some(signed(&hunk.lines[start..=index]));
        }
    }
    None
}

/// diff の行を `Position::context` の形式（先頭に記号）にする。
fn signed(lines: &[Line]) -> String {
    let lines: Vec<String> = lines
        .iter()
        .filter_map(|l| {
            let sign = match l.kind {
                LineKind::Context => ' ',
                LineKind::Add => '+',
                LineKind::Del => '-',
                LineKind::Meta => return None,
            };
            Some(format!("{sign}{}", l.text))
        })
        .collect();
    lines.join("\n")
}

/// `start` から `end` までの範囲が差分の1つの hunk の中に（この順で）あれば、その行を全部
/// `Position::context` の形式で返す。`path` は `end` の側でのファイルの場所。
pub fn locate_range(files: &[FileDiff], path: &str, start: (Side, u32), end: (Side, u32)) -> Option<String> {
    for file in files.iter().filter(|file| file_path(file, end.0) == Some(path)) {
        for hunk in &file.hunks {
            let Some(last) = hunk.lines.iter().position(|l| line_key(l) == Some(end)) else {
                continue;
            };
            let first = hunk.lines[..last].iter().position(|l| line_key(l) == Some(start))?;
            return Some(signed(&hunk.lines[first..=last]));
        }
    }
    None
}

/// `end` の行を最後とする `span` 行の範囲の、最初の行（同じ hunk の中に収まるときだけ）。
pub fn range_start(files: &[FileDiff], path: &str, end: (Side, u32), span: usize) -> Option<(Side, u32)> {
    for file in files.iter().filter(|file| file_path(file, end.0) == Some(path)) {
        for hunk in &file.hunks {
            let lines: Vec<&Line> = hunk.lines.iter().filter(|l| l.kind != LineKind::Meta).collect();
            let Some(last) = lines.iter().position(|l| line_key(l) == Some(end)) else {
                continue;
            };
            return line_key(lines[(last + 1).checked_sub(span)?]);
        }
    }
    None
}

/// コメント時点のコード（`Position::context`）を手がかりに、別の差分の中で同じ行を探す。
///
/// review 全体の差分とコミット 1 つの差分では、同じ行でも行番号が違う（ほかのコミットの変更の分だけ
/// ずれる）。だから番号ではなく中身で照らし合わせる: 対象行の中身が同じで、直前の行がいちばん多く
/// 一致するところを選ぶ。見つかれば、その差分での行番号と、そこで変更された行か（文脈の行でないか）。
///
/// 中身だけが同じ別の行（`}` や空行）に付けないよう、直前の行が1行も合わない候補は、
/// 行番号まで同じときだけ認める。
pub fn find_line(files: &[FileDiff], path: &str, side: Side, line: u32, context: &str) -> Option<(u32, bool)> {
    let wanted: Vec<&str> = context
        .split('\n')
        .map(|l| {
            let mut chars = l.chars();
            chars.next();
            chars.as_str()
        })
        .collect();
    let (target, before) = wanted.split_last()?;
    // (直前の行が一致した数, 行番号の近さ, 行番号, 変更された行か)
    let mut best: Option<(usize, u32, u32, bool)> = None;
    for file in files.iter().filter(|file| file_path(file, side) == Some(path)) {
        for hunk in &file.hunks {
            let lines: Vec<&Line> = hunk.lines.iter().filter(|l| l.kind != LineKind::Meta).collect();
            for (index, candidate) in lines.iter().enumerate() {
                let Some((candidate_side, number)) = line_key(candidate) else { continue };
                if candidate_side != side || candidate.text != *target {
                    continue;
                }
                let matched = before
                    .iter()
                    .rev()
                    .zip(lines[..index].iter().rev())
                    .take_while(|(wanted, have)| **wanted == have.text)
                    .count();
                if matched == 0 && !before.is_empty() && number != line {
                    continue;
                }
                let distance = number.abs_diff(line);
                let better = best.is_none_or(|(most, nearest, _, _)| matched > most || (matched == most && distance < nearest));
                if better {
                    best = Some((matched, distance, number, candidate.kind != LineKind::Context));
                }
            }
        }
    }
    best.map(|(_, _, number, changed)| (number, changed))
}

pub fn parse(text: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    // 現在の hunk で残っている旧・新それぞれの行数。両方 0 になったら hunk の外。
    let (mut old_left, mut new_left) = (0u32, 0u32);
    let (mut old_no, mut new_no) = (0u32, 0u32);

    for line in text.split('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let path = path_from_header(rest);
            files.push(FileDiff {
                old_path: path.clone(),
                new_path: path,
                status: FileStatus::Modified,
                binary: false,
                too_large: false,
                hunks: Vec::new(),
                additions: 0,
                deletions: 0,
            });
            (old_left, new_left) = (0, 0);
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };

        if old_left > 0 || new_left > 0 {
            // hunk の中では、先頭1文字だけで行の種類が決まる（内容が `---` で始まる削除行などを誤認しない）。
            let (kind, text) = match line.as_bytes().first() {
                Some(b'+') => (LineKind::Add, &line[1..]),
                Some(b'-') => (LineKind::Del, &line[1..]),
                Some(b'\\') => (LineKind::Meta, line),
                Some(b' ') => (LineKind::Context, &line[1..]),
                // 行末の空白を落とすツールを経由した空のコンテキスト行。
                None => (LineKind::Context, ""),
                Some(_) => {
                    (old_left, new_left) = (0, 0);
                    continue;
                }
            };
            let mut entry = Line {
                kind,
                old_no: None,
                new_no: None,
                text: text.to_string(),
            };
            match kind {
                LineKind::Context => {
                    entry.old_no = Some(old_no);
                    entry.new_no = Some(new_no);
                    old_no += 1;
                    new_no += 1;
                    old_left = old_left.saturating_sub(1);
                    new_left = new_left.saturating_sub(1);
                }
                LineKind::Add => {
                    entry.new_no = Some(new_no);
                    new_no += 1;
                    new_left = new_left.saturating_sub(1);
                    file.additions += 1;
                }
                LineKind::Del => {
                    entry.old_no = Some(old_no);
                    old_no += 1;
                    old_left = old_left.saturating_sub(1);
                    file.deletions += 1;
                }
                LineKind::Meta => {}
            }
            if let Some(hunk) = file.hunks.last_mut() {
                hunk.lines.push(entry);
            }
            continue;
        }

        if let Some(counts) = line.strip_prefix(TOO_LARGE) {
            // [`Splitter`] が中身の代わりに置いた行。追加・削除の行数だけが書いてある。
            let mut numbers = counts.split(' ').map(|n| n.parse().unwrap_or(0));
            file.too_large = true;
            file.additions = numbers.next().unwrap_or(0);
            file.deletions = numbers.next().unwrap_or(0);
        } else if let Some((old_start, old_count, new_start, new_count)) = parse_hunk_header(line) {
            (old_no, old_left) = (old_start, old_count);
            (new_no, new_left) = (new_start, new_count);
            file.hunks.push(Hunk {
                header: line.to_string(),
                lines: Vec::new(),
            });
        } else if line.starts_with('\\') {
            // hunk 最終行の直後に来る `\ No newline at end of file`。
            if let Some(hunk) = file.hunks.last_mut() {
                hunk.lines.push(Line {
                    kind: LineKind::Meta,
                    old_no: None,
                    new_no: None,
                    text: line.to_string(),
                });
            }
        } else if line.starts_with("new file mode") {
            file.status = FileStatus::Added;
            file.old_path = None;
        } else if line.starts_with("deleted file mode") {
            file.status = FileStatus::Deleted;
            file.new_path = None;
        } else if let Some(path) = line.strip_prefix("rename from ") {
            file.status = FileStatus::Renamed;
            file.old_path = Some(unquote(path));
        } else if let Some(path) = line.strip_prefix("rename to ") {
            file.new_path = Some(unquote(path));
        } else if let Some(path) = line.strip_prefix("--- ") {
            file.old_path = side_path(path, "a/");
        } else if let Some(path) = line.strip_prefix("+++ ") {
            file.new_path = side_path(path, "b/");
        } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            file.binary = true;
        }
    }
    files
}

/// `@@ -12,5 +14,6 @@ fn main()` → (12, 5, 14, 6)。件数の省略は 1 を意味する。
fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |s: &str| -> Option<(u32, u32)> {
        match s.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((s.parse().ok()?, 1)),
        }
    };
    let (old_start, old_count) = range(old)?;
    let (new_start, new_count) = range(new)?;
    Some((old_start, old_count, new_start, new_count))
}

/// `a/X b/X` から X を取り出す。`---` / `+++` 行を持たない差分（モード変更、バイナリ）のための初期値。
/// リネームでは左右が異なり取り出せないが、その場合は `rename from/to` 行が上書きする。
fn path_from_header(rest: &str) -> Option<String> {
    let bytes = rest.as_bytes();
    let n = bytes.len().checked_sub(5)? / 2;
    let left = bytes.get(2..2 + n)?;
    let right = bytes.get(5 + n..)?;
    if bytes.starts_with(b"a/") && bytes.get(2 + n..5 + n)? == b" b/" && left == right {
        Some(String::from_utf8_lossy(left).into_owned())
    } else {
        None
    }
}

/// `--- a/path` / `+++ b/path` のパス。`/dev/null` は「その側には存在しない」。
fn side_path(raw: &str, prefix: &str) -> Option<String> {
    // 空白を含むパスには git が末尾にタブを付ける。
    let raw = unquote(raw.trim_end_matches('\t'));
    if raw == "/dev/null" {
        return None;
    }
    Some(raw.strip_prefix(prefix).unwrap_or(&raw).to_string())
}

/// 特殊文字を含むパスは `"..."` で囲まれる。表示用なので囲みだけ外す。
fn unquote(path: &str) -> String {
    path.strip_prefix('"')
        .and_then(|p| p.strip_suffix('"'))
        .unwrap_or(path)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// review 全体の差分: 3行足している。
    const WHOLE: &str = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,4 +1,7 @@
 fn main() {
+    first();
+    second();
     keep();
+    third();
 }
 // end
";

    /// そのうち `third();` だけを足すコミットの差分。前のコミットの2行は、ここでは文脈。
    const COMMIT: &str = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -2,5 +2,6 @@
     first();
     second();
     keep();
+    third();
 }
 // end
";

    #[test]
    fn a_range_is_the_lines_between_two_lines_of_one_hunk() {
        let whole = parse(WHOLE);
        let lines = "+    first();\n+    second();\n     keep();\n+    third();";
        assert_eq!(locate_range(&whole, "a.rs", (Side::New, 2), (Side::New, 5)).as_deref(), Some(lines));
        // 逆向きや、差分に無い行は範囲にならない。
        assert_eq!(locate_range(&whole, "a.rs", (Side::New, 5), (Side::New, 2)), None);
        assert_eq!(locate_range(&whole, "a.rs", (Side::New, 2), (Side::New, 2)), None);
        assert_eq!(locate_range(&whole, "a.rs", (Side::New, 2), (Side::New, 40)), None);
        assert_eq!(locate_range(&whole, "b.rs", (Side::New, 2), (Side::New, 5)), None);

        // 最後の行と行数から、最初の行へ戻れる。
        assert_eq!(range_start(&whole, "a.rs", (Side::New, 5), 4), Some((Side::New, 2)));
        assert_eq!(range_start(&whole, "a.rs", (Side::New, 5), 1), Some((Side::New, 5)));
        assert_eq!(range_start(&whole, "a.rs", (Side::New, 5), 40), None);
        // 範囲の行をそのまま文脈にしても、別の差分の中で最後の行を探せる。
        assert_eq!(find_line(&parse(COMMIT), "a.rs", Side::New, 5, lines), Some((5, true)));
    }

    #[test]
    fn lines_are_found_by_their_code_when_the_numbers_differ() {
        let (whole, commit) = (parse(WHOLE), parse(COMMIT));
        // コミットで見えている行から、全体の差分での同じ行へ。
        let seen = locate(&commit, "a.rs", Side::New, 5).unwrap();
        assert_eq!(find_line(&whole, "a.rs", Side::New, 5, &seen), Some((5, true)));
        // 全体の差分で付けた位置から、コミットの差分へ。足した行はそこでも足した行、
        // 前のコミットが足した行は文脈として見つかる。
        let third = locate(&whole, "a.rs", Side::New, 5).unwrap();
        assert_eq!(find_line(&commit, "a.rs", Side::New, 5, &third), Some((5, true)));
        let second = locate(&whole, "a.rs", Side::New, 3).unwrap();
        assert_eq!(find_line(&commit, "a.rs", Side::New, 3, &second), Some((3, false)));
        // このコミットの差分に出てこない行は、見つからない。
        let first = locate(&whole, "a.rs", Side::New, 2).unwrap();
        assert_eq!(find_line(&parse(COMMIT.replace("     first();\n", "").replace("-2,5 +2,6", "-3,4 +3,5").as_str()), "a.rs", Side::New, 2, &first), None);
        // 別のファイルや、反対側の行としては見つからない。
        assert_eq!(find_line(&commit, "b.rs", Side::New, 5, &third), None);
        assert_eq!(find_line(&commit, "a.rs", Side::Old, 5, &third), None);
    }

    #[test]
    fn a_line_with_common_code_is_not_matched_on_its_text_alone() {
        let whole = parse(WHOLE);
        // 中身は `}` だが、直前の行が違う: 別の行なので付けない。
        assert_eq!(find_line(&whole, "a.rs", Side::New, 40, " other();\n }"), None);
        // 直前の行が合えば、行番号が違っていても見つかる。
        assert_eq!(find_line(&whole, "a.rs", Side::New, 40, "+    third();\n }"), Some((6, false)));
    }

    const SAMPLE: &str = "\
diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,4 +1,5 @@
 fn main() {
-    println!(\"old\");
+    println!(\"new\");
+    extra();
 }
 // end
@@ -10 +11 @@ fn tail()
--- looks like a header
+++ also looks like one
diff --git a/new.txt b/new.txt
new file mode 100644
index 0000000..3333333
--- /dev/null
+++ b/new.txt
@@ -0,0 +1,2 @@
+hello
+world
\\ No newline at end of file
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index 3333333..0000000
--- a/gone.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
diff --git a/old name.txt b/new name.txt
similarity index 100%
rename from old name.txt
rename to new name.txt
diff --git a/img.png b/img.png
index 4444444..5555555 100644
Binary files a/img.png and b/img.png differ
";

    #[test]
    fn splits_files_and_statuses() {
        let files = parse(SAMPLE);
        let summary: Vec<_> = files.iter().map(|f| (f.title(), f.status, f.binary)).collect();
        assert_eq!(
            summary,
            [
                ("src/main.rs".to_string(), FileStatus::Modified, false),
                ("new.txt".to_string(), FileStatus::Added, false),
                ("gone.txt".to_string(), FileStatus::Deleted, false),
                ("old name.txt → new name.txt".to_string(), FileStatus::Renamed, false),
                ("img.png".to_string(), FileStatus::Modified, true),
            ]
        );
    }

    #[test]
    fn numbers_lines_on_both_sides() {
        let files = parse(SAMPLE);
        let main = &files[0];
        assert_eq!((main.additions, main.deletions), (3, 2));
        assert_eq!(main.hunks.len(), 2);

        let numbers: Vec<_> = main.hunks[0]
            .lines
            .iter()
            .map(|l| (l.kind, l.old_no, l.new_no))
            .collect();
        assert_eq!(
            numbers,
            [
                (LineKind::Context, Some(1), Some(1)),
                (LineKind::Del, Some(2), None),
                (LineKind::Add, None, Some(2)),
                (LineKind::Add, None, Some(3)),
                (LineKind::Context, Some(3), Some(4)),
                (LineKind::Context, Some(4), Some(5)),
            ]
        );
    }

    #[test]
    fn content_that_looks_like_headers_stays_content() {
        let files = parse(SAMPLE);
        let hunk = &files[0].hunks[1];
        assert_eq!(hunk.header, "@@ -10 +11 @@ fn tail()");
        assert_eq!(hunk.lines.len(), 2);
        assert_eq!((hunk.lines[0].kind, hunk.lines[0].text.as_str()), (LineKind::Del, "-- looks like a header"));
        assert_eq!((hunk.lines[1].kind, hunk.lines[1].new_no), (LineKind::Add, Some(11)));
        // 誤ってヘッダとして読んでいればパスが書き換わっている。
        assert_eq!(files[0].new_path.as_deref(), Some("src/main.rs"));
    }

    #[test]
    fn keeps_no_newline_marker_with_its_hunk() {
        let files = parse(SAMPLE);
        let added = &files[1];
        assert_eq!(added.old_path, None);
        assert_eq!(added.additions, 2);
        let last = added.hunks[0].lines.last().unwrap();
        assert_eq!(last.kind, LineKind::Meta);
        assert!(last.text.contains("No newline"));
    }

    #[test]
    fn hunk_headers() {
        assert_eq!(parse_hunk_header("@@ -12,5 +14,6 @@ fn x()"), Some((12, 5, 14, 6)));
        assert_eq!(parse_hunk_header("@@ -1 +1 @@"), Some((1, 1, 1, 1)));
        assert_eq!(parse_hunk_header("@@ -0,0 +1,2 @@"), Some((0, 0, 1, 2)));
        assert_eq!(parse_hunk_header("@@ garbage @@"), None);
    }

    #[test]
    fn header_paths() {
        assert_eq!(path_from_header("a/x b/x").as_deref(), Some("x"));
        assert_eq!(path_from_header("a/dir/a b/c b/dir/a b/c").as_deref(), Some("dir/a b/c"));
        assert_eq!(path_from_header("a/日本語.txt b/日本語.txt").as_deref(), Some("日本語.txt"));
        assert_eq!(path_from_header("a/old b/new1"), None);
        assert_eq!(path_from_header("x"), None);
    }

    #[test]
    fn truncated_input_does_not_panic() {
        for end in 0..SAMPLE.len() {
            if SAMPLE.is_char_boundary(end) {
                parse(&SAMPLE[..end]);
            }
        }
    }

    #[test]
    fn a_huge_file_is_dropped_without_hiding_the_others() {
        let small = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n";
        let huge = format!(
            "diff --git a/big.html b/big.html\n--- a/big.html\n+++ b/big.html\n@@ -1,2 +1,3 @@\n-{}\n+{}\n+more\n context\n",
            "x".repeat(5000),
            "y".repeat(5000)
        );
        let last = "diff --git a/z.txt b/z.txt\nnew file mode 100644\n--- /dev/null\n+++ b/z.txt\n@@ -0,0 +1 @@\n+z\n";
        let text = format!("{small}{huge}{last}");

        // どこで区切って渡しても、結果は同じ。
        for chunk in [1, 7, 4096, text.len()] {
            let mut splitter = Splitter::new(1000, 100_000);
            for part in text.as_bytes().chunks(chunk) {
                splitter.feed(part);
            }
            let (out, limited) = splitter.finish();
            assert!(limited);
            let files = parse(&String::from_utf8(out).unwrap());
            let shape: Vec<_> = files
                .iter()
                .map(|f| (f.title(), f.too_large, f.hunks.len(), f.additions, f.deletions))
                .collect();
            assert_eq!(
                shape,
                [
                    ("a.txt".to_string(), false, 1, 1, 1),
                    ("big.html".to_string(), true, 0, 2, 1),
                    ("z.txt".to_string(), false, 1, 1, 0),
                ],
                "chunk size {chunk}"
            );
            assert_eq!(files[2].status, FileStatus::Added);
        }
    }

    #[test]
    fn files_past_the_total_keep_only_their_headers() {
        let file = |name: &str| format!("diff --git a/{name} b/{name}\n--- a/{name}\n+++ b/{name}\n@@ -1 +1 @@\n-old\n+new\n");
        let text = format!("{}{}{}", file("a"), file("b"), file("c"));
        let mut splitter = Splitter::new(1000, 40);
        splitter.feed(text.as_bytes());
        let (out, limited) = splitter.finish();
        assert!(limited);
        let files = parse(&String::from_utf8(out).unwrap());
        assert_eq!(files.iter().map(|f| f.too_large).collect::<Vec<_>>(), [false, true, true]);
        assert_eq!((files[2].additions, files[2].deletions), (1, 1));
    }

    #[test]
    fn a_small_diff_passes_through_unchanged() {
        let text = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-old\n+new\n\\ No newline at end of file\n";
        let mut splitter = Splitter::new(1000, 1000);
        splitter.feed(text.as_bytes());
        assert_eq!(splitter.finish(), (text.as_bytes().to_vec(), false));
    }

    #[test]
    fn changed_files_are_laid_out_as_a_tree() {
        let file = |path: &str, status: &str| -> String {
            let extra = match status {
                "added" => "new file mode 100644\n",
                "deleted" => "deleted file mode 100644\n",
                _ => "",
            };
            format!("diff --git a/{path} b/{path}\n{extra}--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-a\n+b\n")
        };
        let text = [
            file("README.md", ""),
            file("src/web/api.rs", ""),
            file("src/web/pages/index.rs", "added"),
            file("src/main.rs", ""),
            file("docs/guide/deep/only.md", "deleted"),
            file("src/web/a.rs", ""),
        ]
        .concat();
        let files = parse(&text);
        let shape: Vec<String> = file_tree(&files)
            .iter()
            .map(|item| match item {
                TreeItem::Open { name } => format!("> {name}"),
                TreeItem::Close => "<".to_string(),
                TreeItem::File { name, index, status, .. } => format!("{name} #{index} {}", status.mark().0),
            })
            .collect();
        assert_eq!(
            shape,
            [
                // 分かれ道の無いディレクトリは、1段にまとまる。
                "> docs/guide/deep",
                "only.md #4 D",
                "<",
                "> src",
                // ディレクトリが先、その中も名前順。
                "> web",
                "> pages",
                "index.rs #2 A",
                "<",
                "a.rs #5 M",
                "api.rs #1 M",
                "<",
                "main.rs #3 M",
                "<",
                "README.md #0 M",
            ]
        );
        assert!(file_tree(&[]).is_empty());

        // 差分を木の順に並べ替えると、木の中の番号が上から順になる（木と差分が同じ並びになる）。
        let sorted = in_tree_order(files);
        let paths: Vec<&str> = sorted.iter().filter_map(|file| file.new_path.as_deref().or(file.old_path.as_deref())).collect();
        assert_eq!(
            paths,
            ["docs/guide/deep/only.md", "src/web/pages/index.rs", "src/web/a.rs", "src/web/api.rs", "src/main.rs", "README.md"]
        );
        let indices: Vec<usize> = file_tree(&sorted)
            .into_iter()
            .filter_map(|item| match item {
                TreeItem::File { index, .. } => Some(index),
                _ => None,
            })
            .collect();
        assert_eq!(indices, [0, 1, 2, 3, 4, 5]);
    }
}
