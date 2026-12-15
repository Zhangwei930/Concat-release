// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! The Ask AI card: a sentence typed in the window, edited into the
//! project on screen by an agent while the person watches.
//!
//! The agent is Claude Code, run by [`concat_host::ask`] on a thread of
//! its own, reaching the project through Scripts and apps the way any
//! agent does in live mode - so every edit it makes is drawn as it lands,
//! with its cursor, and is a step of the window's own undo.
//!
//! Each project has a conversation ([`Conversation`]): the agent's session,
//! which the next request goes on with, so "now shorter" is understood;
//! and the turns the card lists, newest first. It is kept in Concat's
//! config folder, so it outlives the window. Each request also carries the
//! project as it is at that moment, so a long conversation, or edits made
//! by hand between requests, never leave the agent working from an old
//! picture of it. New chat starts the project's conversation over.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use concat_host::ask::{self, Ask, Conversation, Event, Pace, Turn};
use slint::{ModelRc, VecModel};

use crate::host::on_ui;
use crate::i18n::{t, tf};
use crate::panes::Msg;
use crate::panes::settings::SettingsMsg;
use crate::studio::Studio;
use crate::ui::{AskData, AskTurnData};

/// Everything that can happen to the card.
#[derive(Clone, Debug)]
pub enum AskMsg {
    /// The strip's button: open the card, or put it away.
    Toggle,
    /// Put away. A request running goes on; the button shows it.
    Close,
    /// Which model, and how long it thinks: an index into `Pace::ALL`.
    PaceChosen(i32),
    /// A sentence to carry out.
    Submit(String),
    /// End the agent now. What it already did stays, and undoes.
    Stop,
    /// Start the project's conversation over: a new session, no turns.
    NewChat,
    /// What the agent of run `.0` is doing.
    Event(u64, Event),
}

/// The card's state.
#[derive(Default)]
pub struct AskPane {
    pub open: bool,
    pace: Pace,
    /// Claude Code, as found when the card last opened.
    claude: Option<PathBuf>,
    /// The conversation of the project on screen, as last read or written.
    talk: Option<Conversation>,
    /// What stood in the way of a request before it was made - no
    /// project, no agent, no server. Said on the card, never kept.
    notice: String,
    /// The request in flight.
    run: Option<Running>,
    /// Runs begun, so an event from one that ended is known as stale.
    runs: u64,
}

/// A request in flight.
struct Running {
    id: u64,
    stop: Arc<AtomicBool>,
    claude: PathBuf,
    ask: Ask,
    /// What the agent is doing now, shown as the turn's reply until it
    /// has one.
    status: String,
    /// Its calls so far.
    steps: u32,
    /// The agent said something since its last call: that is shown in
    /// place of the next tool's name, which says less.
    said: bool,
    /// The session it is in, once it says.
    session: Option<String>,
}

impl AskPane {
    pub fn update(&mut self, msg: AskMsg, studio: &mut Studio) {
        match msg {
            AskMsg::Toggle => {
                self.open = !self.open;
                if self.open {
                    // Looked for at each opening, not each publish: an
                    // install since the last opening is found, and the
                    // file system is not walked once a frame.
                    self.claude = ask::find_claude();
                    self.notice.clear();
                    self.read_talk(studio);
                }
            }
            AskMsg::Close => self.open = false,
            AskMsg::PaceChosen(index) => {
                if let Some(pace) = usize::try_from(index).ok().and_then(|i| Pace::ALL.get(i)) {
                    self.pace = *pace;
                }
            }
            AskMsg::Submit(text) => self.submit(text.trim(), studio),
            AskMsg::Stop => {
                if let Some(run) = &mut self.run {
                    log::info!("ask: stop");
                    run.stop.store(true, Ordering::Release);
                    run.status = t("ask.stopping");
                }
            }
            AskMsg::NewChat => {
                if self.run.is_some() {
                    return;
                }
                self.notice.clear();
                if let Some(talk) = self.read_talk(studio) {
                    log::info!("ask: new chat");
                    talk.session = None;
                    talk.turns.clear();
                    let talk = talk.clone();
                    keep(&talk, studio);
                }
            }
            AskMsg::Event(id, event) => self.event(id, event, studio),
        }
    }

    /// The conversation of the project on screen, read from disk when the
    /// one held is another project's.
    fn read_talk(&mut self, studio: &Studio) -> Option<&mut Conversation> {
        let project = showing(studio)?;
        if self
            .talk
            .as_ref()
            .is_none_or(|talk| talk.project != project)
        {
            self.talk = Some(Conversation::load(&studio.host.dirs.config, &project));
        }
        self.talk.as_mut()
    }

    fn submit(&mut self, text: &str, studio: &mut Studio) {
        if text.is_empty() || self.run.is_some() {
            return;
        }
        self.notice.clear();
        let Some(project) = showing(studio) else {
            self.notice = t("ask.noProject");
            return;
        };
        let Some(claude) = self.claude.clone().or_else(ask::find_claude) else {
            self.notice = t("ask.noClaude");
            return;
        };
        let concat = match concat_host::ai_apps::this_binary() {
            Ok(concat) => concat,
            Err(error) => {
                self.notice = tf("ask.failed", &[&error]);
                return;
            }
        };
        // The agent reaches the project on screen through Scripts and
        // apps; without it, its edits would go to a copy nobody sees.
        if !studio.prefs.server.enabled {
            studio.handle(Msg::Settings(SettingsMsg::ServerEnabledChanged(true)));
        }
        if studio.host.server.is_none() {
            let why = studio.settings.server_error.clone();
            self.notice = tf("ask.serverOff", &[&why]);
            return;
        }
        let resume = self.read_talk(studio).and_then(|talk| talk.session.clone());
        let ask = Ask {
            request: text.to_owned(),
            resume,
            project,
            concat,
            pace: self.pace,
            summary: None,
        };
        log::info!(
            "ask: {} chars, {} model{}",
            text.chars().count(),
            self.pace.model(),
            if ask.resume.is_some() {
                ", continuing"
            } else {
                ""
            }
        );
        self.start(claude, ask);
    }

    /// Runs `ask` on a thread of its own, its events coming back as
    /// [`AskMsg::Event`]s.
    fn start(&mut self, claude: PathBuf, ask: Ask) {
        self.runs += 1;
        let id = self.runs;
        let stop = Arc::new(AtomicBool::new(false));
        self.run = Some(Running {
            id,
            stop: Arc::clone(&stop),
            claude: claude.clone(),
            ask: ask.clone(),
            status: t("ask.starting"),
            steps: 0,
            said: false,
            session: None,
        });
        let started = std::thread::Builder::new()
            .name("concat ask".to_owned())
            .spawn(move || {
                // The project as it is now, read through the window's
                // server and sent with the request: the agent starts from
                // it, and never from an older one earlier in the talk.
                let mut ask = ask;
                match concat_mcp::summary_through_window(&ask.project.to_string_lossy()) {
                    Ok(summary) => ask.summary = Some(summary.to_string()),
                    Err(why) => log::warn!("ask: could not read the project first: {why}"),
                }
                ask::run(&claude, &ask, &stop, |event| {
                    on_ui(move |studio, _, _| studio.handle(Msg::Ask(AskMsg::Event(id, event))));
                });
            });
        if let Err(error) = started {
            self.run = None;
            self.notice = tf("ask.failed", &[&error]);
        }
    }

    fn event(&mut self, id: u64, event: Event, studio: &mut Studio) {
        let Some(run) = self.run.as_mut().filter(|run| run.id == id) else {
            return;
        };
        // The project it was asked about went away under it: it has
        // nothing left to edit on screen.
        if showing(studio).as_ref() != Some(&run.ask.project) && !run.stop.load(Ordering::Acquire) {
            log::info!("ask: the project closed; stopping");
            run.stop.store(true, Ordering::Release);
        }
        match event {
            Event::Began { session, tools } => {
                run.session = Some(session);
                run.status = if tools {
                    t("ask.thinking")
                } else {
                    t("ask.noTools")
                };
            }
            Event::Said(said) => {
                run.said = true;
                run.status = first_line(&said);
            }
            Event::Called(tool) => {
                run.steps += 1;
                if !run.said {
                    run.status = concat_mcp::tools::catalogue()
                        .into_iter()
                        .find(|known| known.name == tool)
                        .map_or(tool, |known| known.title.to_owned());
                }
                run.said = false;
            }
            Event::Done { reply, session } => {
                log::info!("ask: done in {} steps", run.steps);
                let run = self.run.take().expect("the run is this one");
                let reply = if reply.is_empty() {
                    t("ask.done")
                } else {
                    reply
                };
                self.finish(&run, Some(session), reply, false, studio);
            }
            Event::Failed(why) => {
                log::warn!("ask: {why}");
                let run = self.run.take().expect("the run is this one");
                // A session Claude Code no longer has - cleared, or from
                // another computer's sign-in - is started afresh, once.
                if run.ask.resume.is_some() && why.contains("No conversation found") {
                    let mut ask = run.ask;
                    ask.resume = None;
                    self.start(run.claude, ask);
                    return;
                }
                let (reply, failed) = if why == "stopped" {
                    (t("ask.stopped"), false)
                } else if why.contains("/login") || why.contains("Not logged in") {
                    (t("ask.signIn"), true)
                } else {
                    (tf("ask.failed", &[&why]), true)
                };
                let session = run.session.clone();
                self.finish(&run, session, reply, failed, studio);
            }
        }
    }

    /// A request ended: its turn goes into its project's conversation,
    /// with the session to go on from, and the conversation is kept.
    fn finish(
        &mut self,
        run: &Running,
        session: Option<String>,
        reply: String,
        failed: bool,
        studio: &Studio,
    ) {
        let project = &run.ask.project;
        let mut talk = match self.talk.take() {
            Some(talk) if talk.project == *project => talk,
            other => {
                self.talk = other;
                Conversation::load(&studio.host.dirs.config, project)
            }
        };
        if session.is_some() {
            talk.session = session;
        }
        talk.push(Turn {
            asked: run.ask.request.clone(),
            reply,
            failed,
        });
        keep(&talk, studio);
        if showing(studio).as_deref() == Some(project.as_path()) || self.talk.is_none() {
            self.talk = Some(talk);
        }
    }

    /// The card as Slint shows it: the turns of the project on screen,
    /// newest first, the one running at the top.
    pub fn data(&self, studio: &Studio) -> AskData {
        let project = showing(studio);
        let (ready, blocked) = if project.is_none() {
            (false, t("ask.noProject"))
        } else if self.claude.is_none() {
            (false, t("ask.noClaude"))
        } else {
            (true, String::new())
        };
        let mut turns: Vec<AskTurnData> = Vec::new();
        if let Some(run) = self
            .run
            .as_ref()
            .filter(|run| Some(&run.ask.project) == project.as_ref())
        {
            turns.push(AskTurnData {
                asked: run.ask.request.as_str().into(),
                reply: if run.steps > 0 {
                    format!("{}  ·  {}", run.status, tf("ask.steps", &[&run.steps]))
                } else {
                    run.status.clone()
                }
                .into(),
                failed: false,
                running: true,
            });
        }
        if let Some(talk) = self
            .talk
            .as_ref()
            .filter(|talk| Some(&talk.project) == project.as_ref())
        {
            turns.extend(talk.turns.iter().rev().map(|turn| AskTurnData {
                asked: turn.asked.as_str().into(),
                reply: turn.reply.as_str().into(),
                failed: turn.failed,
                running: false,
            }));
        }
        AskData {
            open: self.open,
            running: self.run.is_some(),
            pace: Pace::ALL
                .iter()
                .position(|pace| *pace == self.pace)
                .unwrap_or(1) as i32,
            turns: ModelRc::from(Rc::new(VecModel::from(turns))),
            notice: self.notice.as_str().into(),
            ready,
            blocked: blocked.into(),
        }
    }
}

/// The folder of the project on screen.
fn showing(studio: &Studio) -> Option<PathBuf> {
    studio
        .session
        .as_ref()
        .map(|session| PathBuf::from(session.path()))
}

/// Writes `talk` where it is read next time; a failure costs only the
/// history, and is logged.
fn keep(talk: &Conversation, studio: &Studio) {
    if let Err(error) = talk.save(&studio.host.dirs.config) {
        log::warn!(
            "ask: could not keep the conversation of {}: {error}",
            Path::new(&talk.project).display()
        );
    }
}

/// The first line of what the agent said, held to a length a card can show.
fn first_line(said: &str) -> String {
    let line = said
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim();
    if line.chars().count() > 160 {
        let cut: String = line.chars().take(159).collect();
        format!("{cut}…")
    } else {
        line.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::first_line;

    #[test]
    fn what_the_agent_said_is_one_line_a_card_can_hold() {
        assert_eq!(
            first_line("\n  Trimming the intro.\nThen the title."),
            "Trimming the intro."
        );
        let long = "a".repeat(400);
        assert_eq!(first_line(&long).chars().count(), 160);
        assert!(first_line(&long).ends_with('…'));
    }
}
