// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Edits made of where people speak: the pauses of a clip's speech taken
//! out, and a clip's sound turned down while others speak over it.
//!
//! Where the speech is comes from outside, a voice detector run over the
//! file, as spans of the file's own time ([`Speech`]); these edits lay it
//! on the timeline through each clip's time map, a drawn speed's too.
//! What each would do is worked out by a function of its own
//! ([`pause_cuts`], [`duck_keys`]), so a caller can say what an edit is
//! about to do - "12 pauses, 18 s" - from the very numbers it then does.

use std::collections::BTreeSet;

use crate::id::TypedId;
use crate::model::{Content, Ease, Item, ItemId, Key, LaneId, LinkKind, MediaId, MediaKind, Model};
use crate::time::{Snap, TICKS_PER_SECOND, Tick, TickDur};

use super::heard::{content_of, map_of, shown, timeline_at};
use super::place::lanes;
use super::{CommandError, Ed, MIN_LEN, refuse};

/// Where in a file someone speaks: spans of its source ticks, start
/// before end, in any order and overlapping as they please.
pub type Speech = Vec<(Tick, Tick)>;

/// A gap between two stretches of speech shorter than this, beside the
/// two fades either side of it, keeps a ducked sound down: music that
/// comes up between two words and goes down again pumps, and is worse
/// to hear than music that waits for the speaker to finish.
const STAY_DOWN: f64 = 0.5;

/// The speech inside `low..high`, in ticks, sorted and with overlaps
/// joined.
fn inside(speech: &[(Tick, Tick)], low: f64, high: f64) -> Vec<(f64, f64)> {
    let mut spans: Vec<(f64, f64)> = speech
        .iter()
        .map(|(a, b)| (a.get() as f64, b.get() as f64))
        .map(|(a, b)| (a.max(low), b.min(high)))
        .filter(|(a, b)| b > a)
        .collect();
    spans.sort_by(|x, y| x.0.total_cmp(&y.0));
    joined(spans, 0.0)
}

/// `spans` with `holes` taken out of them; both sorted and apart.
fn without(spans: &[(f64, f64)], holes: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut out = Vec::with_capacity(spans.len());
    for &(a, b) in spans {
        let mut from = a;
        for &(x, y) in holes.iter().filter(|(x, y)| *x < b && *y > a) {
            if x > from {
                out.push((from, x));
            }
            from = from.max(y);
        }
        if b > from {
            out.push((from, b));
        }
    }
    out
}

/// `spans`, sorted, with any two less than `gap` apart made one.
fn joined(spans: Vec<(f64, f64)>, gap: f64) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(spans.len());
    for (a, b) in spans {
        match out.last_mut() {
            Some(last) if a - last.1 < gap || a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// Where a clip's sound comes from: what to hear for its speech.
#[derive(Clone, PartialEq, Debug)]
pub struct Sounded {
    /// The file.
    pub media: MediaId,
    /// Its path.
    pub path: String,
    /// Which of its sound streams, by index; the first when none.
    pub stream: Option<u32>,
    /// The seconds of the file the clip's window shows, earlier first.
    pub from: f64,
    /// Where that ends.
    pub to: f64,
}

/// What `clip` plays sound from: `None` for one that cuts no file, or a
/// file with no sound.
pub fn sounded(m: &Model, clip: ItemId) -> Option<Sounded> {
    let item = m.items.get(clip)?;
    let Content::Media(cut) = &item.content else {
        return None;
    };
    let media = m.media.get(cut.media)?;
    if !media.has_sound && media.kind != MediaKind::Audio {
        return None;
    }
    let (low, high) = shown(item)?;
    let tps = TICKS_PER_SECOND as f64;
    Some(Sounded {
        media: cut.media,
        path: media.path.clone(),
        stream: cut.stream,
        from: (low / tps).max(0.0),
        to: high / tps,
    })
}

/// The clips that may speak over `clip`: every other clip of its
/// timeline with sound that plays while it does, on a lane that is heard
/// and not muted itself. `None` when there is no such clip as `clip`.
pub fn speakers_over(m: &Model, clip: ItemId) -> Option<Vec<ItemId>> {
    let item = m.items.get(clip)?;
    let sequence = m.lanes.get(item.lane)?.sequence;
    let end = item.end()?;
    Some(
        m.items
            .iter()
            .filter(|(id, other)| {
                *id != clip
                    && !other.sound.muted
                    && other.start < end
                    && other.end().is_some_and(|other_end| other_end > item.start)
                    && m.lanes
                        .get(other.lane)
                        .is_some_and(|lane| lane.sequence == sequence && !lane.muted)
                    && sounded(m, *id).is_some()
            })
            .map(|(id, _)| id)
            .collect(),
    )
}

/// The timeline tick at which `clip` plays source tick `s`.
fn on_timeline(clip: &Item, s: f64) -> Option<f64> {
    let at = timeline_at(clip, content_of(map_of(clip)?, s)?);
    at.is_finite().then_some(at)
}

/// The frame grid of the sequence a lane is in, snapping `t` to it.
fn snapped(m: &Model, lane: LaneId, t: f64) -> Tick {
    let tick = Tick::new(t.round() as i64);
    m.lanes
        .get(lane)
        .and_then(|lane| m.sequences.get(lane.sequence))
        .and_then(|sequence| sequence.frame.rate.snap(tick, Snap::Nearest))
        .unwrap_or(tick)
}

/// The stretches of the timeline [`Command::RemovePauses`](super::Command)
/// takes out of `clip`, earliest first: each silence of its speech longer
/// than `longest` cut down to `keep` either side of the words, the one
/// before the first word and the one after the last to `keep` beside
/// them. A filler is cut however short, with the silence either side of
/// it down to `keep`: it is not speech, and the pause it fills goes with
/// it. A stretch of speech a filler is the most of is all filler, since a
/// recogniser times one a little short of its sound. Each cut lies on the frame grid; one that would leave a piece of
/// the clip shorter than [`MIN_LEN`] is widened over it.
///
/// `speech` and `fillers` are spans of the clip's file. Refused for a
/// clip that cuts no file, or one in which `speech` has no one speaking.
pub fn pause_cuts(
    m: &Model,
    clip: ItemId,
    speech: &[(Tick, Tick)],
    fillers: &[(Tick, Tick)],
    longest: TickDur,
    keep: TickDur,
) -> Result<Vec<(Tick, Tick)>, CommandError> {
    let item = m.items.get(clip).ok_or(CommandError::Gone {
        what: "clip",
        id: clip.any(),
    })?;
    let (Some((low, high)), Some(end)) = (shown(item), item.end()) else {
        return refuse("Only a video or a sound has pauses to take out.");
    };
    let spans = inside(speech, low, high);
    // A stretch of speech the fillers take the most of is all filler: a
    // recogniser times "嗯" a little short of the sound it is, and what it
    // leaves of it is a sliver of hum, not a word.
    let mut filled = inside(fillers, low, high);
    for (a, b) in &spans {
        let covered: f64 = filled
            .iter()
            .map(|(x, y)| (y.min(*b) - x.max(*a)).max(0.0))
            .sum();
        if covered * 2.0 > b - a {
            filled.push((*a, *b));
        }
    }
    filled.sort_by(|x, y| x.0.total_cmp(&y.0));
    let fillers = joined(filled, 0.0);
    let spans = without(&spans, &fillers);
    if spans.is_empty() {
        return refuse("No one is heard speaking in this clip.");
    }
    let (longest, keep) = (longest.get().max(0) as f64, keep.get().max(0) as f64);
    // The silences, in the file's time: before the first words, between
    // each two, after the last; each with the fillers in it.
    let mut gaps: Vec<(f64, f64, bool, bool)> = Vec::with_capacity(spans.len() + 1);
    let mut at = low;
    for (a, b) in &spans {
        gaps.push((at, *a, at == low, false));
        at = *b;
    }
    gaps.push((at, high, false, true));
    let mut silences: Vec<(f64, f64)> = Vec::new();
    for (a, b, first, last) in gaps {
        if b <= a {
            continue;
        }
        let filled: Vec<&(f64, f64)> = fillers.iter().filter(|(x, y)| *x < b && *y > a).collect();
        // What is left of the silence beside the words either side: none
        // at the clip's own edges.
        let (before, after) = match (filled.first(), filled.last()) {
            (Some((x, _)), Some((_, y))) => ((x - a).clamp(0.0, keep), (b - y).clamp(0.0, keep)),
            _ if b - a > longest => (keep, keep),
            _ => continue,
        };
        let from = if first { a } else { a + before };
        let to = if last { b } else { b - after };
        if to > from {
            silences.push((from, to));
        }
    }
    let (start, end) = (item.start.get(), end.get());
    let mut cuts: Vec<(i64, i64)> = Vec::new();
    for (a, b) in silences {
        let (Some(x), Some(y)) = (on_timeline(item, a), on_timeline(item, b)) else {
            continue;
        };
        let (x, y) = (x.min(y), x.max(y));
        let mut from = snapped(m, item.lane, x).get().max(start);
        let mut to = snapped(m, item.lane, y).get().min(end);
        if from - start < MIN_LEN.get() {
            from = start;
        }
        if end - to < MIN_LEN.get() {
            to = end;
        }
        if to <= from || (from == start && to == end) {
            continue;
        }
        match cuts.last_mut() {
            Some(last) if from - last.1 < MIN_LEN.get() => last.1 = last.1.max(to),
            _ => cuts.push((from, to)),
        }
    }
    Ok(cuts
        .into_iter()
        .filter(|(from, to)| !(*from == start && *to == end))
        .map(|(from, to)| (Tick::new(from), Tick::new(to)))
        .collect())
}

/// The volume keys [`Command::DuckClip`](super::Command) gives `clip`,
/// as content ticks and gains, in order: its own level, `level` times it
/// wherever one of `voices` speaks over it, reached over `fade` before
/// the words and left over `fade` after them. Each voice is a clip and
/// where in its file it is speech, which goes on the timeline where that
/// clip plays it. Speech with too short a gap between to come up and go
/// down again ([`STAY_DOWN`]) keeps the sound down throughout.
///
/// Refused for a clip with no sound, and when none of the voices speaks
/// while it plays.
pub fn duck_keys(
    m: &Model,
    clip: ItemId,
    voices: &[(ItemId, Speech)],
    level: f64,
    fade: TickDur,
) -> Result<Vec<(Tick, f64)>, CommandError> {
    let item = m.items.get(clip).ok_or(CommandError::Gone {
        what: "clip",
        id: clip.any(),
    })?;
    if !matches!(item.content, Content::Media(_)) {
        return refuse("Only a video or a sound can be turned down under speech.");
    }
    let (start, Some(end)) = (item.start.get() as f64, item.end()) else {
        return refuse("Only a video or a sound can be turned down under speech.");
    };
    let end = end.get() as f64;
    let mut heard: Vec<(f64, f64)> = Vec::new();
    for (voice, speech) in voices {
        if *voice == clip {
            continue;
        }
        let Some(voice) = m.items.get(*voice) else {
            continue;
        };
        let (Some((low, high)), Some(voice_end)) = (shown(voice), voice.end()) else {
            continue;
        };
        let (from, to) = (voice.start.get() as f64, voice_end.get() as f64);
        for (a, b) in inside(speech, low, high) {
            let (Some(x), Some(y)) = (on_timeline(voice, a), on_timeline(voice, b)) else {
                continue;
            };
            let (x, y) = (x.min(y).max(from), x.max(y).min(to));
            if y > x {
                heard.push((x, y));
            }
        }
    }
    heard.sort_by(|a, b| a.0.total_cmp(&b.0));
    let fade = fade.get().max(0) as f64;
    let heard: Vec<(f64, f64)> = joined(heard, 2.0 * fade + STAY_DOWN * TICKS_PER_SECOND as f64)
        .into_iter()
        .map(|(a, b)| (a.max(start), b.min(end)))
        .filter(|(a, b)| b > a)
        .collect();
    if heard.is_empty() {
        return refuse("No one speaks while this clip plays.");
    }
    let base = item.sound.volume.value.max(0.0);
    let down = base * level.clamp(0.0, 1.0);
    let mut keys: Vec<(f64, f64)> = Vec::new();
    for (a, b) in heard {
        if a - fade > start {
            keys.push((a - fade, base));
            keys.push((a, down));
        } else {
            keys.push((start, down));
        }
        if b + fade < end {
            keys.push((b, down));
            keys.push((b + fade, base));
        } else {
            keys.push((end, down));
        }
    }
    let offset = item.offset.get() as f64;
    let mut out: Vec<(Tick, f64)> = Vec::with_capacity(keys.len());
    for (t, gain) in keys {
        let at = Tick::new((offset + (t - start)).round() as i64);
        match out.last_mut() {
            Some(last) if (at - last.0).get() <= super::HAIR.get() => *last = (at, gain),
            _ => out.push((at, gain)),
        }
    }
    Ok(out)
}

impl Ed<'_> {
    /// `removePauses`: [`pause_cuts`] taken out of the clip, and out of
    /// the sound detached from it (or the picture it was detached from),
    /// each cut closing up its lane - and, on a timeline whose lanes
    /// follow its main lane, every lane - behind it. Captions heard in
    /// the clip go with the words they say. Answers with how many pauses
    /// it cut, and selects what is left of the clip.
    pub(crate) fn remove_pauses(
        &mut self,
        clip: ItemId,
        speech: &[(Tick, Tick)],
        fillers: &[(Tick, Tick)],
        longest: TickDur,
        keep: TickDur,
    ) -> Result<(), CommandError> {
        let cuts = pause_cuts(self.d, clip, speech, fillers, longest, keep)?;
        let item = self.item(clip)?;
        let sequence = self.sequence_of(item.lane)?;
        // The clip and what is tied to it, either way.
        let mut family: Vec<ItemId> = vec![clip];
        if let Some(link) = &item.link
            && link.kind == LinkKind::SoundOf
            && self.d.items.contains(link.to)
        {
            family.push(link.to);
        }
        for id in family.clone() {
            family.extend(self.d.items.index().tied_to(id).filter(|id| *id != clip));
        }
        family.sort();
        family.dedup();
        let all = lanes(self.d, sequence);
        let mut moving: BTreeSet<LaneId> = family
            .iter()
            .filter_map(|id| self.d.items.get(*id).map(|item| item.lane))
            .collect();
        let linked = self.d.sequences.get(sequence).is_some_and(|s| s.linkage);
        if linked && all.first().is_some_and(|main| moving.contains(main)) {
            moving.extend(all.iter().copied());
        }
        // Captions are laid again where their clips now play them, after
        // the edit; moved here as well, they would read as moved by hand.
        let heard: Vec<ItemId> = all
            .iter()
            .flat_map(|lane| self.d.items.index().on_lane(*lane).collect::<Vec<_>>())
            .map(|(id, _, _)| id)
            .filter(|id| self.d.items.get(*id).is_some_and(|i| i.heard.is_some()))
            .collect();
        // Latest first, so each cut finds the earlier ones where they were.
        for (from, to) in cuts.iter().rev() {
            let mut gone = Vec::new();
            for id in family.clone() {
                let Some(piece) = self.d.items.get(id).cloned() else {
                    continue;
                };
                let Some(piece_end) = piece.end() else {
                    continue;
                };
                if piece_end <= *from || piece.start >= *to {
                    continue;
                }
                if let Some(tail) = self.split_one(id, *to, TickDur::ZERO)? {
                    family.push(tail);
                }
                let middle = match self.split_one(id, *from, TickDur::ZERO)? {
                    Some(middle) => middle,
                    None => id,
                };
                gone.push(middle);
            }
            for id in &gone {
                self.take_out(*id)?;
            }
            family.retain(|id| !gone.contains(id));
            let by = *from - *to;
            for lane in &moving {
                self.shift_lane(*lane, *to, by, &heard)?;
            }
        }
        self.sweep_transitions(sequence)?;
        let mut left: Vec<(Tick, ItemId)> = family
            .iter()
            .filter_map(|id| {
                let piece = self.d.items.get(*id)?;
                (piece.lane == item.lane).then_some((piece.start, *id))
            })
            .collect();
        left.sort();
        self.out.selection = Some(left.into_iter().map(|(_, id)| id).take(1).collect());
        self.out.count = Some(cuts.len());
        Ok(())
    }

    /// `duckClip`: the clip's volume keys made [`duck_keys`]: down
    /// wherever someone speaks over it, its own level everywhere else.
    /// Any keys it had are replaced.
    pub(crate) fn duck_clip(
        &mut self,
        clip: ItemId,
        voices: &[(ItemId, Speech)],
        level: f64,
        fade: TickDur,
    ) -> Result<(), CommandError> {
        if !level.is_finite() {
            return refuse("A number in that edit is not a number.");
        }
        let keys = duck_keys(self.d, clip, voices, level, fade)?;
        self.out.count = Some(keys.len());
        self.update(clip, |item| {
            item.sound.volume.keys = keys
                .into_iter()
                .map(|(at, value)| Key {
                    at,
                    value,
                    ease: Ease::LINEAR,
                })
                .collect();
        })
    }
}
