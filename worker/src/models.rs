//! エージェントに使わせるモデル。
//!
//! 依頼では `@claude fable …` のように、モデルの系統の名前で選ぶ。指定が無ければ、エージェント
//! ごとの既定（Claude は sonnet、Codex は luna）を使う。どちらも、その系統の最新版を使う。

use std::path::{Path, PathBuf};

/// 推論の強さ。どのモデルでも同じにする。
pub const EFFORT: &str = "high";

/// エージェントごとの、選べる系統。先頭が既定。
const FAMILIES: [(&str, &[&str]); 2] = [
    ("claude", &["sonnet", "opus", "fable", "haiku"]),
    ("codex", &["luna", "sol", "astra", "terra"]),
];

/// Codex のモデル一覧を読めなかったときに使う名前。
const CODEX_FALLBACK: [(&str, &str); 4] = [
    ("sol", "gpt-6.2-sol"),
    ("astra", "gpt-6.2-astra"),
    ("luna", "gpt-6-luna"),
    ("terra", "gpt-6.1-terra"),
];

/// `agent` で選べる系統。モデルを選べないエージェントでは空。
pub fn families(agent: &str) -> &'static [&'static str] {
    FAMILIES.iter().find(|(name, _)| *name == agent).map_or(&[], |(_, families)| families)
}

/// `agent` の既定の系統。
pub fn default_family(agent: &str) -> Option<&'static str> {
    families(agent).first().copied()
}

/// CLI に渡すモデルの名前。
///
/// Claude Code は系統の名前（`opus` など）をそのまま受け取り、最新版にしてくれる。Codex にはその
/// 仕組みが無いので、Codex が手元に置いているモデル一覧から、その系統でいちばん新しいものを選ぶ。
pub fn resolve(data_dir: &Path, agent: &str, family: &str) -> String {
    resolve_with_source(data_dir, agent, family).0
}

/// モデルの名前が、どこから決まったか。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Source {
    /// 系統の名前をそのまま渡す。最新版にするのは CLI。
    Alias,
    /// Codex が手元に置いているモデル一覧から選んだ。
    List,
    /// 一覧を読めなかったので、gitant に書いてある名前を使った。新しいモデルが出ても変わらない。
    Fallback,
}

/// [`resolve`] と同じ。名前がどこから決まったかも返す。
pub fn resolve_with_source(_home: &Path, agent: &str, family: &str) -> (String, Source) {
    if agent != "codex" {
        return (family.to_string(), Source::Alias);
    }
    let listed = codex_cache()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| latest_codex(&text, family));
    if let Some(model) = listed {
        return (model, Source::List);
    }
    (
        CODEX_FALLBACK
            .iter()
            .find(|(name, _)| *name == family)
            .map_or_else(|| family.to_string(), |(_, id)| id.to_string()),
        Source::Fallback,
    )
}

fn codex_cache() -> Option<PathBuf> {
    let home = match std::env::var_os("CODEX_HOME") {
        Some(home) => PathBuf::from(home),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".codex"),
    };
    Some(home.join("models_cache.json"))
}

/// Codex のモデル一覧（`models_cache.json`）から、`family` でいちばん版の新しいモデルを選ぶ。
/// 名前は `gpt-<版>-<系統>` の形（`gpt-6.2-sol`）。一覧に出さない扱いのものは除く。
pub fn latest_codex(cache: &str, family: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(cache).ok()?;
    value
        .get("models")?
        .as_array()?
        .iter()
        .filter(|model| model.get("visibility").and_then(|v| v.as_str()) != Some("hide"))
        .filter_map(|model| model.get("slug").and_then(|slug| slug.as_str()))
        .filter_map(|slug| {
            let version = slug.strip_prefix("gpt-")?.strip_suffix(family)?.strip_suffix('-')?;
            let numbers: Option<Vec<u32>> = version.split('.').map(|part| part.parse().ok()).collect();
            Some((numbers?, slug))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, slug)| slug.to_string())
}

/// コマンドに、使うモデルを指定する。既に指定があれば置き換え、無ければ足す。
/// Claude Code と Codex 以外のプログラムには、渡し方が分からないので何もしない。
pub fn apply(command: &mut Vec<String>, model: &str) {
    let program = command.first().map(|program| program.rsplit('/').next().unwrap_or(program).to_string());
    let (flag, after) = match program.as_deref() {
        Some("claude") => ("--model", None),
        Some("codex") => ("-m", Some("exec")),
        _ => return,
    };
    if let Some(at) = command.iter().position(|word| word == flag || (flag == "-m" && word == "--model")) {
        match command.get_mut(at + 1) {
            Some(value) => *value = model.to_string(),
            None => command.push(model.to_string()),
        }
        return;
    }
    // サブコマンド（`codex exec`）があれば、その直後に置く。
    let at = after
        .and_then(|sub| command.iter().position(|word| word == sub))
        .map_or(1, |index| index + 1);
    command.splice(at..at, [flag.to_string(), model.to_string()]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_belong_to_one_agent_each() {
        assert_eq!(default_family("claude"), Some("sonnet"));
        assert_eq!(default_family("codex"), Some("luna"));
        assert_eq!(default_family("local"), None);
    }

    #[test]
    fn the_newest_listed_codex_model_of_a_family_is_chosen() {
        let cache = r#"{"models": [
            {"slug": "gpt-6.2-sol", "visibility": "list"},
            {"slug": "gpt-6.10-sol", "visibility": "list"},
            {"slug": "gpt-7-sol", "visibility": "hide"},
            {"slug": "gpt-6-sol", "visibility": "list"},
            {"slug": "gpt-6.2-astra", "visibility": "list"},
            {"slug": "gpt-6-luna", "visibility": "list"},
            {"slug": "gpt-5.6-luna", "visibility": "list"},
            {"slug": "codex-auto-review", "visibility": "hide"}
        ]}"#;
        // 版は数として比べる（6.10 は 6.2 より新しい）。
        assert_eq!(latest_codex(cache, "sol").as_deref(), Some("gpt-6.10-sol"));
        assert_eq!(latest_codex(cache, "astra").as_deref(), Some("gpt-6.2-astra"));
        assert_eq!(latest_codex(cache, "luna").as_deref(), Some("gpt-6-luna"));
        assert_eq!(latest_codex(cache, "terra"), None);
        assert_eq!(latest_codex("not json", "sol"), None);
        assert_eq!(resolve(Path::new("/nonexistent"), "claude", "fable"), "fable");
    }

    #[test]
    fn the_model_is_replaced_or_added_in_the_right_place() {
        let words = |text: &str| -> Vec<String> { text.split(' ').map(String::from).collect() };
        let applied = |text: &str, model: &str| {
            let mut command = words(text);
            apply(&mut command, model);
            command.join(" ")
        };
        assert_eq!(applied("claude -p --model opus --effort high", "fable"), "claude -p --model fable --effort high");
        assert_eq!(applied("claude -p", "fable"), "claude --model fable -p");
        assert_eq!(applied("codex exec -m gpt-6.2-sol -", "gpt-6-luna"), "codex exec -m gpt-6-luna -");
        assert_eq!(applied("/opt/bin/codex exec -s read-only -", "gpt-6-luna"), "/opt/bin/codex exec -m gpt-6-luna -s read-only -");
        assert_eq!(applied("ollama run x", "fable"), "ollama run x");
    }
}
