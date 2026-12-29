// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! The tools: which API method or edit command each one is, and what an
//! agent is told about it.
//!
//! Every tool is a [`concat_api::Request`] in the end. Most are one method
//! or one edit command as it is, their arguments that request's fields and
//! their schema cut from the API's ([`crate::schema`]); a handful compose,
//! as captions are a batch of titles and waiting on an export is asking its
//! status until it ends, and say so. None decides what an edit means.
//!
//! Names are stable: an agent's instructions and a user's allow-list name
//! them. A tool is added, never renamed; a removed one would be a version
//! bump of this server.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use concat_api::{ApiError, ErrorCode, Request};
use serde_json::{Map, Value, json};

use crate::backend::Backend;
use crate::schema::Schemas;
use crate::summary;

/// The longest preview side handed back when the agent names no size: a
/// frame an agent can look at without a 4K PNG in its context.
const PREVIEW_SIDE: f64 = 1280.0;
/// How often a wait asks how an export stands.
const POLL: Duration = Duration::from_millis(250);
/// How long `export_wait` waits when told nothing, and at most.
const WAIT_DEFAULT: f64 = 60.0;
const WAIT_LONGEST: f64 = 600.0;
/// How long `captions_transcribe` waits when told nothing: a few minutes
/// of speech is heard in well under this on any machine Concat runs on.
const TRANSCRIBE_DEFAULT: f64 = 300.0;
/// How long `narration_add` waits for its reading when told nothing: a
/// minute of words is read in seconds by any voice but the studio one.
const NARRATE_DEFAULT: f64 = 120.0;
/// The transition `transitions_set` lays when told none: a cross-fade.
pub(crate) const CROSS_FADE: &str = "concat.dissolve";
/// How long its transitions last when told nothing.
const TRANSITION_DEFAULT: f64 = 0.5;
/// The shortest transition the document keeps.
const TRANSITION_SHORTEST: f64 = 0.1;
/// How many places `export_wait` counts an export's stages in, each an
/// equal share of the one figure it reports for the whole job.
const STAGE_PLACES: f64 = 5.0;

/// Where `stage` falls among [`STAGE_PLACES`], from 0: the analyses an
/// export may start with - "cutout" while masks are found, "stabilize"
/// while shake is measured - then each
/// stage the exporter reports - "rendering" (or "rendering in software",
/// going again after the hardware encoder stopped), "mixing audio",
/// "muxing" - in the words the API reports them in. A stage this build
/// has no word for, or none yet, is counted as the first.
fn stage_place(stage: &str) -> f64 {
    match stage {
        "cutout" => 0.0,
        "stabilize" => 1.0,
        "rendering" | "rendering in software" => 2.0,
        "mixing audio" => 3.0,
        "muxing" => 4.0,
        _ => 0.0,
    }
}

/// What a tool does with its arguments.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    /// An API method, its arguments the method's params.
    Method {
        /// The method's name, `area.verb`.
        method: &'static str,
        /// What the reply is shown as.
        reply: Reply,
    },
    /// One edit command on a project: `edit.apply` with the command's
    /// fields as arguments, beside the project's `path`.
    Command {
        /// The command's `op`.
        op: &'static str,
    },
    /// `version`, with how this server reaches Concat added.
    Version,
    /// `project.get`, summarised.
    TimelineRead,
    /// Titles at the given times, as one batch.
    Captions,
    /// `export.status` until the job ends or the time is up.
    ExportWait,
    /// `captions.transcribe`, then its job waited for, and what was heard.
    Transcribe,
    /// `updateClip` with only a mask.
    Mask,
    /// `preview.frame`, as an image.
    PreviewFrame,
    /// `media.frames`, as an image and the instants it shows.
    MediaLook,
    /// A whole cut from a sentence, made with the other tools: see
    /// [`crate::quick`].
    QuickCut,
    /// `speech.speak`, its job waited for, the file imported and laid on
    /// the timeline: a narration in one call.
    Narrate,
    /// One transition on every cut of a lane: a batch of `updateClip`s.
    Transitions,
    /// `media.speech` over a clip's window, a verbatim transcription for
    /// its fillers when asked, and one `removePauses`.
    Pauses,
    /// `media.speech` over each clip that speaks over a sound, and one
    /// `duckClip`.
    Duck,
}

/// How a reply is shown to the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    /// As the API sent it.
    Raw,
    /// An editor view, as [`summary::view`].
    Summary,
}

/// One tool.
#[derive(Clone, Debug)]
pub struct Tool {
    /// The name an agent calls it by.
    pub name: &'static str,
    /// The name a person is shown.
    pub title: &'static str,
    /// What the agent is told: what it does, its units, its ranges.
    pub description: &'static str,
    /// Changes nothing.
    pub read_only: bool,
    /// May remove or overwrite something.
    pub destructive: bool,
    /// Calling it twice is calling it once.
    pub idempotent: bool,
    /// What it does.
    pub action: Action,
}

const fn method(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    method: &'static str,
    reply: Reply,
) -> Tool {
    Tool {
        name,
        title,
        description,
        read_only: false,
        destructive: false,
        idempotent: false,
        action: Action::Method { method, reply },
    }
}

const fn command(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    op: &'static str,
) -> Tool {
    Tool {
        name,
        title,
        description,
        read_only: false,
        destructive: false,
        idempotent: false,
        action: Action::Command { op },
    }
}

impl Tool {
    const fn reading(mut self) -> Tool {
        self.read_only = true;
        self.idempotent = true;
        self
    }

    const fn destroying(mut self) -> Tool {
        self.destructive = true;
        self
    }

    const fn idempotent(mut self) -> Tool {
        self.idempotent = true;
        self
    }
}

/// Every tool, in the order `tools/list` gives them.
pub fn catalogue() -> Vec<Tool> {
    use Reply::{Raw, Summary};
    vec![
        Tool {
            name: "quick_cut",
            title: "Make a quick cut",
            description: "Makes a whole cut of an open project in one call, on a new timeline of its own (the one that was showing stays as it was): the bin's videos and pictures taken in turn, a different stretch of a video each time; cut on the beats of the bin's first song - every other beat when fast, a bar when steady, two when calm - or at a steady length without one; stills pushed in slowly; the song faded out at the end; a blurred fill where the frame's shape leaves room; a look over it, a title at the start, a transition on every cut and a narration when asked. `request` is what the cut should be in the person's words, English or Chinese (\"30 s vertical, fast, on the beat, black and white, title: Summer, dissolve transitions\"), read for length, pace, frame, beat, look, music, title, transition (\"转场\" or \"transitions\" alone is a cross-fade; \"叠化\", \"闪白\", \"黑场\", \"fade to black\", \"whip pan\" and others name one) and which files; and for a narration's words after \"旁白：\", \"配音：\" or \"narration:\" - quoted, or to the end of the request - read aloud as narration_add reads them, from half a second in, the cut made as long as they need and the song turned down under them. Pass the `settings` an earlier quick_cut returned as `previous`, and a request like \"faster\" or \"20 seconds\" changes that cut (its narration is not read again). Returns what it made and the settings it used; `made: false` when the request names nothing it does, and `cannot` lists what it was asked for and does not do (captions, sound effects, a voice with no words given...). The fastest way to a first cut - from pictures an agent made, say: import them, make one, then refine it with the other tools.",
            read_only: false,
            destructive: false,
            idempotent: false,
            action: Action::QuickCut,
        },
        Tool {
            name: "concat_version",
            title: "Concat version",
            description: "What this Concat speaks: the API version, the build, its capabilities, and how this MCP server reaches it (`mcp.mode`: \"window\" when it goes through the open Concat window's server, \"headless\" when it runs the editor engine itself). Through the window, `live` lists the projects open on its screen: those are edited in place, with the person watching. Call it first if unsure what is available.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Version,
        },
        method(
            "project_list",
            "Recent projects",
            "The projects this machine opened most recently, newest first: each one's folder `path`, name, frame size and rate. A project is a folder; every other project tool names it by that `path`.",
            "project.list",
            Raw,
        )
        .reading(),
        method(
            "project_create",
            "Create a project",
            "Creates a project folder named `name` inside the existing directory `location`, and opens it. `video` sets the frame and rate (1920×1080 at 30 fps when absent). Returns the project summary; its folder is `location/name`, which is the `path` later tools take. Refuses a folder that already holds a project.",
            "project.create",
            Summary,
        ),
        method(
            "project_open",
            "Open a project",
            "Opens a project folder so it can be read and edited. Opening one already open returns it as it stands, unsaved edits included. A project open in the Concat window (`live` in concat_version) is opened in place when this server goes through that window: every edit then shows on screen at once and is a step of the window's own undo. Without the window's server it is refused. Returns the project summary.",
            "project.open",
            Summary,
        )
        .idempotent(),
        method(
            "project_save",
            "Save a project",
            "Writes an open project's document to its folder; edits are only in memory until this is called. `name` renames the project as it saves. A project on the window's screen is saved as the window saves it (it also autosaves), and is renamed only in the window.",
            "project.save",
            Raw,
        )
        .idempotent(),
        method(
            "project_close",
            "Close a project",
            "Closes an open project. With `save: true` it is saved first; otherwise unsaved edits are dropped. A project on the window's screen stays open there: closing it only lets go, and drops nothing.",
            "project.close",
            Raw,
        )
        .destroying(),
        Tool {
            name: "timeline_read",
            title: "Read the timeline",
            description: "An open project's active timeline as a compact summary: frame size and fps, the lanes (`tracks`, top to bottom, with their ids), every clip in time order with its id, kind, track, start, duration and end in seconds and whatever is not at its default (speed, volume, opacity, transform, effects, keyframed properties, text), and the media bin with each item's id. Read this to learn the ids other tools need.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::TimelineRead,
        },
        method(
            "project_get",
            "Get the whole project",
            "An open project's full state: every timeline, clip field, media item and setting, as the editor holds it. Large; `timeline_read` is usually enough.",
            "project.get",
            Raw,
        )
        .reading(),
        method(
            "project_set_video",
            "Set frame size and rate",
            "Sets the active timeline's frame (width, height in pixels) and rate (rateNum/rateDen frames a second, e.g. 30000/1001 for 29.97) as one undoable edit.",
            "project.setVideo",
            Summary,
        ),
        method(
            "media_probe",
            "Probe a media file",
            "Reports what is inside a video, audio or image file - duration in seconds, streams, frame size and rate, codecs - without changing any project.",
            "media.probe",
            Raw,
        )
        .reading(),
        method(
            "media_import",
            "Import media",
            "Adds a file (an absolute path) to an open project's media bin, as dropping it on the window does. The new item's id is the summary's `createdId`; place it on the timeline with `clip_add`. Importing a path already in the bin changes nothing.",
            "media.import",
            Summary,
        )
        .idempotent(),
        Tool {
            name: "media_look",
            title: "Look at a file",
            description: "Shows what a video or picture file holds, before it is cut: pictures of it at chosen instants as one sheet to look at, left to right then down. Give `times` (seconds into the file, up to 16) or let `count` pictures (6 by default, up to 16) spread across `from`..`to` (the whole file when absent); `width` is each picture's, 480 pixels by default. A picture file is one picture. Look at every file before choosing its moments: pick the stretches whose pictures are sharp, lit and moving, leave out the black, blurred or empty ones, and order the shots so each leads into the next. Nothing in any project changes.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::MediaLook,
        },
        method(
            "media_beats",
            "Hear a song's beats",
            "Listens to a song (or a video's sound) and returns its `tempo` (beats a minute), its length in `seconds`, every beat in `beats` and the beats that start a bar in `downbeats`, as seconds into the file - the same beats the window marks on the song's clip. To cut on the music: lay the song at timeline second S playing from the file's start, then end each shot on S + a beat (a downbeat for the big changes, every beat or every second beat for fast runs), so every cut lands on the beat. A few seconds for a song the first time; with `path` (a project folder) the beats are kept in its cache, which the window reads too, and come back at once after.",
            "media.beats",
            Raw,
        )
        .idempotent(),
        method(
            "edit_apply",
            "Apply an edit",
            "Applies any one edit command to an open project, as one undoable step. `command` is an object tagged by `op` - every edit the window can make is one, with the same limits and refusals; the typed tools below are the common ones. `{\"op\": \"batch\", \"commands\": [...]}` applies several commands as one atomic, undoable step: all land or none does, and `createdId` is the last id minted inside. A refusal comes back as the sentence the window would show, with nothing changed. Returns what the edit changed; a command that creates something puts its id in `createdId`, and every clip it made is in `created`.",
            "edit.apply",
            Summary,
        ),
        method(
            "edit_undo",
            "Undo",
            "Steps an open project's history back one edit (a batch is one edit).",
            "edit.undo",
            Summary,
        ),
        method(
            "edit_redo",
            "Redo",
            "Steps an open project's history forward one edit.",
            "edit.redo",
            Summary,
        ),
        command(
            "clip_add",
            "Place a clip",
            "Places a clip of a media item (`mediaId`, from the bin) on a lane (`trackId`, from `timeline_read`) starting at `start` seconds. Its length is the media's (5 s for a still). `ripple: true` pushes later clips on that lane right instead of overlapping them. The new clip's id is `createdId`.",
            "addClip",
        ),
        command(
            "clips_add_sequence",
            "Place clips end to end",
            "Lays several media items (`mediaIds`, from the bin, in order) end to end starting at `start` seconds, each its media's length (5 s for a still), in one undoable step. With no `trackId` they go on the lowest lane free for the whole run that is neither hidden nor muted; on a named lane the run lands there together, `ripple: true` making room for all of it, or on one new lane just above where a clip across `start` leaves none. `created` lists every new clip with its id; `createdId` is the first's.",
            "addClipsInSequence",
        ),
        command(
            "clips_add_ranges",
            "Cut chosen moments into a rough cut",
            "Lays stretches of files end to end from `start` seconds, in one undoable step: each of `ranges` is a `mediaId` from the bin and the seconds `from` and `to` of that file's own time, and becomes a clip showing only that stretch - its trims pull the rest of the file back out. This is how moments chosen from a long recording become a rough cut: hear the recording with `captions_transcribe` (for a clip that plays the whole file at its own pace, its times are the file's), choose whole answers by their words, and lay them here in the order the story wants. A `to` past the file's end is its end; a still, or a range empty or past its file, is refused and nothing is laid. With no `trackId` the cut is a new timeline of its own, which is then the one showing - the one `timeline_read` reads and `export_start` renders - while the recording's timeline stays as it was, so the recording is neither heard under the cut nor exported with it, and the reply is that timeline whole. On a named lane the run lands there together: with `ripple: true` what starts from `start` on moves right to make room for all of it; where a clip across `start` leaves no room, the whole run goes on one new lane just above and nothing moves. `created` lists every new clip with its id; `createdId` is the first's.",
            "addClipRanges",
        ),
        command(
            "clip_trim",
            "Trim a clip",
            "Moves one edge of a clip by `delta` seconds of timeline: `edge` \"start\" with a positive delta shortens it from the head (the picture does not slide), \"end\" with a positive delta lengthens it. A clip is never shorter than 1/60 s or longer than its media allows. `ripple: true` closes or opens the gap behind it on that lane, and on the main lane the other lanes follow while the timeline's linkage is on (`timeline_linkage`).",
            "trimClip",
        ),
        command(
            "clips_split",
            "Split clips",
            "Cuts each named clip in two at `time` seconds on the timeline. The first part keeps the id; the second gets a new one. Clips the time does not fall inside are left alone.",
            "splitClips",
        ),
        command(
            "clips_move",
            "Move clips",
            "Moves clips in one undoable step: each to a new `start` (seconds, at least 0) and `trackId`. Unknown ids are skipped.",
            "moveClips",
        ),
        command(
            "clips_move_to_new_lane",
            "Move clips onto a new lane",
            "Moves clips onto a lane made for them, in one undoable step: each to a new `start` (seconds), the lane on top or with `bottom: true` under every other. Its id is `createdId`. A move that lands no clip makes no lane.",
            "moveClipsToNewTrack",
        ),
        command(
            "clips_remove",
            "Delete clips",
            "Deletes clips from the active timeline. `ripple: true` closes the gaps they leave on their lanes, and on the main lane the other lanes follow while the timeline's linkage is on (`timeline_linkage`); false leaves the gaps.",
            "removeClips",
        )
        .destroying(),
        command(
            "clip_update",
            "Change a clip",
            "Changes only the fields given in `patch`: volume (gain, 1 is unchanged, may exceed 1), fadeIn/fadeOut (seconds), opacity (0-1), muted, flipH/flipV, blend, crop (fractions off each edge, null to remove), videoEffects and filters (the whole chain: a list of {id, params}; ids from `effects_list`), transitionIn ({id, duration} on the cut into the clip, null to remove), text (a title's style, null to remove), masks (see `clip_masks`), background (the clip's own background, null to follow the timeline's) and audioStream.",
            "updateClip",
        ),
        Tool {
            name: "clip_masks",
            title: "Mask a clip",
            description: "Sets a clip's masks, top first; an empty list takes them all off. Each is {source: {kind: \"shape\", shape, width, height, roundness}, mode, x, y, rotation, scale, feather, expand, opacity, invert}. `shape` is linear, mirror, circle, rectangle, heart or star; `mode` (add, subtract, intersect, none) is how it joins the masks above it; `x`/`y` move its centre as fractions of the picture's width/height (positive right/down); `width`/`height` and `expand` are fractions of the picture's shorter side; `rotation` in degrees; `feather`, `opacity` and `roundness` 0-1; `invert` keeps the outside. Fields left out take a new circle's. Give an `id` to key it later with `mask_key_set`.",
            read_only: false,
            destructive: false,
            idempotent: true,
            action: Action::Mask,
        },
        command(
            "mask_key_set",
            "Key a mask",
            "Animates one of a clip's masks: puts a key on `number` (x, y, rotation, scale, feather, expand, opacity, width, height, roundness) of the mask `maskId` at `at`, a fraction of the clip's length from 0 to 1, holding `value`. A key already within a hair of `at` is replaced. `ease` as `keyframe_set`'s.",
            "setMaskKey",
        ),
        command(
            "clip_stabilize",
            "Stabilize a clip",
            "Takes the camera's shake out of a video clip, or with `stabilize: null` stops. `smoothness` 0-1 (low keeps pans and removes jitter, high leaves only the slowest moves), `maxZoom` (at least 1) is how far the picture may be enlarged to hide the moving edges, `tripod: true` locks the frame entirely. The shake is measured when the clip is previewed or exported.",
            "setClipStabilize",
        ),
        command(
            "clip_frame",
            "Fit or fill the frame",
            "Sizes a picture to the frame in one step: `framing` \"fit\" shows all of it (bars where the shapes differ), \"fill\" covers the frame and crops the overhang. Where the clip's scale is keyframed, the key goes at `at` (a fraction of the clip, 0-1).",
            "frameClip",
        ),
        command(
            "timeline_background",
            "Set the background",
            "Sets what shows behind pictures that do not cover the frame, on a whole timeline (`timelineId` from `timeline_read`): `{\"kind\": \"none\"}` (black), `{\"kind\": \"blur\", \"amount\": 0-1}` (the clip itself, enlarged and blurred), `{\"kind\": \"color\", \"color\": \"#rrggbb\"}` or `{\"kind\": \"image\", \"mediaId\": ...}`. One clip's own background is `clip_update`'s `background`.",
            "setTimelineBackground",
        ),
        command(
            "timeline_linkage",
            "Link the lanes to the main one",
            "Turns linkage on or off for a timeline (`timelineId` from `timeline_read`, `on`). On - the default - a ripple on the main lane (the lowest one with a picture) moves the other lanes with it: clips after the edit follow, a clip running across it stays, and a title wholly over footage a ripple delete removed goes with it. Off, a ripple moves only its own lane.",
            "setTimelineLinkage",
        ),
        command(
            "clip_transform",
            "Place, scale or rotate a clip",
            "Sets a picture's placement; only the fields given change. scale 0.05-8 (1 fits the frame), offsetX/offsetY as fractions of the frame's width/height from the centre (positive is right/down, within ±3), rotation in degrees, stretchX/stretchY 0.1-10.",
            "setClipTransform",
        ),
        command(
            "clip_speed",
            "Change a clip's speed",
            "Plays a clip faster or slower: `speed` from 0.0625 to 16 (2 is double speed). The same stretch of source is kept, so the clip's length on the timeline changes.",
            "setClipSpeed",
        ),
        command(
            "title_add",
            "Add a title",
            "Places a title (text over the picture) at `start` seconds for `duration` seconds (4 s when absent). `style` sets the words and look - `content`, `fontFamily`, `fontSize` (fraction of frame height, 0.09 by default), `fontWeight` (100-900), `color` (\"#rrggbb\"), `align`, `background`, `strokeWidth`... - and needs only the fields that differ from the default. `offsetY` places it vertically as a fraction of frame height from the centre (positive is down). With no `trackId` and `above: true` it lands on a lane above the picture. The new clip's id is `createdId`. To give some of its words a look of their own afterwards, use `title_style_words`.",
            "addTextClip",
        ),
        command(
            "title_style_words",
            "Style some of a title's words",
            "Gives some of a title's words a look of their own, as dragging over them in the window's Text tab does: the characters `start` to `end` (counted in characters of the title's text, not bytes; `end` is one past the last) wear each field of `patch` - `color` (\"#rrggbb\"), `fontWeight` (100-900), `italic`, `underline`, `strikethrough`, `fontScale` (a multiple of the title's size, 0.1-10) and `strokeColor` - over the title's own look. Fields left out stay as they were on those characters; the rest of the title is untouched and keeps following its style. Typed words carry these looks along. `timeline_read` lists them as the clip's `textRuns`.",
            "styleTextRange",
        ),
        command(
            "title_clear_word_styles",
            "Clear words' own looks",
            "Gives a title's words back to its own look: every look of their own between the characters `start` and `end`, or on all of its words when they are left out.",
            "clearTextStyles",
        ),
        Tool {
            name: "captions_add",
            title: "Add captions",
            description: "Places a run of captions in one undoable step: one title per entry, from `start` to `end` seconds, on a caption lane of their own above the picture (its id is `createdId`; restyle them all at once with `edit_apply` and a `setCaptionLook` command). `style` applies to all of them (its `content` is ignored); without one they look like the window's captions - Hanken Grotesk, weight 600, 0.04 of the frame high. `offsetY` is where they sit, as a fraction of frame height from the centre: 0.35 (the default) is near the bottom, 0 the middle, -0.35 the top. For the words someone says, do not guess the times: hear them with `captions_transcribe` and lay them with `captions_place`, so each caption meets the mouth.",
            read_only: false,
            destructive: false,
            idempotent: false,
            action: Action::Captions,
        },
        Tool {
            name: "captions_transcribe",
            title: "Hear what is said",
            description: "Hears the speech in one clip (`clipId`: a video or sound clip) with a downloaded speech model (`model`: a transcriber id from `models_list`; `language` such as \"zh\" or \"en\", found by ear when absent; Chinese is written in simplified characters, or in traditional ones with \"zh-Hant\"), waits for it - up to `timeoutSeconds` (300 by default, 600 at most) - and returns what was said as `segments`: each with `start` and `end` in seconds of the clip's own sound, counted from `sourceStart` (the second of the clip's file the hearing began at), its `text`, and its `words`, each timed. The times are the speech's own, so captions laid from them meet the mouth in any video. Nothing is placed: read the words, correct any a segment got wrong (its `text` and its `words` together), then lay them with `captions_place`, handing it this `sourceStart`. If it is still running when the time is up, follow its `job` with `export_wait`.",
            read_only: true,
            destructive: false,
            idempotent: false,
            action: Action::Transcribe,
        },
        method(
            "captions_place",
            "Place heard captions",
            "Lays what `captions_transcribe` heard - or a corrected copy of its `segments` - on the timeline as captions over `clipId`, each line where it was said and each word timed, in one undo step. This is how spoken words become captions: their times come from the sound, not from a guess. Pass the `sourceStart` the transcription returned: then a clip trimmed, moved or re-timed since it was heard is captioned where it now plays each moment (without it the times count from the clip's in-point as it is now). `placement` \"top\", \"middle\" or \"bottom\" (bottom when absent), `size` \"small\", \"medium\" or \"large\", `style` a caption style id (\"concat.classic\" when absent).",
            "captions.place",
            Summary,
        ),
        method(
            "models_list",
            "List speech models",
            "Every speech model on offer - for hearing (`transcriber`: what `captions_transcribe` takes as `model`) and for reading aloud (`speech`) - with the languages each knows, its size and whether it is downloaded.",
            "models.list",
            Raw,
        )
        .reading(),
        method(
            "models_download",
            "Download a speech model",
            "Downloads one model (`kind` \"transcriber\" or \"speech\", `id` from `models_list`) as a job; follow it with `export_wait`. Downloaded once, it works offline from then on.",
            "models.download",
            Raw,
        ),
        Tool {
            name: "narration_add",
            title: "Add a narration",
            description: "Reads `text` aloud and lays it on the timeline in one call: the words are read into a sound file in the project's folder, imported into the bin, and placed from `start` seconds (0 when absent) on `trackId`, or on the lowest lane free for its length (a new one on top when none is). Leave `model` and `voice` out and they are chosen for the text: Chinese, Japanese and Korean are read by the computer's own voice (\"system-voice\": on a Mac, a voice of the text's language), anything else by the many-voices model when it is downloaded, else by the system voice; name them (ids from `models_list`) to choose. `speed` 1 is the voice's own pace. `musicVolume` turns every other sound clip it plays over down to that volume (0.3 keeps music under a voice). Waits for the reading up to `timeoutSeconds` (120 by default). Returns what changed and `narration`: the new clip's id, its file, start, length, model and voice. Captions of it go on as for any speech, so they meet the voice: hear the new clip with `captions_transcribe`, correct the words to the text read, and lay them with `captions_place`.",
            read_only: false,
            destructive: false,
            idempotent: false,
            action: Action::Narrate,
        },
        command(
            "keyframe_set",
            "Set a keyframe",
            "Animates a clip: puts a key on `property` (scale, offsetX, offsetY, rotation, stretchX, stretchY, opacity, volume; a mask's numbers are `mask_key_set`'s) at `at`, a fraction of the clip's length from 0 (its start) to 1 (its end), holding `value` in the property's own units - the number the inspector shows. A key already within a hair of `at` is replaced. `ease` is how the value is approached: [x1, y1, x2, y2] like a CSS cubic-bezier, linear when absent.",
            "setClipKey",
        ),
        command(
            "keyframe_clear",
            "Remove a keyframe",
            "Removes the key on `property` at `at` (a fraction of the clip's length), if there is one.",
            "clearClipKey",
        )
        .destroying(),
        command(
            "effect_layer_add",
            "Add an effect layer",
            "Places an effect or look as a layer over the timeline: from `start` for `duration` seconds (5 s when absent), it treats everything beneath it. `effectId` is a package id from `effects_list`; the layer's opacity (via `clip_update`) is how strongly it applies. To put an effect on one clip instead, set that clip's `videoEffects` with `clip_update`. With `sound: true` and an \"audio\" package it is a sound layer (kind \"soundLayer\"): its chain, in the clip's `filters`, treats the mix of everything audible for its span, its opacity the wet/dry and its fades the ramps.",
            "addLayerClip",
        ),
        command(
            "effect_key_set",
            "Animate an effect parameter",
            "Puts a key on one parameter (`key`, from `effects_list`) of one effect in a clip's chain (`entry`, its index in the clip's videoEffects, from 0) at `at` (a fraction of the clip's length, 0-1), holding `value` in the parameter's own units. Keep the value within the range `effects_list` gives.",
            "setEffectKey",
        ),
        command(
            "track_add",
            "Add a lane",
            "Adds a lane to the active timeline: on top, or with `bottom: true` under every other. Its id is `createdId`.",
            "addTrack",
        ),
        method(
            "effects_list",
            "List effects",
            "Every effect package this build has - id, name, kind (\"effect\", \"filter\", \"audio\", \"transition\" or \"generator\"), category and each parameter's key, range, default and unit - so an effect chain, a layer or a transition can be built correctly. `kind` narrows the list.",
            "catalogue.list",
            Raw,
        )
        .reading(),
        Tool {
            name: "transitions_set",
            title: "Set transitions on every cut",
            description: "Puts one transition on every cut of a lane in one undoable step: each clip that starts where the one before it on the lane ends gets `id` - a package from `effects_list` with kind \"transition\"; \"concat.dissolve\" (a cross-fade) when absent, others such as \"concat.fade-black\", \"concat.fade-white\", \"concat.flash-transition\", \"concat.push\", \"concat.slide\", \"concat.zoom-transition\", \"concat.whip-pan\", \"concat.glitch-transition\" - on its cut in, lasting `duration` seconds (0.5 when absent), shortened to half the shorter clip where one on either side is short, and passed over where that leaves under a tenth of a second. `trackId` is the lane; when absent, the lane with the most videos and pictures. `clipIds` limits it to the cuts into those clips. `id` \"none\" takes the transitions off instead. Returns what changed and `cuts`, how many cuts it set.",
            read_only: false,
            destructive: false,
            idempotent: true,
            action: Action::Transitions,
        },
        Tool {
            name: "pauses_remove",
            title: "Remove pauses",
            description: "Takes the pauses out of a clip where someone talks, in one undoable step, as a talking-head edit wants: the clip's sound is heard with the voice detector the captions are timed by, and each silence longer than `longest` seconds (0.5 when absent) is cut down to `keep` (0.15) either side of the words; the silence before the first words and after the last goes too. Sound as loud as speech nearly is is never cut. With `fillers: true` the clip is also heard word for word with a transcriber (`model`, a downloaded one from `models_list`, the first downloaded when absent; `language` as for `captions_transcribe`), and each \"um\", \"uh\", \"嗯\", \"呃\" - and \"啊\" or \"哦\" set off at the start of a clause - is cut however short, with the pause it fills. Each cut closes up the clip's lane and the sound detached from it, and every lane when the timeline's lanes follow its main lane; captions heard in the clip stay on their words. Do it before laying captions or music, so they are timed to the tight cut. Returns what changed and `removed`: how many pauses it cut, how many fillers it heard, and the seconds taken out.",
            read_only: false,
            destructive: true,
            idempotent: false,
            action: Action::Pauses,
        },
        Tool {
            name: "music_duck",
            title: "Turn music down under speech",
            description: "Turns a sound clip - a song, a video's own sound - down while someone speaks over it, and back up between, in one undoable step: each clip that speaks (`voiceClipIds`; when absent, every other clip with sound that plays at the same time and is not muted) is heard with the voice detector, and the clip's volume is keyed to `level` (0.25 when absent: a quarter, about 12 dB down) of its own wherever the speech is, going down over `fade` seconds (0.25) before the words and coming up over `fade` after; gaps too short to come up in stay down. Any volume keys the clip had are replaced. Do it after the cut is settled; after moving or trimming the talk, call it again. Returns what changed and `ducked`: the voices heard and how many keys were set.",
            read_only: false,
            destructive: false,
            idempotent: true,
            action: Action::Duck,
        },
        method(
            "media_speech",
            "Hear where a file is speech",
            "Where a file's sound is speech, as the voice detector the captions are timed by hears it: `speech`, spans `[start, end]` in seconds into the file, from `from` to `to` (the whole file when absent); and `loud`, the spans beside them nearly as loud - a quiet first word, a laugh - which are not silence. For cutting by what is said: `pauses_remove` and `music_duck` do the common cuts with it in one call.",
            "media.speech",
            Raw,
        )
        .reading(),
        method(
            "project_cover",
            "Write the project's cover",
            "Writes the project's cover to `output` as a PNG: the picture or frame set with `edit_apply` and a `setCover` command ({\"kind\":\"frame\",\"time\":s} or {\"kind\":\"picture\",\"path\":file}), or with none a frame early in the edit. `width` and `height` default to the timeline's.",
            "project.cover",
            Raw,
        ),
        method(
            "clips_bounds",
            "Where titles and shapes are drawn",
            "Each title's and shape's painted block in the active timeline, as the renderer measured it: `width` and `height` as fractions of the frame, and `offsetX`/`offsetY`, where the block's centre sits from the clip's position. Sizes are before the clip's scale.",
            "clips.bounds",
            Raw,
        )
        .reading(),
        method(
            "shapes_list",
            "List stickers",
            "Every card on the Stickers page, in order: its `id` and the `style` it places. Lay one with `edit_apply` and an `addShapeClip` command carrying the card's style, so it lands as the editor's own card would.",
            "shapes.list",
            Raw,
        )
        .reading(),
        method(
            "template_list",
            "List templates",
            "The template library: each template's folder, name and the slots (placeholder media ids) a project made from it must fill.",
            "template.list",
            Raw,
        )
        .reading(),
        method(
            "template_instantiate",
            "Make a project from a template",
            "Makes a project from a template - `template` (its folder), `location` and `name` as for `project_create` - with every slot filled by a file (`fills`: [{mediaId, file}]). Opens it and returns its summary.",
            "template.instantiate",
            Summary,
        ),
        method(
            "export_start",
            "Start an export",
            "Starts rendering an open project's active timeline to `output` (an .mp4 path), as the window's Export does. Returns at once with a `job` id; follow it with `export_wait` or `export_status`. Optional: crf (quality, lower is better, 20 by default), preset (x264 speed, \"medium\"), width/height, rateNum/rateDen, codec (\"h264\", \"hevc\" or \"av1\"), tenBit, colorRange, hdr. One export runs at a time; another is refused as busy.",
            "export.run",
            Raw,
        ),
        method(
            "export_status",
            "Export status",
            "How an export job stands, at once: `state` (\"running\", \"done\", \"cancelled\" or \"failed\"), `stage` (\"cutout\", \"stabilize\", \"rendering\", \"rendering in software\" when the video is drawn again on the CPU, \"mixing audio\" or \"muxing\"), frames done of total, `fraction` of the stage (0-1), and once done the file and its picture size (`width`, `height`), or the error.",
            "export.status",
            Raw,
        )
        .reading(),
        Tool {
            name: "export_wait",
            title: "Wait for a job",
            description: "Waits for a job - an export, a transcription, a model download - to end, up to `timeoutSeconds` (60 by default, 600 at most), reporting progress as it goes, and returns its status as `export_status` does; a finished transcription's status carries its `segments`. If it is still running when the time is up, call it again.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::ExportWait,
        },
        method(
            "export_cancel",
            "Cancel an export",
            "Stops a running export job at its next frame; it then ends as \"cancelled\".",
            "export.cancel",
            Raw,
        )
        .destroying(),
        Tool {
            name: "preview_frame",
            title: "Preview a frame",
            description: "Renders the true composited frame at `time` seconds on an open project's timeline and returns it as an image to look at - titles, effects and transforms included. Without `width` and `height` it fits within 1280 pixels; give both for another size (8192 at most). With `output` (a .png path) it is written there instead, replacing any file already at that path.",
            // Not read-only: with `output` it writes a file, over one that
            // is there. A client that trusts the hint to skip asking would
            // let an agent overwrite anything under home.
            read_only: false,
            destructive: true,
            idempotent: true,
            action: Action::PreviewFrame,
        },
    ]
}

/// What a tool call came to: MCP content, and whether it is an error the
/// agent should read and correct.
pub struct Outcome {
    /// The content blocks.
    pub content: Vec<Value>,
    /// The same result as JSON, for a client that reads it structured.
    pub structured: Option<Value>,
    /// A tool execution error.
    pub is_error: bool,
}

impl Outcome {
    fn json(value: Value) -> Outcome {
        // Compact: an agent reads JSON as well without the indent, and the
        // indent was a third of what it was given to read.
        let text = value.to_string();
        Outcome {
            content: vec![json!({ "type": "text", "text": text })],
            structured: value.is_object().then_some(value),
            is_error: false,
        }
    }

    fn error(error: &ApiError) -> Outcome {
        let code = serde_json::to_value(error.code)
            .ok()
            .and_then(|code| code.as_str().map(str::to_owned))
            .unwrap_or_default();
        Outcome {
            content: vec![
                json!({ "type": "text", "text": format!("{} (code: {code})", error.message) }),
            ],
            structured: Some(json!({ "error": { "code": code, "message": error.message } })),
            is_error: true,
        }
    }
}

/// What a call may use besides its arguments.
pub struct Context<'a> {
    /// Where requests go.
    pub backend: &'a mut dyn Backend,
    /// Set when the client cancels the call.
    pub cancelled: &'a AtomicBool,
    /// Reports progress, when the client asked for it: done so far, out
    /// of a total, and a sentence.
    pub progress: Option<&'a dyn Fn(f64, f64, String)>,
}

/// The tools with their schemas, made once.
pub struct Toolbox {
    tools: Vec<(Tool, Value)>,
    schemas: Schemas,
    seen: Seen,
}

/// The summary each open project was last told as, by the `path` it was
/// named by: what an edit's [`summary::changes`] are counted from.
#[derive(Default)]
struct Seen(Mutex<HashMap<String, Value>>);

impl Seen {
    /// The whole summary, told and remembered: an open, a read.
    fn whole(&self, path: Option<&str>, summary: Value) -> Value {
        if let Some(path) = path {
            self.lock().insert(path.to_owned(), summary.clone());
        }
        summary
    }

    /// What changed since the project was last told; the whole summary
    /// when it never was (a path written another way included, which is
    /// only a longer reply).
    fn changed(&self, path: Option<&str>, summary: Value) -> Value {
        let Some(path) = path else {
            return summary;
        };
        let mut seen = self.lock();
        let told = match seen.get(path) {
            Some(before) => summary::changes(before, &summary),
            None => summary.clone(),
        };
        seen.insert(path.to_owned(), summary);
        told
    }

    fn forget(&self, path: Option<&str>) {
        if let Some(path) = path {
            self.lock().remove(path);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Value>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Toolbox {
    /// Every tool in [`catalogue`], with the schema the API gives it.
    /// Panics on a tool whose method or command the API does not have: a
    /// test builds this, so the panic is a failed build, not a user's.
    pub fn new() -> Toolbox {
        let schemas = Schemas::generate();
        let tools = catalogue()
            .into_iter()
            .map(|tool| {
                let schema = input_schema(&schemas, &tool)
                    .unwrap_or_else(|| panic!("the API has nothing for the {} tool", tool.name));
                (tool, schema)
            })
            .collect();
        Toolbox {
            tools,
            schemas,
            seen: Seen::default(),
        }
    }

    /// `tools/list`'s list.
    pub fn list(&self) -> Vec<Value> {
        self.tools
            .iter()
            .map(|(tool, schema)| {
                json!({
                    "name": tool.name,
                    "title": tool.title,
                    "description": tool.description,
                    "inputSchema": schema,
                    "annotations": {
                        "title": tool.title,
                        "readOnlyHint": tool.read_only,
                        "destructiveHint": tool.destructive,
                        "idempotentHint": tool.idempotent,
                        "openWorldHint": false,
                    },
                })
            })
            .collect()
    }

    /// The tool called `name`, with its schema.
    pub fn find(&self, name: &str) -> Option<&(Tool, Value)> {
        self.tools.iter().find(|(tool, _)| tool.name == name)
    }

    /// The schemas tools are cut from.
    pub fn schemas(&self) -> &Schemas {
        &self.schemas
    }

    /// Runs the tool `name`; `None` when there is no such tool.
    pub fn call(&self, name: &str, arguments: Value, context: Context<'_>) -> Option<Outcome> {
        let (tool, _) = self.find(name)?;
        let arguments = match arguments {
            Value::Null => Value::Object(Map::new()),
            other => other,
        };
        if matches!(tool.action, Action::QuickCut) {
            return Some(match self.quick_cut(&arguments, context) {
                Ok(outcome) => outcome,
                Err(error) => Outcome::error(&error),
            });
        }
        Some(match run(tool, arguments, context, &self.seen) {
            Ok(outcome) => outcome,
            Err(error) => Outcome::error(&error),
        })
    }
}

impl Toolbox {
    /// `quick_cut`: made here rather than in [`run`], since it is made of
    /// the other tools.
    fn quick_cut(&self, arguments: &Value, context: Context<'_>) -> Result<Outcome, ApiError> {
        let text = |field: &str| {
            arguments[field].as_str().ok_or_else(|| {
                ApiError::invalid(format!("invalid arguments: missing field `{field}`"))
            })
        };
        let path = text("path")?;
        let request = text("request")?;
        let previous = match arguments.get("previous").filter(|given| !given.is_null()) {
            Some(given) => Some(
                serde_json::from_value::<crate::quick::Settings>(given.clone()).map_err(
                    |error| ApiError::invalid(format!("invalid arguments: previous: {error}")),
                )?,
            ),
            None => None,
        };
        let name = arguments["name"].as_str().unwrap_or("Quick cut");
        crate::quick::run(self, context.backend, path, request, previous, name)
            .map(Outcome::json)
            .map_err(ApiError::failed)
    }
}

impl Default for Toolbox {
    fn default() -> Self {
        Toolbox::new()
    }
}

/// The schema a tool's arguments follow.
fn input_schema(schemas: &Schemas, tool: &Tool) -> Option<Value> {
    match tool.action {
        Action::Method { method, .. } => schemas.method(method),
        Action::Command { op } => schemas.command(op),
        Action::Version => schemas.method("version"),
        Action::TimelineRead => schemas.method("project.get"),
        Action::ExportWait => {
            let mut schema = schemas.method("export.status")?;
            schema["properties"]["timeoutSeconds"] = json!({
                "type": "number",
                "minimum": 0,
                "maximum": WAIT_LONGEST,
                "default": WAIT_DEFAULT,
                "description": "How long to wait, in seconds.",
            });
            Some(schema)
        }
        Action::Transcribe => {
            let mut schema = schemas.method("captions.transcribe")?;
            schema["properties"]["timeoutSeconds"] = json!({
                "type": "number",
                "minimum": 0,
                "maximum": WAIT_LONGEST,
                "default": TRANSCRIBE_DEFAULT,
                "description": "How long to wait for the hearing, in seconds.",
            });
            Some(schema)
        }
        Action::PreviewFrame => schemas.method("preview.frame"),
        Action::QuickCut => Some(json!({
            "type": "object",
            "properties": {
                "path": schemas.method("project.get")?.pointer("/properties/path")?.clone(),
                "request": {
                    "type": "string",
                    "description": "What the cut should be, in the person's words.",
                },
                "previous": {
                    "type": "object",
                    "description": "The `settings` an earlier quick_cut returned, for the request to change.",
                },
                "name": {
                    "type": "string",
                    "description": "What the new timeline is called, before its number; \"Quick cut\" when absent.",
                },
            },
            "required": ["path", "request"],
        })),
        Action::MediaLook => schemas.method("media.frames"),
        Action::Narrate => {
            let speak = schemas.method("speech.speak")?;
            Some(json!({
                "type": "object",
                "properties": {
                    "path": speak.pointer("/properties/path")?.clone(),
                    "text": {
                        "type": "string",
                        "description": "The words to read, as they are to be said.",
                    },
                    "model": {
                        "type": "string",
                        "description": "A speech model's id from `models_list`; chosen for the text when absent.",
                    },
                    "voice": {
                        "type": "integer",
                        "description": "A voice's id from `models_list`, one the model's family reads with; the family's own when absent.",
                    },
                    "speed": {
                        "type": "number",
                        "minimum": 0.25,
                        "maximum": 4,
                        "default": 1,
                        "description": "Speaking rate; 1 is the voice's own pace.",
                    },
                    "start": {
                        "type": "number",
                        "minimum": 0,
                        "default": 0,
                        "description": "Where it starts, in seconds on the timeline.",
                    },
                    "trackId": {
                        "type": "string",
                        "description": "The lane it goes on; the lowest free for its length when absent.",
                    },
                    "musicVolume": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": 1,
                        "description": "Turns every other sound clip it plays over down to this volume; nothing is turned down when absent.",
                    },
                    "timeoutSeconds": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": WAIT_LONGEST,
                        "default": NARRATE_DEFAULT,
                        "description": "How long to wait for the reading, in seconds.",
                    },
                },
                "required": ["path", "text"],
            }))
        }
        Action::Transitions => Some(json!({
            "type": "object",
            "properties": {
                "path": schemas.method("project.get")?.pointer("/properties/path")?.clone(),
                "id": {
                    "type": "string",
                    "default": CROSS_FADE,
                    "description": "The transition package, from `effects_list` with kind \"transition\"; \"none\" takes them off.",
                },
                "duration": {
                    "type": "number",
                    "minimum": TRANSITION_SHORTEST,
                    "default": TRANSITION_DEFAULT,
                    "description": "How long each transition lasts, in seconds.",
                },
                "trackId": {
                    "type": "string",
                    "description": "The lane; the one with the most videos and pictures when absent.",
                },
                "clipIds": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Only the cuts into these clips.",
                },
            },
            "required": ["path"],
        })),
        Action::Pauses => {
            let transcribe = schemas.method("captions.transcribe")?;
            Some(json!({
                "type": "object",
                "properties": {
                    "path": transcribe.pointer("/properties/path")?.clone(),
                    "clipId": {
                        "type": "string",
                        "description": "The clip where someone talks: a video or a sound.",
                    },
                    "longest": {
                        "type": "number",
                        "minimum": 0,
                        "default": concat_api::wire::PAUSE_LONGEST,
                        "description": "The longest silence left as it is, in seconds.",
                    },
                    "keep": {
                        "type": "number",
                        "minimum": 0,
                        "default": concat_api::wire::PAUSE_KEEP,
                        "description": "What is kept of a silence that is cut, either side of the words, in seconds.",
                    },
                    "fillers": {
                        "type": "boolean",
                        "default": false,
                        "description": "Cut \"um\", \"uh\", \"嗯\", \"呃\" and the like too: the clip is heard word for word, which takes a transcriber and some seconds.",
                    },
                    "model": {
                        "type": "string",
                        "description": "The transcriber for `fillers`, from `models_list`; the first downloaded when absent.",
                    },
                    "language": transcribe.pointer("/properties/language")?.clone(),
                    "timeoutSeconds": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": WAIT_LONGEST,
                        "default": TRANSCRIBE_DEFAULT,
                        "description": "How long to wait for the hearing word for word, in seconds.",
                    },
                },
                "required": ["path", "clipId"],
            }))
        }
        Action::Duck => Some(json!({
            "type": "object",
            "properties": {
                "path": schemas.method("project.get")?.pointer("/properties/path")?.clone(),
                "clipId": {
                    "type": "string",
                    "description": "The clip turned down: a song, or a video's own sound.",
                },
                "voiceClipIds": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "The clips that speak; every other clip with sound playing over it and not muted when absent.",
                },
                "level": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 1,
                    "default": concat_api::wire::DUCK_LEVEL,
                    "description": "Its volume under speech, as a share of its own: 0.25 is about 12 dB down.",
                },
                "fade": {
                    "type": "number",
                    "minimum": 0,
                    "default": concat_api::wire::DUCK_FADE,
                    "description": "How long it takes to go down before the words and to come up after them, in seconds.",
                },
            },
            "required": ["path", "clipId"],
        })),
        Action::Mask => {
            let update = schemas.command("updateClip")?;
            let mut masks = update
                .pointer("/properties/patch/properties/masks")?
                .clone();
            masks["description"] = json!("The masks, top first; empty takes them all off.");
            Some(json!({
                "type": "object",
                "properties": {
                    "path": update.pointer("/properties/path")?.clone(),
                    "clipId": update.pointer("/properties/clipId")?.clone(),
                    "masks": masks,
                },
                "required": ["path", "clipId", "masks"],
            }))
        }
        Action::Captions => {
            let path = schemas
                .method("project.get")?
                .pointer("/properties/path")?
                .clone();
            let mut style = schemas.def("TextStyle")?;
            style["description"] = json!(
                "The look every caption shares, as a title's style; only the fields that differ from the default are needed. Its content is replaced by each caption's text."
            );
            Some(json!({
                "type": "object",
                "properties": {
                    "path": path,
                    "captions": {
                        "type": "array",
                        "minItems": 1,
                        "description": "The captions, each shown from start to end.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "start": { "type": "number", "minimum": 0, "description": "When it appears, in seconds on the timeline." },
                                "end": { "type": "number", "minimum": 0, "description": "When it goes, in seconds on the timeline; after start." },
                                "text": { "type": "string", "description": "The words. A newline breaks the line." },
                            },
                            "required": ["start", "end", "text"],
                        },
                    },
                    "style": style,
                    "offsetY": {
                        "type": "number",
                        "default": 0.35,
                        "minimum": -3,
                        "maximum": 3,
                        "description": "Vertical placement as a fraction of frame height from the centre, positive down.",
                    },
                },
                "required": ["path", "captions"],
            }))
        }
    }
}

/// A request from a method's arguments.
fn request(method: &str, mut arguments: Value) -> Result<Request, ApiError> {
    let Some(fields) = arguments.as_object_mut() else {
        return Err(ApiError::invalid("the arguments are an object"));
    };
    fields.insert("method".to_owned(), json!(method));
    serde_json::from_value(arguments)
        .map_err(|error| ApiError::invalid(format!("invalid arguments: {error}")))
}

/// `edit.apply` of one command, from the command's arguments and the
/// project's `path` beside them.
fn edit(op: &str, mut arguments: Value) -> Result<Request, ApiError> {
    let Some(fields) = arguments.as_object_mut() else {
        return Err(ApiError::invalid("the arguments are an object"));
    };
    let path = fields
        .remove("path")
        .ok_or_else(|| ApiError::invalid("invalid arguments: missing field `path`"))?;
    fields.insert("op".to_owned(), json!(op));
    request("edit.apply", json!({ "path": path, "command": arguments }))
}

fn run(
    tool: &Tool,
    arguments: Value,
    context: Context<'_>,
    seen: &Seen,
) -> Result<Outcome, ApiError> {
    let backend = context.backend;
    // The project a call names, for what it was last told. A new project
    // is named by where it was made.
    let path = match (tool.name, arguments.get("path")) {
        (_, Some(path)) => path.as_str().map(str::to_owned),
        ("project_create", None) => {
            match (arguments["location"].as_str(), arguments["name"].as_str()) {
                (Some(location), Some(name)) => Some(
                    std::path::Path::new(location)
                        .join(name)
                        .to_string_lossy()
                        .into_owned(),
                ),
                _ => None,
            }
        }
        _ => None,
    };
    let path = path.as_deref();
    match tool.action {
        Action::Method { method, reply } => {
            let result = backend.call(request(method, arguments)?)?;
            Ok(Outcome::json(match reply {
                Reply::Raw => {
                    if tool.name == "project_close" {
                        seen.forget(path);
                    }
                    result
                }
                // Opening is reading: the whole project, once.
                Reply::Summary if matches!(tool.name, "project_open" | "project_create") => {
                    seen.whole(path, summary::view(&result))
                }
                Reply::Summary => seen.changed(path, summary::view(&result)),
            }))
        }
        Action::Command { op } => {
            let result = backend.call(edit(op, arguments)?)?;
            Ok(Outcome::json(seen.changed(path, summary::view(&result))))
        }
        Action::Version => {
            let mut result = backend.call(request("version", arguments)?)?;
            result["mcp"] = backend.describe();
            Ok(Outcome::json(result))
        }
        Action::TimelineRead => {
            let result = backend.call(request("project.get", arguments)?)?;
            Ok(Outcome::json(seen.whole(path, summary::view(&result))))
        }
        Action::Captions => {
            let result = backend.call(captions(arguments)?)?;
            Ok(Outcome::json(seen.changed(path, summary::view(&result))))
        }
        Action::ExportWait => export_wait(arguments, backend, context.cancelled, context.progress),
        Action::Transcribe => transcribe(arguments, backend, context.cancelled, context.progress),
        Action::PreviewFrame => preview(arguments, backend),
        Action::MediaLook => look(arguments, backend),
        // Made of the other tools, so made where they are: Toolbox::call.
        Action::QuickCut => Err(ApiError::failed("quick_cut is made by the toolbox")),
        Action::Narrate => narrate(arguments, backend, context.cancelled, context.progress)
            .map(|(view, said)| {
                let mut out = seen.changed(path, summary::view(&view));
                if let Some(fields) = out.as_object_mut() {
                    fields.insert("narration".to_owned(), said);
                }
                Outcome::json(out)
            })
            .or_else(|still| match still {
                Unfinished::Running(note) => Ok(Outcome::json(note)),
                Unfinished::Refused(error) => Err(error),
            }),
        Action::Pauses => pauses(arguments, backend, context.cancelled, context.progress)
            .map(|(view, removed)| {
                let mut out = seen.changed(path, summary::view(&view));
                if let Some(fields) = out.as_object_mut() {
                    fields.insert("removed".to_owned(), removed);
                }
                Outcome::json(out)
            })
            .or_else(|still| match still {
                Unfinished::Running(note) => Ok(Outcome::json(note)),
                Unfinished::Refused(error) => Err(error),
            }),
        Action::Duck => {
            let (view, ducked) = duck(arguments, backend)?;
            let mut out = seen.changed(path, summary::view(&view));
            if let Some(fields) = out.as_object_mut() {
                fields.insert("ducked".to_owned(), ducked);
            }
            Ok(Outcome::json(out))
        }
        Action::Transitions => {
            let (view, cuts) = transitions(arguments, backend)?;
            let mut out = seen.changed(path, summary::view(&view));
            if let Some(fields) = out.as_object_mut() {
                fields.insert("cuts".to_owned(), json!(cuts));
            }
            Ok(Outcome::json(out))
        }
        Action::Mask => {
            let result = backend.call(mask(arguments)?)?;
            Ok(Outcome::json(seen.changed(path, summary::view(&result))))
        }
    }
}

/// `clip_masks`: a clip patch with only its masks.
fn mask(mut arguments: Value) -> Result<Request, ApiError> {
    let invalid = |why: &str| ApiError::invalid(format!("invalid arguments: {why}"));
    let fields = arguments
        .as_object_mut()
        .ok_or_else(|| invalid("the arguments are an object"))?;
    let path = fields
        .remove("path")
        .ok_or_else(|| invalid("missing field `path`"))?;
    let clip = fields
        .remove("clipId")
        .ok_or_else(|| invalid("missing field `clipId`"))?;
    let masks = fields
        .remove("masks")
        .ok_or_else(|| invalid("missing field `masks`"))?;
    if let Some(unknown) = fields.keys().next() {
        return Err(invalid(&format!("unknown field `{unknown}`")));
    }
    edit(
        "updateClip",
        json!({ "path": path, "clipId": clip, "patch": { "masks": masks } }),
    )
}

/// `captions_add`: one `placeCaptions`, on a caption lane of their own.
fn captions(mut arguments: Value) -> Result<Request, ApiError> {
    let invalid = |why: &str| ApiError::invalid(format!("invalid arguments: {why}"));
    let fields = arguments
        .as_object_mut()
        .ok_or_else(|| invalid("the arguments are an object"))?;
    let path = fields
        .remove("path")
        .ok_or_else(|| invalid("missing field `path`"))?;
    let captions = match fields.remove("captions") {
        Some(Value::Array(captions)) if !captions.is_empty() => captions,
        _ => return Err(invalid("`captions` is a list of {start, end, text}")),
    };
    let offset = match fields.remove("offsetY") {
        None | Some(Value::Null) => 0.35,
        Some(value) => value
            .as_f64()
            .ok_or_else(|| invalid("`offsetY` is a number"))?,
    };
    let style = match fields.remove("style") {
        None | Some(Value::Null) => json!({
            "fontFamily": "Hanken Grotesk",
            "fontSize": 0.04,
            "fontWeight": 600,
        }),
        // Some words' looks are about one title's words, not every
        // caption's, so a style's runs do not carry over.
        Some(Value::Object(mut style)) => {
            style.remove("runs");
            Value::Object(style)
        }
        Some(_) => return Err(invalid("`style` is an object")),
    };
    if let Some(unknown) = fields.keys().next() {
        return Err(invalid(&format!("unknown field `{unknown}`")));
    }
    let mut cues = Vec::with_capacity(captions.len());
    for (index, caption) in captions.iter().enumerate() {
        let number = |key: &str| caption.get(key).and_then(Value::as_f64);
        let (Some(start), Some(end), Some(text)) = (
            number("start"),
            number("end"),
            caption.get("text").and_then(Value::as_str),
        ) else {
            return Err(invalid(&format!(
                "caption {index} needs a start, an end and a text"
            )));
        };
        if !(start >= 0.0 && end > start) {
            return Err(invalid(&format!(
                "caption {index} ends at {end} s, not after its start at {start} s"
            )));
        }
        cues.push(json!({ "start": start, "duration": end - start, "text": text }));
    }
    let mut style = style;
    style["content"] = json!("");
    request(
        "edit.apply",
        json!({
            "path": path,
            "command": {
                "op": "placeCaptions",
                "trackId": null,
                "look": { "style": style, "offsetY": offset },
                "cues": cues,
            },
        }),
    )
}

/// The `timeoutSeconds` taken out of `arguments`: `default` when absent,
/// [`WAIT_LONGEST`] at most.
fn take_timeout(arguments: &mut Value, default: f64) -> Result<f64, ApiError> {
    match arguments
        .as_object_mut()
        .and_then(|fields| fields.remove("timeoutSeconds"))
    {
        None | Some(Value::Null) => Ok(default),
        Some(value) => Ok(value
            .as_f64()
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .ok_or_else(|| {
                ApiError::invalid("invalid arguments: `timeoutSeconds` is a number of seconds")
            })?
            .min(WAIT_LONGEST)),
    }
}

/// `export_wait`: the job's status once it has ended, or when the time is
/// up, with progress reported on the way.
fn export_wait(
    mut arguments: Value,
    backend: &mut dyn Backend,
    cancelled: &AtomicBool,
    progress: Option<&dyn Fn(f64, f64, String)>,
) -> Result<Outcome, ApiError> {
    let timeout = take_timeout(&mut arguments, WAIT_DEFAULT)?;
    wait_job(arguments, timeout, backend, cancelled, progress).map(Outcome::json)
}

/// `captions_transcribe`: the hearing begun, its job waited for, and what
/// was heard handed back - the segments with their own times, which is
/// what makes captions meet the mouth.
fn transcribe(
    mut arguments: Value,
    backend: &mut dyn Backend,
    cancelled: &AtomicBool,
    progress: Option<&dyn Fn(f64, f64, String)>,
) -> Result<Outcome, ApiError> {
    let timeout = take_timeout(&mut arguments, TRANSCRIBE_DEFAULT)?;
    let clip = arguments.get("clipId").cloned().unwrap_or(Value::Null);
    let started = backend.call(request("captions.transcribe", arguments)?)?;
    let job = started
        .get("job")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::failed("the transcription began without naming its job"))?
        .to_owned();
    let status = wait_job(json!({ "job": job }), timeout, backend, cancelled, progress)?;
    match status["state"].as_str().unwrap_or_default() {
        "done" => Ok(Outcome::json(json!({
            "job": job,
            "clipId": clip,
            "state": "done",
            "sourceStart": status.get("sourceStart").cloned().unwrap_or(Value::Null),
            "segments": status.get("segments").cloned().unwrap_or_else(|| json!([])),
        }))),
        "running" => Ok(Outcome::json(json!({
            "job": job,
            "clipId": clip,
            "state": "running",
            "note": "still hearing: follow `job` with export_wait; its status carries the segments once done",
        }))),
        _ => Err(job_failure(&status, "the transcription did not finish")),
    }
}

/// The error a job ended in, or `fallback` when its status names none.
fn job_failure(status: &Value, fallback: &str) -> ApiError {
    status
        .get("error")
        .cloned()
        .and_then(|error| serde_json::from_value::<ApiError>(error).ok())
        .unwrap_or_else(|| ApiError::failed(fallback))
}

/// A number among `arguments`, when it is there.
fn number(arguments: &Value, field: &str) -> Result<Option<f64>, ApiError> {
    match arguments.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(given) => given
            .as_f64()
            .filter(|number| number.is_finite())
            .map(Some)
            .ok_or_else(|| ApiError::invalid(format!("invalid arguments: `{field}` is a number"))),
    }
}

/// A string among `arguments`, when it is there.
fn text<'a>(arguments: &'a Value, field: &str) -> Result<Option<&'a str>, ApiError> {
    match arguments.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(given)) => Ok(Some(given)),
        Some(_) => Err(ApiError::invalid(format!(
            "invalid arguments: `{field}` is a string"
        ))),
    }
}

/// Why a narration did not come back laid.
pub(crate) enum Unfinished {
    /// The reading goes on past the wait; what to tell the agent of it.
    Running(Value),
    /// It was refused, or failed.
    Refused(ApiError),
}

impl From<ApiError> for Unfinished {
    fn from(error: ApiError) -> Self {
        Unfinished::Refused(error)
    }
}

/// A narration read into a file and imported into the bin.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Read {
    /// The sound file, in the project's folder.
    pub file: String,
    /// Its id in the bin.
    pub media: String,
    /// How long it is, in seconds.
    pub seconds: f64,
    /// The model it was read by.
    pub model: String,
    /// The voice it was read in.
    pub voice: i64,
}

/// Whether `text` is written in Chinese, Japanese or Korean, which only
/// the system voice reads in this build.
fn eastern(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            u32::from(c),
            0x1100..=0x11FF
                | 0x3040..=0x30FF
                | 0x3130..=0x318F
                | 0x31F0..=0x31FF
                | 0x3400..=0x4DBF
                | 0x4E00..=0x9FFF
                | 0xAC00..=0xD7AF
                | 0xF900..=0xFAFF
        )
    })
}

/// The model and voice `text` is read in, from what `models.list` says is
/// on this computer: those named; a named one's partner; or, naming
/// neither, the first ready of the families that read it - the system
/// voice for Chinese, Japanese and Korean, which nothing else reads in
/// this build, and for anything else the many voices, the system's, then
/// the studio's.
pub(crate) fn choose_voice(
    text: &str,
    models: &Value,
    model: Option<&str>,
    voice: Option<i64>,
) -> Result<(String, i64), ApiError> {
    let empty = Vec::new();
    let speech = models["speech"].as_array().unwrap_or(&empty);
    let voices = models["voices"].as_array().unwrap_or(&empty);
    let family_of_model = |id: &str| {
        speech
            .iter()
            .find(|known| known["id"] == id)
            .and_then(|known| known["family"].as_str())
    };
    let family_of_voice = |id: i64| {
        voices
            .iter()
            .find(|known| known["id"] == id)
            .and_then(|known| known["family"].as_str())
    };
    let downloaded = |id: &str| {
        speech
            .iter()
            .any(|known| known["id"] == id && known["downloaded"] == true)
    };
    let ready = |family: &str| {
        speech
            .iter()
            .find(|known| known["family"] == family && known["downloaded"] == true)
            .and_then(|known| known["id"].as_str())
    };
    // A family's own voice: Kokoro's Heart, the one its card grades best;
    // another's first, a recording to clone from aside.
    let own_voice = |family: &str| {
        let of = || {
            voices.iter().filter(move |known| {
                known["family"] == family && known["name"] != "chatterbox_clone"
            })
        };
        of().find(|known| known["name"] == "af_heart")
            .or_else(|| of().next())
            .and_then(|known| known["id"].as_i64())
    };
    let eastern = eastern(text);
    let (model, family) = match (model, voice) {
        (Some(model), _) => {
            let family = family_of_model(model).ok_or_else(|| {
                ApiError::invalid(format!(
                    "there is no speech model {model:?}: models_list names them"
                ))
            })?;
            if !downloaded(model) {
                return Err(ApiError::invalid(format!(
                    "{model} is not downloaded: download it with models_download (kind \"speech\")"
                )));
            }
            (model.to_owned(), family)
        }
        (None, Some(voice)) => {
            let family = family_of_voice(voice).ok_or_else(|| {
                ApiError::invalid(format!("there is no voice {voice}: models_list names them"))
            })?;
            let model = ready(family).ok_or_else(|| {
                ApiError::invalid(format!(
                    "no model that reads voice {voice} is downloaded: download one with models_download (kind \"speech\")"
                ))
            })?;
            (model.to_owned(), family)
        }
        (None, None) => {
            let order: &[&str] = if eastern {
                &["system"]
            } else {
                &["kokoro", "system", "chatterbox"]
            };
            match order
                .iter()
                .find_map(|family| Some((ready(family)?, *family)))
            {
                Some((model, family)) => (model.to_owned(), family),
                None if eastern => {
                    return Err(ApiError::invalid(
                        "nothing on this computer reads Chinese, Japanese or Korean aloud: a Mac reads them in its own voice (\"system-voice\"), and the many-voices model reads English, Spanish, Italian, Portuguese and Hindi",
                    ));
                }
                None => {
                    return Err(ApiError::invalid(
                        "no voice is downloaded to read with: download one with models_download (kind \"speech\") - \"kokoro-82m-v1.0\" is quick and light",
                    ));
                }
            }
        }
    };
    if eastern && family != "system" {
        return Err(ApiError::invalid(format!(
            "{model} does not read Chinese, Japanese or Korean in this build: leave `model` out, or name \"system-voice\", the computer's own voice"
        )));
    }
    let voice = match voice {
        Some(voice) if family_of_voice(voice) == Some(family) => voice,
        Some(voice) => {
            return Err(ApiError::invalid(format!(
                "voice {voice} is not one {model} reads with: models_list gives each voice's family"
            )));
        }
        None => own_voice(family)
            .ok_or_else(|| ApiError::failed(format!("{model} has no voice to read with")))?,
    };
    Ok((model, voice))
}

/// Reads the `text` of `arguments` aloud into the project at `path` - in
/// their `model` and `voice`, or those chosen for it, at their `speed` -
/// and imports the file into its bin: what `narration_add` and a quick
/// cut's narration share. With the editor view after the import.
pub(crate) fn read_aloud(
    path: &str,
    arguments: &Value,
    timeout: f64,
    backend: &mut dyn Backend,
    cancelled: &AtomicBool,
    progress: Option<&dyn Fn(f64, f64, String)>,
) -> Result<(Read, Value), Unfinished> {
    let words = text(arguments, "text")?
        .map(str::trim)
        .filter(|words| !words.is_empty())
        .ok_or_else(|| ApiError::invalid("invalid arguments: `text` is the words to read"))?;
    let voice = match arguments.get("voice") {
        None | Some(Value::Null) => None,
        Some(given) => Some(given.as_i64().ok_or_else(|| {
            ApiError::invalid("invalid arguments: `voice` is a voice's id, a whole number")
        })?),
    };
    let speed = number(arguments, "speed")?;
    let models = backend.call(request("models.list", json!({}))?)?;
    let (model, voice) = choose_voice(words, &models, text(arguments, "model")?, voice)?;
    let mut speak = json!({ "path": path, "text": words, "model": model, "voice": voice });
    if let Some(speed) = speed {
        speak["speed"] = json!(speed.clamp(0.25, 4.0));
    }
    let started = backend.call(request("speech.speak", speak)?)?;
    let job = started["job"]
        .as_str()
        .ok_or_else(|| ApiError::failed("the reading began without naming its job"))?
        .to_owned();
    let status = wait_job(json!({ "job": job }), timeout, backend, cancelled, progress)?;
    match status["state"].as_str().unwrap_or_default() {
        "done" => {}
        "running" => {
            return Err(Unfinished::Running(json!({
                "job": job,
                "state": "running",
                "note": "still reading: follow `job` with export_wait; once done its `output` is the sound file - import it with media_import and lay it with clip_add",
            })));
        }
        _ => return Err(job_failure(&status, "the reading did not finish").into()),
    }
    let file = status["output"]
        .as_str()
        .filter(|file| !file.is_empty())
        .ok_or_else(|| ApiError::failed("the reading finished without naming its file"))?
        .to_owned();
    let view = backend.call(request(
        "media.import",
        json!({ "path": path, "file": file }),
    )?)?;
    let summary = summary::view(&view);
    let bin = summary["media"].as_array().cloned().unwrap_or_default();
    let imported = summary["createdId"]
        .as_str()
        .and_then(|id| bin.iter().find(|media| media["id"] == id))
        .or_else(|| bin.iter().find(|media| media["path"] == file.as_str()))
        .ok_or_else(|| ApiError::failed("the narration did not reach the bin"))?;
    let read = Read {
        media: imported["id"].as_str().unwrap_or_default().to_owned(),
        seconds: imported["duration"].as_f64().unwrap_or(0.0),
        file,
        model,
        voice,
    };
    Ok((read, view))
}

/// `narration_add`: the text read aloud, the file imported and laid on
/// the timeline, and what it plays over turned down when asked. With the
/// last editor view, and what to tell of the narration.
fn narrate(
    mut arguments: Value,
    backend: &mut dyn Backend,
    cancelled: &AtomicBool,
    progress: Option<&dyn Fn(f64, f64, String)>,
) -> Result<(Value, Value), Unfinished> {
    let timeout = take_timeout(&mut arguments, NARRATE_DEFAULT)?;
    let path = text(&arguments, "path")?
        .ok_or_else(|| ApiError::invalid("invalid arguments: missing field `path`"))?
        .to_owned();
    let start = number(&arguments, "start")?.unwrap_or(0.0).max(0.0);
    let music = number(&arguments, "musicVolume")?.map(|volume| volume.clamp(0.0, 1.0));
    let track = text(&arguments, "trackId")?.map(str::to_owned);
    let (read, _) = read_aloud(&path, &arguments, timeout, backend, cancelled, progress)?;
    let command = match &track {
        Some(track) => {
            json!({ "op": "addClip", "mediaId": read.media, "trackId": track, "start": start })
        }
        None => json!({ "op": "addClipAtFirstFree", "mediaId": read.media, "start": start }),
    };
    let mut view = backend.call(request(
        "edit.apply",
        json!({ "path": path, "command": command }),
    )?)?;
    let laid = summary::view(&view);
    let clip = laid["createdId"]
        .as_str()
        .and_then(|id| {
            laid["timeline"]["clips"]
                .as_array()?
                .iter()
                .find(|clip| clip["id"] == id)
        })
        .cloned()
        .ok_or_else(|| ApiError::failed("the narration was laid without an id"))?;
    let id = clip["id"].as_str().unwrap_or_default().to_owned();
    let from = clip["start"].as_f64().unwrap_or(start);
    let to = clip["end"].as_f64().unwrap_or(from + read.seconds);
    let mut turned = 0;
    if let Some(volume) = music {
        let under = turn_down(&laid, &id, from, to, volume);
        turned = under.len();
        if !under.is_empty() {
            view = backend.call(request(
                "edit.apply",
                json!({ "path": path, "command": { "op": "batch", "commands": under } }),
            )?)?;
        }
    }
    let said = json!({
        "clipId": id,
        "mediaId": read.media,
        "file": read.file,
        "start": from,
        "duration": round3(to - from),
        "model": read.model,
        "voice": read.voice,
        "turnedDown": turned,
    });
    Ok((view, said))
}

/// The `updateClip`s that turn every sound clip of `summary`'s timeline
/// playing between `from` and `to` - `clip` aside - down to `volume`.
pub(crate) fn turn_down(
    summary: &Value,
    clip: &str,
    from: f64,
    to: f64,
    volume: f64,
) -> Vec<Value> {
    summary["timeline"]["clips"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|other| other["kind"] == "audio" && other["id"] != clip)
        .filter(|other| {
            other["start"].as_f64().unwrap_or(f64::MAX) < to
                && other["end"].as_f64().unwrap_or(0.0) > from
        })
        .map(|other| {
            json!({ "op": "updateClip", "clipId": other["id"], "patch": { "volume": volume } })
        })
        .collect()
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// How far apart a clip's end and the next one's start may be and still
/// be a cut: a frame at 50 fps.
const CUT_SLACK: f64 = 0.02;

/// Whether a clip can have a transition on its cut in: a picture of some
/// kind - not a sound, a layer, or a transition laid as a clip.
fn takes_transition(clip: &Value) -> bool {
    matches!(
        clip["kind"].as_str(),
        Some("video" | "image" | "timeline" | "text" | "shape")
    )
}

/// The lane of `clips` with the most videos and pictures.
pub(crate) fn picture_lane(clips: &[Value]) -> Option<String> {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for clip in clips
        .iter()
        .filter(|clip| matches!(clip["kind"].as_str(), Some("video" | "image")))
    {
        let Some(lane) = clip["track"].as_str() else {
            continue;
        };
        match counts.iter_mut().find(|(known, _)| *known == lane) {
            Some((_, count)) => *count += 1,
            None => counts.push((lane, 1)),
        }
    }
    counts
        .into_iter()
        .rev()
        .max_by_key(|(_, count)| *count)
        .map(|(lane, _)| lane.to_owned())
}

/// The `updateClip`s that put `transition` - or, with none, take it off -
/// on every cut of `lane`, into the clips `only` names when it names any:
/// each clip that starts where the one before it ends, its transition
/// `duration` long, or half the shorter of the two where that is less, and
/// none where that leaves under the shortest the document keeps.
pub(crate) fn cut_commands(
    clips: &[Value],
    lane: &str,
    only: Option<&[String]>,
    transition: Option<&str>,
    duration: f64,
) -> Vec<Value> {
    let seconds = |clip: &Value, key: &str| clip[key].as_f64().unwrap_or(0.0);
    let mut on: Vec<&Value> = clips
        .iter()
        .filter(|clip| clip["track"] == lane && takes_transition(clip))
        .collect();
    on.sort_by(|a, b| seconds(a, "start").total_cmp(&seconds(b, "start")));
    let wanted =
        |clip: &Value| only.is_none_or(|only| only.iter().any(|id| clip["id"] == id.as_str()));
    let Some(transition) = transition else {
        return on
            .into_iter()
            .filter(|clip| clip.get("transitionIn").is_some() && wanted(clip))
            .map(|clip| {
                json!({ "op": "updateClip", "clipId": clip["id"], "patch": { "transitionIn": null } })
            })
            .collect();
    };
    on.windows(2)
        .filter_map(|pair| {
            let (before, after) = (pair[0], pair[1]);
            if (seconds(after, "start") - seconds(before, "end")).abs() > CUT_SLACK
                || !wanted(after)
            {
                return None;
            }
            let room = seconds(before, "duration").min(seconds(after, "duration")) / 2.0;
            let length = duration.min(room);
            (length >= TRANSITION_SHORTEST).then(|| {
                json!({ "op": "updateClip", "clipId": after["id"],
                        "patch": { "transitionIn": { "id": transition, "duration": round3(length) } } })
            })
        })
        .collect()
}

/// The document an editor view carries, read as its file is read.
fn document_of(view: &Value) -> Result<concat_doc::Document<concat_doc::model::Model>, ApiError> {
    concat_doc::file::read(view["project"].to_string().as_bytes())
        .map(|opened| opened.document)
        .map_err(|error| ApiError::failed(format!("the project could not be read: {error}")))
}

/// A clip's id, as the document has it.
fn clip_id(clip: &str) -> Result<concat_doc::model::ItemId, ApiError> {
    clip.parse()
        .map_err(|_| ApiError::invalid(format!("{clip:?} is no clip's id")))
}

/// `[start, end]` spans of seconds from a reply's array of them.
fn spans_of(given: &Value) -> Vec<[f64; 2]> {
    given
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|span| Some([span.get(0)?.as_f64()?, span.get(1)?.as_f64()?]))
        .collect()
}

/// Spans of seconds as spans of ticks, as the API reads them from JSON.
fn ticked(spans: &[[f64; 2]]) -> concat_doc::commands::Speech {
    use concat_doc::Tick;
    spans
        .iter()
        .filter_map(|[a, b]| {
            Some((
                Tick::from_display_seconds(a.max(0.0))?,
                Tick::from_display_seconds(b.max(0.0))?,
            ))
        })
        .collect()
}

fn ticks_long(seconds: f64) -> concat_doc::TickDur {
    concat_doc::TickDur::from_display_seconds(seconds.max(0.0)).unwrap_or(concat_doc::TickDur::ZERO)
}

/// The first transcriber on this machine: one that hears every language
/// before one that hears English alone.
fn default_transcriber(backend: &mut dyn Backend) -> Result<String, ApiError> {
    let models = backend.call(request("models.list", json!({}))?)?;
    let downloaded: Vec<&Value> = models["transcribers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| model["downloaded"] == true)
        .collect();
    downloaded
        .iter()
        .find(|model| model["englishOnly"] != true)
        .or(downloaded.first())
        .and_then(|model| model["id"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| {
            ApiError::invalid(
                "fillers are heard with a transcriber, and none is downloaded: models_download one from models_list",
            )
        })
}

/// `pauses_remove`: the clip's speech heard, its fillers too when asked,
/// and its pauses cut in one `removePauses`. With the editor view after
/// it (as it was, when there was nothing to cut) and what was cut.
fn pauses(
    mut arguments: Value,
    backend: &mut dyn Backend,
    cancelled: &AtomicBool,
    progress: Option<&dyn Fn(f64, f64, String)>,
) -> Result<(Value, Value), Unfinished> {
    let timeout = take_timeout(&mut arguments, TRANSCRIBE_DEFAULT)?;
    let missing =
        |field: &str| ApiError::invalid(format!("invalid arguments: missing field `{field}`"));
    let path = text(&arguments, "path")?
        .ok_or_else(|| missing("path"))?
        .to_owned();
    let clip = text(&arguments, "clipId")?
        .ok_or_else(|| missing("clipId"))?
        .to_owned();
    let longest = number(&arguments, "longest")?
        .unwrap_or(concat_api::wire::PAUSE_LONGEST)
        .max(0.0);
    let keep = number(&arguments, "keep")?
        .unwrap_or(concat_api::wire::PAUSE_KEEP)
        .max(0.0);
    let fillers = match arguments.get("fillers") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(on)) => *on,
        Some(_) => {
            return Err(ApiError::invalid("invalid arguments: `fillers` is true or false").into());
        }
    };
    let view = backend.call(request("project.get", json!({ "path": path }))?)?;
    let document = document_of(&view)?;
    let model = document.tables();
    let id = clip_id(&clip)?;
    let sound = concat_doc::commands::sounded(model, id)
        .ok_or_else(|| ApiError::invalid(format!("clip {clip} plays no sound to hear")))?;
    let heard = backend.call(request(
        "media.speech",
        json!({ "file": sound.path, "stream": sound.stream, "from": sound.from, "to": sound.to }),
    )?)?;
    let mut sounding = spans_of(&heard["speech"]);
    sounding.extend(spans_of(&heard["loud"]));
    sounding.sort_by(|a, b| a[0].total_cmp(&b[0]));

    let mut filled: Vec<[f64; 2]> = Vec::new();
    if fillers {
        let transcriber = match text(&arguments, "model")? {
            Some(model) => model.to_owned(),
            None => default_transcriber(backend)?,
        };
        let mut ask =
            json!({ "path": path, "clipId": clip, "model": transcriber, "verbatim": true });
        if let Some(language) = text(&arguments, "language")? {
            ask["language"] = json!(language);
        }
        let started = backend.call(request("captions.transcribe", ask)?)?;
        let job = started["job"]
            .as_str()
            .ok_or_else(|| ApiError::failed("the transcription began without naming its job"))?
            .to_owned();
        let status = wait_job(json!({ "job": job }), timeout, backend, cancelled, progress)?;
        match status["state"].as_str().unwrap_or_default() {
            "done" => {}
            "running" => {
                return Err(Unfinished::Running(json!({
                    "job": job,
                    "state": "running",
                    "note": "still hearing the clip word for word: wait for `job` with export_wait, then call pauses_remove again with a longer timeoutSeconds",
                })));
            }
            _ => return Err(job_failure(&status, "the transcription did not finish").into()),
        }
        let from = status["sourceStart"].as_f64().unwrap_or(sound.from);
        for segment in status["segments"].as_array().into_iter().flatten() {
            for word in segment["words"].as_array().into_iter().flatten() {
                if word["filler"] == true
                    && let (Some(start), Some(end)) = (word["start"].as_f64(), word["end"].as_f64())
                {
                    filled.push([from + start, from + end]);
                }
            }
        }
    }

    let cuts = concat_doc::commands::pause_cuts(
        model,
        id,
        &ticked(&sounding),
        &ticked(&filled),
        ticks_long(longest),
        ticks_long(keep),
    )
    .map_err(|error| ApiError::invalid(error.to_string()))?;
    let seconds: f64 = cuts
        .iter()
        .map(|(a, b)| (*b - *a).get() as f64 / concat_doc::TICKS_PER_SECOND as f64)
        .sum();
    let removed = json!({
        "clipId": clip,
        "pauses": cuts.len(),
        "fillers": filled.len(),
        "seconds": round3(seconds),
    });
    if cuts.is_empty() {
        return Ok((view, removed));
    }
    let view = backend.call(request(
        "edit.apply",
        json!({ "path": path, "command": {
            "op": "removePauses", "clipId": clip, "speech": sounding, "fillers": filled,
            "longest": longest, "keep": keep,
        } }),
    )?)?;
    Ok((view, removed))
}

/// `music_duck`: each voice's speech heard, and the clip keyed down under
/// it in one `duckClip`. With the editor view after it and what was heard.
fn duck(arguments: Value, backend: &mut dyn Backend) -> Result<(Value, Value), ApiError> {
    let missing =
        |field: &str| ApiError::invalid(format!("invalid arguments: missing field `{field}`"));
    let path = text(&arguments, "path")?.ok_or_else(|| missing("path"))?;
    let clip = text(&arguments, "clipId")?.ok_or_else(|| missing("clipId"))?;
    let level = number(&arguments, "level")?
        .unwrap_or(concat_api::wire::DUCK_LEVEL)
        .clamp(0.0, 1.0);
    let fade = number(&arguments, "fade")?
        .unwrap_or(concat_api::wire::DUCK_FADE)
        .max(0.0);
    let view = backend.call(request("project.get", json!({ "path": path }))?)?;
    let document = document_of(&view)?;
    let model = document.tables();
    let id = clip_id(clip)?;
    let named: Option<Vec<concat_doc::model::ItemId>> = match arguments.get("voiceClipIds") {
        None | Some(Value::Null) => None,
        Some(Value::Array(ids)) => Some(
            ids.iter()
                .map(|id| clip_id(id.as_str().unwrap_or_default()))
                .collect::<Result<_, _>>()?,
        ),
        Some(_) => {
            return Err(ApiError::invalid(
                "invalid arguments: `voiceClipIds` is a list of clip ids",
            ));
        }
    };
    let voices = match named {
        Some(named) => named,
        None => concat_doc::commands::speakers_over(model, id)
            .ok_or_else(|| ApiError::invalid(format!("no clip {clip} on the timeline")))?,
    };
    // One hearing a stretch of a file, however many clips play it.
    let mut heard: HashMap<String, Vec<[f64; 2]>> = HashMap::new();
    let mut spoken: Vec<(String, Vec<[f64; 2]>)> = Vec::new();
    for voice in voices {
        let Some(sound) = concat_doc::commands::sounded(model, voice) else {
            continue;
        };
        let key = format!(
            "{}|{:?}|{}|{}",
            sound.path, sound.stream, sound.from, sound.to
        );
        if !heard.contains_key(&key) {
            let reply = backend.call(request(
                "media.speech",
                json!({ "file": sound.path, "stream": sound.stream, "from": sound.from, "to": sound.to }),
            )?)?;
            heard.insert(key.clone(), spans_of(&reply["speech"]));
        }
        spoken.push((voice.to_string(), heard[&key].clone()));
    }
    let keys = concat_doc::commands::duck_keys(
        model,
        id,
        &spoken
            .iter()
            .filter_map(|(voice, speech)| Some((clip_id(voice).ok()?, ticked(speech))))
            .collect::<Vec<_>>(),
        level,
        ticks_long(fade),
    )
    .map_err(|error| ApiError::invalid(error.to_string()))?;
    let voices: Vec<Value> = spoken
        .iter()
        .map(|(voice, speech)| json!({ "clipId": voice, "speech": speech }))
        .collect();
    let view = backend.call(request(
        "edit.apply",
        json!({ "path": path, "command": {
            "op": "duckClip", "clipId": clip, "voices": voices, "level": level, "fade": fade,
        } }),
    )?)?;
    let ducked = json!({
        "clipId": clip,
        "voices": spoken.iter().map(|(voice, _)| voice).collect::<Vec<_>>(),
        "keys": keys.len(),
        "level": level,
    });
    Ok((view, ducked))
}

/// `transitions_set`: one transition on every cut of a lane, as one
/// batch. With the editor view after it and how many cuts it set.
fn transitions(arguments: Value, backend: &mut dyn Backend) -> Result<(Value, usize), ApiError> {
    let path = text(&arguments, "path")?
        .ok_or_else(|| ApiError::invalid("invalid arguments: missing field `path`"))?;
    let id = text(&arguments, "id")?.unwrap_or(CROSS_FADE);
    let duration = number(&arguments, "duration")?.unwrap_or(TRANSITION_DEFAULT);
    if duration < TRANSITION_SHORTEST {
        return Err(ApiError::invalid(format!(
            "invalid arguments: a transition lasts at least {TRANSITION_SHORTEST} s"
        )));
    }
    let only: Option<Vec<String>> = match arguments.get("clipIds") {
        None | Some(Value::Null) => None,
        Some(Value::Array(ids)) => Some(
            ids.iter()
                .map(|id| id.as_str().map(str::to_owned))
                .collect::<Option<_>>()
                .ok_or_else(|| ApiError::invalid("invalid arguments: `clipIds` are clip ids"))?,
        ),
        Some(_) => {
            return Err(ApiError::invalid(
                "invalid arguments: `clipIds` is a list of clip ids",
            ));
        }
    };
    let transition = if id == "none" {
        None
    } else {
        // A package this build has: one it does not know renders as a
        // plain cut, which would say nothing of the mistake.
        let known = backend.call(request("catalogue.list", json!({ "kind": "transition" }))?)?;
        if !known
            .as_array()
            .is_some_and(|packages| packages.iter().any(|package| package["id"] == id))
        {
            return Err(ApiError::invalid(format!(
                "there is no transition {id:?}: effects_list with kind \"transition\" names them"
            )));
        }
        Some(id)
    };
    let read = backend.call(request("project.get", json!({ "path": path }))?)?;
    let clips = summary::view(&read)["timeline"]["clips"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let lane = match text(&arguments, "trackId")? {
        Some(lane) => lane.to_owned(),
        None => picture_lane(&clips).ok_or_else(|| {
            ApiError::invalid(
                "there are no videos or pictures on the timeline to put transitions between",
            )
        })?,
    };
    let commands = cut_commands(&clips, &lane, only.as_deref(), transition, duration);
    if commands.is_empty() {
        return Err(ApiError::invalid(match transition {
            Some(_) => {
                "there is no cut on that lane to put a transition on: no clip there starts where another ends, or the clips are too short for one"
            }
            None => "no clip on that lane has a transition to take off",
        }));
    }
    let count = commands.len();
    let view = backend.call(request(
        "edit.apply",
        json!({ "path": path, "command": { "op": "batch", "commands": commands } }),
    )?)?;
    Ok((view, count))
}

/// A job's status once it has ended, or when the time is up (with a note
/// saying so), with progress reported on the way. `arguments` name the
/// job, as `export.status` takes it.
fn wait_job(
    arguments: Value,
    timeout: f64,
    backend: &mut dyn Backend,
    cancelled: &AtomicBool,
    progress: Option<&dyn Fn(f64, f64, String)>,
) -> Result<Value, ApiError> {
    let status = request("export.status", arguments)?;
    let until = Instant::now() + Duration::from_secs_f64(timeout);
    let mut reported = -1.0_f64;
    loop {
        let mut current = backend.call(status.clone())?;
        let running = current["state"] == "running";
        if let Some(progress) = progress {
            let stage = current["stage"].as_str().unwrap_or_default();
            let fraction = current["fraction"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
            let overall = if running {
                // Short of 100 until the job has ended: a last stage done
                // is not yet a file written.
                ((stage_place(stage) + fraction) / STAGE_PLACES * 100.0).min(99.9)
            } else {
                100.0
            };
            // A progress value must rise; a stage that starts over at 0
            // says nothing new until it passes where the last one was.
            if overall > reported {
                reported = overall;
                let frames = match (current["frame"].as_i64(), current["total"].as_i64()) {
                    (Some(frame), Some(total)) if total > 0 => format!(" {frame}/{total}"),
                    _ => String::new(),
                };
                let state = current["state"].as_str().unwrap_or_default();
                progress(
                    (overall * 10.0).round() / 10.0,
                    100.0,
                    format!("{state} {stage}{frames}").trim().to_owned(),
                );
            }
        }
        if !running {
            return Ok(current);
        }
        if cancelled.load(Ordering::Relaxed) {
            return Err(ApiError::new(
                ErrorCode::Cancelled,
                "stopped waiting; the job goes on",
            ));
        }
        if Instant::now() >= until {
            current["note"] = json!("still running: call export_wait again, or export_status");
            return Ok(current);
        }
        std::thread::sleep(POLL);
    }
}

/// `preview_frame`: the picture as an image, or the file written.
/// `media_look`: the sheet as an image, and which instant each picture
/// is, said so the agent can name the moment it chooses.
fn look(arguments: Value, backend: &mut dyn Backend) -> Result<Outcome, ApiError> {
    let result = backend.call(request("media.frames", arguments)?)?;
    let Some(png) = result.pointer("/picture/png").and_then(Value::as_str) else {
        return Ok(Outcome::json(result));
    };
    let times: Vec<f64> = result["times"]
        .as_array()
        .map(|times| times.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default();
    let columns = result["columns"].as_u64().unwrap_or(1).max(1);
    let still = result["still"].as_bool().unwrap_or(false);
    let text = if still {
        "A picture file: one picture, the whole of it.".to_owned()
    } else {
        let listed: Vec<String> = times.iter().map(|time| format!("{time} s")).collect();
        let length = result["duration"]
            .as_f64()
            .map(|seconds| format!(" of a file {seconds:.3} s long"))
            .unwrap_or_default();
        format!(
            "{} pictures{length}, {columns} to a row, left to right then down, at: {}.",
            times.len(),
            listed.join(", ")
        )
    };
    let mut structured = result.clone();
    if let Some(picture) = structured.get_mut("picture").and_then(Value::as_object_mut) {
        picture.remove("png");
    }
    Ok(Outcome {
        content: vec![
            json!({ "type": "image", "data": png, "mimeType": "image/png" }),
            json!({ "type": "text", "text": text }),
        ],
        structured: Some(structured),
        is_error: false,
    })
}

fn preview(mut arguments: Value, backend: &mut dyn Backend) -> Result<Outcome, ApiError> {
    let wants_file = arguments
        .get("output")
        .is_some_and(|output| !output.is_null());
    let sized = ["width", "height"]
        .iter()
        .all(|key| arguments.get(*key).is_some_and(|value| !value.is_null()));
    if !wants_file && !sized {
        // The timeline's own frame, fitted within PREVIEW_SIDE.
        let path = arguments.get("path").cloned().unwrap_or(Value::Null);
        let view = backend.call(request("project.get", json!({ "path": path }))?)?;
        let width = view
            .pointer("/settings/width")
            .and_then(Value::as_f64)
            .unwrap_or(1920.0);
        let height = view
            .pointer("/settings/height")
            .and_then(Value::as_f64)
            .unwrap_or(1080.0);
        let scale = (PREVIEW_SIDE / width.max(height)).min(1.0);
        if let Some(fields) = arguments.as_object_mut() {
            fields.insert(
                "width".to_owned(),
                json!(((width * scale).round() as u32).max(1)),
            );
            fields.insert(
                "height".to_owned(),
                json!(((height * scale).round() as u32).max(1)),
            );
        }
    }
    let time = arguments.get("time").cloned().unwrap_or(Value::Null);
    let result = backend.call(request("preview.frame", arguments)?)?;
    let Some(png) = result.get("png").and_then(Value::as_str) else {
        return Ok(Outcome::json(result));
    };
    Ok(Outcome {
        content: vec![
            json!({ "type": "image", "data": png, "mimeType": "image/png" }),
            json!({
                "type": "text",
                "text": format!("The frame at {time} s, {}×{}.", result["width"], result["height"]),
            }),
        ],
        structured: Some(
            json!({ "width": result["width"], "height": result["height"], "time": time }),
        ),
        is_error: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::check;

    /// One call each tool may take, as an agent would write it.
    fn samples() -> Vec<(&'static str, Value)> {
        vec![
            (
                "quick_cut",
                json!({ "path": "/tmp/Cut", "request": "30 s vertical, fast", "previous": { "pace": "calm" } }),
            ),
            ("concat_version", json!({})),
            ("project_list", json!({})),
            (
                "project_create",
                json!({ "location": "/tmp", "name": "Cut", "video": { "width": 1080, "height": 1920, "rateNum": 30, "rateDen": 1 } }),
            ),
            ("project_open", json!({ "path": "/tmp/Cut" })),
            ("project_save", json!({ "path": "/tmp/Cut" })),
            ("project_close", json!({ "path": "/tmp/Cut", "save": true })),
            ("timeline_read", json!({ "path": "/tmp/Cut" })),
            ("project_get", json!({ "path": "/tmp/Cut" })),
            (
                "project_set_video",
                json!({ "path": "/tmp/Cut", "video": { "width": 1920, "height": 1080, "rateNum": 30000, "rateDen": 1001 } }),
            ),
            ("media_probe", json!({ "path": "/tmp/a.mp4" })),
            (
                "media_import",
                json!({ "path": "/tmp/Cut", "file": "/tmp/a.mp4" }),
            ),
            (
                "media_look",
                json!({ "file": "/tmp/a.mp4", "from": 2.0, "to": 8.0, "count": 4, "width": 320 }),
            ),
            (
                "media_beats",
                json!({ "path": "/tmp/Cut", "file": "/tmp/song.mp3" }),
            ),
            (
                "edit_apply",
                json!({ "path": "/tmp/Cut", "command": { "op": "addTrack" } }),
            ),
            ("edit_undo", json!({ "path": "/tmp/Cut" })),
            ("edit_redo", json!({ "path": "/tmp/Cut" })),
            (
                "clip_add",
                json!({ "path": "/tmp/Cut", "mediaId": "m1", "trackId": "t1", "start": 2.5 }),
            ),
            (
                "clip_trim",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "edge": "end", "delta": -1.0, "ripple": true }),
            ),
            (
                "clips_split",
                json!({ "path": "/tmp/Cut", "clipIds": ["c1"], "time": 3.0 }),
            ),
            (
                "clips_move",
                json!({ "path": "/tmp/Cut", "moves": [{ "clipId": "c1", "start": 0.0, "trackId": "t2" }] }),
            ),
            (
                "clips_move_to_new_lane",
                json!({ "path": "/tmp/Cut", "moves": [{ "clipId": "c1", "start": 2.0 }], "bottom": true }),
            ),
            (
                "clips_remove",
                json!({ "path": "/tmp/Cut", "clipIds": ["c1"], "ripple": false }),
            ),
            (
                "clip_update",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "patch": { "volume": 0.5, "crop": null, "transitionIn": { "id": "cross-fade", "duration": 0.5 }, "videoEffects": [{ "id": "concat.warm", "params": { "amount": 0.4 } }] } }),
            ),
            (
                "clip_transform",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "scale": 1.2, "rotation": 15.0 }),
            ),
            (
                "clip_speed",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "speed": 0.5 }),
            ),
            (
                "title_add",
                json!({ "path": "/tmp/Cut", "start": 1.0, "duration": 3.0, "above": true, "style": { "content": "Hello", "fontSize": 0.08, "align": "left" }, "offsetY": -0.3 }),
            ),
            (
                "title_style_words",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "start": 0, "end": 4, "patch": { "color": "#ffd400", "fontWeight": 800 } }),
            ),
            (
                "title_clear_word_styles",
                json!({ "path": "/tmp/Cut", "clipId": "c1" }),
            ),
            (
                "captions_add",
                json!({ "path": "/tmp/Cut", "captions": [{ "start": 0.0, "end": 1.5, "text": "Hi" }], "style": { "color": "#ffff00" }, "offsetY": 0.3 }),
            ),
            (
                "captions_transcribe",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "model": "base", "language": "zh", "timeoutSeconds": 5 }),
            ),
            (
                "captions_place",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "segments": [{ "start": 0.4, "end": 1.6, "text": "你好", "words": [{ "start": 0.4, "end": 1.6, "text": "你好" }] }], "placement": "bottom" }),
            ),
            ("models_list", json!({})),
            (
                "models_download",
                json!({ "kind": "transcriber", "id": "base" }),
            ),
            (
                "keyframe_set",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "property": "scale", "at": 0.0, "value": 1.0, "ease": [0.42, 0.0, 0.58, 1.0] }),
            ),
            (
                "keyframe_clear",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "property": "opacity", "at": 1.0 }),
            ),
            (
                "effect_layer_add",
                json!({ "path": "/tmp/Cut", "start": 0.0, "duration": 2.0, "effectId": "concat.warm", "name": "Warm", "trackId": null }),
            ),
            (
                "effect_key_set",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "entry": 0, "key": "amount", "at": 0.5, "value": 0.8 }),
            ),
            ("track_add", json!({ "path": "/tmp/Cut", "bottom": false })),
            (
                "clips_add_sequence",
                json!({ "path": "/tmp/Cut", "mediaIds": ["m1", "m2"], "start": 0.0 }),
            ),
            (
                "clips_add_ranges",
                json!({ "path": "/tmp/Cut", "ranges": [{ "mediaId": "m1", "from": 30.0, "to": 34.5 }, { "mediaId": "m1", "from": 10.0, "to": 12.0 }], "start": 0.0 }),
            ),
            (
                "clip_masks",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "masks": [{ "id": "heart", "source": { "kind": "shape", "shape": "heart", "width": 0.5, "height": 0.5 }, "mode": "add", "feather": 0.1, "invert": true }] }),
            ),
            (
                "mask_key_set",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "maskId": "heart", "number": "feather", "at": 0.5, "value": 0.3 }),
            ),
            (
                "clip_stabilize",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "stabilize": { "smoothness": 0.7, "maxZoom": 1.2, "tripod": false } }),
            ),
            (
                "clip_frame",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "framing": "fill" }),
            ),
            (
                "timeline_background",
                json!({ "path": "/tmp/Cut", "timelineId": "tl1", "background": { "kind": "blur", "amount": 0.5 } }),
            ),
            (
                "timeline_linkage",
                json!({ "path": "/tmp/Cut", "timelineId": "tl1", "on": false }),
            ),
            ("effects_list", json!({ "kind": "transition" })),
            (
                "transitions_set",
                json!({ "path": "/tmp/Cut", "id": "concat.fade-black", "duration": 0.4, "trackId": "t1", "clipIds": ["c2"] }),
            ),
            (
                "narration_add",
                json!({ "path": "/tmp/Cut", "text": "秋天的京都。", "start": 0.5, "speed": 1.1, "musicVolume": 0.3, "timeoutSeconds": 60 }),
            ),
            (
                "pauses_remove",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "longest": 0.4, "keep": 0.1, "fillers": true, "model": "small", "language": "zh", "timeoutSeconds": 120 }),
            ),
            (
                "music_duck",
                json!({ "path": "/tmp/Cut", "clipId": "c2", "voiceClipIds": ["c1"], "level": 0.3, "fade": 0.2 }),
            ),
            (
                "media_speech",
                json!({ "file": "/tmp/talk.mp4", "stream": 0, "from": 2.0, "to": 12.0 }),
            ),
            ("template_list", json!({})),
            ("shapes_list", json!({})),
            ("clips_bounds", json!({ "path": "/tmp/Cut" })),
            (
                "project_cover",
                json!({ "path": "/tmp/Cut", "output": "/tmp/cover.png", "width": 270, "height": 480 }),
            ),
            (
                "template_instantiate",
                json!({ "template": "/t", "location": "/tmp", "name": "From", "fills": [{ "mediaId": "m1", "file": "/tmp/a.mp4" }] }),
            ),
            (
                "export_start",
                json!({ "path": "/tmp/Cut", "output": "/tmp/cut.mp4", "crf": 23, "codec": "h264" }),
            ),
            ("export_status", json!({ "job": "j1" })),
            ("export_wait", json!({ "job": "j1", "timeoutSeconds": 5 })),
            ("export_cancel", json!({ "job": "j1" })),
            (
                "preview_frame",
                json!({ "path": "/tmp/Cut", "time": 1.5, "width": 320, "height": 180 }),
            ),
        ]
    }

    #[test]
    fn every_tool_has_a_schema_and_a_sample_and_names_are_unique() {
        let toolbox = Toolbox::new();
        let listed = toolbox.list();
        let samples = samples();
        assert_eq!(listed.len(), samples.len(), "a sample for every tool");
        let mut names: Vec<&str> = listed
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), listed.len(), "unique names");
        for tool in &listed {
            let name = tool["name"].as_str().expect("named");
            assert!(
                name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "{name}"
            );
            assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
            assert!(
                tool["description"]
                    .as_str()
                    .is_some_and(|text| text.len() > 40),
                "{name}"
            );
        }
    }

    /// The round trip: what each tool's schema accepts is what its Rust
    /// type reads, and what the Rust type writes the schema accepts.
    #[test]
    fn every_sample_fits_its_schema_and_reads_as_its_request() {
        let toolbox = Toolbox::new();
        for (name, sample) in samples() {
            let (tool, schema) = toolbox.find(name).unwrap_or_else(|| panic!("no {name}"));
            check(schema, &sample, schema, name).unwrap_or_else(|why| panic!("{why}"));
            let built = match tool.action {
                Action::Method { method, .. } => request(method, sample.clone()),
                Action::Command { op } => edit(op, sample.clone()),
                Action::Version => request("version", sample.clone()),
                Action::TimelineRead => request("project.get", sample.clone()),
                Action::Captions => captions(sample.clone()),
                Action::ExportWait => {
                    let mut sample = sample.clone();
                    sample
                        .as_object_mut()
                        .map(|fields| fields.remove("timeoutSeconds"));
                    request("export.status", sample)
                }
                Action::Transcribe => {
                    let mut sample = sample.clone();
                    sample
                        .as_object_mut()
                        .map(|fields| fields.remove("timeoutSeconds"));
                    request("captions.transcribe", sample)
                }
                Action::PreviewFrame => request("preview.frame", sample.clone()),
                Action::MediaLook => request("media.frames", sample.clone()),
                Action::Mask => mask(sample.clone()),
                // No one request: its sample fits its schema, and that is
                // all there is to check here.
                Action::QuickCut
                | Action::Narrate
                | Action::Transitions
                | Action::Pauses
                | Action::Duck => continue,
            };
            let built = built.unwrap_or_else(|error| panic!("{name}: {error}"));
            // Back again: the request as the API writes it fits the API's
            // own schema for requests.
            let written = serde_json::to_value(&built).expect("writes");
            let root = concat_api::request_schema();
            check(&root, &written, &root, name).unwrap_or_else(|why| panic!("{why}"));
        }
    }

    #[test]
    fn a_wrong_argument_is_refused_by_the_schema_and_by_the_type_alike() {
        let toolbox = Toolbox::new();
        let (_, schema) = toolbox.find("clip_speed").expect("a tool");
        let wrong = json!({ "path": "/p", "clipId": "c1", "speed": "fast" });
        assert!(check(schema, &wrong, schema, "clip_speed").is_err());
        let error = edit("setClipSpeed", wrong).expect_err("refused");
        assert_eq!(error.code, ErrorCode::Invalid);
        let missing = request("project.open", json!({}));
        assert!(missing.expect_err("refused").message.contains("path"));
        assert!(
            captions(json!({ "path": "/p", "captions": [{ "start": 2, "end": 1, "text": "x" }] }))
                .is_err()
        );
    }

    /// A backend that answers each `export.status` with the next of
    /// `statuses`, and with the last of them for ever after.
    struct Replay {
        statuses: Vec<Value>,
        next: usize,
    }

    impl Backend for Replay {
        fn call(&mut self, _: Request) -> Result<Value, ApiError> {
            let at = self.next.min(self.statuses.len() - 1);
            self.next += 1;
            Ok(self.statuses[at].clone())
        }

        fn describe(&self) -> Value {
            json!({ "mode": "test" })
        }
    }

    /// A job's status as `export.status` replies with it.
    fn status(state: &str, stage: Option<&str>, frame: i64, total: i64, fraction: f64) -> Value {
        let mut status = json!({
            "job": "j1",
            "path": "/tmp/Cut",
            "output": "/tmp/cut.mp4",
            "state": state,
            "frame": frame,
            "total": total,
            "fraction": fraction,
        });
        if let Some(stage) = stage {
            status["stage"] = json!(stage);
        }
        status
    }

    /// What `export_wait` reports over `statuses`: each figure, what it is
    /// out of, and the sentence beside it.
    fn reported(statuses: Vec<Value>) -> Vec<(f64, f64, String)> {
        let mut backend = Replay { statuses, next: 0 };
        let heard = std::sync::Mutex::new(Vec::new());
        let report = |progress: f64, total: f64, message: String| {
            heard
                .lock()
                .expect("unpoisoned")
                .push((progress, total, message));
        };
        let cancelled = AtomicBool::new(false);
        export_wait(
            json!({ "job": "j1", "timeoutSeconds": 30 }),
            &mut backend,
            &cancelled,
            Some(&report),
        )
        .expect("waits");
        heard.into_inner().expect("unpoisoned")
    }

    fn figures(heard: &[(f64, f64, String)]) -> Vec<f64> {
        heard.iter().map(|(progress, _, _)| *progress).collect()
    }

    /// What `models.list` says of a computer with the many voices and the
    /// system voice ready, and the studio voice not downloaded.
    fn models(kokoro: bool, system: bool) -> Value {
        json!({
            "transcribers": [],
            "speech": [
                { "id": "chatterbox-turbo-q8", "family": "chatterbox", "downloaded": false },
                { "id": "kokoro-82m-v1.0", "family": "kokoro", "downloaded": kokoro },
                { "id": "system-voice", "family": "system", "downloaded": system },
            ],
            "voices": [
                { "id": 2000, "name": "af_elizabeth", "family": "chatterbox" },
                { "id": 2099, "name": "chatterbox_clone", "family": "chatterbox" },
                { "id": 0, "name": "af_alloy", "family": "kokoro" },
                { "id": 3, "name": "af_heart", "family": "kokoro" },
                { "id": 48, "name": "zf_xiaoxiao", "family": "kokoro" },
                { "id": 3000, "name": "system_default", "family": "system" },
            ],
        })
    }

    #[test]
    fn a_narration_is_read_by_a_voice_that_reads_its_language() {
        let both = models(true, true);
        let chosen = |text: &str, models: &Value, model: Option<&str>, voice: Option<i64>| {
            choose_voice(text, models, model, voice)
        };
        // Chinese by the system voice, anything else by the many voices.
        assert_eq!(
            chosen("秋天的京都。", &both, None, None).expect("chosen"),
            ("system-voice".to_owned(), 3000)
        );
        assert_eq!(
            chosen("Autumn in Kyoto.", &both, None, None).expect("chosen"),
            ("kokoro-82m-v1.0".to_owned(), 3)
        );
        assert_eq!(
            chosen("Autumn in Kyoto.", &models(false, true), None, None).expect("chosen"),
            ("system-voice".to_owned(), 3000)
        );
        // A voice named finds its model; a model named, its own voice.
        assert_eq!(
            chosen("Autumn.", &both, None, Some(0)).expect("chosen"),
            ("kokoro-82m-v1.0".to_owned(), 0)
        );
        assert_eq!(
            chosen("Autumn.", &both, Some("system-voice"), None).expect("chosen"),
            ("system-voice".to_owned(), 3000)
        );
        let refused = |text: &str, models: &Value, model: Option<&str>, voice: Option<i64>| {
            choose_voice(text, models, model, voice)
                .expect_err("refused")
                .message
        };
        // Nothing but the system voice reads Chinese in this build, even
        // in a Chinese voice of another family.
        assert!(
            refused("秋天。", &both, Some("kokoro-82m-v1.0"), None)
                .contains("does not read Chinese")
        );
        assert!(refused("秋天。", &both, None, Some(48)).contains("does not read Chinese"));
        assert!(refused("秋天。", &models(true, false), None, None).contains("Chinese"));
        assert!(refused("Autumn.", &models(false, false), None, None).contains("models_download"));
        assert!(
            refused("Autumn.", &both, Some("chatterbox-turbo-q8"), None).contains("not downloaded")
        );
        assert!(
            refused("Autumn.", &both, Some("kokoro-82m-v1.0"), Some(3000)).contains("is not one")
        );
        assert!(refused("Autumn.", &both, Some("nope"), None).contains("models_list"));
    }

    fn clip(id: &str, track: &str, kind: &str, start: f64, end: f64) -> Value {
        json!({ "id": id, "track": track, "kind": kind, "start": start, "end": end,
                "duration": ((end - start) * 1000.0_f64).round() / 1000.0 })
    }

    #[test]
    fn a_transition_goes_on_each_cut_and_fits_the_clips_either_side() {
        let mut clips = vec![
            clip("a", "t1", "video", 0.0, 2.0),
            clip("b", "t1", "image", 2.0, 2.6),
            clip("c", "t1", "video", 2.6, 5.0),
            clip("d", "t1", "video", 5.0, 5.15),
            clip("e", "t1", "video", 5.15, 7.0),
            clip("f", "t1", "video", 8.0, 10.0),
            clip("title", "t0", "text", 0.0, 3.0),
            clip("song", "t2", "audio", 0.0, 10.0),
        ];
        assert_eq!(picture_lane(&clips).as_deref(), Some("t1"));
        let set = cut_commands(&clips, "t1", None, Some(CROSS_FADE), 0.5);
        // b is 0.6 s, so the cuts either side of it take 0.3; d is too
        // short for any; f follows a gap, which is no cut.
        assert_eq!(
            set,
            [
                json!({ "op": "updateClip", "clipId": "b", "patch": { "transitionIn": { "id": CROSS_FADE, "duration": 0.3 } } }),
                json!({ "op": "updateClip", "clipId": "c", "patch": { "transitionIn": { "id": CROSS_FADE, "duration": 0.3 } } }),
            ]
        );
        let only = ["c".to_owned()];
        assert_eq!(
            cut_commands(&clips, "t1", Some(&only), Some("concat.push"), 0.2),
            [
                json!({ "op": "updateClip", "clipId": "c", "patch": { "transitionIn": { "id": "concat.push", "duration": 0.2 } } })
            ]
        );
        assert!(cut_commands(&clips, "t2", None, Some(CROSS_FADE), 0.5).is_empty());
        // Off: every clip that has one, and only those.
        clips[2]["transitionIn"] = json!({ "id": CROSS_FADE, "duration": 0.3 });
        assert_eq!(
            cut_commands(&clips, "t1", None, None, 0.5),
            [json!({ "op": "updateClip", "clipId": "c", "patch": { "transitionIn": null } })]
        );
    }

    #[test]
    fn a_narration_turns_down_only_the_sound_it_plays_over() {
        let summary = json!({ "timeline": { "clips": [
            clip("song", "t3", "audio", 0.0, 10.0),
            clip("voice", "t4", "audio", 0.5, 5.0),
            clip("later", "t3", "audio", 11.0, 12.0),
            clip("shot", "t1", "video", 0.0, 10.0),
        ] } });
        assert_eq!(
            turn_down(&summary, "voice", 0.5, 5.0, 0.3),
            [json!({ "op": "updateClip", "clipId": "song", "patch": { "volume": 0.3 } })]
        );
    }

    #[test]
    fn the_figure_climbs_through_the_stages_the_api_reports() {
        let heard = reported(vec![
            status("running", Some("rendering"), 50, 100, 0.5),
            status("running", Some("mixing audio"), 0, 100, 0.0),
            status("running", Some("muxing"), 100, 100, 1.0),
            status("done", Some("muxing"), 100, 100, 1.0),
        ]);
        assert_eq!(figures(&heard), [50.0, 60.0, 99.9, 100.0]);
        assert!(heard.iter().all(|(_, total, _)| *total == 100.0));
        assert_eq!(heard[0].2, "running rendering 50/100");
    }

    #[test]
    fn each_stage_has_its_place_and_one_without_a_known_word_is_the_first() {
        assert_eq!(stage_place("cutout"), 0.0);
        assert_eq!(stage_place("stabilize"), 1.0);
        assert_eq!(stage_place("rendering"), 2.0);
        assert_eq!(stage_place("rendering in software"), 2.0);
        assert_eq!(stage_place("mixing audio"), 3.0);
        assert_eq!(stage_place("muxing"), 4.0);
        assert_eq!(stage_place("pondering"), 0.0);
        assert_eq!(stage_place(""), 0.0);
        let heard = reported(vec![
            status("running", None, 5, 10, 0.5),
            status("running", Some("stabilize"), 0, 0, 0.5),
            status("done", None, 10, 10, 1.0),
        ]);
        assert_eq!(figures(&heard), [10.0, 30.0, 100.0]);
    }

    #[test]
    fn the_figure_never_falls() {
        let heard = reported(vec![
            status("running", Some("rendering"), 50, 100, 0.5),
            // Drawn again from its first frame: lower, so nothing is said.
            status("running", Some("rendering in software"), 10, 100, 0.1),
            status("running", Some("rendering in software"), 80, 100, 0.8),
            status("done", Some("muxing"), 100, 100, 1.0),
        ]);
        assert_eq!(figures(&heard), [50.0, 56.0, 100.0]);
    }

    #[test]
    fn a_running_job_stays_short_of_the_whole_and_an_ended_one_is_all_of_it() {
        for ended in ["done", "failed", "cancelled"] {
            let heard = reported(vec![
                status("running", Some("muxing"), 100, 100, 7.0),
                status(ended, Some("muxing"), 100, 100, 1.0),
            ]);
            assert_eq!(figures(&heard), [99.9, 100.0], "{ended}");
        }
    }
}
