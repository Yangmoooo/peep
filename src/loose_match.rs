use std::ops::{ControlFlow, Range};

pub(crate) struct LooseMatcher {
    characters: Vec<char>,
    prefix: Vec<usize>,
}

impl LooseMatcher {
    pub(crate) fn new(query: &str) -> Self {
        let characters = query
            .chars()
            .filter(|character| *character != '\n' && *character != '\r')
            .filter(|character| !is_loose_separator(*character))
            .flat_map(normalize_character)
            .collect::<Vec<_>>();
        let prefix = prefix_table(&characters);
        Self { characters, prefix }
    }

    pub(crate) fn is_empty(&self) -> bool { self.characters.is_empty() }

    pub(crate) fn is_match(&self, text: &str) -> bool {
        if self.is_empty() {
            return false;
        }
        let mut found = false;
        self.for_each(text, |_| {
            found = true;
            ControlFlow::Break(())
        });
        found
    }

    pub(crate) fn for_each(
        &self,
        text: &str,
        mut visit: impl FnMut(Range<usize>) -> ControlFlow<()>,
    ) {
        debug_assert!(!self.characters.is_empty());
        let mut state = MatchCursor::new(&self.characters, &self.prefix);

        for (start, character) in text.char_indices() {
            if character == '\n' || character == '\r' {
                state.reset();
                continue;
            }
            if is_loose_separator(character) {
                continue;
            }
            let end = start + character.len_utf8();
            let folded = fold_width(character);
            if folded.is_ascii() {
                if state.step(folded.to_ascii_lowercase(), start, end, &mut visit).is_break() {
                    return;
                }
            } else if ('\u{4e00}'..='\u{9fff}').contains(&folded) {
                if state.step(folded, start, end, &mut visit).is_break() {
                    return;
                }
            } else {
                for normalized in folded.to_lowercase() {
                    if state.step(normalized, start, end, &mut visit).is_break() {
                        return;
                    }
                }
            }
        }
    }
}

struct MatchCursor<'a> {
    characters: &'a [char],
    prefix: &'a [usize],
    first_char: char,
    matched: usize,
    starts: Vec<usize>,
    write_pos: usize,
}

impl<'a> MatchCursor<'a> {
    fn new(characters: &'a [char], prefix: &'a [usize]) -> Self {
        Self {
            characters,
            prefix,
            first_char: characters[0],
            matched: 0,
            starts: vec![0; characters.len()],
            write_pos: 0,
        }
    }

    #[inline(always)]
    fn reset(&mut self) { self.matched = 0; }

    #[inline(always)]
    fn step(
        &mut self,
        normalized: char,
        start: usize,
        end: usize,
        visit: &mut impl FnMut(Range<usize>) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let pattern_len = self.characters.len();
        if self.matched == 0 {
            if normalized != self.first_char {
                return ControlFlow::Continue(());
            }
            self.starts[0] = start;
            self.write_pos = usize::from(pattern_len > 1);
            self.matched = 1;
            if pattern_len == 1 {
                self.matched = 0;
                return visit(start..end);
            }
            return ControlFlow::Continue(());
        }
        while self.matched > 0 && self.characters[self.matched] != normalized {
            self.matched = self.prefix[self.matched - 1];
        }
        if self.characters[self.matched] == normalized {
            self.matched += 1;
            self.starts[self.write_pos] = start;
            self.write_pos += 1;
            if self.write_pos == pattern_len {
                self.write_pos = 0;
            }
            if self.matched == pattern_len {
                let range = self.starts[self.write_pos]..end;
                self.matched = 0;
                return visit(range);
            }
        }
        ControlFlow::Continue(())
    }
}

fn prefix_table(pattern: &[char]) -> Vec<usize> {
    let mut prefix = vec![0; pattern.len()];
    let mut matched = 0;
    for index in 1..pattern.len() {
        while matched > 0 && pattern[index] != pattern[matched] {
            matched = prefix[matched - 1];
        }
        if pattern[index] == pattern[matched] {
            matched += 1;
        }
        prefix[index] = matched;
    }
    prefix
}

fn normalize_character(character: char) -> impl Iterator<Item = char> {
    fold_width(character).to_lowercase()
}

fn fold_width(character: char) -> char {
    match character {
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(character as u32 - 0xfee0).unwrap_or(character),
        other => other,
    }
}

fn is_loose_separator(character: char) -> bool {
    let folded = fold_width(character);
    (character.is_whitespace() && character != '\n' && character != '\r')
        || folded.is_ascii_punctuation()
        || matches!(
            character,
            '、' | '。'
                | '，'
                | '；'
                | '：'
                | '！'
                | '？'
                | '…'
                | '—'
                | '–'
                | '·'
                | '・'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '「'
                | '」'
                | '『'
                | '』'
                | '《'
                | '》'
                | '〈'
                | '〉'
                | '【'
                | '】'
                | '〔'
                | '〕'
                | '〖'
                | '〗'
                | '（'
                | '）'
                | '［'
                | '］'
                | '｛'
                | '｝'
                | '～'
                | '﹏'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_case_width_whitespace_and_punctuation_without_skipping_prose() {
        let matcher = LooseMatcher::new("chapter １２：风起");
        assert!(matcher.is_match("CHAPTER 12 风起"));
        assert!(!matcher.is_match("chapter 12 风雨起"));
    }

    #[test]
    fn never_matches_across_a_hard_line() {
        assert!(!LooseMatcher::new("第一章风起").is_match("第一章\n风起"));
    }

    #[test]
    fn kmp_ring_buffer_tracks_exact_ranges_across_fallbacks() {
        type Case<'a> = (&'a str, &'a str, &'a [(usize, usize)]);
        let cases: &[Case<'_>] = &[
            ("abab", "abaabab", &[(3, 7)]),
            ("abac", "ababac", &[(2, 6)]),
            ("a", "b a A", &[(2, 3), (4, 5)]),
            ("第一章", "第 第一章", &[("第 ".len(), "第 第一章".len())]),
        ];
        for &(pattern, text, expected) in cases {
            let matcher = LooseMatcher::new(pattern);
            let mut ranges = Vec::new();
            matcher.for_each(text, |range| {
                ranges.push((range.start, range.end));
                ControlFlow::Continue(())
            });
            assert_eq!(ranges.as_slice(), expected, "pattern={pattern:?}, text={text:?}");
        }
    }
}
