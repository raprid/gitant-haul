//! 利用者からの入力: 本文（引数、ファイル、エディタ）、問い合わせ、確認。

use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::Command;

use clap::Args;

use super::CliError;

/// 本文の与え方。どれも無ければ「指定なし」。
#[derive(Args, Default)]
pub struct BodyArgs {
    /// Text, as Markdown
    #[arg(long, short)]
    pub body: Option<String>,
    /// Read the text from a file (`-` for standard input)
    #[arg(long, short = 'F', value_name = "FILE", conflicts_with = "body")]
    pub body_file: Option<PathBuf>,
    /// Write the text in your editor ($VISUAL or $EDITOR)
    #[arg(long, short, conflicts_with_all = ["body", "body_file"])]
    pub editor: bool,
}

impl BodyArgs {
    /// 指定された本文。何も指定が無ければ `None`。
    pub fn read(&self, initial: &str) -> Result<Option<String>, CliError> {
        if let Some(body) = &self.body {
            return Ok(Some(body.clone()));
        }
        if let Some(path) = &self.body_file {
            let mut text = String::new();
            if path.as_os_str() == "-" {
                std::io::stdin()
                    .read_to_string(&mut text)
                    .map_err(|e| CliError(format!("reading standard input: {e}")))?;
            } else {
                text = std::fs::read_to_string(path).map_err(|e| CliError(format!("{}: {e}", path.display())))?;
            }
            return Ok(Some(text));
        }
        if self.editor {
            return edit(initial).map(Some);
        }
        Ok(None)
    }

    /// 本文が必須のとき用。指定が無ければ、端末ならエディタを開き、そうでなければエラーにする。
    pub fn require(&self, what: &str) -> Result<String, CliError> {
        let text = match self.read("")? {
            Some(text) => text,
            None if interactive() => edit("")?,
            None => return Err(CliError(format!("give the {what} with --body or --body-file"))),
        };
        if text.trim().is_empty() {
            return Err(CliError(format!("the {what} is empty; nothing was sent")));
        }
        Ok(text)
    }
}

/// 対話できる状況か（入力も出力も端末）。
pub fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// エディタで文章を書いてもらう。
fn edit(initial: &str) -> Result<String, CliError> {
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .ok()
        .filter(|editor| !editor.trim().is_empty())
        .unwrap_or_else(|| "vi".to_string());
    let path = std::env::temp_dir().join(format!("gitant-{}-{}.md", std::process::id(), crate::timefmt::now()));
    std::fs::write(&path, initial).map_err(|e| CliError(format!("{}: {e}", path.display())))?;
    // $EDITOR は「code --wait」のように引数付きのことがあるので、シェルに解釈させる。
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(&path)
        .status();
    let text = std::fs::read_to_string(&path);
    let _ = std::fs::remove_file(&path);
    match status {
        Ok(status) if status.success() => text.map_err(|e| CliError(format!("{}: {e}", path.display()))),
        Ok(_) => Err(CliError(format!("the editor ({editor}) exited with an error; nothing was sent"))),
        Err(e) => Err(CliError(format!("could not start the editor ({editor}): {e}"))),
    }
}

/// 1行の入力を求める。端末でなければ `None`。
pub fn prompt(question: &str) -> Option<String> {
    if !interactive() {
        return None;
    }
    eprint!("{question} ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).ok()?;
    Some(line.trim().to_string())
}

/// 取り消せない操作の前に、2回続けて確かめる。どちらも `y` と答えたときだけ進む。`yes` なら尋ねない。
pub fn confirm_twice(yes: bool, warning: &str) -> Result<(), CliError> {
    if yes {
        return Ok(());
    }
    eprintln!("{warning}");
    for question in ["Delete it? [y/N]", "This cannot be undone. Really delete it? [y/N]"] {
        match prompt(question) {
            Some(answer) if matches!(answer.trim(), "y" | "Y" | "yes" | "Yes") => {}
            Some(_) => return Err(CliError("nothing was deleted".to_string())),
            None => return Err(CliError("pass --yes to confirm when not running in a terminal".to_string())),
        }
    }
    Ok(())
}

/// 取り消せない操作の前に、`expected` をそのまま打ってもらう。`yes` なら尋ねない。
pub fn confirm_by_typing(yes: bool, expected: &str, warning: &str) -> Result<(), CliError> {
    if yes {
        return Ok(());
    }
    eprintln!("{warning}");
    match prompt(&format!("Type {expected} to confirm:")) {
        Some(answer) if answer == expected => Ok(()),
        Some(_) => Err(CliError("that does not match; nothing was deleted".to_string())),
        None => Err(CliError("pass --yes to confirm when not running in a terminal".to_string())),
    }
}
