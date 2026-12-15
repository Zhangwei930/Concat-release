// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! The agents at work on the project on screen (live mode, #337), drawn as
//! cursors on the lanes: each one's name in a colour of its own, gliding to
//! the clip its last edit touched and outlining it for a moment, with what
//! it did beside its name. A person watching one agent - or several at
//! once, each through its own connection - sees whose hand each edit is
//! and where it fell.
//!
//! An agent says who it is with each call (`concat_api::rpc::Call::agent`);
//! one that says nothing gets no cursor. Where it is is read off the edit
//! itself: the clips that are new or changed after it, the one it named
//! first when it named any, else the one it made, else the latest of them;
//! the place a clip it deleted had; the instant it looked at. So a cursor
//! is never a guess at what the agent meant, only where its edit landed.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use concat_api::{Reply, Request, Response};
use concat_doc::model::{Item, Model as Doc};
use serde_json::Value;

use super::*;

/// How long a cursor stays after its agent's last request. An agent quiet
/// for this long has gone, or gone idle, and its cursor goes with it.
const STAYS: Duration = Duration::from_secs(300);

/// How far into a long clip the cursor points: a clip's middle is off the
/// screen for a song, and the head is where a cut was made.
const INTO_CLIP: f64 = 2.0;

/// The cursors, in the order their agents arrived, so each keeps its place
/// (and its row in the lanes' model) for as long as it stays.
#[derive(Default)]
pub struct Agents {
    cursors: Vec<Cursor>,
}

struct Cursor {
    name: String,
    /// What it did last, as the label says it; empty for nothing to say.
    action: String,
    row: i32,
    seconds: f64,
    /// The clip its last edit touched, for the outline.
    clip: Option<Outline>,
    /// Up by one with each of its edits: the lanes flash the outline and
    /// show the action again on each.
    beat: i32,
    seen: Instant,
}

/// A clip's place on the lanes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Outline {
    pub row: i32,
    pub start: f64,
    pub duration: f64,
}

/// What an agent's request was, read before it runs (which takes it).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Asked {
    /// The i18n key of the word for what it does; empty for a request
    /// that changes nothing.
    action: &'static str,
    /// The clips it names, in its order.
    named: Vec<String>,
    /// An instant it names: a split's, a looked-at frame's.
    time: Option<f64>,
    /// A trim's edge: true for the end.
    trims_end: Option<bool>,
    /// It opens the project, which brings the agent's cursor on.
    opens: bool,
    /// It lets the project go, which takes the cursor off.
    closes: bool,
}

/// The timeline on screen before a request: which one it was, and its
/// clips.
pub(crate) struct Before {
    showing: Option<String>,
    clips: HashMap<String, Item>,
}

impl Asked {
    /// Reads `request`.
    pub(crate) fn of(request: &Request) -> Asked {
        let value = serde_json::to_value(request).unwrap_or(Value::Null);
        let method = value["method"].as_str().unwrap_or_default();
        let mut asked = Asked::default();
        match request {
            Request::EditApply { .. } => {
                let command = &value["command"];
                asked.action = command_action(command);
                named_clips(command, &mut asked.named);
                if command["op"] == "splitClips" {
                    asked.time = command["time"].as_f64();
                }
                if command["op"] == "trimClip" {
                    asked.trims_end = Some(command["edge"] == "end");
                }
            }
            Request::PreviewFrame { time, .. } => {
                asked.action = "common.preview";
                asked.time = Some(*time);
            }
            Request::ProjectOpen { .. } => asked.opens = true,
            Request::ProjectClose { .. } => asked.closes = true,
            _ => {
                asked.action = match method {
                    "edit.undo" => "studio.undo",
                    "edit.redo" => "studio.redo",
                    "media.import" => "mediaPane.import",
                    "captions.place"
                    | "captions.import"
                    | "captions.edit"
                    | "captions.transcribe" => "captions.captions",
                    "export.run" => "common.export",
                    "project.setVideo" | "clips.freeze" | "clips.replace" | "clips.reverse"
                    | "clips.useReversed" | "speech.speak" | "template.save" => "common.adjust",
                    _ => "",
                };
                named_clips(&value, &mut asked.named);
            }
        }
        asked
    }
}

/// The word for an edit command, as an i18n key: the window's own words
/// for the same edits, so a cursor says it in the person's language.
fn command_action(command: &Value) -> &'static str {
    let op = command["op"].as_str().unwrap_or_default();
    if op == "batch" {
        // One word when every step is the same kind; "Edit" for a mix.
        let words: Vec<&'static str> = command["commands"]
            .as_array()
            .map(|steps| steps.iter().map(command_action).collect())
            .unwrap_or_default();
        return match words.split_first() {
            Some((first, rest)) if rest.iter().all(|word| word == first) => first,
            _ => "titleBar.edit",
        };
    }
    match op {
        "addClip" | "addClipAtFirstFree" | "addClipsInSequence" | "addClipRanges"
        | "addShapeClip" | "duplicateClips" | "replaceClipMedia" | "fillSlot" | "freezeFrame"
        | "mergeClips" | "consolidateClips" => "phoneCaptions.place",
        "addTextClip" | "styleTextRange" | "clearTextStyles" => "common.text",
        "placeCaptions" | "setCaptionLook" => "captions.captions",
        "addLayerClip" => "common.effects",
        "addTransitionClip" => "clipInspector.transition",
        "setClipSpeed" | "setClipSpeedCurve" => "common.speed",
        "setClipKey" | "clearClipKey" | "clearClipKeys" | "setEffectKey" | "clearEffectKey"
        | "clearEffectKeys" | "setMaskKey" | "clearMaskKey" | "clearMaskKeys" => {
            "phoneEditor.keyframe"
        }
        "moveClips" | "moveClipsToNewTrack" => "phoneEditor.move",
        "trimClip" => "phoneEditor.trim",
        "splitClips" => "phoneEditor.split",
        "removeClips" | "removeMedia" | "removeTrack" | "removeTimeline" => "common.delete",
        "addMedia" => "mediaPane.import",
        _ => "common.adjust",
    }
}

/// Every clip id `value` names, in order and once each: under a key that
/// names a clip (`clipId`, `clipIds`, a move's `clipId`), at any depth.
fn named_clips(value: &Value, named: &mut Vec<String>) {
    match value {
        Value::Object(fields) => {
            for (key, field) in fields {
                let names_clip = key == "clipId" || key == "clipIds";
                match field {
                    Value::String(id) if names_clip => push_once(named, id),
                    Value::Array(ids) if names_clip => {
                        for id in ids.iter().filter_map(Value::as_str) {
                            push_once(named, id);
                        }
                    }
                    _ => named_clips(field, named),
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| named_clips(item, named)),
        _ => {}
    }
}

fn push_once(list: &mut Vec<String>, id: &str) {
    if !list.iter().any(|held| held == id) {
        list.push(id.to_owned());
    }
}

impl Agents {
    /// The lanes' rows for the cursors still here, dropping those whose
    /// agents have been quiet past [`STAYS`].
    pub(crate) fn rows(&self) -> Vec<AgentCursorData> {
        self.cursors
            .iter()
            .filter(|cursor| cursor.seen.elapsed() < STAYS)
            .map(|cursor| {
                let (color, ink) = colours(&cursor.name);
                let clip = cursor.clip.unwrap_or(Outline {
                    row: cursor.row,
                    start: cursor.seconds,
                    duration: 0.0,
                });
                AgentCursorData {
                    name: cursor.name.as_str().into(),
                    action: cursor.action.as_str().into(),
                    color,
                    ink,
                    row: cursor.row,
                    seconds: cursor.seconds as f32,
                    clip_row: clip.row,
                    clip_start: clip.start as f32,
                    clip_duration: clip.duration as f32,
                    beat: cursor.beat,
                }
            })
            .collect()
    }

    /// The cursor named `name`, made where `start` says when it is new.
    fn cursor(&mut self, name: &str, start: (i32, f64)) -> &mut Cursor {
        self.cursors.retain(|cursor| cursor.seen.elapsed() < STAYS);
        let index = match self.cursors.iter().position(|cursor| cursor.name == name) {
            Some(index) => index,
            None => {
                self.cursors.push(Cursor {
                    name: name.to_owned(),
                    action: String::new(),
                    row: start.0,
                    seconds: start.1,
                    clip: None,
                    beat: 0,
                    seen: Instant::now(),
                });
                self.cursors.len() - 1
            }
        };
        let cursor = &mut self.cursors[index];
        cursor.seen = Instant::now();
        cursor
    }

    /// Takes `name`'s cursor off.
    fn leave(&mut self, name: &str) {
        self.cursors.retain(|cursor| cursor.name != name);
    }
}

impl Before {
    /// The timeline showing in `doc` as it stands, for [`landing`] to
    /// compare with after a request.
    pub(crate) fn of(doc: &Doc) -> Before {
        Before {
            showing: doc_view::showing(doc).map(|id| id.to_string()),
            clips: doc_view::items(doc)
                .into_iter()
                .map(|(id, item)| (id.to_string(), item.clone()))
                .collect(),
        }
    }
}

impl Studio {
    /// The timeline on screen as it stands, for [`Studio::agent_did`] to
    /// compare with after a request.
    pub(crate) fn agent_before(&self) -> Before {
        Before::of(self.doc())
    }

    /// Moves `agent`'s cursor to where `asked` landed, given the timeline
    /// `before` it and what it was answered.
    pub(crate) fn agent_did(
        &mut self,
        agent: &str,
        asked: &Asked,
        before: &Before,
        response: &Response,
    ) {
        if asked.closes {
            self.agents.leave(agent);
            return;
        }
        let worked = matches!(response, Response::Result(_));
        let here = (0, f64::from(self.playhead));
        if asked.opens || !worked || asked.action.is_empty() {
            // On for an open, and kept where it was for a request that
            // changed nothing or was refused: only an edit moves it.
            let _ = self.agents.cursor(agent, here);
            return;
        }
        let created = match response {
            Response::Result(Reply::View(view)) => view.created_id.clone(),
            _ => None,
        };
        let row = self
            .agents
            .cursors
            .iter()
            .find(|cursor| cursor.name == agent)
            .map_or(0, |cursor| cursor.row);
        let landed = landing(self.doc(), asked, before, created.as_deref(), row);
        let action = t(asked.action);
        let cursor = self.agents.cursor(agent, here);
        if let Some((row, seconds, clip)) = landed {
            cursor.row = row;
            cursor.seconds = seconds;
            cursor.clip = clip;
        }
        cursor.action = action;
        cursor.beat = cursor.beat.wrapping_add(1);
    }
}

/// Where an edit landed in `doc`: the row and instant to point at, and the
/// clip to outline; an instant alone stays on `row`, the cursor's own.
/// `None` when nothing on the timeline says.
fn landing(
    doc: &Doc,
    asked: &Asked,
    before: &Before,
    created: Option<&str>,
    row: i32,
) -> Option<(i32, f64, Option<Outline>)> {
    let row_of = |item: &Item| doc_view::row_of(doc, item.lane).map_or(0, |row| row as i32);
    let same_timeline = doc_view::showing(doc).map(|id| id.to_string()) == before.showing;
    let now: Vec<(String, &Item)> = doc_view::items(doc)
        .into_iter()
        .map(|(id, item)| (id.to_string(), item))
        .collect();
    let changed: Vec<(&String, &Item)> = now
        .iter()
        .filter(|(id, item)| !same_timeline || before.clips.get(id) != Some(*item))
        .map(|(id, item)| (id, *item))
        .collect();
    let pick = asked
        .named
        .iter()
        .find_map(|named| changed.iter().find(|(id, _)| *id == named))
        .or_else(|| created.and_then(|made| changed.iter().find(|(id, _)| *id == made)))
        .or_else(|| {
            changed
                .iter()
                .max_by(|a, b| doc_view::start_s(a.1).total_cmp(&doc_view::start_s(b.1)))
        })
        .map(|(_, item)| *item)
        // A request that names a clip it left as it was - one it looked
        // at, or a trim held at its limit - still points there.
        .or_else(|| {
            asked
                .named
                .iter()
                .find_map(|named| now.iter().find(|(id, _)| id == named))
                .map(|(_, item)| *item)
        });
    if let Some(item) = pick {
        let outline = Outline {
            row: row_of(item),
            start: doc_view::start_s(item),
            duration: doc_view::len_s(item),
        };
        return Some((outline.row, point_into(asked, &outline), Some(outline)));
    }
    // Gone: where the first clip it named and deleted was.
    let gone = asked
        .named
        .iter()
        .find_map(|named| before.clips.get(named).filter(|_| same_timeline));
    if let Some(item) = gone {
        return Some((row_of(item), doc_view::start_s(item), None));
    }
    asked.time.map(|time| (row, time, None))
}

/// The instant to point at on `clip` for `asked`: a split's cut, a trimmed
/// edge, or a little way into the clip.
fn point_into(asked: &Asked, clip: &Outline) -> f64 {
    let end = clip.start + clip.duration;
    if let Some(time) = asked.time.filter(|time| (clip.start..=end).contains(time)) {
        return time;
    }
    match asked.trims_end {
        Some(true) => end,
        Some(false) => clip.start,
        None => clip.start + (clip.duration / 2.0).min(INTO_CLIP),
    }
}

/// An agent's colour, and the colour its name is written in on it. The
/// agents people know by name keep theirs; any other is given one of a
/// set by its name, the same each time.
pub(crate) fn colours(name: &str) -> (slint::Color, slint::Color) {
    const KNOWN: [(&str, u32); 8] = [
        ("claude", 0xD97757),
        ("codex", 0x10A37F),
        ("gemini", 0xB14BF4),
        ("antigravity", 0xD4E157),
        ("grok", 0x26A69A),
        ("cursor", 0x4F8CFF),
        ("copilot", 0x8957E5),
        ("windsurf", 0x2EC4B6),
    ];
    const SET: [u32; 8] = [
        0xF59E0B, 0xEF4444, 0x22C55E, 0x3B82F6, 0xEC4899, 0x14B8A6, 0xA855F7, 0xF97316,
    ];
    let lower = name.to_lowercase();
    let rgb = KNOWN
        .iter()
        .find(|(word, _)| lower.contains(word))
        .map(|(_, rgb)| *rgb)
        .unwrap_or_else(|| {
            SET[(concat_host::media::fnv1a(lower.as_bytes()) % SET.len() as u64) as usize]
        });
    let [_, r, g, b] = rgb.to_be_bytes();
    // Dark ink on a light colour, white on the rest: Rec. 709 luma.
    let luma = 0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b);
    let ink = if luma > 150.0 {
        slint::Color::from_rgb_u8(0x14, 0x14, 0x14)
    } else {
        slint::Color::from_rgb_u8(0xFF, 0xFF, 0xFF)
    };
    (slint::Color::from_rgb_u8(r, g, b), ink)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(command: Value) -> Request {
        serde_json::from_value(serde_json::json!({
            "method": "edit.apply",
            "path": "/p",
            "command": command,
        }))
        .expect("a request")
    }

    #[test]
    fn an_edit_is_read_for_its_word_its_clips_and_its_instant() {
        let split = Asked::of(&edit(serde_json::json!({
            "op": "splitClips", "clipIds": ["c2", "c1", "c2"], "time": 3.5,
        })));
        assert_eq!(split.action, "phoneEditor.split");
        assert_eq!(split.named, vec!["c2", "c1"]);
        assert_eq!(split.time, Some(3.5));

        let moved = Asked::of(&edit(serde_json::json!({
            "op": "moveClips",
            "moves": [{ "clipId": "c3", "start": 1.0, "trackId": "t1" }],
        })));
        assert_eq!(moved.action, "phoneEditor.move");
        assert_eq!(moved.named, vec!["c3"]);

        let trim = Asked::of(&edit(serde_json::json!({
            "op": "trimClip", "clipId": "c1", "edge": "end", "delta": -0.5,
        })));
        assert_eq!(trim.trims_end, Some(true));

        let same = Asked::of(&edit(serde_json::json!({
            "op": "batch",
            "commands": [
                { "op": "trimClip", "clipId": "c1", "edge": "start", "delta": 0.5 },
                { "op": "trimClip", "clipId": "c2", "edge": "end", "delta": 0.5 },
            ],
        })));
        assert_eq!(same.action, "phoneEditor.trim");
        let mixed = Asked::of(&edit(serde_json::json!({
            "op": "batch",
            "commands": [
                { "op": "trimClip", "clipId": "c1", "edge": "start", "delta": 0.5 },
                { "op": "splitClips", "clipIds": ["c2"], "time": 2.0 },
            ],
        })));
        assert_eq!(mixed.action, "titleBar.edit");
        assert_eq!(mixed.named, vec!["c1", "c2"]);

        let look = Asked::of(&Request::PreviewFrame {
            path: "/p".into(),
            time: 7.25,
            output: None,
            width: None,
            height: None,
        });
        assert_eq!((look.action, look.time), ("common.preview", Some(7.25)));
        let read = Asked::of(&Request::ProjectGet { path: "/p".into() });
        assert_eq!(read.action, "", "a read moves nothing");
        assert!(Asked::of(&Request::ProjectOpen { path: "/p".into() }).opens);
    }

    #[test]
    fn a_cursor_points_at_the_cut_the_edge_or_a_little_way_in() {
        let clip = Outline {
            row: 1,
            start: 10.0,
            duration: 20.0,
        };
        let split = Asked {
            time: Some(12.5),
            ..Asked::default()
        };
        assert_eq!(point_into(&split, &clip), 12.5);
        let end = Asked {
            trims_end: Some(true),
            ..Asked::default()
        };
        assert_eq!(point_into(&end, &clip), 30.0);
        assert_eq!(point_into(&Asked::default(), &clip), 10.0 + INTO_CLIP);
        let short = Outline {
            duration: 1.0,
            ..clip
        };
        assert_eq!(point_into(&Asked::default(), &short), 10.5);
    }

    /// An edit on a document alone, as the window's session would make
    /// it: where it lands is read off the document after it.
    fn on_the_bench() -> (crate::doc_view::bench::Bench, ItemId, ItemId) {
        use concat_doc::model::MediaKind;
        let mut bench = crate::doc_view::bench::Bench::new();
        let media = bench.add_media("take.mov", MediaKind::Video, 10.0);
        let lane = bench.main_lane();
        let first = bench.add_clip(media, lane, 0.0);
        let second = bench.add_clip(media, lane, 10.0);
        (bench, first, second)
    }

    /// The main lane's row on the panel, counted from the top.
    fn main_row(bench: &crate::doc_view::bench::Bench) -> i32 {
        doc_view::row_of(bench.doc(), bench.main_lane()).expect("on the panel") as i32
    }

    #[test]
    fn a_cursor_goes_to_the_clip_the_edit_named_where_it_now_is() {
        use concat_doc::commands::{ClipMove, Command};
        let (mut bench, first, second) = on_the_bench();
        let before = Before::of(bench.doc());
        bench.apply(&Command::MoveClips {
            moves: vec![ClipMove {
                item: second,
                start: doc_view::tick(25.0),
                lane: None,
            }],
        });
        let asked = Asked {
            action: "phoneEditor.move",
            named: vec![second.to_string()],
            ..Asked::default()
        };
        let main = main_row(&bench);
        let (row, seconds, clip) =
            landing(bench.doc(), &asked, &before, None, 0).expect("it landed");
        let clip = clip.expect("on a clip");
        assert_eq!(
            (row, clip.row, clip.start, clip.duration),
            (main, main, 25.0, 10.0)
        );
        assert_eq!(seconds, 25.0 + INTO_CLIP);

        // A split points at its cut; the head keeps the id it named.
        let before = Before::of(bench.doc());
        bench.apply(&Command::SplitClips {
            items: vec![first],
            at: doc_view::tick(4.0),
        });
        let asked = Asked {
            action: "phoneEditor.split",
            named: vec![first.to_string()],
            time: Some(4.0),
            ..Asked::default()
        };
        let (_, seconds, clip) = landing(bench.doc(), &asked, &before, None, 0).expect("it landed");
        assert_eq!(seconds, 4.0);
        assert_eq!(clip.expect("on a clip").duration, 4.0);
    }

    #[test]
    fn a_cursor_goes_to_what_was_made_and_to_where_a_deleted_clip_was() {
        use concat_doc::commands::Command;
        use concat_doc::model::MediaKind;
        let (mut bench, first, _) = on_the_bench();
        // Made: no clip named, so the one the edit made.
        let before = Before::of(bench.doc());
        let song = bench.add_media("song.mp3", MediaKind::Audio, 30.0);
        let lane = bench.main_lane();
        let laid = bench.add_clip(song, lane, 20.0);
        let asked = Asked {
            action: "phoneCaptions.place",
            ..Asked::default()
        };
        let made = laid.to_string();
        let (_, _, clip) =
            landing(bench.doc(), &asked, &before, Some(made.as_str()), 0).expect("it landed");
        assert_eq!(clip.expect("on a clip").start, 20.0);

        // Deleted: where it was, with nothing left to outline.
        let before = Before::of(bench.doc());
        bench.apply(&Command::RemoveClips {
            items: vec![first],
            ripple: false,
        });
        let asked = Asked {
            action: "common.delete",
            named: vec![first.to_string()],
            ..Asked::default()
        };
        let (row, seconds, clip) =
            landing(bench.doc(), &asked, &before, None, 99).expect("it landed");
        assert_eq!((row, seconds, clip), (main_row(&bench), 0.0, None));

        // An instant alone - a frame looked at - keeps the cursor's row.
        let before = Before::of(bench.doc());
        let asked = Asked {
            action: "common.preview",
            time: Some(6.5),
            ..Asked::default()
        };
        assert_eq!(
            landing(bench.doc(), &asked, &before, None, 2),
            Some((2, 6.5, None))
        );
    }

    #[test]
    fn each_agent_keeps_a_colour_and_its_name_reads_on_it() {
        let (claude, ink) = colours("Claude");
        assert_eq!(claude, slint::Color::from_rgb_u8(0xD9, 0x77, 0x57));
        assert_eq!(ink, slint::Color::from_rgb_u8(0xFF, 0xFF, 0xFF));
        let (_, on_light) = colours("Antigravity");
        assert_eq!(on_light, slint::Color::from_rgb_u8(0x14, 0x14, 0x14));
        assert_eq!(colours("Someone"), colours("Someone"), "the same each time");
    }
}
