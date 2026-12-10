//! The WordPiece tokenizer of uncased BERT models, as all-MiniLM-L6-v2 uses
//! it: clean the text, lower-case it, split it at whitespace and
//! punctuation, then split each word into the longest pieces the vocabulary
//! has. Accents stay on letters (BERT strips them); command lines rarely
//! have any.

use std::collections::HashMap;

/// Longer words become `[UNK]`, as in BERT.
const MAX_WORD_CHARS: usize = 100;

pub struct Tokenizer {
    vocab: HashMap<String, u32>,
    unk: u32,
    cls: u32,
    sep: u32,
}

impl Tokenizer {
    /// Reads `vocab.txt`: one token per line, its id the line number.
    pub fn new(vocab: &str) -> Result<Self, String> {
        let vocab: HashMap<String, u32> = vocab
            .lines()
            .enumerate()
            .map(|(id, token)| (token.to_owned(), id as u32))
            .collect();
        let id = |token: &str| {
            vocab
                .get(token)
                .copied()
                .ok_or_else(|| format!("the vocabulary has no {token}"))
        };
        Ok(Self {
            unk: id("[UNK]")?,
            cls: id("[CLS]")?,
            sep: id("[SEP]")?,
            vocab,
        })
    }

    /// The ids of `text`, between `[CLS]` and `[SEP]`, at most `max` in all.
    pub fn encode(&self, text: &str, max: usize) -> Vec<u32> {
        let mut ids = vec![self.cls];
        'words: for word in words(text) {
            for id in self.pieces(&word) {
                if ids.len() + 1 >= max {
                    break 'words;
                }
                ids.push(id);
            }
        }
        ids.push(self.sep);
        ids
    }

    /// The vocabulary ids of one word's pieces.
    fn pieces(&self, word: &str) -> Vec<u32> {
        let chars: Vec<(usize, char)> = word.char_indices().collect();
        if chars.len() > MAX_WORD_CHARS {
            return vec![self.unk];
        }
        let mut ids = Vec::new();
        let mut start = 0;
        let mut piece = String::new();
        while start < chars.len() {
            let mut found = None;
            let mut end = chars.len();
            while end > start {
                let from = chars[start].0;
                let to = chars.get(end).map_or(word.len(), |(i, _)| *i);
                piece.clear();
                if start > 0 {
                    piece.push_str("##");
                }
                piece.push_str(&word[from..to]);
                if let Some(&id) = self.vocab.get(piece.as_str()) {
                    found = Some(id);
                    break;
                }
                end -= 1;
            }
            match found {
                Some(id) => ids.push(id),
                None => return vec![self.unk],
            }
            start = end;
        }
        ids
    }
}

/// The words of `text` as BERT's basic tokenizer splits them: lower case,
/// at whitespace, with each punctuation mark and CJK character a word of
/// its own.
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let end = |word: &mut String, words: &mut Vec<String>| {
        if !word.is_empty() {
            words.push(std::mem::take(word));
        }
    };
    for c in text.chars() {
        if c == '\0' || c == '\u{fffd}' || (c.is_control() && !c.is_whitespace()) {
            continue;
        }
        if c.is_whitespace() {
            end(&mut word, &mut words);
        } else if punctuation(c) || cjk(c) {
            end(&mut word, &mut words);
            words.push(c.to_string());
        } else {
            word.extend(c.to_lowercase());
        }
    }
    end(&mut word, &mut words);
    words
}

/// ASCII symbols count as punctuation in BERT, as do other characters that
/// are neither letters, digits nor marks.
fn punctuation(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_punctuation();
    }
    matches!(c,
        '\u{2000}'..='\u{206f}' | '\u{3000}'..='\u{303f}' | '\u{ff01}'..='\u{ff0f}' |
        '\u{ff1a}'..='\u{ff20}' | '\u{ff3b}'..='\u{ff40}' | '\u{ff5b}'..='\u{ff65}' |
        '\u{a1}' | '\u{a7}' | '\u{ab}' | '\u{b6}' | '\u{b7}' | '\u{bb}' | '\u{bf}')
}

fn cjk(c: char) -> bool {
    matches!(c,
        '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}' | '\u{20000}'..='\u{2a6df}' |
        '\u{2a700}'..='\u{2b73f}' | '\u{2b740}'..='\u{2b81f}' | '\u{2b820}'..='\u{2ceaf}' |
        '\u{f900}'..='\u{faff}' | '\u{2f800}'..='\u{2fa1f}')
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOCAB: &str =
        "[PAD]\n[UNK]\n[CLS]\n[SEP]\ncargo\ntest\n-\np\ncm\n##d\n##term\n/\nsrc\n.\nrs\n";

    #[test]
    fn words_split_into_the_longest_pieces() {
        let tokenizer = Tokenizer::new(VOCAB).unwrap();
        // [CLS] cargo test - - p cm ##d ##term [SEP]
        assert_eq!(
            tokenizer.encode("Cargo  TEST --p cmdterm", 64),
            vec![2, 4, 5, 6, 6, 7, 8, 9, 10, 3]
        );
        // A word without pieces is unknown as a whole.
        assert_eq!(tokenizer.encode("cmx", 64), vec![2, 1, 3]);
        // The end marker stays when the text is cut.
        assert_eq!(
            tokenizer.encode("cargo test cargo test", 4),
            vec![2, 4, 5, 3]
        );
    }

    #[test]
    fn punctuation_splits_words() {
        assert_eq!(
            words("src/cpu.rs --lib"),
            ["src", "/", "cpu", ".", "rs", "-", "-", "lib"]
        );
    }
}
