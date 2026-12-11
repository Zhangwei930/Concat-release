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
//! The table is Unicode's "Hant-Hans" transform, a character at a time:
//! the few characters whose simplified form depends on the word they are
//! in (乾 in 乾隆 and in 乾净) are written as the transform writes them.

use crate::hans_table::HANS;

/// What whisper is told before Chinese speech: "What follows is
/// sentences in Mandarin", in simplified characters and with Chinese
/// punctuation, so it writes the same.
pub(crate) const PROMPT: &str = "以下是普通话的句子。";

/// `text` with each traditional Chinese character the table knows as its
/// simplified one; everything else as it was.
pub fn simplified(text: &str) -> String {
    text.chars().map(simple).collect()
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
