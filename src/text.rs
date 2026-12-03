//! Text normalization shared by the transcripts and the narration, so both sides
//! compare equal regardless of case, punctuation or curly quotes.

/// Lowercase, keep letters, digits and inner apostrophes, drop everything else.
pub fn normalize(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c == '\u{2019}' || c == '\u{2018}' { '\'' } else { c })
        .filter(|c| c.is_alphanumeric() || *c == '\'')
        .flat_map(|c| c.to_lowercase())
        .collect();
    cleaned.trim_matches('\'').to_string()
}

fn is_word_separator(c: char) -> bool {
    matches!(c, '-' | '\u{2013}' | '\u{2014}' | '/')
}

/// Split narration into normalized words. Hyphens and dashes separate words.
pub fn narration_words(narration: &str) -> Vec<String> {
    narration
        .split(|c: char| c.is_whitespace() || is_word_separator(c))
        .map(normalize)
        .filter(|w| !w.is_empty())
        .collect()
}

/// Pause lengths (seconds) for punctuation and line breaks.
#[derive(Clone, Debug)]
pub struct Pauses {
    pub comma: f64,
    pub sentence: f64,
    pub line: f64,
    pub stanza: f64,
}

impl Pauses {
    pub fn scaled(k: f64) -> Self {
        Self { comma: 0.35 * k, sentence: 0.6 * k, line: 0.3 * k, stanza: 0.9 * k }
    }
}

/// The pause to hold after each word of `narration_words(narration)`, from the
/// punctuation that follows it and from line and stanza breaks.
pub fn word_pauses(narration: &str, p: &Pauses) -> Vec<f64> {
    let punct = |raw: &str| -> f64 {
        let raw = raw.trim_end_matches(['"', '\'', '\u{201D}', '\u{2019}', ')']);
        match raw.chars().last() {
            Some('.' | '!' | '?') => p.sentence,
            Some(',' | ';' | ':' | '\u{2013}' | '\u{2014}') => p.comma,
            _ => 0.0,
        }
    };

    let lines: Vec<&str> = narration.lines().collect();
    let mut out: Vec<f64> = Vec::new();
    for (li, line) in lines.iter().enumerate() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        for (ti, raw) in tokens.iter().enumerate() {
            let n = raw.split(is_word_separator).filter(|w| !normalize(w).is_empty()).count();
            let mut pause = punct(raw);
            if ti + 1 == tokens.len() {
                let stanza_end = lines.get(li + 1).is_some_and(|l| l.trim().is_empty());
                pause = pause.max(if stanza_end { p.stanza } else { p.line });
            }
            if n == 0 {
                // A lone dash or similar: it punctuates the previous word.
                if let Some(last) = out.last_mut() {
                    *last = last.max(pause);
                }
                continue;
            }
            out.extend(std::iter::repeat_n(0.0, n - 1));
            out.push(pause);
        }
    }
    if let Some(last) = out.last_mut() {
        *last = 0.0; // the planner adds its own lead-out after the last word
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_punctuation_and_quotes() {
        assert_eq!(normalize(" Hello,"), "hello");
        assert_eq!(normalize("Don\u{2019}t"), "don't");
        assert_eq!(normalize("'quoted'"), "quoted");
        assert_eq!(normalize("..."), "");
    }

    #[test]
    fn pauses_follow_punctuation_and_breaks() {
        let text = "Hi there, friend.\nSo well-known\n\nNext \u{2014} end";
        let p = Pauses { comma: 1.0, sentence: 2.0, line: 0.5, stanza: 3.0 };
        assert_eq!(narration_words(text).len(), word_pauses(text, &p).len());
        assert_eq!(word_pauses(text, &p), [0.0, 1.0, 2.0, 0.0, 0.0, 3.0, 1.0, 0.0]);
    }

    #[test]
    fn splits_narration() {
        assert_eq!(
            narration_words("Well-known facts \u{2014} don't lie!"),
            ["well", "known", "facts", "don't", "lie"]
        );
    }
}
