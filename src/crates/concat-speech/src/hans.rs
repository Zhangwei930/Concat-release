// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Chinese heard in simplified characters.
//!
//! Whisper writes Chinese in traditional characters as often as not, and
//! captions in them read wrong to most who speak it. So Chinese is heard
//! with a line of simplified Chinese before the speech ([`PROMPT`]), which
//! whisper's writing follows, and what still comes in traditional
//! characters is written as simplified after ([`simplified`]): one
//! character for one, so every word keeps its characters and its times.
//!
//! Its punctuation is written as Chinese is too: whisper puts full stops
//! in full width and commas in half, so "，" for "," after a Chinese
//! character ([`punctuate`]).
//!
//! The table is Unicode's "Hant-Hans" transform, a character at a time:
//! the few characters whose simplified form depends on the word they are
//! in (乾 in 乾隆 and in 乾净) are written as the transform writes them.

use crate::hans_table::HANS;
use crate::words::{Word, tight};

/// What whisper is told before Chinese speech: "What follows is
/// sentences in Mandarin", in simplified characters and with Chinese
/// punctuation, so it writes the same.
pub(crate) const PROMPT: &str = "以下是普通话的句子。";

/// `text` with each traditional Chinese character the table knows as its
/// simplified one; everything else as it was.
pub fn simplified(text: &str) -> String {
    text.chars().map(simple).collect()
}

/// The words of Chinese heard as it is written: in simplified characters
/// ([`simplified`]), and with its punctuation in full width
/// ([`punctuate`]). One character for one, so the words keep their
/// times.
pub(crate) fn as_written(words: &mut [Word]) {
    let mut last: Option<char> = None;
    for word in words {
        let text = simplified(&word.text);
        word.text = punctuate(&text, last);
        last = word.text.trim_end().chars().next_back().or(last);
    }
}

/// `text` with the half-width punctuation straight after a Chinese
/// character - "，" for "," - in the full width Chinese is written with;
/// after a digit or a Latin letter, as in "10:30" or "Hello,", it stays.
/// `before` is the character before `text`, for punctuation at its start.
pub fn punctuate(text: &str, before: Option<char>) -> String {
    let mut last = before;
    text.chars()
        .map(|c| {
            let wide = match c {
                ',' => '，',
                '.' => '。',
                '!' => '！',
                '?' => '？',
                ';' => '；',
                ':' => '：',
                _ => c,
            };
            let out = if wide != c && last.is_some_and(|l| tight(l) && l.is_alphanumeric()) {
                wide
            } else {
                c
            };
            last = Some(c);
            out
        })
        .collect()
}

/// One character as it is written in simplified Chinese.
fn simple(c: char) -> char {
    let code = u32::from(c);
    HANS.binary_search_by_key(&code, |(from, _)| *from)
        .ok()
        .and_then(|at| char::from_u32(HANS[at].1))
        .unwrap_or(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What whisper heard of a talk about a start-up, as it wrote it.
    #[test]
    fn traditional_characters_are_written_as_simplified() {
        assert_eq!(
            simplified("開始創業,第一個產品是一個視頻剪輯工具。投資,團隊慢慢變大了。"),
            "开始创业,第一个产品是一个视频剪辑工具。投资,团队慢慢变大了。"
        );
        assert_eq!(simplified("大家好，我是嘉宾。"), "大家好，我是嘉宾。");
        assert_eq!(simplified("Hello, 世界 2018"), "Hello, 世界 2018");
    }

    /// Punctuation after Chinese is written in full width, as its full
    /// stops are; after digits and Latin letters it stays as it is.
    #[test]
    fn punctuation_after_chinese_is_full_width() {
        assert_eq!(
            punctuate("刚开始的时候,我们只有三个人!真的?", None),
            "刚开始的时候，我们只有三个人！真的？"
        );
        assert_eq!(punctuate("10:30, Hello, 3.5", None), "10:30, Hello, 3.5");
        assert_eq!(punctuate(",我们", Some('候')), "，我们");
        let word = |text: &str| Word {
            start: 0.0,
            end: 0.1,
            text: text.to_owned(),
            confidence: 1.0,
            keyword: false,
        };
        let mut words = vec![
            word("開始"),
            word("創業"),
            word(","),
            word("2018"),
            word(","),
        ];
        as_written(&mut words);
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["开始", "创业", "，", "2018", ","]);
    }

    /// The table is in order and one character for one, so a word keeps
    /// its characters' count, and the times laid over them.
    #[test]
    fn the_table_is_in_order_and_a_character_for_a_character() {
        assert!(HANS.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert!(HANS.iter().all(|(from, to)| from != to));
        assert!(HANS.iter().all(|(from, to)| {
            char::from_u32(*from).is_some() && char::from_u32(*to).is_some()
        }));
        let heard = "後來我們拿到了第一筆";
        assert_eq!(simplified(heard).chars().count(), heard.chars().count());
    }
}
