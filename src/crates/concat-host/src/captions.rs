// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! What was said in a clip, as captions: the one way words heard become
//! captions, for every caller - the desktop's Captions sheet, the phone app
//! and an agent through the API - so captions look and time the same
//! whoever asked for them.
//!
//! Captions go on a caption lane, laid by one `PlaceCaptions`: one edit
//! however many there are, and one look the lane keeps, so restyling them
//! all is one `SetCaptionLook` rather than an edit to every caption.

use concat_doc::commands::{Command, Cue, played_at};
use concat_doc::model::{
    CaptionLook, Content, Item, ItemId, LaneId, Model, SequenceId, TimedWord, Title, join_words,
    realign_words, whole_words, word_by_word, word_spans,
};
use concat_doc::{Tick, TickLen};

/// Where a caption sits, by the sheet's row: a frame-height fraction from
/// the centre, positive down. Bottom, centre, top.
pub const CAPTION_OFFSETS: [f64; 3] = [0.35, 0.0, -0.35];

/// A caption's cap height by the sheet's row, as a fraction of the frame:
/// small, medium, large.
pub const CAPTION_SIZES: [f64; 3] = [0.04, 0.05, 0.065];

/// The shortest a caption stays up, in seconds: a word on its own is not a
/// flicker.
const SHORTEST: f64 = 0.2;

/// What a trim must leave of a stretch it cuts through for that to be
/// captioned, in seconds - or else half the stretch: less is the tail of
/// a line the cut was not about, and its caption a flicker.
const CUT_KEPT: f64 = 0.5;

/// How heard words are laid into captions: a screen - one caption - is up
/// to `lines` lines, each of up to `chars_per_line` characters and
/// `words_per_line` words, up for `max_seconds` at the most. A word too
/// long for a line has a line to itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// Characters a line holds, about: a Chinese, Japanese or Korean one
    /// counts as two, being as wide.
    pub chars_per_line: u32,
    /// Lines a screen holds.
    pub lines: u32,
    /// Words a line holds, or as many as fit.
    pub words_per_line: Option<u32>,
    /// Seconds a screen stays up at the most, from its first word's start
    /// to its last's end.
    pub max_seconds: f64,
}

impl Layout {
    /// One short line of a few words, read at a glance over the middle of
    /// a phone's screen.
    pub const SHORT: Layout = Layout {
        chars_per_line: 32,
        lines: 1,
        words_per_line: None,
        max_seconds: 3.0,
    };
    /// Two lines of about 42 characters each: what broadcast guidelines
    /// set for a line read at speaking pace.
    pub const TWO_LINES: Layout = Layout {
        chars_per_line: 42,
        lines: 2,
        words_per_line: None,
        max_seconds: 7.0,
    };
    /// A word at a time.
    pub const ONE_WORD: Layout = Layout {
        chars_per_line: 32,
        lines: 1,
        words_per_line: Some(1),
        max_seconds: 3.0,
    };

    /// This layout with what `with` sets in place of its own: characters
    /// a line, lines a screen and words a line, each kept within reason.
    pub fn with(self, with: LayoutChange) -> Layout {
        Layout {
            chars_per_line: with
                .chars_per_line
                .unwrap_or(self.chars_per_line)
                .clamp(1, 200),
            lines: with.lines.unwrap_or(self.lines).clamp(1, 6),
            words_per_line: match with.words_per_line {
                Some(0) => None,
                Some(words) => Some(words.min(50)),
                None => self.words_per_line,
            },
            max_seconds: self.max_seconds,
        }
    }
}

impl Default for Layout {
    fn default() -> Self {
        Layout::SHORT
    }
}

/// Some of a [`Layout`] asked for over a style's own; each field left
/// `None` is the style's. Words a line at zero is as many as fit.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct LayoutChange {
    /// Characters a line.
    pub chars_per_line: Option<u32>,
    /// Lines a screen.
    pub lines: Option<u32>,
    /// Words a line.
    pub words_per_line: Option<u32>,
}

impl LayoutChange {
    /// All of `layout` but its seconds as a change, so a picked layout
    /// lands the same over any style.
    pub fn of(layout: Layout) -> LayoutChange {
        LayoutChange {
            chars_per_line: Some(layout.chars_per_line),
            lines: Some(layout.lines),
            words_per_line: Some(layout.words_per_line.unwrap_or(0)),
        }
    }
}

/// One stretch of speech: when it starts and ends in the clip's own
/// source, in seconds, and its words.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    /// Seconds into the clip's sound.
    pub start: f64,
    /// Seconds into the clip's sound.
    pub end: f64,
    /// What was said.
    pub text: String,
    /// Its words each timed, where the recogniser timed them; empty where
    /// it did not.
    pub words: Vec<HeardWord>,
}

/// One word heard, timed in the clip's own source.
#[derive(Clone, Debug, PartialEq)]
pub struct HeardWord {
    /// Seconds into the clip's sound.
    pub start: f64,
    /// Seconds into the clip's sound.
    pub end: f64,
    /// The word, with the punctuation that follows it.
    pub text: String,
    /// A word that matters more than the rest, drawn in its caption's
    /// keyword look.
    pub keyword: bool,
}

/// How a clip plays what was heard in it: the timeline second of the
/// moment `seconds` into the window of its file that was heard, which
/// starts `source_start` seconds into the file. Through the clip's time
/// map, so a drawn speed times each word at the pace it plays at, not at
/// the clip's average. `None` for an item that cuts no file.
pub fn played_in(clip: &Item, source_start: f64) -> impl Fn(f64) -> Option<f64> + '_ {
    move |seconds| played_at(clip, source_start + seconds)
}

/// The span of the timeline a clip shows: where it starts and ends.
/// What was heard in it outside that span - trimmed away since - is not
/// captioned.
pub fn shown(clip: &Item) -> Option<(Tick, Tick)> {
    Some((clip.start, clip.end()?))
}

/// The cues for what was heard in a clip, each moment of it on the
/// timeline where `at` says the clip plays it (see [`played_in`]): one a
/// stretch, where it was said and never shorter than a word can be
/// read, each word timed from the cue's start. Stretches with no words,
/// or that the clip does not play, are left out. With `shows` (see
/// [`shown`]), only what the clip still shows is captioned: a stretch
/// trimmed away is left out, and one a trim cuts through is held to what
/// is left of it and says only the words it still shows - unless what is
/// left is under half a second and under half the stretch, the tail of
/// a line the cut was not about, which is left out too. A stretch whose
/// text was corrected keeps the times of the words still in it. Each cue
/// is heard in `clip`, when it is named, so it stays with the clip as
/// the clip is edited.
pub fn heard_cues(
    heard: &[Heard],
    clip: Option<ItemId>,
    at: &dyn Fn(f64) -> Option<f64>,
    shows: Option<(Tick, Tick)>,
) -> Vec<Cue> {
    heard
        .iter()
        .filter(|stretch| !stretch.text.trim().is_empty())
        .filter_map(|stretch| {
            let (from, to) = (at(stretch.start)?, at(stretch.end)?);
            // A clip played backwards plays the stretch's end first.
            let (low, high) = (from.min(to), from.max(to));
            let mut start = Tick::from_display_seconds(low.max(0.0))?;
            let mut end = Tick::from_display_seconds(high.max(low + SHORTEST).max(0.0))?;
            if let Some((first, last)) = shows {
                start = start.max(first);
                end = end.min(last);
            }
            let len = TickLen::new(end.get() - start.get())?;
            let text = stretch.text.trim();
            let seconds = concat_doc::TickDur::from(len).display_seconds();
            let said = high - low;
            let cut = seconds + 1e-6 < said;
            if shows.is_some() && cut && seconds < CUT_KEPT && seconds < said / 2.0 {
                return None;
            }
            // Its words the clip shows, timed from the cue's start; past
            // the cue's end too, as the recogniser heard them, but not past
            // the clip's.
            let window =
                shows.map(|(first, last)| (first.display_seconds(), last.display_seconds()));
            let cue_start = start.display_seconds();
            let times: Vec<TimedWord> = timed(stretch, text, at, cue_start, window)
                .into_iter()
                .map(|word| match window {
                    Some((_, last)) => TimedWord {
                        end: word.end.min(last - cue_start).max(word.start),
                        ..word
                    },
                    None => word,
                })
                .collect();
            // Cut through, it says the words the clip still shows: from
            // the first of them to the last, their characters moved with
            // them. A stretch without words says what it says.
            let (words, times) = match (cut, times.first(), times.last()) {
                (true, Some(first), Some(last)) => {
                    let (from, to) = (first.from, last.to);
                    let kept: String = text
                        .chars()
                        .skip(from as usize)
                        .take((to - from) as usize)
                        .collect();
                    let times = times
                        .iter()
                        .map(|word| TimedWord {
                            from: word.from - from,
                            to: word.to - from,
                            ..*word
                        })
                        .collect();
                    (kept, times)
                }
                (true, None, None) if !stretch.words.is_empty() => return None,
                _ => (text.to_owned(), times),
            };
            Some(Cue {
                start,
                len,
                words,
                times,
                heard: clip,
            })
        })
        .collect()
}

/// A stretch's words timed from `cue_start` on the timeline, each moment
/// where `at` plays it, over the characters of `text`: the words as
/// heard, laid end to end as their script is written, moved onto `text`
/// where it was corrected. With a `window` of the timeline, in seconds, only
/// the words the clip shows there: one that ends before it starts, or
/// starts at or after it ends, was trimmed away.
fn timed(
    stretch: &Heard,
    text: &str,
    at: &dyn Fn(f64) -> Option<f64>,
    cue_start: f64,
    window: Option<(f64, f64)>,
) -> Vec<TimedWord> {
    let mut said: Vec<&str> = Vec::with_capacity(stretch.words.len());
    let mut times: Vec<(f64, f64, bool)> = Vec::with_capacity(stretch.words.len());
    for word in &stretch.words {
        let text = word.text.trim();
        if text.is_empty() || !word.start.is_finite() || !word.end.is_finite() {
            continue;
        }
        let (Some(from), Some(to)) = (at(word.start), at(word.end)) else {
            continue;
        };
        said.push(text);
        times.push((from.min(to), from.max(to), word.keyword));
    }
    let (_, spans) = join_words(said.iter().copied());
    // From the cue's start, before it too: a word the clip no longer
    // shows is found in the text like the rest, and left out after.
    let words: Vec<TimedWord> = times
        .into_iter()
        .zip(spans)
        .map(|((start, end, keyword), (from, to))| TimedWord {
            start: start - cue_start,
            end: end - cue_start,
            from,
            to,
            keyword,
        })
        .collect();
    // Each word found where it is in the text first - "go go now" with
    // the first "go" trimmed away keeps the second's place - then those
    // the window no longer shows left out.
    words_onto(&said, &words, text)
        .into_iter()
        .filter(|word| {
            window.is_none_or(|(first, last)| {
                let (first, last) = (first - cue_start, last - cue_start);
                !((word.end <= first && word.start < first) || word.start >= last)
            })
        })
        .map(|word| {
            let start = word.start.max(0.0);
            TimedWord {
                start,
                end: word.end.max(start),
                ..word
            }
        })
        .collect()
}

/// Words heard - `said`, each timed by its `words` entry over the
/// characters of `said` as [`join_words`] writes them - moved onto
/// `text`, a timed word to each of its words (see [`word_spans`]).
/// Where `text` is the words as heard, spaced or not (Chinese and
/// Japanese run their words together), each keeps its times on its own
/// characters; where it was corrected, the words still there keep
/// theirs ([`realign_words`]). A word heard over several of the text's
/// words - "大家好", two words of Chinese - shares its time among them by
/// where in it they are.
pub fn words_onto(said: &[&str], words: &[TimedWord], text: &str) -> Vec<TimedWord> {
    let moved = match words_in_order(said, text) {
        Some(spans) => words
            .iter()
            .zip(spans)
            .map(|(word, (from, to))| TimedWord { from, to, ..*word })
            .collect(),
        None => realign_words(&join_words(said.iter().copied()).0, words, text),
    };
    word_by_word(text, &moved)
}

/// Where each of `words` is in `text`, one after another with nothing
/// but whitespace between: the characters each starts at and ends one
/// past. `None` when the text is not the words as they were heard.
pub fn words_in_order(words: &[&str], text: &str) -> Option<Vec<(u32, u32)>> {
    let chars: Vec<char> = text.chars().collect();
    let mut at = 0usize;
    let mut out = Vec::with_capacity(words.len());
    for word in words {
        while chars.get(at).is_some_and(|c| c.is_whitespace()) {
            at += 1;
        }
        let word: Vec<char> = word.chars().collect();
        if chars.get(at..at + word.len())? != word.as_slice() {
            return None;
        }
        out.push((at as u32, (at + word.len()) as u32));
        at += word.len();
    }
    chars[at..].iter().all(|c| c.is_whitespace()).then_some(out)
}

/// A caption lane's look: the kept look where there is one (family,
/// weight, colours, stroke, shadow, background) at the sheet's size and
/// place, the bundled face otherwise. `look` is (offset from the middle,
/// size).
pub fn caption_look(look: (f64, f64), base: Option<&Title>) -> CaptionLook {
    let (offset_y, font_size) = look;
    let title = match base {
        Some(base) => Title {
            content: String::new(),
            font_size,
            max_width: 0.0,
            max_height: 0.0,
            // Runs are some words' looks, and these are other words.
            runs: Vec::new(),
            words: Vec::new(),
            ..base.clone()
        },
        None => Title {
            content: String::new(),
            font_family: "Hanken Grotesk".to_owned(),
            font_size,
            font_weight: 600.0,
            ..Title::default()
        },
    };
    CaptionLook { title, offset_y }
}

/// `cues` laid on a new caption lane in `look` over `base`, as one edit.
/// None when no cue has words.
pub fn place_captions(cues: Vec<Cue>, look: (f64, f64), base: Option<&Title>) -> Option<Command> {
    let cues: Vec<Cue> = cues
        .into_iter()
        .filter(|cue| !cue.words.trim().is_empty())
        .collect();
    (!cues.is_empty()).then(|| Command::PlaceCaptions {
        lane: None,
        look: caption_look(look, base),
        cues,
    })
}

/// One caption as a caption list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptionRow {
    /// The caption.
    pub id: ItemId,
    /// Its caption lane.
    pub lane: LaneId,
    /// Where it starts on the timeline, in seconds.
    pub start: f64,
    /// Where it ends, in seconds.
    pub end: f64,
    /// What it says.
    pub text: String,
    /// Its words, in order.
    pub words: Vec<CaptionWord>,
    /// The clip it was heard in, which it stays with; none for one placed
    /// by hand, from a script or from a file.
    pub heard_in: Option<ItemId>,
}

/// One word of a caption.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptionWord {
    /// The word.
    pub text: String,
    /// Where on the timeline it starts being said, in seconds, where that
    /// is known.
    pub start: Option<f64>,
    /// Where it has been said.
    pub end: Option<f64>,
    /// Drawn in its caption's keyword look.
    pub keyword: bool,
}

/// Every caption on the caption lanes of a sequence, or of one of them,
/// in time order, lower lane first at one time.
pub fn caption_rows(model: &Model, sequence: SequenceId, lane: Option<LaneId>) -> Vec<CaptionRow> {
    let lanes: Vec<LaneId> = model
        .lanes
        .index()
        .of(sequence)
        .map(|(id, _)| id)
        .filter(|id| lane.is_none_or(|only| only == *id))
        .filter(|id| model.lanes.get(*id).is_some_and(|l| l.captions.is_some()))
        .collect();
    let mut rows = Vec::new();
    for (order, lane) in lanes.iter().enumerate() {
        for (id, _, _) in model.items.index().on_lane(*lane) {
            let Some(item) = model.items.get(id) else {
                continue;
            };
            let Content::Title(title) = &item.content else {
                continue;
            };
            let zero = (item.start.get() - item.offset.get()) as f64 / TICKS as f64;
            // A word each, a caption saved with several timed as one, or
            // with one timed in pieces, too.
            let timed_words = whole_words(&title.content, &title.words);
            let words = word_spans(&title.content)
                .into_iter()
                .map(|(text, from, _)| {
                    let timed = timed_words.iter().find(|w| w.from == from);
                    CaptionWord {
                        text,
                        start: timed.map(|w| zero + w.start),
                        end: timed.map(|w| zero + w.end),
                        keyword: timed.is_some_and(|w| w.keyword),
                    }
                })
                .collect();
            let end = item.end().unwrap_or(item.start);
            rows.push((
                order,
                CaptionRow {
                    id,
                    lane: *lane,
                    start: item.start.display_seconds(),
                    end: end.display_seconds(),
                    text: title.content.clone(),
                    words,
                    heard_in: item.heard.map(|heard| heard.clip),
                },
            ));
        }
    }
    rows.sort_by(|(a, x), (b, y)| x.start.total_cmp(&y.start).then(a.cmp(b)));
    rows.into_iter().map(|(_, row)| row).collect()
}

/// Ticks in a second.
const TICKS: i64 = concat_doc::TICKS_PER_SECOND;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_doc::Doc;
    use concat_doc::model::{Color, Content, LaneId};

    fn heard(start: f64, end: f64, text: &str) -> Heard {
        Heard {
            start,
            end,
            text: text.to_owned(),
            words: Vec::new(),
        }
    }

    fn secs(len: TickLen) -> f64 {
        concat_doc::TickDur::from(len).display_seconds()
    }

    /// A clip at `start` on the timeline playing its window at `speed`.
    fn steady(start: f64, speed: f64) -> impl Fn(f64) -> Option<f64> {
        move |seconds| Some(start + seconds / speed)
    }

    /// On a drawn speed each caption, and each of its words, starts where
    /// the clip plays the moment it was said - not where the clip's
    /// average pace would put it, up to a second off on this curve.
    #[test]
    fn on_a_drawn_speed_each_word_lands_where_the_clip_plays_it() {
        use concat_doc::model::SpeedPoint;
        let mut doc = Doc::new();
        let media = doc.media(crate::test_doc::video("talk.mp4", 10.0));
        let clip = doc.item(Command::AddClipAtFirstFree {
            media,
            start: crate::test_doc::at(2.0),
        });
        let point = |at: f64, speed: f64| SpeedPoint {
            at,
            speed,
            slope: None,
        };
        doc.apply(Command::SetClipSpeedCurve {
            item: clip,
            curve: Some(vec![point(0.0, 0.5), point(0.5, 2.0), point(1.0, 1.0)]),
            ripple: false,
        });
        let item = (**doc.model().items.get(clip).expect("the clip")).clone();
        let Content::Media(cut) = &item.content else {
            panic!("a cut")
        };
        let source_start = cut
            .time
            .source_of(item.offset)
            .expect("its in-point")
            .display_seconds();
        let word = |start: f64, end: f64, text: &str| HeardWord {
            start,
            end,
            text: text.to_owned(),
            keyword: false,
        };
        let said = [
            Heard {
                words: vec![word(1.0, 1.4, "we"), word(1.6, 2.0, "began")],
                ..heard(1.0, 2.0, "we began")
            },
            Heard {
                words: vec![word(4.0, 4.5, "then"), word(5.2, 6.0, "sped")],
                ..heard(4.0, 6.0, "then sped")
            },
            Heard {
                words: vec![word(8.5, 9.0, "and"), word(9.2, 9.8, "stopped")],
                ..heard(8.5, 9.8, "and stopped")
            },
        ];
        let cues = heard_cues(
            &said,
            Some(clip),
            &played_in(&item, source_start),
            shown(&item),
        );
        assert_eq!(cues.len(), 3);
        // The source second the clip shows at a timeline second.
        let shows = |seconds: f64| {
            let content = item.offset + (crate::test_doc::at(seconds) - item.start);
            cut.time
                .source_of(content)
                .expect("in the clip")
                .display_seconds()
                - source_start
        };
        for (cue, stretch) in cues.iter().zip(&said) {
            let start = cue.start.display_seconds();
            assert!(
                (shows(start) - stretch.start).abs() < 0.01,
                "{} starts off the mouth",
                cue.words
            );
            for (timed, heard) in cue.times.iter().zip(&stretch.words) {
                let off = shows(start + timed.start) - heard.start;
                assert!(off.abs() < 0.01, "{:?} is {off} s off", heard.text);
            }
        }
    }

    #[test]
    fn a_stretch_lands_where_it_was_said_at_the_clips_speed() {
        let cues = heard_cues(
            &[heard(2.0, 4.0, " hello "), heard(5.0, 5.05, "hi")],
            None,
            &steady(10.0, 2.0),
            None,
        );
        assert_eq!(cues[0].start.display_seconds(), 11.0);
        assert_eq!(secs(cues[0].len), 1.0);
        assert_eq!(cues[0].words, "hello");
        assert_eq!(cues[1].start.display_seconds(), 12.5);
        assert_eq!(secs(cues[1].len), SHORTEST, "long enough to read");
    }

    /// Words land timed from their caption's start at the clip's speed,
    /// and a corrected word loses its times while the rest keep theirs.
    #[test]
    fn words_are_timed_from_their_caption_at_the_clips_speed() {
        let word = |start: f64, end: f64, text: &str| HeardWord {
            start,
            end,
            text: text.to_owned(),
            keyword: false,
        };
        let stretch = Heard {
            words: vec![
                word(2.0, 2.5, "we"),
                word(3.0, 3.5, "went"),
                word(4.0, 5.0, "home."),
            ],
            ..heard(2.0, 5.0, "we went home.")
        };
        let cues = heard_cues(
            std::slice::from_ref(&stretch),
            None,
            &steady(10.0, 2.0),
            None,
        );
        let times: Vec<(f64, f64, u32, u32)> = cues[0]
            .times
            .iter()
            .map(|w| (w.start, w.end, w.from, w.to))
            .collect();
        assert_eq!(
            times,
            [(0.0, 0.25, 0, 2), (0.5, 0.75, 3, 7), (1.0, 1.5, 8, 13)]
        );
        let corrected = Heard {
            text: "we walked home.".to_owned(),
            ..stretch
        };
        let cues = heard_cues(&[corrected], None, &steady(10.0, 2.0), None);
        let kept: Vec<(u32, u32)> = cues[0].times.iter().map(|w| (w.from, w.to)).collect();
        assert_eq!(kept, [(0, 2), (10, 15)]);
    }

    /// Words heard run together, as Chinese is written, keep their own
    /// times: each on its own characters of the caption, and those still
    /// there after a correction keep theirs.
    #[test]
    fn words_run_together_keep_their_times() {
        let word = |start: f64, end: f64, text: &str| HeardWord {
            start,
            end,
            text: text.to_owned(),
            keyword: false,
        };
        let stretch = Heard {
            words: vec![
                word(1.0, 1.25, "大"),
                word(1.25, 1.5, "家"),
                word(1.5, 2.0, "好"),
            ],
            ..heard(1.0, 2.0, "大家好")
        };
        let spans = |cues: &[Cue]| -> Vec<(f64, f64, u32, u32)> {
            cues[0]
                .times
                .iter()
                .map(|w| (w.start, w.end, w.from, w.to))
                .collect()
        };
        let cues = heard_cues(
            std::slice::from_ref(&stretch),
            None,
            &steady(0.0, 1.0),
            None,
        );
        assert_eq!(cues[0].words, "大家好");
        assert_eq!(
            spans(&cues),
            [(0.0, 0.25, 0, 1), (0.25, 0.5, 1, 2), (0.5, 1.0, 2, 3)]
        );
        // A word of two characters, and one corrected.
        let stretch = Heard {
            words: vec![word(1.0, 1.5, "大家"), word(1.5, 2.0, "好")],
            text: "大家号".to_owned(),
            ..stretch
        };
        let cues = heard_cues(
            std::slice::from_ref(&stretch),
            None,
            &steady(0.0, 1.0),
            None,
        );
        assert_eq!(spans(&cues), [(0.0, 0.5, 0, 2)]);
        // Heard as one word, it is two: "大家" and "好" share its time by
        // their length.
        let stretch = Heard {
            words: vec![word(1.0, 1.75, "大家好")],
            text: "大家好".to_owned(),
            ..stretch
        };
        let cues = heard_cues(&[stretch], None, &steady(0.0, 1.0), None);
        assert_eq!(spans(&cues), [(0.0, 0.5, 0, 2), (0.5, 0.75, 2, 3)]);
    }

    /// Over a clip trimmed to 5.3-7.07 s, what it shows is captioned: a
    /// line it shows whole as it is, one it cuts through held to what is
    /// left of it, and the tail of a line the cut was not about - under
    /// half a second and under half the line - left out.
    #[test]
    fn only_what_the_clip_shows_is_captioned() {
        let shows = Some((
            Tick::from_display_seconds(5.3).unwrap(),
            Tick::from_display_seconds(7.07).unwrap(),
        ));
        let said = [
            heard(3.68, 5.5, "before"),
            heard(5.5, 6.5, "whole"),
            heard(6.5, 8.0, "across"),
            heard(7.0, 7.4, "tail"),
            heard(8.0, 9.0, "after"),
        ];
        let cues = heard_cues(&said, None, &steady(0.0, 1.0), shows);
        let seen: Vec<(&str, f64, f64)> = cues
            .iter()
            .map(|cue| {
                let start = cue.start.display_seconds();
                (cue.words.as_str(), start, start + secs(cue.len))
            })
            .collect();
        assert_eq!(seen, [("whole", 5.5, 6.5), ("across", 6.5, 7.07)]);
        // Cut through between its words, a line says those it still shows.
        let word = |start: f64, end: f64, text: &str| HeardWord {
            start,
            end,
            text: text.to_owned(),
            keyword: false,
        };
        let cut = Heard {
            words: vec![word(4.5, 5.0, "gone"), word(5.5, 6.25, "stays")],
            ..heard(4.5, 6.25, "gone stays")
        };
        let cues = heard_cues(&[cut], None, &steady(0.0, 1.0), shows);
        assert_eq!(cues[0].words, "stays");
        let times: Vec<(f64, f64, u32, u32)> = cues[0]
            .times
            .iter()
            .map(|w| (w.start, w.end, w.from, w.to))
            .collect();
        assert_eq!(times.len(), 1);
        assert_eq!((times[0].2, times[0].3), (0, 5));
        // A word said twice, the first trimmed away: the line says the
        // second where it is, not the first.
        let twice = Heard {
            words: vec![
                word(4.6, 5.0, "go"),
                word(5.5, 5.9, "go"),
                word(6.0, 6.4, "now"),
            ],
            ..heard(4.6, 6.4, "go go now")
        };
        let cues = heard_cues(&[twice], None, &steady(0.0, 1.0), shows);
        assert_eq!(cues[0].words, "go now");
        let kept: Vec<(u32, u32)> = cues[0].times.iter().map(|w| (w.from, w.to)).collect();
        assert_eq!(kept, [(0, 2), (3, 6)]);
        // Inside the clip, a word heard with no length at a line's start
        // and one heard running past its end keep their times.
        let whole = Heard {
            words: vec![
                word(5.5, 5.5, "投"),
                word(5.5, 6.0, "資"),
                word(6.25, 6.75, "了"),
            ],
            ..heard(5.5, 6.5, "投資了")
        };
        let cues = heard_cues(&[whole], None, &steady(0.0, 1.0), shows);
        assert_eq!(cues[0].times.len(), 3, "{:?}", cues[0].times);
        assert!(
            (times[0].0 - 0.2).abs() < 1e-6 && (times[0].1 - 0.95).abs() < 1e-6,
            "{times:?}"
        );
    }

    #[test]
    fn a_stretch_with_no_words_is_left_out() {
        assert!(heard_cues(&[heard(0.0, 1.0, "   ")], None, &steady(0.0, 1.0), None).is_empty());
        assert!(place_captions(Vec::new(), (0.0, 0.05), None).is_none());
    }

    /// Placed captions are one edit on one caption lane, the empty lane on
    /// top and no new one beside it, each a title
    /// in the lane's look with its own words; one change to the look
    /// restyles them all and keeps their words.
    #[test]
    fn captions_are_one_lane_one_edit_and_one_look() {
        let mut doc = Doc::new();
        let lanes = doc.model().lanes.len();
        let cues = heard_cues(
            &[
                heard(0.0, 1.5, "one"),
                heard(1.0, 3.0, "two"),
                heard(4.0, 5.0, "three"),
            ],
            None,
            &steady(0.0, 1.0),
            None,
        );
        let command = place_captions(cues, (CAPTION_OFFSETS[0], CAPTION_SIZES[1]), None)
            .expect("words to place");
        let lane: LaneId = doc
            .apply(command)
            .created
            .expect("the lane")
            .typed()
            .expect("a lane");
        assert_eq!(
            doc.model().lanes.len(),
            lanes,
            "the empty top lane, no new one"
        );
        let on = |doc: &Doc| -> Vec<(String, Color, f64)> {
            doc.model()
                .items
                .index()
                .on_lane(lane)
                .filter_map(|(id, _, _)| doc.model().items.get(id).cloned())
                .map(|item| match &item.content {
                    Content::Title(title) => (
                        title.content.clone(),
                        title.color,
                        item.picture.offset_y.value,
                    ),
                    _ => panic!("a title"),
                })
                .collect()
        };
        let captions = on(&doc);
        assert_eq!(captions.len(), 3);
        assert!(captions.iter().all(|c| c.2 == CAPTION_OFFSETS[0]));
        let mut look = doc
            .model()
            .lanes
            .get(lane)
            .and_then(|lane| lane.captions.clone())
            .expect("a caption lane");
        let gold = Color::rgb(0xff, 0xd6, 0x0a);
        look.title.color = gold;
        look.offset_y = -0.3;
        doc.apply(Command::SetCaptionLook {
            lane,
            look: Some(look),
        });
        assert_eq!(
            on(&doc),
            vec![
                ("one".to_owned(), gold, -0.3),
                ("two".to_owned(), gold, -0.3),
                ("three".to_owned(), gold, -0.3),
            ]
        );
    }
}
