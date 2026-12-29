// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Audio › Pauses and Duck under speech: a talk's silences cut short, the
//! "um"s with them when asked, and a song turned down wherever someone
//! speaks over it.
//!
//! Each is a button. The sound is heard in the background - in a worker,
//! as the captions' transcriptions are, since the voice detector is
//! native code - and what comes back is laid as one edit, worked out by
//! the same functions the edit runs (`concat_doc::commands::pause_cuts`,
//! `duck_keys`), so the note after it says what it did.

use concat_doc::commands::{Speech, duck_keys, pause_cuts, sounded, speakers_over};
use concat_doc::{Tick, TickDur};
use concat_host::AppDirs;
use concat_speech::apart::Stretch;
use concat_speech::transcribe::{HeardSpeech, TranscribeRequest};

use super::*;

/// How much of a pause Remove pauses keeps, by the Pace control: the
/// longest silence left as it is, and what is kept either side of the
/// words of one it cuts, in seconds.
const PACES: [(f64, f64); 3] = [(0.3, 0.08), (0.5, 0.15), (0.8, 0.25)];

/// How far Duck turns a clip down under speech, by its control: about 6,
/// 12 and 20 dB.
const DUCKS: [f64; 3] = [0.5, 0.25, 0.1];

/// How long a ducked clip takes to go down before the words, and to come
/// up after them.
const DUCK_FADE: f64 = 0.25;

/// Audio › Pauses and Duck under speech, as the inspector holds them.
pub(crate) struct Talk {
    /// The Pace control: 0 tight, 1 natural, 2 loose.
    pub pace: i32,
    /// Fillers are cut too.
    pub fillers: bool,
    /// The Duck control: 0 a little, 1 half, 2 a lot.
    pub duck: i32,
    /// What is being heard.
    pub busy: Busy,
}

impl Default for Talk {
    fn default() -> Talk {
        Talk {
            pace: 1,
            fillers: false,
            duck: 1,
            busy: Busy::Idle,
        }
    }
}

/// What the talk's buttons are waiting for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Busy {
    Idle,
    Pauses,
    Duck,
}

impl Busy {
    /// The inspector's number for it.
    pub fn index(self) -> i32 {
        match self {
            Busy::Idle => 0,
            Busy::Pauses => 1,
            Busy::Duck => 2,
        }
    }
}

/// A clip's speech heard for Remove pauses: the clip, the stretch of its
/// file heard, and what was heard in it.
pub(crate) struct PausesHeard {
    clip: ItemId,
    stretch: Stretch,
    heard: Result<(HeardSpeech, Vec<(f64, f64)>), String>,
}

/// The voices heard for Duck under speech: the clip turned down, and each
/// voice with where its file is speech, in seconds into it.
pub(crate) struct VoicesHeard {
    clip: ItemId,
    voices: Result<Vec<(ItemId, Vec<(f64, f64)>)>, String>,
}

/// Seconds into a file as spans of its ticks.
fn ticked(spans: impl IntoIterator<Item = (f64, f64)>) -> Speech {
    spans
        .into_iter()
        .filter_map(|(a, b)| {
            Some((
                Tick::from_display_seconds(a.max(0.0))?,
                Tick::from_display_seconds(b.max(0.0))?,
            ))
        })
        .collect()
}

fn seconds(by: f64) -> TickDur {
    TickDur::from_display_seconds(by.max(0.0)).unwrap_or(TickDur::ZERO)
}

/// The program the workers are started from: this one.
fn program() -> Option<std::path::PathBuf> {
    std::env::current_exe().ok()
}

/// Where `stretches` are speech: in a worker of this program, or here
/// when none can be started.
fn hear(dirs: &AppDirs, stretches: Vec<Stretch>) -> Result<Vec<HeardSpeech>, String> {
    let heard = match program() {
        Some(program) => concat_speech::apart::hear(&program, dirs, stretches),
        None => concat_speech::apart::hear_in_turn(
            dirs,
            &stretches,
            &std::sync::atomic::AtomicBool::new(false),
            |_| {},
        ),
    };
    heard.map_err(|halt| halt.to_string())
}

impl Studio {
    /// The clip Audio › Pauses and Duck speak of: the sole selected clip
    /// that plays sound from a file, on a lane that is not locked.
    fn talk_clip(&mut self) -> Option<ItemId> {
        let id = self.sole_selection()?;
        let clip = self.clip(&id).cloned()?;
        if !matches!(self.kind(&clip), Kind::Audio | Kind::Video) {
            return None;
        }
        if self.lane_locked(clip.lane) {
            self.notify(&crate::i18n::t("talk.locked"), true);
            return None;
        }
        let id: ItemId = id.parse().ok()?;
        sounded(self.doc(), id).is_some().then_some(id)
    }

    /// The transcriber Remove pauses hears fillers with: the one the
    /// captions use when it is on this machine, else the first that is.
    fn filler_model(&self) -> Option<String> {
        let installed = crate::panes::settings::installed(&self.settings.transcribers);
        installed
            .iter()
            .find(|model| model.active)
            .or(installed.first())
            .map(|model| model.id.clone())
    }

    /// Whether a transcriber is there to hear fillers with.
    pub(crate) fn fillers_ready(&self) -> bool {
        self.filler_model().is_some()
    }

    /// Remove pauses: the selected clip's speech heard in the background,
    /// its fillers too when asked, then its pauses cut in one step.
    pub(crate) fn remove_pauses(&mut self) {
        if self.talk.busy != Busy::Idle {
            return;
        }
        let Some(clip) = self.talk_clip() else {
            return;
        };
        let Some(sound) = sounded(self.doc(), clip) else {
            return;
        };
        let model = if self.talk.fillers {
            match self.filler_model() {
                Some(model) => Some(model),
                None => {
                    self.notify(&crate::i18n::t("talk.fillersNeedModel"), true);
                    return;
                }
            }
        } else {
            None
        };
        let stretch = Stretch {
            path: sound.path.clone(),
            stream: sound.stream,
            from: sound.from,
            window: Some(sound.to - sound.from),
        };
        let language = self.prefs.caption_language.clone();
        let dirs = self.host.dirs.clone();
        let transcriber = Arc::clone(&self.host.transcriber);
        self.talk.busy = Busy::Pauses;
        let asked = stretch.clone();
        crate::host::spawn_long_in_project(
            move || {
                let heard = hear(&dirs, vec![asked.clone()]).and_then(|mut heard| {
                    let speech = heard.pop().ok_or("nothing was heard")?;
                    let fillers = match model {
                        Some(model) => fillers_in(&dirs, &transcriber, &asked, model, language)?,
                        None => Vec::new(),
                    };
                    Ok((speech, fillers))
                });
                PausesHeard {
                    clip,
                    stretch: asked,
                    heard,
                }
            },
            |studio, _, _, heard: PausesHeard| studio.pauses_heard(heard),
        );
    }

    /// The speech came back: the pauses cut, and said so.
    fn pauses_heard(&mut self, heard: PausesHeard) {
        self.talk.busy = Busy::Idle;
        let (speech, fillers) = match heard.heard {
            Ok(heard) => heard,
            Err(why) => {
                log::warn!("talk: the pauses could not be heard: {why}");
                self.notify(&crate::i18n::tf("talk.couldNotHear", &[&why]), true);
                return;
            }
        };
        // The clip as it is now: one moved is cut where it now is, one
        // trimmed to show sound not heard is heard again.
        let now = sounded(self.doc(), heard.clip);
        let same = now.as_ref().is_some_and(|now| {
            now.path == heard.stretch.path
                && (now.from - heard.stretch.from).abs() < 1e-3
                && heard
                    .stretch
                    .window
                    .is_some_and(|window| (now.to - now.from - window).abs() < 1e-3)
        });
        if !same {
            self.notify(&crate::i18n::t("talk.changed"), true);
            return;
        }
        let from = heard.stretch.from;
        let speech = ticked(
            speech
                .sounding()
                .into_iter()
                .map(|(a, b)| (from + a, from + b)),
        );
        let fillers = ticked(fillers);
        let (longest, keep) = PACES[self.talk.pace.clamp(0, 2) as usize];
        self.flush_commit();
        let cuts = match pause_cuts(
            self.doc(),
            heard.clip,
            &speech,
            &fillers,
            seconds(longest),
            seconds(keep),
        ) {
            Ok(cuts) => cuts,
            Err(_) => {
                self.notify(&crate::i18n::t("talk.noSpeech"), false);
                return;
            }
        };
        if cuts.is_empty() {
            self.notify(&crate::i18n::t("talk.noPauses"), false);
            return;
        }
        let cut: f64 = cuts.iter().map(|(a, b)| doc_view::dur_secs(*b - *a)).sum();
        let count = cuts.len();
        let filled = fillers.len();
        self.apply(Command::RemovePauses {
            item: heard.clip,
            speech,
            fillers,
            longest: seconds(longest),
            keep: seconds(keep),
        });
        log::info!("talk: {count} pauses cut, {filled} fillers heard, {cut:.2} s out");
        self.notify(
            &crate::i18n::tf("talk.removed", &[&count, &format!("{cut:.1}")]),
            false,
        );
    }

    /// Duck under speech: every clip that speaks over the selected one
    /// heard in the background, then the selected one keyed down under
    /// them in one step.
    pub(crate) fn duck_under_speech(&mut self) {
        if self.talk.busy != Busy::Idle {
            return;
        }
        let Some(clip) = self.talk_clip() else {
            return;
        };
        let voices: Vec<(ItemId, Stretch)> = speakers_over(self.doc(), clip)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|voice| {
                let sound = sounded(self.doc(), voice)?;
                Some((
                    voice,
                    Stretch {
                        path: sound.path,
                        stream: sound.stream,
                        from: sound.from,
                        window: Some(sound.to - sound.from),
                    },
                ))
            })
            .collect();
        if voices.is_empty() {
            self.notify(&crate::i18n::t("talk.noVoices"), false);
            return;
        }
        // One hearing a stretch, however many clips play it.
        let mut stretches: Vec<Stretch> = Vec::new();
        let mut which: Vec<(ItemId, usize, f64)> = Vec::new();
        for (voice, stretch) in voices {
            let from = stretch.from;
            let at = match stretches.iter().position(|known| *known == stretch) {
                Some(at) => at,
                None => {
                    stretches.push(stretch);
                    stretches.len() - 1
                }
            };
            which.push((voice, at, from));
        }
        let dirs = self.host.dirs.clone();
        self.talk.busy = Busy::Duck;
        crate::host::spawn_long_in_project(
            move || VoicesHeard {
                clip,
                voices: hear(&dirs, stretches).map(|heard| {
                    which
                        .into_iter()
                        .filter_map(|(voice, at, from)| {
                            let speech = heard.get(at)?.speech.iter();
                            Some((voice, speech.map(|(a, b)| (from + a, from + b)).collect()))
                        })
                        .collect()
                }),
            },
            |studio, _, _, heard: VoicesHeard| studio.voices_heard(heard),
        );
    }

    /// The voices came back: the clip keyed down under them, and said so.
    fn voices_heard(&mut self, heard: VoicesHeard) {
        self.talk.busy = Busy::Idle;
        let voices = match heard.voices {
            Ok(voices) => voices,
            Err(why) => {
                log::warn!("talk: the voices could not be heard: {why}");
                self.notify(&crate::i18n::tf("talk.couldNotHear", &[&why]), true);
                return;
            }
        };
        let voices: Vec<(ItemId, Speech)> = voices
            .into_iter()
            .map(|(voice, speech)| (voice, ticked(speech)))
            .collect();
        let level = DUCKS[self.talk.duck.clamp(0, 2) as usize];
        self.flush_commit();
        if duck_keys(self.doc(), heard.clip, &voices, level, seconds(DUCK_FADE)).is_err() {
            self.notify(&crate::i18n::t("talk.noVoices"), false);
            return;
        }
        let count = voices.len();
        self.apply(Command::DuckClip {
            item: heard.clip,
            voices,
            level,
            fade: seconds(DUCK_FADE),
        });
        log::info!("talk: ducked under {count} clips at {level}");
        self.notify(&crate::i18n::tf("talk.ducked", &[&count]), false);
    }
}

/// Where in `stretch` of its file the speaker says "um" or "嗯", in
/// seconds into the file: the stretch heard word for word by `model`.
fn fillers_in(
    dirs: &AppDirs,
    transcriber: &Arc<concat_speech::Transcriber>,
    stretch: &Stretch,
    model: String,
    language: Option<String>,
) -> Result<Vec<(f64, f64)>, String> {
    let request = TranscribeRequest {
        path: stretch.path.clone(),
        audio_stream: stretch.stream,
        source_start: stretch.from,
        window: stretch.window.unwrap_or(0.0),
        language: (!concat_speech::transcribe::english_only(&model))
            .then_some(language)
            .flatten(),
        model_id: model,
        verbatim: true,
        speech: None,
    };
    let heard = program()
        .and_then(|program| {
            std::env::var_os("CONCAT_TRANSCRIBE_IN_PROCESS")
                .is_none()
                .then(|| concat_speech::apart::transcribe(&program, dirs, &request, |_| {}))
                .flatten()
        })
        .unwrap_or_else(|| transcriber.transcribe(dirs, &request, |_| {}))
        .map_err(|halt| halt.to_string())?;
    Ok(heard
        .iter()
        .flat_map(|segment| {
            let fillers = concat_speech::words::fillers(&segment.words);
            segment
                .words
                .iter()
                .zip(fillers)
                .filter(|(_, filler)| *filler)
                .map(|(word, _)| (stretch.from + word.start, stretch.from + word.end))
                .collect::<Vec<_>>()
        })
        .collect())
}
