// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Edits made of where people speak: a clip's pauses taken out, with
//! what follows closed up and its captions kept on their words, and a
//! song turned down while someone speaks over it. Each edit is one step,
//! and undo gives back the document before it exactly.

use concat_doc::commands::{Applied, Command, Cue, Speech, duck_keys, pause_cuts, run};
use concat_doc::model::{
    CaptionLook, Content, Item, ItemId, LaneId, Media, MediaId, MediaKind, Model, Size, TimedWord,
};
use concat_doc::{
    Budget, Document, Entry as Step, History, Origin, TICKS_PER_SECOND, Tick, TickDur, TickLen,
    TypedId,
};

type Hist = History<Model, Command, ()>;

fn secs(s: f64) -> Tick {
    Tick::new((s * TICKS_PER_SECOND as f64).round() as i64)
}

fn dur(s: f64) -> TickDur {
    TickDur::new((s * TICKS_PER_SECOND as f64).round() as i64)
}

fn len(s: f64) -> TickLen {
    TickLen::new((s * TICKS_PER_SECOND as f64).round() as i64).unwrap()
}

fn seconds(t: Tick) -> f64 {
    ms(t.get() as f64 / TICKS_PER_SECOND as f64)
}

fn ms(s: f64) -> f64 {
    (s * 1000.0).round() / 1000.0
}

/// Runs a command as one step, and checks that undo gives back the
/// document before it and redo the one after.
fn exec(h: &mut Hist, command: Command) -> Applied {
    let before = h.current().clone();
    let outcome = run(&before, &command, Origin(0)).unwrap_or_else(|e| panic!("refused: {e}"));
    let Some(commit) = outcome.commit else {
        return outcome.applied;
    };
    let after = commit.document().clone();
    h.record(commit, Step::new(vec![command], (), ())).unwrap();
    let undone = h.undo().unwrap();
    assert_eq!(undone.document.items, before.items, "undo gives it back");
    let redone = h.redo().unwrap();
    assert_eq!(redone.document.items, after.items, "redo makes it again");
    outcome.applied
}

/// Why a command is refused.
fn refused(h: &Hist, command: Command) -> String {
    match run(h.current(), &command, Origin(0)) {
        Ok(_) => panic!("{command:?} was made"),
        Err(error) => error.to_string(),
    }
}

fn m(h: &Hist) -> &Model {
    h.current().tables()
}

fn item(h: &Hist, id: ItemId) -> Item {
    (**m(h).items.get(id).unwrap()).clone()
}

fn created<I: TypedId>(applied: &Applied) -> I {
    applied.created.unwrap().typed().unwrap()
}

fn file(h: &mut Hist, name: &str, kind: MediaKind, length: f64) -> MediaId {
    created(&exec(
        h,
        Command::AddMedia {
            media: Media {
                path: name.into(),
                name: name.into(),
                kind: kind.clone(),
                length: Some(len(length)),
                size: if kind == MediaKind::Audio {
                    Size::new(0, 0)
                } else {
                    Size::new(1920, 1080)
                },
                has_sound: true,
                ..Media::default()
            },
        },
    ))
}

fn clip_at(h: &mut Hist, media: MediaId, start: f64) -> ItemId {
    created(&exec(
        h,
        Command::AddClipAtFirstFree {
            media,
            start: secs(start),
        },
    ))
}

/// Ten seconds of someone talking, placed at two seconds: words from 1
/// to 3 s of the file, 4.5 to 6 and 6.2 to 8, on the frame grid.
fn talk() -> (Hist, MediaId, ItemId) {
    let mut h = History::new(Document::new(), Budget::default());
    exec(&mut h, Command::AddTimeline);
    let media = file(&mut h, "talk.mp4", MediaKind::Video, 10.0);
    let clip = clip_at(&mut h, media, 2.0);
    (h, media, clip)
}

fn spoken() -> Speech {
    vec![
        (secs(4.5), secs(6.0)),
        (secs(1.0), secs(3.0)),
        (secs(6.2), secs(8.0)),
    ]
}

fn remove_pauses(clip: ItemId) -> Command {
    Command::RemovePauses {
        item: clip,
        speech: spoken(),
        fillers: Vec::new(),
        longest: dur(0.5),
        keep: dur(0.1),
    }
}

/// The clips on a lane: where each starts and ends, and the second of
/// its file it starts at.
fn on_lane(h: &Hist, lane: LaneId) -> Vec<(f64, f64, f64)> {
    m(h).items
        .index()
        .on_lane(lane)
        .map(|(id, start, end)| {
            let clip = item(h, id);
            let Content::Media(cut) = &clip.content else {
                return (seconds(start), seconds(end), -1.0);
            };
            let into = cut.time.source_of(clip.offset).unwrap();
            (seconds(start), seconds(end), seconds(into))
        })
        .collect()
}

/// A silence longer than half a second is cut to a tenth either side of
/// the words; the one before the first word and after the last to a
/// tenth beside them; the short one between 6 and 6.2 s stays. What is
/// left plays end to end where the clip began, and is one step to undo.
#[test]
fn pauses_longer_than_the_longest_are_cut_to_what_is_kept_beside_the_words() {
    let (mut h, _, clip) = talk();
    let cuts = pause_cuts(m(&h), clip, &spoken(), &[], dur(0.5), dur(0.1)).unwrap();
    let cuts: Vec<(f64, f64)> = cuts
        .iter()
        .map(|(a, b)| (seconds(*a), seconds(*b)))
        .collect();
    assert_eq!(cuts, [(2.0, 2.9), (5.1, 6.4), (10.1, 12.0)]);

    let lane = item(&h, clip).lane;
    let applied = exec(&mut h, remove_pauses(clip));
    assert_eq!(applied.count, Some(3));
    assert_eq!(
        on_lane(&h, lane),
        [(2.0, 4.2, 0.9), (4.2, 7.9, 4.4)],
        "the words from 0.9 to 3.1 s, then from 4.4 to 8.1 s"
    );
    let selected = applied.selection.unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(seconds(item(&h, selected[0]).start), 2.0);
}

/// What follows on the clip's lane closes up behind each cut.
#[test]
fn what_follows_on_the_lane_closes_up() {
    let (mut h, media, clip) = talk();
    let after = clip_at(&mut h, media, 12.0);
    let lane = item(&h, clip).lane;
    assert_eq!(item(&h, after).lane, lane);
    exec(&mut h, remove_pauses(clip));
    assert_eq!(seconds(item(&h, after).start), 7.9);
}

/// Captions heard in the clip stay on their words: each moves left by
/// the pauses cut before it, and is still heard in the piece that plays
/// it.
#[test]
fn captions_heard_in_the_clip_stay_on_their_words() {
    let (mut h, _, clip) = talk();
    let captions: LaneId = created(&exec(
        &mut h,
        Command::PlaceCaptions {
            cues: vec![
                cue(3.0, 5.0, "one two", clip),
                cue(6.5, 8.0, "three four", clip),
            ],
            look: CaptionLook::default(),
            lane: None,
        },
    ));
    exec(&mut h, remove_pauses(clip));
    let laid: Vec<(f64, f64, bool)> = m(&h)
        .items
        .index()
        .on_lane(captions)
        .map(|(id, start, end)| {
            let caption = item(&h, id);
            let heard = caption
                .heard
                .is_some_and(|heard| m(&h).items.contains(heard.clip));
            (seconds(start), seconds(end), heard)
        })
        .collect();
    // 3 s is 1 s into the file, 0.1 s into what is kept: 2.1 s. The second
    // caption is 4.5 s into the file, 0.1 s into the second piece at 4.2.
    assert_eq!(laid, [(2.1, 4.1, true), (4.3, 5.8, true)]);
}

/// On a timeline whose lanes follow the main lane, a title over the end
/// of the talk moves with it; without, it stays where it was.
#[test]
fn other_lanes_close_up_only_when_they_follow_the_main_lane() {
    for linked in [true, false] {
        let (mut h, _, clip) = talk();
        let sequence = m(&h).view.showing.unwrap();
        exec(
            &mut h,
            Command::SetTimelineLinkage {
                sequence,
                on: linked,
            },
        );
        let title: ItemId = created(&exec(
            &mut h,
            Command::AddTextClip {
                start: secs(11.0),
                len: Some(len(1.0)),
                lane: None,
                above: true,
                offset_y: None,
                title: None,
            },
        ));
        exec(&mut h, remove_pauses(clip));
        let expected = if linked { 11.0 - 2.2 } else { 11.0 };
        assert_eq!(
            seconds(item(&h, title).start),
            ms(expected),
            "linked: {linked}"
        );
    }
}

/// The sound detached from the clip is cut where its picture is, so the
/// two stay together.
#[test]
fn a_detached_sound_is_cut_with_its_picture() {
    let (mut h, _, clip) = talk();
    let sound: ItemId = created(&exec(&mut h, Command::DetachAudio { item: clip }));
    let (picture_lane, sound_lane) = (item(&h, clip).lane, item(&h, sound).lane);
    exec(&mut h, remove_pauses(clip));
    assert_eq!(on_lane(&h, picture_lane), on_lane(&h, sound_lane));
    assert_eq!(on_lane(&h, sound_lane).len(), 2);
}

/// A filler goes however short, with the silence beside it down to what
/// is kept beside the words: an "um" heard from 4.5 to 4.8 s, the words
/// going on as it ends, takes the pause before it with it; one between
/// two words with no pause either side goes alone.
#[test]
fn a_filler_is_cut_however_short_with_the_pause_it_fills() {
    let (h, _, clip) = talk();
    let fillers = vec![(secs(4.5), secs(4.8)), (secs(7.0), secs(7.3))];
    let cuts = pause_cuts(m(&h), clip, &spoken(), &fillers, dur(0.5), dur(0.1)).unwrap();
    let cuts: Vec<(f64, f64)> = cuts
        .iter()
        .map(|(a, b)| (seconds(*a), seconds(*b)))
        .collect();
    // On the timeline the file is 2 s on: the silence 3-4.5 and the
    // filler after it go from 3.1 to 4.8 of the file, a tenth kept after
    // the words before and none before the words that follow the filler
    // at once; the filler at 7-7.3 alone.
    assert_eq!(cuts, [(2.0, 2.9), (5.1, 6.8), (9.0, 9.3), (10.1, 12.0)]);
}

/// A filler heard a little short of its sound - "嗯" timed from 4.51 to
/// 4.71 s where the voice detector hears it to 4.85 - takes the whole of
/// that sound with it, not leaving its tail as a word; a filler that is
/// the lesser part of a stretch of speech takes only itself.
#[test]
fn the_sound_a_filler_is_most_of_goes_with_it() {
    let (h, _, clip) = talk();
    let speech = vec![
        (secs(1.0), secs(3.0)),
        (secs(4.5), secs(4.85)),
        (secs(5.04), secs(8.0)),
    ];
    let cuts = |fillers: &[(Tick, Tick)]| -> Vec<(f64, f64)> {
        pause_cuts(m(&h), clip, &speech, fillers, dur(0.5), dur(0.1))
            .unwrap()
            .iter()
            .map(|(a, b)| (seconds(*a), seconds(*b)))
            .collect()
    };
    // The silence 3-4.5 and the hum to 4.85 go, a tenth kept beside the
    // words either side: 3.1 to 4.94 of the file, on the frame grid.
    assert_eq!(
        cuts(&[(secs(4.51), secs(4.71))]),
        [(2.0, 2.9), (5.1, 6.933), (10.1, 12.0)]
    );
    // Heard inside the long stretch, it is cut alone.
    assert_eq!(
        cuts(&[(secs(6.0), secs(6.3))]),
        [(2.0, 2.9), (5.1, 6.4), (8.0, 8.3), (10.1, 12.0)]
    );
}

/// A clip with no speech in it is refused, and changes nothing.
#[test]
fn a_clip_no_one_speaks_in_is_refused() {
    let (h, _, clip) = talk();
    let why = refused(
        &h,
        Command::RemovePauses {
            item: clip,
            speech: vec![(secs(20.0), secs(21.0))],
            fillers: Vec::new(),
            longest: dur(0.5),
            keep: dur(0.1),
        },
    );
    assert!(why.contains("No one is heard speaking"), "{why}");
}

/// A song under the talk: every voice clip's speech laid where it plays,
/// gaps too short to come up in joined, and the song's own level brought
/// down over a quarter second before the words and up over one after.
#[test]
fn a_song_is_turned_down_where_someone_speaks_over_it() {
    let (mut h, _, talk) = talk();
    let song_file = file(&mut h, "song.mp3", MediaKind::Audio, 20.0);
    let song = clip_at(&mut h, song_file, 0.0);
    exec(
        &mut h,
        Command::SetClipKey {
            item: song,
            property: concat_doc::commands::KeyProperty::Volume,
            at: secs(1.0),
            value: 0.5,
            ease: concat_doc::model::Ease::LINEAR,
        },
    );
    let voices = vec![(talk, spoken())];
    let keys = duck_keys(m(&h), song, &voices, 0.25, dur(0.25)).unwrap();
    let keys: Vec<(f64, f64)> = keys.iter().map(|(at, v)| (seconds(*at), *v)).collect();
    // The talk is at 2 s: its words are at 3-5, 6.5-8 and 8.2-10, the
    // last two less than a second apart and so one.
    assert_eq!(
        keys,
        [
            (2.75, 1.0),
            (3.0, 0.25),
            (5.0, 0.25),
            (5.25, 1.0),
            (6.25, 1.0),
            (6.5, 0.25),
            (10.0, 0.25),
            (10.25, 1.0),
        ]
    );
    let applied = exec(
        &mut h,
        Command::DuckClip {
            item: song,
            voices,
            level: 0.25,
            fade: dur(0.25),
        },
    );
    assert_eq!(applied.count, Some(8));
    let volume = item(&h, song).sound.volume;
    assert_eq!(volume.keys.len(), 8, "the key it had is replaced");
    assert_eq!(volume.value, 1.0);
}

/// A sound at a level of its own is brought down to a share of that; one
/// whose talk starts as it does starts down; the voice itself is never
/// turned down under its own words.
#[test]
fn the_duck_is_a_share_of_the_sound_s_own_level() {
    let (mut h, _, talk) = talk();
    let song_file = file(&mut h, "song.mp3", MediaKind::Audio, 20.0);
    let song = clip_at(&mut h, song_file, 2.9);
    exec(
        &mut h,
        Command::UpdateClip {
            item: song,
            patch: concat_doc::commands::ItemPatch {
                volume: Some(0.8),
                ..Default::default()
            },
        },
    );
    let keys = duck_keys(m(&h), song, &[(talk, spoken())], 0.5, dur(0.25)).unwrap();
    assert_eq!(keys[0], (Tick::ZERO, 0.4), "down from its first moment");
    assert!(keys.iter().all(|(_, gain)| *gain == 0.4 || *gain == 0.8));
    let why = refused(
        &h,
        Command::DuckClip {
            item: talk,
            voices: vec![(talk, spoken())],
            level: 0.5,
            fade: dur(0.25),
        },
    );
    assert!(why.contains("No one speaks"), "{why}");
}

/// A cue heard in `clip`, its two words each half of it.
fn cue(start: f64, end: f64, words: &str, clip: ItemId) -> Cue {
    let half = (end - start) / 2.0;
    let gap = words.find(' ').unwrap_or(words.len()) as u32;
    Cue {
        start: secs(start),
        len: len(end - start),
        words: words.into(),
        times: vec![
            TimedWord {
                start: 0.0,
                end: half,
                from: 0,
                to: gap,
                keyword: false,
            },
            TimedWord {
                start: half,
                end: half * 2.0,
                from: gap + 1,
                to: words.chars().count() as u32,
                keyword: false,
            },
        ],
        heard: Some(clip),
    }
}
