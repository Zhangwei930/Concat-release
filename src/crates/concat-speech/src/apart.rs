// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! A transcription, a read aloud, or a hearing for speech, in a process
//! of its own: the [`concat_worker::Job`]s the window hands its captions,
//! its many-voices speech and its pause and duck edits to on a desktop.
//!
//! whisper.cpp is native code, and when it fails it does not return an
//! error: a transcription that overran its stack closed the editor with
//! STATUS_STACK_BUFFER_OVERRUN (#673), and others closed it outright (#736,
//! #715), taking unsaved work along. In a worker the same failure costs the
//! captions one run and the editor nothing: the sheet says the
//! transcription stopped, and the person can try a smaller model.
//!
//! A worker that dies is not run again: whisper fails the same way on the
//! same sound, and a second crash is only a second wait. The model is
//! loaded per run, the price of the worker's separate memory; a phone, which
//! starts no worker, keeps it loaded between runs as before.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use concat_core::Halt;
use concat_host::AppDirs;
use concat_worker::{Context, Event, Policy};
use serde::{Deserialize, Serialize};

use crate::JobStage;
use crate::transcribe::{HeardSpeech, Segment, TranscribeRequest, Transcriber, hear_speech};
use crate::tts::{SpeakRequest, SpeakResult, Speech};

/// The transcription job, as the worker table names it.
pub struct Transcribe;

/// What a worker needs to hear a clip: where the models are, and what to
/// hear.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Order {
    /// [`AppDirs::config`].
    pub config: PathBuf,
    /// [`AppDirs::data`], where the models are.
    pub data: PathBuf,
    /// The clip's sound, and the model and language to hear it with.
    pub request: TranscribeRequest,
}

/// Raised by [`cancel`], read by the run in flight.
static CANCEL: AtomicBool = AtomicBool::new(false);

impl concat_worker::Job for Transcribe {
    const NAME: &'static str = "transcribe";
    type Request = Order;
    type Progress = JobStage;
    type Output = Vec<Segment>;

    fn run(order: Order, context: &Context<JobStage>) -> Result<Vec<Segment>, Halt> {
        let dirs = AppDirs {
            config: order.config,
            data: order.data,
        };
        let transcriber = Arc::new(Transcriber::new());
        // The window's cancel reaches the worker as its stop flag; whisper
        // looks at its own, so the one is handed on to the other.
        let watch = {
            let transcriber = Arc::clone(&transcriber);
            let flag = context.cancel_handle();
            std::thread::Builder::new()
                .name("concat transcribe cancel".into())
                .spawn(move || {
                    while Arc::strong_count(&transcriber) > 1 {
                        if flag.load(Ordering::Relaxed) {
                            transcriber.cancel();
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                })
                .ok()
        };
        let report = context.reporter();
        let heard = transcriber.transcribe(&dirs, &order.request, move |stage| report(&stage));
        drop(transcriber);
        if let Some(watch) = watch {
            let _ = watch.join();
        }
        heard
    }

    /// whisper reports once per thirty seconds of sound, and on a slow CPU
    /// with a large model thirty seconds takes minutes.
    fn quiet(_last: Option<&JobStage>) -> Duration {
        Duration::from_secs(15 * 60)
    }
}

/// The window's side: hears `request` in a worker of `program`, reporting
/// each stage, and hands back what was heard. `None` when no worker could
/// be started, and the caller transcribes in its own process.
pub fn transcribe(
    program: &Path,
    dirs: &AppDirs,
    request: &TranscribeRequest,
    mut progress: impl FnMut(JobStage),
) -> Option<Result<Vec<Segment>, Halt>> {
    CANCEL.store(false, Ordering::Relaxed);
    let order = Order {
        config: dirs.config.clone(),
        data: dirs.data.clone(),
        request: request.clone(),
    };
    let heard =
        concat_worker::run::<Transcribe>(program, &order, &Policy::once(), &CANCEL, |event| {
            if let Event::Progress(stage) = event {
                progress(stage);
            }
        })?;
    Some(heard.map_err(|halt| match halt {
        Halt::Failed(why) if why.contains("stopped each time") => Halt::Failed(format!(
            "The transcription stopped unexpectedly. A smaller model may get through: {why}"
        )),
        other => other,
    }))
}

/// Stops the transcription running in a worker, if one is.
pub fn cancel() {
    CANCEL.store(true, Ordering::Relaxed);
}

/// A read aloud, as the worker table names it: the many-voices model,
/// whose runtime and network are native code like whisper's, so a failure
/// in either costs the read and never the editor. The model and its
/// dictionaries are opened per read, under a second on a recent machine.
pub struct Speak;

/// What a worker needs to read: where the models are, and what to say.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpeakOrder {
    /// [`AppDirs::config`].
    pub config: PathBuf,
    /// [`AppDirs::data`], where the models are.
    pub data: PathBuf,
    /// The text, the voice, and where the sound goes.
    pub request: SpeakRequest,
}

/// Raised by [`cancel_speech`], read by the read in flight.
static CANCEL_SPEECH: AtomicBool = AtomicBool::new(false);

impl concat_worker::Job for Speak {
    const NAME: &'static str = "speak";
    type Request = SpeakOrder;
    type Progress = JobStage;
    type Output = SpeakResult;

    fn run(order: SpeakOrder, context: &Context<JobStage>) -> Result<SpeakResult, Halt> {
        let dirs = AppDirs {
            config: order.config,
            data: order.data,
        };
        let speech = Arc::new(Speech::new());
        let watch = {
            let speech = Arc::clone(&speech);
            let flag = context.cancel_handle();
            std::thread::Builder::new()
                .name("concat speak cancel".into())
                .spawn(move || {
                    while Arc::strong_count(&speech) > 1 {
                        if flag.load(Ordering::Relaxed) {
                            speech.cancel();
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                })
                .ok()
        };
        let report = context.reporter();
        let spoken = speech.speak(&dirs, &order.request, move |stage| report(&stage));
        drop(speech);
        if let Some(watch) = watch {
            let _ = watch.join();
        }
        spoken
    }

    /// A long script on a slow machine reads a piece at a time, each a
    /// few seconds; ten minutes without a word is a stuck worker.
    fn quiet(_last: Option<&JobStage>) -> Duration {
        Duration::from_secs(10 * 60)
    }
}

/// The window's side: reads `request` in a worker of `program`, reporting
/// each stage, and hands back the file written. `None` when no worker
/// could be started, and the caller reads in its own process.
pub fn speak(
    program: &Path,
    dirs: &AppDirs,
    request: &SpeakRequest,
    mut progress: impl FnMut(JobStage),
) -> Option<Result<SpeakResult, Halt>> {
    CANCEL_SPEECH.store(false, Ordering::Relaxed);
    let order = SpeakOrder {
        config: dirs.config.clone(),
        data: dirs.data.clone(),
        request: request.clone(),
    };
    let spoken =
        concat_worker::run::<Speak>(program, &order, &Policy::once(), &CANCEL_SPEECH, |event| {
            if let Event::Progress(stage) = event {
                progress(stage);
            }
        })?;
    Some(spoken.map_err(|halt| match halt {
        Halt::Failed(why) if why.contains("stopped each time") => {
            Halt::Failed(format!("The read stopped unexpectedly: {why}"))
        }
        other => other,
    }))
}

/// Stops the read running in a worker, if one is.
pub fn cancel_speech() {
    CANCEL_SPEECH.store(true, Ordering::Relaxed);
}

/// Where stretches of files are speech, as the worker table names it:
/// Silero runs in whisper.cpp's native code, which may fail the way a
/// transcription does, so the window hears speech in a worker too.
pub struct HearSpeech;

/// One stretch of a file to hear for speech.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Stretch {
    /// The file.
    pub path: String,
    /// Which of its sound streams, by index; the first when none.
    pub stream: Option<u32>,
    /// Seconds into it where the stretch starts.
    pub from: f64,
    /// How long the stretch is, in seconds; to the file's end when none.
    pub window: Option<f64>,
}

/// What a worker needs to hear speech: where the models are, and the
/// stretches, heard in turn.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HearOrder {
    /// [`AppDirs::config`].
    pub config: PathBuf,
    /// [`AppDirs::data`], where the voice detector is written.
    pub data: PathBuf,
    /// What to hear.
    pub stretches: Vec<Stretch>,
}

impl concat_worker::Job for HearSpeech {
    const NAME: &'static str = "hear-speech";
    type Request = HearOrder;
    /// How many of the stretches are heard.
    type Progress = usize;
    type Output = Vec<HeardSpeech>;

    fn run(order: HearOrder, context: &Context<usize>) -> Result<Vec<HeardSpeech>, Halt> {
        let report = context.reporter();
        hear_in_turn(
            &AppDirs {
                config: order.config,
                data: order.data,
            },
            &order.stretches,
            &context.cancel_handle(),
            |done| report(&done),
        )
    }

    /// A minute of sound is heard in a fraction of a second; reading a
    /// long file off a slow disk is the most of it.
    fn quiet(_last: Option<&usize>) -> Duration {
        Duration::from_secs(5 * 60)
    }
}

/// Each of `stretches` heard in this process, in turn, `progress` told
/// how many are done after each.
pub fn hear_in_turn(
    dirs: &AppDirs,
    stretches: &[Stretch],
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize),
) -> Result<Vec<HeardSpeech>, Halt> {
    let mut heard = Vec::with_capacity(stretches.len());
    for stretch in stretches {
        if cancel.load(Ordering::Relaxed) {
            return Err(Halt::Cancelled);
        }
        heard.push(hear_speech(
            dirs,
            &stretch.path,
            stretch.stream,
            stretch.from,
            stretch.window,
        )?);
        progress(heard.len());
    }
    Ok(heard)
}

/// The window's side: hears `stretches` in a worker of `program`, or, when
/// no worker could be started, here.
pub fn hear(
    program: &Path,
    dirs: &AppDirs,
    stretches: Vec<Stretch>,
) -> Result<Vec<HeardSpeech>, Halt> {
    let order = HearOrder {
        config: dirs.config.clone(),
        data: dirs.data.clone(),
        stretches,
    };
    let never = AtomicBool::new(false);
    concat_worker::run::<HearSpeech>(program, &order, &Policy::once(), &never, |_| {})
        .unwrap_or_else(|| hear_in_turn(dirs, &order.stretches, &never, |_| {}))
}
