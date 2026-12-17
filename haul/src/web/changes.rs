//! 差分を見る画面の、共通の部分（`_changes.html`）。
//!
//! review の Changes と、コミット1つの画面が使う。左にファイルの木、右にファイルごとの差分を出す。
//! 違いは、行にコメントできるかどうかだけ（コミットの画面ではできない）。

use super::threads::ThreadView;
use crate::diff::{self, FileDiff};
use crate::discuss::Side;

/// ファイルの木の1項目（[`diff::TreeItem`] を表示用にしたもの）。
pub enum TreeView {
    Open { name: String },
    Close,
    File {
        name: String,
        path: String,
        /// 本文の該当する場所（`#file-3`）。
        href: String,
        mark: &'static str,
        meaning: &'static str,
        additions: usize,
        deletions: usize,
    },
}

/// 行にコメントを書く欄（開いている行にだけ付く）。
pub struct LineForm {
    pub path: String,
    pub side: &'static str,
    pub line: u32,
    /// 複数行を指すときの、範囲の最初の行。1行だけなら `start_side` は空。
    pub start_side: &'static str,
    pub start_line: u32,
    /// 「line 12」「lines 12–18」。
    pub label: String,
}

pub struct LineView {
    pub class: &'static str,
    pub old: String,
    pub new: String,
    pub text: String,
    /// この行にコメントを書き始めるリンク。
    pub comment_href: Option<String>,
    pub threads: Vec<ThreadView>,
    pub form: Option<LineForm>,
    /// コメントの位置としてのこの行（どちら側の何行目か）。
    pub key: Option<(Side, u32)>,
    /// いまコメントを書こうとしている範囲に入っている。
    pub selected: bool,
}

pub struct HunkView {
    pub header: String,
    pub lines: Vec<LineView>,
}

pub struct FileView {
    pub title: String,
    /// クリップボードへ写す場所（名前が変わったファイルは、新しいほう）。
    pub path: String,
    pub status_label: &'static str,
    pub additions: usize,
    pub deletions: usize,
    pub binary: bool,
    pub too_large: bool,
    pub hunks: Vec<HunkView>,
}

/// `_changes.html` に渡すもの。
pub struct ChangesView {
    pub files: Vec<FileView>,
    /// 左に出す、変更されたファイルの木。
    pub tree: Vec<TreeView>,
    pub additions: usize,
    pub deletions: usize,
    /// 大きすぎて、中身を載せていないファイルがある。
    pub truncated: bool,
    /// 行にコメントできる（コメントの入口の列を出す）。
    pub commentable: bool,
    /// 件数の後ろに添える一言（「merge commit, compared with its first parent」など）。無ければ空。
    pub note: String,
    /// 行へのコメントの送り先と、やめたときの戻り先（コメントできる画面だけ）。
    pub line_action: String,
    pub cancel_href: String,
}

pub fn tree_view(files: &[FileDiff]) -> Vec<TreeView> {
    diff::file_tree(files)
        .into_iter()
        .map(|item| match item {
            diff::TreeItem::Open { name } => TreeView::Open { name },
            diff::TreeItem::Close => TreeView::Close,
            diff::TreeItem::File { name, path, index, status, additions, deletions } => {
                let (mark, meaning) = status.mark();
                TreeView::File { name, path, href: format!("#file-{}", index + 1), mark, meaning, additions, deletions }
            }
        })
        .collect()
}

/// コメントの無い、見るだけの差分（コミットの画面）。
pub fn plain(files: Vec<FileDiff>, truncated: bool, note: String) -> ChangesView {
    // 左の木と同じ順に並べる。
    let files = diff::in_tree_order(files);
    let tree = tree_view(&files);
    let additions = files.iter().map(|file| file.additions).sum();
    let deletions = files.iter().map(|file| file.deletions).sum();
    let files = files
        .into_iter()
        .map(|file| FileView {
            title: file.title(),
            path: file.path().to_string(),
            status_label: file.status_label(),
            additions: file.additions,
            deletions: file.deletions,
            binary: file.binary,
            too_large: file.too_large,
            hunks: file
                .hunks
                .into_iter()
                .map(|hunk| HunkView {
                    header: hunk.header,
                    lines: hunk
                        .lines
                        .into_iter()
                        .map(|line| LineView {
                            class: line.class(),
                            old: line.old(),
                            new: line.new(),
                            text: line.text,
                            comment_href: None,
                            threads: Vec::new(),
                            form: None,
                            key: None,
                            selected: false,
                        })
                        .collect(),
                })
                .collect(),
        })
        .collect();
    ChangesView {
        files,
        tree,
        additions,
        deletions,
        truncated,
        commentable: false,
        note,
        line_action: String::new(),
        cancel_href: String::new(),
    }
}
