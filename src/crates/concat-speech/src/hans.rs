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
//! The table is Unicode's "Hant-Hans" transform, a character at a time,
//! but for the characters simplified Chinese writes too: 乾 is 乾 in 乾隆
//! and 干 in 乾淨, 著 is 著 in 著作 and 着 in 戴著. Those are written as
//! simplified but in the few words they are themselves in ([`KEPT`]), so
//! text already simplified is left as it is.
//!
//! Asked for in traditional characters ("zh-Hant"), Chinese is heard with
//! the line in traditional characters ([`PROMPT_TRADITIONAL`]) and left in
//! them; its punctuation is full width all the same.

use concat_doc::model::spaced;

use crate::hans_table::HANS;
use crate::words::Word;

/// Whether `c` is of a script written without spaces, so none is written
/// beside it.
fn tight(c: char) -> bool {
    !spaced(c.encode_utf8(&mut [0; 4]), "a")
}

/// What whisper is told before Chinese speech: "What follows is
/// sentences in Mandarin", in simplified characters and with Chinese
/// punctuation, so it writes the same.
pub(crate) const PROMPT: &str = "以下是普通话的句子。";

/// The same in traditional characters, for Chinese asked for in them.
pub(crate) const PROMPT_TRADITIONAL: &str = "以下是普通話的句子。";

/// [`PROMPT`] with the fillers a speaker says in it, for Chinese heard
/// verbatim: whisper writes "嗯" and "呃" only where the text before the
/// speech has them.
pub(crate) const PROMPT_VERBATIM: &str = "嗯，以下是，呃，普通话的句子。";

/// The same in traditional characters.
pub(crate) const PROMPT_TRADITIONAL_VERBATIM: &str = "嗯，以下是，呃，普通話的句子。";

/// The characters simplified Chinese writes too that are, in every other
/// word, the traditional form of another, which the table leaves out:
/// 乾 of 干, 著 of 着, 藉 of 借, 夥 of 伙.
const TWO_WAYS: [(char, char); 4] = [('乾', '干'), ('著', '着'), ('藉', '借'), ('夥', '伙')];

/// The words those characters are themselves in, in simplified Chinese,
/// and as traditional Chinese writes them: there they stay. A closed set -
/// names and written words - where the words they are the other in are
/// not (戴著, 握著, 乾淨 ...), so it is the one listed.
const KEPT: &[&str] = &[
    "乾隆", "乾坤", "乾元", "乾卦", "乾陵", "乾清", "乾县", "乾縣", "乾嘉", "著作", "著名", "著称",
    "著稱", "著述", "著书", "著書", "著录", "著錄", "著者", "显著", "顯著", "名著", "原著", "巨著",
    "论著", "論著", "编著", "編著", "昭著", "卓著", "土著", "遗著", "遺著", "合著", "专著", "專著",
    "拙著", "新著", "译著", "譯著", "狼藉", "慰藉", "蕴藉", "蘊藉", "枕藉", "夥颐", "夥頤",
];
/// `text` with each traditional character the table knows as its
/// simplified one, and each of [`TWO_WAYS`] as simplified but in the
/// words it is itself in ([`KEPT`]); everything else as it was. One
/// character for one.
pub fn simplified(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    (0..chars.len())
        .map(|at| {
            let c = chars[at];
            match TWO_WAYS.iter().find(|(two, _)| *two == c) {
                Some((_, other)) if !kept_at(&chars, at) => *other,
                Some(_) => c,
                None => simple(c),
            }
        })
        .collect()
}

/// Whether the character at `at` of `chars` is in one of the words of
/// [`KEPT`] there.
fn kept_at(chars: &[char], at: usize) -> bool {
    KEPT.iter().any(|word| {
        let word: Vec<char> = word.chars().collect();
        word.iter()
            .enumerate()
            .filter(|(_, c)| **c == chars[at])
            .any(|(place, _)| {
                at.checked_sub(place)
                    .and_then(|from| chars.get(from..from + word.len()))
                    .is_some_and(|there| there == word.as_slice())
            })
    })
}

/// The words of Chinese heard as it is written: in simplified characters
/// ([`simplified`]) unless asked for in `traditional` ones, and with its
/// punctuation in full width ([`punctuate`]). Read as one text, so a word
/// of [`KEPT`] whisper heard as two is found; one character for one, so
/// each word keeps its own characters and its times.
pub(crate) fn as_written(words: &mut [Word], traditional: bool) {
    let joined: String = words.iter().map(|word| word.text.as_str()).collect();
    let written = if traditional {
        joined
    } else {
        simplified(&joined)
    };
    let mut written = punctuate(&written, None)
        .chars()
        .collect::<Vec<char>>()
        .into_iter();
    for word in words {
        let count = word.text.chars().count();
        word.text = written.by_ref().take(count).collect();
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
        as_written(&mut words, false);
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["开始", "创业", "，", "2018", ","]);
        // Asked for in traditional characters: they stay, the commas widen.
        let mut words = vec![word("開始"), word("創業,"), word("團隊")];
        as_written(&mut words, true);
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["開始", "創業，", "團隊"]);
    }

    /// A character simplified Chinese writes too is left as it is, and
    /// written as simplified only in the words it is traditional in -
    /// whisper's two words of one of them too.
    #[test]
    fn a_character_simplified_writes_too_is_simplified_only_in_its_words() {
        assert_eq!(
            simplified("乾隆 乾坤 著作 显著 狼藉 俱乐部 姊妹 摔跤 大阪 哪吒"),
            "乾隆 乾坤 著作 显著 狼藉 俱乐部 姊妹 摔跤 大阪 哪吒"
        );
        assert_eq!(
            simplified("房間很乾淨，我們接著說，隨著時間，這是藉口，他是我的夥伴。"),
            "房间很干净，我们接着说，随着时间，这是借口，他是我的伙伴。"
        );
        assert_eq!(simplified("顯著的著作"), "显著的著作");
        assert_eq!(
            simplified("他戴著帽子，握著手，把衣服晒乾。"),
            "他戴着帽子，握着手，把衣服晒干。"
        );
        assert_eq!(simplified("名著原著土著，慰藉"), "名著原著土著，慰藉");
        let word = |text: &str| Word {
            start: 0.0,
            end: 0.1,
            text: text.to_owned(),
            confidence: 1.0,
            keyword: false,
        };
        let mut words = vec![word("我"), word("看"), word("著"), word("他")];
        as_written(&mut words, false);
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["我", "看", "着", "他"]);
    }

    /// Each kept word holds one of the characters written two ways.
    #[test]
    fn every_kept_word_holds_a_character_written_two_ways() {
        for word in KEPT {
            assert!(
                word.chars()
                    .any(|c| TWO_WAYS.iter().any(|(two, _)| *two == c)),
                "{word}"
            );
            assert!(
                TWO_WAYS.iter().all(|(two, _)| simple(*two) == *two),
                "not in the table"
            );
        }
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
