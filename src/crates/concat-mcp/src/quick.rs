// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Quick cut: a whole cut made on this computer from a sentence, in a
//! second or two, with no AI.
//!
//! The sentence is read for a handful of settings ([`Settings`]) by plain
//! matching of words, in English and Chinese ([`understand`]): how long,
//! how fast the shots change, which frame, on the beat or not, which look,
//! music or none, a title, which files. A request after a quick cut starts
//! from that cut's settings, so "faster" and "make it 20 seconds" are
//! understood; what it cannot do - captions, a voice, transitions - is
//! named back, for an agent to do instead.
//!
//! The cut ([`cut`]) is laid by the same tools an agent uses, through any
//! backend - the window's, where every step shows with the cut's own
//! cursor - on a timeline of its own, so the one the person had is left as
//! it was: the bin's footage taken in turn, a stretch of each; cut on the
//! song's beats (every other beat when fast, a bar when steady, two when
//! calm) or at a steady length without one; stills pushed in slowly; the
//! song under it all, faded at the end; a blurred fill where the frame's
//! shape leaves room; the look over everything, and the title first.

use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend::Backend;
use crate::tools::{Context, Outcome, Toolbox};

/// How fast the shots change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pace {
    /// Two bars a shot, or 4 s.
    Calm,
    /// A bar a shot, or 2.5 s.
    #[default]
    Steady,
    /// Two beats a shot, or 1.2 s.
    Fast,
}

impl Pace {
    fn faster(self) -> Pace {
        match self {
            Pace::Calm => Pace::Steady,
            Pace::Steady | Pace::Fast => Pace::Fast,
        }
    }

    fn slower(self) -> Pace {
        match self {
            Pace::Fast => Pace::Steady,
            Pace::Steady | Pace::Calm => Pace::Calm,
        }
    }

    /// A shot's length without a song to cut to.
    fn steady_seconds(self) -> f64 {
        match self {
            Pace::Fast => 1.2,
            Pace::Steady => 2.5,
            Pace::Calm => 4.0,
        }
    }

    /// The beats a shot lasts, at a tempo near 120.
    fn beats(self) -> usize {
        match self {
            Pace::Fast => 2,
            Pace::Steady => 4,
            Pace::Calm => 8,
        }
    }
}

/// The frame's shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    /// The timeline's own.
    #[default]
    Keep,
    /// 9:16, for phones.
    Vertical,
    /// 16:9.
    Horizontal,
    /// 1:1.
    Square,
}

impl Shape {
    fn size(self) -> Option<(u32, u32)> {
        match self {
            Shape::Keep => None,
            Shape::Vertical => Some((1080, 1920)),
            Shape::Horizontal => Some((1920, 1080)),
            Shape::Square => Some((1080, 1080)),
        }
    }
}

/// What a quick cut is made to.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// How long; the song's length, up to a minute, or 30 s without one.
    pub seconds: Option<f64>,
    /// How fast the shots change.
    pub pace: Pace,
    /// The frame's shape.
    pub shape: Shape,
    /// Cut on the song's beats. None is yes whenever there is a song.
    pub beat: Option<bool>,
    /// A filter package over the whole cut, by id.
    pub look: Option<String>,
    /// No song under it, though the bin has one.
    pub no_music: bool,
    /// Words over the first seconds.
    pub title: Option<String>,
    /// Only these files, by name as the bin has them.
    pub only: Vec<String>,
    /// Not these files.
    pub skip: Vec<String>,
}

/// What a sentence was read as.
#[derive(Clone, Debug, PartialEq)]
pub struct Understood {
    /// The settings it asks for, over the ones it was read against.
    pub settings: Settings,
    /// Something in it was understood. A sentence of nothing it knows is
    /// better sent to an agent than answered with a cut it did not ask
    /// for.
    pub heard: bool,
    /// What it asks for that a quick cut cannot do, in its own words.
    pub cannot: Vec<String>,
}

/// Words that ask for a cut and nothing in particular: "make a video".
const GENERIC: &[&str] = &[
    "剪",
    "做一个",
    "做个",
    "生成",
    "成片",
    "视频",
    "片子",
    "短片",
    "cut",
    "edit",
    "make",
    "video",
    "montage",
    "reel",
    "highlight",
];

/// What a quick cut does not do, and the words that ask for it.
const CANNOT: &[&[&str]] = &[
    &["字幕", "subtitle", "caption"],
    &["配音", "旁白", "解说", "voiceover", "voice-over", "narrat"],
    &["音效", "sound effect", "sfx", "whoosh"],
    &["转场", "transition"],
    &["贴纸", "表情包", "sticker", "emoji"],
    &["慢动作", "慢放", "slow motion", "slow-mo", "slowmo"],
    &[
        "加速",
        "倍速",
        "快进",
        "延时",
        "speed up",
        "timelapse",
        "time-lapse",
    ],
    &["抠图", "去背", "绿幕", "cutout", "green screen"],
    &["防抖", "stabili"],
    &["笑脸", "微笑", "笑容", "人脸", "smiling", "smile", "faces"],
    &[
        "最好的",
        "精彩",
        "高光",
        "best part",
        "best moment",
        "best shot",
    ],
];

const FASTER: &[&str] = &[
    "再快",
    "更快",
    "快一点",
    "快点",
    "快一些",
    "faster",
    "quicker",
];
const FAST: &[&str] = &[
    "快节奏",
    "节奏快",
    "节奏感",
    "快切",
    "动感",
    "紧凑",
    "燃",
    "fast",
    "punchy",
    "energetic",
    "upbeat",
    "snappy",
    "quick cuts",
];
const SLOWER: &[&str] = &["再慢", "更慢", "慢一点", "慢点", "慢一些", "slower"];
const CALM: &[&str] = &[
    "慢节奏",
    "节奏慢",
    "舒缓",
    "安静",
    "抒情",
    "温柔",
    "悠闲",
    "慢慢",
    "calm",
    "slow",
    "relaxed",
    "gentle",
    "chill",
    "mellow",
];
const VERTICAL: &[&str] = &[
    "竖",
    "直式",
    "直屏",
    "9:16",
    "vertical",
    "portrait",
    "抖音",
    "快手",
    "视频号",
    "小红书",
    "reels",
    "tiktok",
    "shorts",
];
const HORIZONTAL: &[&str] = &[
    "横",
    "16:9",
    "horizontal",
    "landscape",
    "widescreen",
    "youtube",
    "b站",
    "哔哩",
];
const SQUARE: &[&str] = &["正方", "方形", "方版", "1:1", "square"];
const NO_BEAT: &[&str] = &[
    "不卡点",
    "不用卡点",
    "不要卡点",
    "别卡点",
    "no beat",
    "not on the beat",
    "off the beat",
];
const BEAT: &[&str] = &[
    "卡点",
    "踩点",
    "节拍",
    "跟着音乐",
    "跟着节奏",
    "合拍",
    "on the beat",
    "to the beat",
    "beat",
];
const NO_MUSIC: &[&str] = &[
    "不要音乐",
    "去掉音乐",
    "删掉音乐",
    "关掉音乐",
    "无音乐",
    "没有音乐",
    "不配乐",
    "不要配乐",
    "静音",
    "no music",
    "without music",
    "remove the music",
    "mute",
    "silent",
];
const MUSIC: &[&str] = &[
    "加音乐",
    "配乐",
    "配上音乐",
    "加上音乐",
    "要音乐",
    "with music",
    "add music",
];
const SHORTER: &[&str] = &["再短", "短一点", "短一些", "更短", "shorter"];
const LONGER: &[&str] = &["再长", "长一点", "长一些", "更长", "longer"];
const NO_LOOK: &[&str] = &[
    "去掉滤镜",
    "不要滤镜",
    "去掉调色",
    "不要调色",
    "原色",
    "no filter",
    "no look",
    "no grade",
    "remove the filter",
];
const NO_TITLE: &[&str] = &[
    "去掉标题",
    "不要标题",
    "删掉标题",
    "no title",
    "remove the title",
];
const ONLY: &[&str] = &["只用", "只要", "仅用", "只放", "only", "just"];
const SKIP: &[&str] = &[
    "不要",
    "去掉",
    "除了",
    "别用",
    "不用",
    "删掉",
    "without",
    "except",
    "skip",
    "leave out",
];

/// The looks a sentence can name, and the filter each is.
const LOOKS: &[(&[&str], &str)] = &[
    (
        &[
            "黑白",
            "b&w",
            "black and white",
            "black & white",
            "monochrome",
            "mono",
        ],
        "concat.mono",
    ),
    (
        &["暖色", "暖调", "温暖", "暖", "warm", "golden"],
        "concat.golden-hour",
    ),
    (
        &[
            "冷色",
            "冷调",
            "冷",
            "cool tone",
            "cool look",
            "cold",
            "blue tone",
        ],
        "concat.cool",
    ),
    (
        &["复古", "怀旧", "老照片", "vintage", "retro"],
        "concat.retro-70s",
    ),
    (&["胶片", "film look", "filmic", "analog"], "concat.film"),
    (
        &["电影感", "电影", "大片", "cinematic"],
        "concat.teal-orange",
    ),
    (
        &["清新", "鲜艳", "明亮", "fresh", "vivid", "bright"],
        "concat.fresh",
    ),
    (&["梦幻", "dreamy", "dream"], "concat.dreamy"),
    (&["赛博", "霓虹", "cyberpunk", "neon"], "concat.cyberpunk"),
    (&["美食", "food"], "concat.delicious"),
    (&["暗黑", "忧郁", "moody", "noir"], "concat.moody"),
    (&["录像带", "vhs"], "concat.vhs"),
    (&["自然", "natural"], "concat.natural"),
];

/// Reads `text` for a quick cut's settings, over `before` - the last cut's,
/// or the defaults. `names` are the bin's files, for "only" and "not".
pub fn understand(text: &str, before: &Settings, names: &[String]) -> Understood {
    let original = text.trim();
    let mut lower = original.to_lowercase().replace('：', ":");
    let mut settings = before.clone();
    let mut heard = false;

    // The title first, so its words are read for nothing else.
    if contains(&lower, NO_TITLE) {
        settings.title = None;
        heard = true;
    } else if let Some((title, rest)) = title_in(original, &lower) {
        settings.title = Some(title);
        lower = rest;
        heard = true;
    }

    // Then what it cannot do, taken out of the way: "slow motion" is not
    // a calm pace, "sound effects" not music.
    let mut cannot = Vec::new();
    for words in CANNOT {
        for word in *words {
            if lower.contains(word) {
                cannot.push(said(original, word));
                lower = lower.replace(word, " ");
                break;
            }
        }
    }

    // Files named, picked or left out.
    for name in names {
        let stem = stem(name).to_lowercase();
        if stem.chars().count() < 2 {
            continue;
        }
        let Some(at) = lower.find(&stem) else {
            continue;
        };
        let before_it: String = lower[..at]
            .chars()
            .rev()
            .take(12)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        // The nearer of "only" and "not" before the name is the one that
        // says which: "不要音乐，只用 beach" picks beach.
        let nearest = |words: &[&str]| words.iter().filter_map(|word| before_it.rfind(word)).max();
        let (skip_at, only_at) = (nearest(SKIP), nearest(ONLY));
        if skip_at.is_some() && skip_at >= only_at {
            settings.skip.push(name.clone());
            settings.only.retain(|kept| kept != name);
        } else if only_at.is_some() || contains(&lower, ONLY) {
            if !settings.only.contains(name) {
                settings.only.push(name.clone());
            }
            settings.skip.retain(|left| left != name);
        } else {
            continue;
        }
        lower = lower.replacen(&stem, " ", 1);
        heard = true;
    }

    if let Some(seconds) = seconds_in(&lower) {
        settings.seconds = Some(seconds);
        heard = true;
    } else if contains(&lower, SHORTER) {
        settings.seconds = Some((before.seconds.unwrap_or(30.0) * 0.75).round().max(3.0));
        heard = true;
    } else if contains(&lower, LONGER) {
        settings.seconds = Some((before.seconds.unwrap_or(30.0) * 1.33).round());
        heard = true;
    }

    if contains(&lower, FASTER) {
        settings.pace = before.pace.faster();
        heard = true;
    } else if contains(&lower, SLOWER) {
        settings.pace = before.pace.slower();
        heard = true;
    } else if contains(&lower, FAST) {
        settings.pace = Pace::Fast;
        heard = true;
    } else if contains(&lower, CALM) {
        settings.pace = Pace::Calm;
        heard = true;
    }

    if contains(&lower, SQUARE) {
        settings.shape = Shape::Square;
        heard = true;
    } else if contains(&lower, VERTICAL) {
        settings.shape = Shape::Vertical;
        heard = true;
    } else if contains(&lower, HORIZONTAL) {
        settings.shape = Shape::Horizontal;
        heard = true;
    }

    if contains(&lower, NO_BEAT) {
        settings.beat = Some(false);
        heard = true;
    } else if contains(&lower, BEAT) {
        settings.beat = Some(true);
        heard = true;
    }

    if contains(&lower, NO_MUSIC) {
        settings.no_music = true;
        heard = true;
    } else if contains(&lower, MUSIC) {
        settings.no_music = false;
        heard = true;
    }

    if contains(&lower, NO_LOOK) {
        settings.look = None;
        heard = true;
    } else if let Some((_, id)) = LOOKS.iter().find(|(words, _)| contains(&lower, words)) {
        settings.look = Some((*id).to_owned());
        heard = true;
    }

    // "Make a video" asks for a cut, though it names nothing - unless all
    // it does name is what a quick cut cannot do: "给视频加字幕".
    heard |= cannot.is_empty() && contains(&lower, GENERIC);
    Understood {
        settings,
        heard,
        cannot,
    }
}

fn contains(text: &str, words: &[&str]) -> bool {
    words.iter().any(|word| text.contains(word))
}

/// `word` as `original` has it, to the end of the word it starts:
/// "Captions" for "caption".
fn said(original: &str, word: &str) -> String {
    let folded = original.to_lowercase();
    if folded.len() == original.len()
        && let Some(at) = folded.find(word)
    {
        let mut end = at + word.len();
        while original
            .as_bytes()
            .get(end)
            .is_some_and(u8::is_ascii_alphabetic)
        {
            end += 1;
        }
        if let Some(said) = original.get(at..end) {
            return said.to_owned();
        }
    }
    word.to_owned()
}

fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// A title in `original`: quoted after "标题"/"title", or what follows
/// "标题：" / "title:" to the end of the clause. With what is left of
/// `lower` once it is taken out.
fn title_in(original: &str, lower: &str) -> Option<(String, String)> {
    // Found in `original` folded, whose offsets are its own: `lower` has
    // had its full-width colons narrowed.
    let folded = original.to_lowercase();
    if folded.len() != original.len() {
        return None;
    }
    let at = ["标题", "片头", "title"]
        .iter()
        .filter_map(|word| folded.find(word).map(|at| (at, word.len())))
        .min()?;
    let after = &original.get(at.0 + at.1..)?;
    // Quoted: the first pair of quotes after the word.
    for (open, close) in [
        ('“', '”'),
        ('「', '」'),
        ('『', '』'),
        ('"', '"'),
        ('‘', '’'),
        ('\'', '\''),
    ] {
        if let Some(start) = after.find(open) {
            let inner = &after[start + open.len_utf8()..];
            if let Some(end) = inner.find(close) {
                let title = inner[..end].trim().to_owned();
                if !title.is_empty() {
                    let rest = lower.replacen(&title.to_lowercase(), " ", 1);
                    return Some((title, rest));
                }
            }
        }
    }
    // "标题：..." / "标题是..." / "title: ...", to the clause's end.
    let after = after.trim_start();
    let after = after
        .strip_prefix(':')
        .or_else(|| after.strip_prefix('：'))
        .or_else(|| after.strip_prefix('是'))
        .or_else(|| after.strip_prefix("用"))
        .or_else(|| after.strip_prefix("写"))
        .or_else(|| after.strip_prefix(" is "))?;
    let title: String = after
        .chars()
        .take_while(|c| !matches!(c, '，' | ',' | '。' | '；' | ';' | '\n' | '!' | '！'))
        .collect();
    let title = title.trim().to_owned();
    if title.is_empty() {
        return None;
    }
    let rest = lower.replacen(&title.to_lowercase(), " ", 1);
    Some((title, rest))
}

/// A length in `text`: "30 秒", "30s", "1分30秒", "一分半", "半分钟",
/// "2 minutes". Numbers only count with a unit after them, so "9:16" or
/// "1080" is never a length.
fn seconds_in(text: &str) -> Option<f64> {
    let text = arabic(text)
        .replace("半分钟", "30秒")
        .replace("分半", "分30秒")
        .replace("分钟", "分");
    let chars: Vec<char> = text.chars().collect();
    let mut total = 0.0;
    let mut found = false;
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
            i += 1;
        }
        let number: f64 = chars[start..i].iter().collect::<String>().parse().ok()?;
        let mut j = i;
        while j < chars.len() && chars[j] == ' ' {
            j += 1;
        }
        let unit: String = chars[j..chars.len().min(j + 7)].iter().collect();
        let scale = if unit.starts_with('秒') || unit.starts_with("sec") || unit.starts_with('″')
        {
            Some(1.0)
        } else if unit.starts_with('分') || unit.starts_with("min") {
            Some(60.0)
        } else if unit.starts_with('s') && !unit[1..].starts_with(|c: char| c.is_ascii_alphabetic())
        {
            Some(1.0)
        } else {
            None
        };
        if let Some(scale) = scale {
            total += number * scale;
            found = true;
        }
    }
    (found && total >= 1.0).then_some(total.min(600.0))
}

/// `text` with its Chinese numbers in Arabic digits: "三十秒" is "30秒".
fn arabic(text: &str) -> String {
    let digit = |c: char| match c {
        '零' => Some(0),
        '一' => Some(1),
        '二' | '两' => Some(2),
        '三' => Some(3),
        '四' => Some(4),
        '五' => Some(5),
        '六' => Some(6),
        '七' => Some(7),
        '八' => Some(8),
        '九' => Some(9),
        _ => None,
    };
    let numeral = |c: char| digit(c).is_some() || c == '十' || c == '百';
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if !numeral(chars[i]) {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && numeral(chars[i]) {
            i += 1;
        }
        // A number only before a unit of time: "一个" stays as it is.
        let next = chars.get(i).copied();
        if !matches!(next, Some('秒' | '分')) {
            out.extend(&chars[start..i]);
            continue;
        }
        let mut value = 0u32;
        let mut current = 0u32;
        for &c in &chars[start..i] {
            match c {
                '十' => {
                    value += current.max(1) * 10;
                    current = 0;
                }
                '百' => {
                    value += current.max(1) * 100;
                    current = 0;
                }
                c => current = digit(c).unwrap_or(0),
            }
        }
        out.push_str(&(value + current).to_string());
    }
    out
}

/// A song's beats, as `media_beats` gives them.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Beats {
    /// Beats a minute.
    pub tempo: Option<f64>,
    /// Every beat, in seconds of the song.
    pub beats: Vec<f64>,
    /// The beats that start a bar.
    pub downbeats: Vec<f64>,
}

/// The shortest shot: one shorter is folded into the one before it.
const SHORTEST: f64 = 0.4;

/// Where the cuts fall, from 0 to `total` inclusive: on a song's beats
/// when there are any, every [`Pace::beats`] of them (scaled so a shot is
/// about as long whatever the tempo); at a steady length otherwise.
pub fn cut_points(total: f64, beats: Option<&Beats>, pace: Pace) -> Vec<f64> {
    let mut points = vec![0.0];
    match beats.filter(|beats| beats.beats.len() >= 4) {
        Some(beats) => {
            let tempo = beats.tempo.unwrap_or(120.0).clamp(40.0, 240.0);
            // A shot of `pace.beats()` at 120, so a fast song takes more
            // beats to the shot and a slow one fewer.
            let per = ((pace.beats() as f64) * tempo / 120.0).round().max(1.0) as usize;
            for beat in beats.beats.iter().skip(per).step_by(per) {
                if *beat < total - SHORTEST {
                    points.push(*beat);
                }
            }
        }
        None => {
            let step = pace.steady_seconds();
            let mut at = step;
            while at < total - SHORTEST {
                points.push(at);
                at += step;
            }
        }
    }
    points.push(total);
    // Folds the too-short shots: a beat a hair after 0, or before the end.
    let mut kept: Vec<f64> = Vec::with_capacity(points.len());
    for point in points {
        match kept.last() {
            Some(last) if point - last < SHORTEST && point < total => {}
            Some(last) if point - last < SHORTEST => {
                kept.pop();
                kept.push(point);
            }
            _ => kept.push(point),
        }
    }
    if kept.len() < 2 {
        kept = vec![0.0, total];
    }
    kept
}

/// A file in the bin a shot can be cut from.
#[derive(Clone, Debug, PartialEq)]
pub struct Footage {
    /// Its id in the bin.
    pub id: String,
    /// Its name in the bin.
    pub name: String,
    /// A still, which can be any length.
    pub still: bool,
    /// How long a video is.
    pub seconds: f64,
    /// Width over height.
    pub aspect: f64,
}

/// One shot of the cut.
#[derive(Clone, Debug, PartialEq)]
pub enum Shot {
    /// A stretch of a video, in its own seconds.
    Range {
        /// The video, by id.
        media: String,
        /// Where the stretch starts in it.
        from: f64,
        /// Where it ends.
        to: f64,
    },
    /// A still, for `seconds`.
    Still {
        /// The picture, by id.
        media: String,
        /// How long it shows.
        seconds: f64,
    },
}

impl Shot {
    /// How long the shot is.
    pub fn seconds(&self) -> f64 {
        match self {
            Shot::Range { from, to, .. } => to - from,
            Shot::Still { seconds, .. } => *seconds,
        }
    }
}

/// The shots for cuts of `lengths`, the footage taken in turn. A video
/// gives each of its turns a different stretch, spread through its middle
/// (its first and last tenth left out, where a take starts and stops); a
/// video too short for a shot is passed over for the next.
pub fn shots(footage: &[Footage], lengths: &[f64]) -> Vec<Shot> {
    if footage.is_empty() {
        return Vec::new();
    }
    let turns = lengths.len().div_ceil(footage.len()).max(1);
    let mut used = vec![0usize; footage.len()];
    let mut next = 0usize;
    let mut out = Vec::with_capacity(lengths.len());
    for &length in lengths {
        // The next file that can give this shot, in turn.
        let pick = (0..footage.len())
            .map(|step| (next + step) % footage.len())
            .find(|&i| footage[i].still || footage[i].seconds >= length + 0.05);
        let Some(i) = pick else {
            // Nothing is long enough: the longest video, whole.
            let longest = footage
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.seconds.total_cmp(&b.1.seconds))
                .map_or(0, |(i, _)| i);
            out.push(Shot::Range {
                media: footage[longest].id.clone(),
                from: 0.0,
                to: footage[longest].seconds.min(length),
            });
            next = (longest + 1) % footage.len();
            continue;
        };
        let file = &footage[i];
        if file.still {
            out.push(Shot::Still {
                media: file.id.clone(),
                seconds: length,
            });
        } else {
            let head = file.seconds * 0.1;
            let room = (file.seconds * 0.9 - head - length).max(0.0);
            let from = if room > 0.0 {
                head + room * (used[i] % turns) as f64 / turns.max(2).saturating_sub(1) as f64
            } else {
                ((file.seconds - length) / 2.0).max(0.0)
            };
            let from = from.min(file.seconds - length).max(0.0);
            out.push(Shot::Range {
                media: file.id.clone(),
                from: round3(from),
                to: round3(from + length),
            });
        }
        used[i] += 1;
        next = (i + 1) % footage.len();
    }
    out
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// What a quick cut made, for the person to be told.
#[derive(Clone, Debug, PartialEq)]
pub struct Made {
    /// The new timeline, by id ...
    pub timeline: String,
    /// ... and by name.
    pub name: String,
    /// How long the cut is.
    pub seconds: f64,
    /// How many shots it has.
    pub shots: usize,
    /// The song under it, by name.
    pub song: Option<String>,
    /// Its shots change on the song's beats.
    pub on_beat: bool,
    /// The frame it was made to.
    pub shape: Shape,
    /// The look over it, by its package's name.
    pub look: Option<String>,
    /// Its title.
    pub title: Option<String>,
}

/// Runs one tool and gives back its result as JSON, or the sentence it was
/// refused with.
fn call(
    toolbox: &Toolbox,
    backend: &mut dyn Backend,
    name: &str,
    arguments: Value,
) -> Result<Value, String> {
    let cancelled = AtomicBool::new(false);
    let context = Context {
        backend,
        cancelled: &cancelled,
        progress: None,
    };
    match toolbox.call(name, arguments, context) {
        Some(Outcome {
            is_error: false,
            structured,
            content,
        }) => Ok(structured.unwrap_or_else(|| {
            content
                .first()
                .and_then(|block| block["text"].as_str())
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or(Value::Null)
        })),
        Some(outcome) => Err(outcome
            .content
            .first()
            .and_then(|block| block["text"].as_str())
            .unwrap_or("refused")
            .to_owned()),
        None => Err(format!("there is no {name} tool")),
    }
}

fn edit(
    toolbox: &Toolbox,
    backend: &mut dyn Backend,
    path: &str,
    command: Value,
) -> Result<Value, String> {
    call(
        toolbox,
        backend,
        "edit_apply",
        json!({ "path": path, "command": command }),
    )
}

/// The id of the first clip an edit made.
fn made_clip(reply: &Value) -> Result<(String, f64), String> {
    let clip = reply["created"]
        .as_array()
        .and_then(|clips| clips.first())
        .or_else(|| {
            reply["timeline"]["clips"]
                .as_array()
                .and_then(|clips| clips.iter().find(|clip| clip["id"] == reply["createdId"]))
        })
        .ok_or("the edit made no clip")?;
    let id = clip["id"].as_str().ok_or("a clip with no id")?.to_owned();
    Ok((id, clip["duration"].as_f64().unwrap_or(0.0)))
}

/// A song in the bin.
#[derive(Clone, Debug, PartialEq)]
pub struct Song {
    /// Its id in the bin.
    pub id: String,
    /// Its name in the bin.
    pub name: String,
    /// Its file, for its beats.
    pub file: String,
    /// How long it is.
    pub seconds: f64,
}

/// The footage and songs in the bin of a project summary, as a quick cut
/// takes them.
pub fn bin(summary: &Value) -> (Vec<Footage>, Vec<Song>) {
    let mut footage = Vec::new();
    let mut songs = Vec::new();
    for media in summary["media"].as_array().into_iter().flatten() {
        let id = media["id"].as_str().unwrap_or_default().to_owned();
        let name = media["name"].as_str().unwrap_or_default().to_owned();
        let seconds = media["duration"].as_f64().unwrap_or(0.0);
        let width = media["width"].as_f64().unwrap_or(0.0);
        let height = media["height"].as_f64().unwrap_or(0.0);
        let aspect = if height > 0.0 {
            width / height
        } else {
            16.0 / 9.0
        };
        match media["kind"].as_str() {
            Some("video") => footage.push(Footage {
                id,
                name,
                still: false,
                seconds,
                aspect,
            }),
            Some("image") => footage.push(Footage {
                id,
                name,
                still: true,
                seconds,
                aspect,
            }),
            Some("audio") => songs.push(Song {
                id,
                name,
                file: media["path"].as_str().unwrap_or_default().to_owned(),
                seconds,
            }),
            _ => {}
        }
    }
    (footage, songs)
}

/// The files' names in a project summary's bin.
pub fn names(summary: &Value) -> Vec<String> {
    summary["media"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|media| media["name"].as_str().map(str::to_owned))
        .collect()
}

/// A frame rate as the API takes it.
fn rate(fps: f64) -> (i64, i64) {
    for (num, den) in [(24000, 1001), (30000, 1001), (60000, 1001)] {
        if (fps - num as f64 / den as f64).abs() < 0.01 {
            return (num, den);
        }
    }
    (fps.round().max(1.0) as i64, 1)
}

/// Makes a quick cut of the project at `path` - open already through
/// `backend` - to `settings`, on a new timeline called `name` and a
/// number. `summary` is the project as `project_open` or `timeline_read`
/// gave it.
pub fn cut(
    toolbox: &Toolbox,
    backend: &mut dyn Backend,
    path: &str,
    summary: &Value,
    settings: &Settings,
    name: &str,
) -> Result<Made, String> {
    let (all, songs) = bin(summary);
    let footage: Vec<Footage> = all
        .into_iter()
        .filter(|file| settings.only.is_empty() || settings.only.contains(&file.name))
        .filter(|file| !settings.skip.contains(&file.name))
        .collect();
    if footage.is_empty() {
        return Err(String::from(
            "there is no video or picture in the bin to cut",
        ));
    }
    let song = (!settings.no_music)
        .then(|| songs.first().cloned())
        .flatten();
    let beats: Option<Beats> = match (&song, settings.beat) {
        (Some(_), Some(false)) | (None, _) => None,
        (Some(song), _) => call(
            toolbox,
            backend,
            "media_beats",
            json!({ "path": path, "file": song.file }),
        )
        .ok()
        .and_then(|heard| serde_json::from_value(heard).ok()),
    };
    let total = settings.seconds.unwrap_or_else(|| match &song {
        Some(song) if song.seconds >= 3.0 => song.seconds.min(60.0),
        _ => 30.0,
    });
    let points = cut_points(total, beats.as_ref(), settings.pace);
    let lengths: Vec<f64> = points.windows(2).map(|pair| pair[1] - pair[0]).collect();
    let shots = shots(&footage, &lengths);

    // A timeline of its own, named after the ones before it.
    let made = edit(toolbox, backend, path, json!({ "op": "addTimeline" }))?;
    let timeline = made["createdId"]
        .as_str()
        .or_else(|| made["timeline"]["id"].as_str())
        .ok_or("the new timeline has no id")?
        .to_owned();
    let tracks: Vec<String> = made["timeline"]["tracks"]
        .as_array()
        .map(|tracks| {
            tracks
                .iter()
                .filter_map(|track| track["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let [top, _, music_lane, picture_lane] = tracks.as_slice() else {
        return Err(String::from(
            "the new timeline does not have its four lanes",
        ));
    };
    let (top, music_lane, picture_lane) = (top.clone(), music_lane.clone(), picture_lane.clone());
    let earlier = summary["timelines"].as_array().map_or(0, |timelines| {
        timelines
            .iter()
            .filter(|timeline| {
                timeline["name"]
                    .as_str()
                    .is_some_and(|known| known.starts_with(name))
            })
            .count()
    });
    let title = format!("{name} {}", earlier + 1);
    edit(
        toolbox,
        backend,
        path,
        json!({ "op": "renameTimeline", "timelineId": timeline, "name": title }),
    )?;

    // The frame.
    let width = made["project"]["width"].as_f64().unwrap_or(1920.0);
    let height = made["project"]["height"].as_f64().unwrap_or(1080.0);
    let (width, height) = settings
        .shape
        .size()
        .map_or((width, height), |(w, h)| (f64::from(w), f64::from(h)));
    if settings.shape != Shape::Keep {
        let (num, den) = rate(made["project"]["fps"].as_f64().unwrap_or(30.0));
        edit(
            toolbox,
            backend,
            path,
            json!({ "op": "setTimelineVideo", "timelineId": timeline,
                    "video": { "width": width as u32, "height": height as u32,
                               "rateNum": num, "rateDen": den } }),
        )?;
    }
    // Footage of another shape than the frame's is filled around with
    // itself, blurred, rather than with black bars.
    let frame = width / height.max(1.0);
    if footage
        .iter()
        .any(|file| (file.aspect - frame).abs() / frame > 0.05)
    {
        edit(
            toolbox,
            backend,
            path,
            json!({ "op": "setTimelineBackground", "timelineId": timeline,
                    "background": { "kind": "blur", "amount": 0.6 } }),
        )?;
    }

    // The shots, a run of video stretches at a time.
    let mut run: Vec<Value> = Vec::new();
    let mut run_start = 0.0;
    let flush = |run: &mut Vec<Value>,
                 start: f64,
                 backend: &mut dyn Backend|
     -> Result<(), String> {
        if run.is_empty() {
            return Ok(());
        }
        edit(
            toolbox,
            backend,
            path,
            json!({ "op": "addClipRanges", "ranges": run, "start": start, "trackId": picture_lane }),
        )?;
        run.clear();
        Ok(())
    };
    for (shot, start) in shots.iter().zip(&points) {
        match shot {
            Shot::Range { media, from, to } => {
                if run.is_empty() {
                    run_start = *start;
                }
                run.push(json!({ "mediaId": media, "from": from, "to": to }));
            }
            Shot::Still { media, seconds } => {
                flush(&mut run, run_start, backend)?;
                let placed = edit(
                    toolbox,
                    backend,
                    path,
                    json!({ "op": "addClip", "mediaId": media, "trackId": picture_lane, "start": start }),
                )?;
                let (clip, length) = made_clip(&placed)?;
                if (length - seconds).abs() > 0.01 {
                    edit(
                        toolbox,
                        backend,
                        path,
                        json!({ "op": "trimClip", "clipId": clip, "edge": "end", "delta": seconds - length }),
                    )?;
                }
                // A still pushed in slowly, so it is not a slide.
                for (key, scale) in [(0.0, 1.0), (1.0, 1.12)] {
                    edit(
                        toolbox,
                        backend,
                        path,
                        json!({ "op": "setClipKey", "clipId": clip, "property": "scale", "at": key, "value": scale }),
                    )?;
                }
            }
        }
    }
    flush(&mut run, run_start, backend)?;

    // The song under it, cut at the end and faded out.
    if let Some(song) = &song {
        let placed = edit(
            toolbox,
            backend,
            path,
            json!({ "op": "addClip", "mediaId": song.id, "trackId": music_lane, "start": 0.0 }),
        )?;
        let (clip, length) = made_clip(&placed)?;
        let length = if length > 0.0 { length } else { song.seconds };
        if length > total + 0.01 {
            edit(
                toolbox,
                backend,
                path,
                json!({ "op": "trimClip", "clipId": clip, "edge": "end", "delta": total - length }),
            )?;
        }
        edit(
            toolbox,
            backend,
            path,
            json!({ "op": "updateClip", "clipId": clip,
                    "patch": { "fadeOut": (total / 4.0).min(1.5) } }),
        )?;
    }

    // The look over everything, and the title over its first seconds.
    let look = match &settings.look {
        Some(look) => {
            edit(
                toolbox,
                backend,
                path,
                json!({ "op": "addLayerClip", "start": 0.0, "effectId": look,
                        "name": look_name(look), "duration": total, "trackId": top }),
            )?;
            Some(look_name(look))
        }
        None => None,
    };
    if let Some(words) = &settings.title {
        edit(
            toolbox,
            backend,
            path,
            json!({ "op": "addTextClip", "start": 0.0, "duration": total.min(3.0), "above": true,
                    "offsetY": -0.22,
                    "style": { "content": words, "fontSize": 0.07, "fontWeight": 800 } }),
        )?;
    }

    Ok(Made {
        timeline,
        name: title,
        seconds: total,
        shots: shots.len(),
        song: song.map(|song| song.name),
        on_beat: beats.is_some(),
        shape: settings.shape,
        look,
        title: settings.title.clone(),
    })
}

/// `quick_cut`: reads `request` over `previous` - the settings an earlier
/// quick cut was made to - and makes the cut, when there is anything to
/// make. Gives back what it made, the settings it made it to (for the
/// next request to change), and what it was asked for and cannot do.
pub fn run(
    toolbox: &Toolbox,
    backend: &mut dyn Backend,
    path: &str,
    request: &str,
    previous: Option<Settings>,
    name: &str,
) -> Result<Value, String> {
    let summary = call(toolbox, backend, "timeline_read", json!({ "path": path }))?;
    let understood = understand(request, &previous.unwrap_or_default(), &names(&summary));
    if !understood.heard {
        return Ok(json!({
            "made": false,
            "cannot": understood.cannot,
            "settings": understood.settings,
        }));
    }
    let made = cut(toolbox, backend, path, &summary, &understood.settings, name)?;
    Ok(json!({
        "made": true,
        "timeline": { "id": made.timeline, "name": made.name },
        "seconds": made.seconds,
        "shots": made.shots,
        "song": made.song,
        "onBeat": made.on_beat,
        "shape": made.shape,
        "look": made.look,
        "title": made.title,
        "cannot": understood.cannot,
        "settings": understood.settings,
    }))
}

/// A look's package as people call it: "concat.golden-hour" is "Golden Hour".
fn look_name(id: &str) -> String {
    id.trim_start_matches("concat.")
        .split('-')
        .map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Understood {
        understand(text, &Settings::default(), &[])
    }

    #[test]
    fn a_chinese_brief_is_read_for_its_settings() {
        let heard = read("剪成 30 秒竖版，快节奏，跟着音乐卡点，加黑白滤镜");
        assert!(heard.heard);
        assert!(heard.cannot.is_empty(), "{:?}", heard.cannot);
        let s = heard.settings;
        assert_eq!(s.seconds, Some(30.0));
        assert_eq!(s.shape, Shape::Vertical);
        assert_eq!(s.pace, Pace::Fast);
        assert_eq!(s.beat, Some(true));
        assert_eq!(s.look.as_deref(), Some("concat.mono"));
    }

    #[test]
    fn an_english_brief_is_read_too() {
        let s = read("Make a 45 second square video, calm, warm look, no music").settings;
        assert_eq!(s.seconds, Some(45.0));
        assert_eq!(s.shape, Shape::Square);
        assert_eq!(s.pace, Pace::Calm);
        assert_eq!(s.look.as_deref(), Some("concat.golden-hour"));
        assert!(s.no_music);
    }

    #[test]
    fn lengths_are_read_with_their_units_only() {
        assert_eq!(seconds_in("三十秒"), Some(30.0));
        assert_eq!(seconds_in(&arabic("一分半")), Some(90.0));
        assert_eq!(seconds_in("1分30秒"), Some(90.0));
        assert_eq!(seconds_in("半分钟"), Some(30.0));
        assert_eq!(seconds_in("2 minutes"), Some(120.0));
        assert_eq!(seconds_in("15s"), Some(15.0));
        assert_eq!(seconds_in("四十五秒"), Some(45.0));
        assert_eq!(seconds_in("9:16 的 1080 视频"), None);
        assert_eq!(seconds_in("3 shots"), None);
        assert_eq!(seconds_in("一个视频"), None);
    }

    #[test]
    fn a_follow_up_changes_the_last_cut() {
        let first = read("30秒竖版").settings;
        let faster = understand("再快一点", &first, &[]).settings;
        assert_eq!(faster.pace, Pace::Fast);
        assert_eq!(faster.shape, Shape::Vertical, "kept from the last cut");
        let shorter = understand("短一点", &first, &[]).settings;
        assert_eq!(shorter.seconds, Some(23.0));
        let slower = understand("slower", &faster, &[]).settings;
        assert_eq!(slower.pace, Pace::Steady);
    }

    #[test]
    fn what_it_cannot_do_is_named_and_not_misread() {
        let heard = read("加字幕，再来点慢动作");
        assert!(!heard.heard, "{heard:?}");
        assert_eq!(heard.cannot, ["字幕", "慢动作"]);
        // "slow motion" is not a calm pace.
        assert_eq!(
            read("30 seconds with slow motion").settings.pace,
            Pace::Steady
        );
        // "video" asks for nothing when all it names is what a quick cut
        // cannot do.
        let captions = read("给视频加字幕");
        assert!(
            !captions.heard && captions.cannot == ["字幕"],
            "{captions:?}"
        );
        assert_eq!(read("add Captions to the video").cannot, ["Captions"]);
        // Words that mean something else in English are no look.
        assert_eq!(read("make a film that looks cool").settings.look, None);
        let nothing = read("今天天气怎么样");
        assert!(!nothing.heard && nothing.cannot.is_empty());
        // "no beat" is not "beat".
        assert_eq!(read("不要卡点").settings.beat, Some(false));
        assert!(read("不要音乐").settings.no_music);
    }

    #[test]
    fn a_title_is_taken_whole() {
        let s = read("竖版，标题“美中硅谷商会”，卡点").settings;
        assert_eq!(s.title.as_deref(), Some("美中硅谷商会"));
        assert_eq!(s.shape, Shape::Vertical);
        let s = read("title: Summer Trip, vertical").settings;
        assert_eq!(s.title.as_deref(), Some("Summer Trip"));
        let s = understand("去掉标题", &s, &[]).settings;
        assert_eq!(s.title, None);
    }

    #[test]
    fn files_are_picked_and_left_out_by_name() {
        let names = vec![
            "beach.mp4".to_owned(),
            "dog.mp4".to_owned(),
            "city.jpg".to_owned(),
        ];
        let s = understand("只用 beach 和 dog", &Settings::default(), &names).settings;
        assert_eq!(s.only, ["beach.mp4", "dog.mp4"]);
        let s = understand("不要 city", &Settings::default(), &names).settings;
        assert_eq!(s.skip, ["city.jpg"]);
        assert!(s.only.is_empty());
        let s = understand("不要音乐，只用 beach", &Settings::default(), &names).settings;
        assert_eq!(s.only, ["beach.mp4"]);
        assert!(s.no_music && s.skip.is_empty());
    }

    fn beats(tempo: f64, count: usize) -> Beats {
        let step = 60.0 / tempo;
        Beats {
            tempo: Some(tempo),
            beats: (0..count).map(|i| round3(0.1 + i as f64 * step)).collect(),
            downbeats: Vec::new(),
        }
    }

    #[test]
    fn cuts_fall_on_beats_at_the_pace() {
        let song = beats(120.0, 64);
        let fast = cut_points(10.0, Some(&song), Pace::Fast);
        // Every other beat at 120: a cut a second, on a beat.
        assert_eq!(fast[0], 0.0);
        assert_eq!(*fast.last().unwrap(), 10.0);
        assert!(
            fast[1..fast.len() - 1]
                .iter()
                .all(|cut| song.beats.contains(cut))
        );
        assert!((fast[2] - fast[1] - 1.0).abs() < 1e-9);
        let steady = cut_points(10.0, Some(&song), Pace::Steady);
        assert!((steady[2] - steady[1] - 2.0).abs() < 1e-9);
        // A song twice as fast takes twice the beats to a shot.
        let quick_song = beats(240.0, 128);
        let fast_song = cut_points(10.0, Some(&quick_song), Pace::Fast);
        assert!((fast_song[2] - fast_song[1] - 1.0).abs() < 1e-9);
    }

    #[test]
    fn without_a_song_shots_are_steady_and_none_is_too_short() {
        let points = cut_points(10.0, None, Pace::Steady);
        assert_eq!(points, [0.0, 2.5, 5.0, 7.5, 10.0]);
        let points = cut_points(5.1, None, Pace::Steady);
        assert_eq!(points, [0.0, 2.5, 5.1]);
        let lengths: Vec<f64> = cut_points(7.0, Some(&beats(120.0, 32)), Pace::Calm)
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .collect();
        assert!(
            lengths.iter().all(|length| *length >= SHORTEST),
            "{lengths:?}"
        );
    }

    fn video(id: &str, seconds: f64) -> Footage {
        Footage {
            id: id.into(),
            name: format!("{id}.mp4"),
            still: false,
            seconds,
            aspect: 16.0 / 9.0,
        }
    }

    #[test]
    fn footage_is_taken_in_turn_a_new_stretch_each_time() {
        let footage = vec![video("a", 10.0), video("b", 10.0)];
        let shots = shots(&footage, &[2.0, 2.0, 2.0, 2.0]);
        let media: Vec<&str> = shots
            .iter()
            .map(|shot| match shot {
                Shot::Range { media, .. } | Shot::Still { media, .. } => media.as_str(),
            })
            .collect();
        assert_eq!(media, ["a", "b", "a", "b"]);
        let Shot::Range { from: first, .. } = &shots[0] else {
            panic!()
        };
        let Shot::Range { from: second, .. } = &shots[2] else {
            panic!()
        };
        assert!(
            second > first,
            "a different stretch of a: {first} then {second}"
        );
        for shot in &shots {
            let Shot::Range { from, to, .. } = shot else {
                panic!()
            };
            assert!(*from >= 0.0 && *to <= 10.0 && (to - from - 2.0).abs() < 1e-6);
        }
    }

    #[test]
    fn a_video_too_short_is_passed_over_and_stills_take_any_length() {
        let mut still = video("p", 5.0);
        still.still = true;
        let footage = vec![video("short", 1.0), still];
        let shots = shots(&footage, &[3.0]);
        assert_eq!(
            shots,
            [Shot::Still {
                media: "p".into(),
                seconds: 3.0
            }]
        );
    }

    #[test]
    fn a_look_is_named_as_people_call_it() {
        assert_eq!(look_name("concat.golden-hour"), "Golden Hour");
        assert_eq!(look_name("concat.mono"), "Mono");
    }
}
