//! エージェントに使わせるモデル。
//!
//! 依頼では `@claude fable …` のように、モデルの系統の名前で選ぶ。指定が無ければ、エージェント
//! ごとの既定（Claude は sonnet、Codex は luna）を使う。どちらも、その系統の最新版を使う。

/// エージェントごとの、選べる系統。先頭が既定。
const FAMILIES: [(&str, &[&str]); 2] = [
    ("claude", &["sonnet", "opus", "fable", "haiku"]),
    ("codex", &["luna", "sol", "astra", "terra"]),
];

/// `agent` で選べる系統。モデルを選べないエージェントでは空。
pub fn families(agent: &str) -> &'static [&'static str] {
    FAMILIES.iter().find(|(name, _)| *name == agent).map_or(&[], |(_, families)| families)
}

/// `agent` の既定の系統。モデルを選べないエージェントでは `None`。
pub fn default_family(agent: &str) -> Option<&'static str> {
    families(agent).first().copied()
}

/// モデルを選べるエージェントと、その系統。先頭が元々の既定。
pub fn agents() -> impl Iterator<Item = (&'static str, &'static [&'static str])> {
    FAMILIES.iter().map(|(agent, families)| (*agent, *families))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_belong_to_one_agent_each() {
        assert_eq!(families("claude").first(), Some(&"sonnet"));
        assert_eq!(families("codex").first(), Some(&"luna"));
        assert!(families("local").is_empty());
    }

}
