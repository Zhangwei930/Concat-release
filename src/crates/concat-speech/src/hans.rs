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
//! and 干 in 乾淨, 著 is 著 in 著作 and 着 in 看著. Those are written as
//! simplified only in the words they are traditional in ([`PHRASES`]),
//! so text already simplified is left as it is.
//!
//! Asked for in traditional characters ("zh-Hant"), Chinese is heard with
//! the line in traditional characters ([`PROMPT_TRADITIONAL`]) and left in
//! them; its punctuation is full width all the same.

use crate::hans_table::HANS;
use crate::words::{Word, tight};

/// What whisper is told before Chinese speech: "What follows is
/// sentences in Mandarin", in simplified characters and with Chinese
/// punctuation, so it writes the same.
pub(crate) const PROMPT: &str = "以下是普通话的句子。";

/// The same in traditional characters, for Chinese asked for in them.
pub(crate) const PROMPT_TRADITIONAL: &str = "以下是普通話的句子。";

/// Words written as simplified as a whole, before the table: those in
/// which a character simplified Chinese writes too is the traditional
/// form of another (乾淨 is 干净, 看著 is 看着, 藉口 is 借口, 夥伴 is
/// 伙伴). Each is as many characters as it was, so the words keep their
/// times. Longer ones first, so a word is matched whole.
const PHRASES: &[(&str, &str)] = &[
    ("一乾二淨", "一干二净"),
    ("乾瞪眼", "干瞪眼"),
    ("意味著", "意味着"),
    ("乾淨", "干净"),
    ("乾燥", "干燥"),
    ("乾脆", "干脆"),
    ("乾杯", "干杯"),
    ("餅乾", "饼干"),
    ("乾旱", "干旱"),
    ("乾貨", "干货"),
    ("乾枯", "干枯"),
    ("乾涸", "干涸"),
    ("乾糧", "干粮"),
    ("乾果", "干果"),
    ("乾冰", "干冰"),
    ("乾洗", "干洗"),
    ("乾咳", "干咳"),
    ("乾笑", "干笑"),
    ("乾嘛", "干嘛"),
    ("乾媽", "干妈"),
    ("乾爹", "干爹"),
    ("曬乾", "晒干"),
    ("烘乾", "烘干"),
    ("吹乾", "吹干"),
    ("擦乾", "擦干"),
    ("看著", "看着"),
    ("穿著", "穿着"),
    ("接著", "接着"),
    ("跟著", "跟着"),
    ("隨著", "随着"),
    ("睡著", "睡着"),
    ("等著", "等着"),
    ("帶著", "带着"),
    ("拿著", "拿着"),
    ("想著", "想着"),
    ("說著", "说着"),
    ("沿著", "沿着"),
    ("朝著", "朝着"),
    ("為著", "为着"),
    ("對著", "对着"),
    ("向著", "向着"),
    ("有著", "有着"),
    ("試著", "试着"),
    ("活著", "活着"),
    ("坐著", "坐着"),
    ("站著", "站着"),
    ("走著", "走着"),
    ("笑著", "笑着"),
    ("聽著", "听着"),
    ("做著", "做着"),
    ("用著", "用着"),
    ("叫著", "叫着"),
    ("寫著", "写着"),
    ("開著", "开着"),
    ("關著", "关着"),
    ("忙著", "忙着"),
    ("留著", "留着"),
    ("藏著", "藏着"),
    ("沉著", "沉着"),
    ("執著", "执着"),
    ("衣著", "衣着"),
    ("著急", "着急"),
    ("著想", "着想"),
    ("著重", "着重"),
    ("著火", "着火"),
    ("著涼", "着凉"),
    ("著陸", "着陆"),
    ("著手", "着手"),
    ("著迷", "着迷"),
    ("著落", "着落"),
    ("著實", "着实"),
    ("著裝", "着装"),
    ("藉口", "借口"),
    ("憑藉", "凭借"),
    ("藉此", "借此"),
    ("藉由", "借由"),
    ("藉助", "借助"),
    ("藉著", "借着"),
    ("夥伴", "伙伴"),
    ("夥計", "伙计"),
    ("團夥", "团伙"),
    ("合夥", "合伙"),
    ("夥同", "伙同"),
    ("傢夥", "家伙"),
];

/// `text` with each traditional Chinese word of [`PHRASES`], and each
/// traditional character the table knows, as its simplified one;
/// everything else as it was. One character for one.
pub fn simplified(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    'text: while at < chars.len() {
        for (from, to) in PHRASES {
            let word: Vec<char> = from.chars().collect();
            if chars[at..].starts_with(&word) {
                out.push_str(to);
                at += word.len();
                continue 'text;
            }
        }
        out.push(simple(chars[at]));
        at += 1;
    }
    out
}

/// The words of Chinese heard as it is written: in simplified characters
/// ([`simplified`]) unless asked for in `traditional` ones, and with its
/// punctuation in full width ([`punctuate`]). Read as one text, so a word
/// of [`PHRASES`] whisper heard as two is matched; one character for one,
/// so each word keeps its own characters and its times.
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

    /// Every word of the phrases is as many characters simplified, holds
    /// a character the table leaves alone, and comes before any it starts.
    #[test]
    fn the_phrases_keep_their_length_and_longer_ones_come_first() {
        for (at, (from, to)) in PHRASES.iter().enumerate() {
            assert_eq!(from.chars().count(), to.chars().count(), "{from}");
            assert!(
                from.chars()
                    .any(|c| simple(c) == c && "乾著藉夥".contains(c)),
                "{from}"
            );
            for (shorter, _) in &PHRASES[..at] {
                assert!(
                    !from.starts_with(shorter) || shorter == from,
                    "{shorter} before {from}"
                );
            }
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
