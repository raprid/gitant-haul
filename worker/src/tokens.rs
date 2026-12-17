//! エージェントの回答の長さを、トークン数で数えて抑える。
//!
//! 数え方は OpenAI の tiktoken（`o200k_base`）。どのエージェントの回答にも同じ物差しを使う。

use tiktoken_rs::o200k_base_singleton;

/// `text` のトークン数。
#[cfg(test)]
pub fn count(text: &str) -> usize {
    o200k_base_singleton().encode_ordinary(text).len()
}

/// `text` を `max_tokens` トークン以内に収める。収まっていればそのまま返す。
///
/// 超えていたら先頭の `max_tokens` トークン分だけを残し、切ったことが分かる一文を足す。
/// 戻り値の2つめは、切ったかどうか。
pub fn limit(text: &str, max_tokens: usize) -> (String, bool) {
    let bpe = o200k_base_singleton();
    let tokens = bpe.encode_ordinary(text);
    if tokens.len() <= max_tokens {
        return (text.to_string(), false);
    }
    // トークンの境目が文字（UTF-8 の複数バイト）の途中に来ることがある。文字として読める所まで戻す。
    let mut keep = max_tokens;
    let mut kept = String::new();
    while keep > 0 {
        if let Ok(decoded) = bpe.decode(&tokens[..keep]) {
            kept = decoded;
            break;
        }
        keep -= 1;
    }
    let mut out = kept.trim_end().to_string();
    // コードブロックの途中で切れたら閉じておく（閉じないと、後ろの一文までコードとして表示される）。
    if out.lines().filter(|line| line.trim_start().starts_with("```")).count() % 2 == 1 {
        out.push_str("\n```");
    }
    out.push_str(&format!(
        "\n\n*(The answer was cut here: it was {} tokens long, and the limit is {max_tokens}.)*",
        tokens.len()
    ));
    (out, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_answers_pass_through_unchanged() {
        let text = "短い回答です。\n\n- one\n- two";
        assert_eq!(limit(text, 600), (text.to_string(), false));
        assert!(count(text) < 30);
        assert_eq!(count(""), 0);
    }

    #[test]
    fn long_answers_are_cut_at_the_limit_with_a_note() {
        let text = "word ".repeat(2000);
        let total = count(&text);
        assert!(total > 600);
        let (cut, was_cut) = limit(&text, 600);
        assert!(was_cut);
        let (body, note) = cut.rsplit_once("\n\n").unwrap();
        assert!(count(body) <= 600, "{}", count(body));
        assert!(count(body) > 590);
        assert_eq!(note, format!("*(The answer was cut here: it was {total} tokens long, and the limit is 600.)*"));
    }

    #[test]
    fn cutting_never_leaves_broken_characters() {
        // 日本語は1文字が複数のトークンにまたがることがある。どの長さで切っても文字として読めること。
        let text = "期限切れのタスクを目立たせたい。絵文字も混ぜる🙂。".repeat(40);
        for max in [1, 2, 3, 5, 8, 13, 50, 97] {
            let (cut, was_cut) = limit(&text, max);
            assert!(was_cut);
            let body = cut.rsplit_once("\n\n").unwrap().0;
            assert!(text.starts_with(body), "max={max}: {body:?}");
            assert!(count(body) <= max);
        }
    }

    #[test]
    fn an_open_code_block_is_closed_before_the_note() {
        let text = format!("See:\n\n```rust\n{}\n```\n", "let x = 1;\n".repeat(400));
        let (cut, was_cut) = limit(&text, 50);
        assert!(was_cut);
        assert!(cut.contains("\n```\n\n*(The answer was cut here"), "{cut}");
    }
}
