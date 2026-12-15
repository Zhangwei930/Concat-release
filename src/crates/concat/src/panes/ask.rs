// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! The Ask AI card: a sentence typed in the window, edited into the
//! project on screen by an agent while the person watches.
//!
//! The agent is Claude Code, run by [`concat_host::ask`] on a thread of
//! its own, reaching the project through Scripts and apps the way any
//! agent does in live mode - so every edit it makes is drawn as it lands,
//! with its cursor, and is a step of the window's own undo. This pane
//! holds what the card shows: what was asked, what the agent is doing,
//! how it ended; and per project the session to continue, so the next
//! sentence can say "now shorter" and be understood.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use concat_host::ask::{self, Ask, Event, Pace};

use crate::host::on_ui;
use crate::i18n::{t, tf};
use crate::panes::Msg;
use crate::panes::settings::SettingsMsg;
use crate::studio::Studio;
use crate::ui::AskData;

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
    /// The sentence last sent.
    asked: String,
    /// What the agent is doing, did, or why not.
    status: String,
    failed: bool,
    /// Its calls so far.
    steps: u32,
    /// The request in flight.
    run: Option<Running>,
    /// Runs begun, so an event from one that ended is known as stale.
    runs: u64,
    /// The session each project's last request left, to continue.
    sessions: HashMap<PathBuf, String>,
}

/// A request in flight.
struct Running {
    id: u64,
    stop: Arc<AtomicBool>,
    claude: PathBuf,
    ask: Ask,
    /// What the agent said last: shown in place of a tool's name, which
    /// says less.
    said: bool,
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
                if let Some(run) = &self.run {
                    log::info!("ask: stop");
                    run.stop.store(true, Ordering::Release);
                    self.status = t("ask.stopping");
                }
            }
            AskMsg::Event(id, event) => self.event(id, event, studio),
        }
    }

    fn submit(&mut self, text: &str, studio: &mut Studio) {
        if text.is_empty() || self.run.is_some() {
            return;
        }
        let Some(project) = studio
            .session
            .as_ref()
            .map(|session| PathBuf::from(session.path()))
        else {
            self.fail(t("ask.noProject"));
            return;
        };
        let Some(claude) = self.claude.clone().or_else(ask::find_claude) else {
            self.fail(t("ask.noClaude"));
            return;
        };
        let concat = match concat_host::ai_apps::this_binary() {
            Ok(concat) => concat,
            Err(error) => {
                self.fail(tf("ask.failed", &[&error]));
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
            self.fail(tf("ask.serverOff", &[&why]));
            return;
        }
        self.asked = text.to_owned();
        let ask = Ask {
            request: text.to_owned(),
            resume: self.sessions.get(&project).cloned(),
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
        self.status = t("ask.starting");
        self.failed = false;
        self.steps = 0;
        self.run = Some(Running {
            id,
            stop: Arc::clone(&stop),
            claude: claude.clone(),
            ask: ask.clone(),
            said: false,
        });
        let started = std::thread::Builder::new()
            .name("concat ask".to_owned())
            .spawn(move || {
                // The project read here, through the window's server, so
                // the agent starts from it: a turn of its thinking saved.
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
            self.fail(tf("ask.failed", &[&error]));
        }
    }

    fn event(&mut self, id: u64, event: Event, studio: &mut Studio) {
        let Some(run) = self.run.as_mut().filter(|run| run.id == id) else {
            return;
        };
        // The project it was asked about went away under it: it has
        // nothing left to edit on screen.
        let showing = studio
            .session
            .as_ref()
            .map(|session| PathBuf::from(session.path()));
        if showing.as_ref() != Some(&run.ask.project) && !run.stop.load(Ordering::Acquire) {
            log::info!("ask: the project closed; stopping");
            run.stop.store(true, Ordering::Release);
        }
        match event {
            Event::Began { session, tools } => {
                self.sessions.insert(run.ask.project.clone(), session);
                self.status = if tools {
                    t("ask.thinking")
                } else {
                    t("ask.noTools")
                };
            }
            Event::Said(said) => {
                run.said = true;
                self.status = first_line(&said);
            }
            Event::Called(tool) => {
                self.steps += 1;
                if !run.said {
                    self.status = concat_mcp::tools::catalogue()
                        .into_iter()
                        .find(|known| known.name == tool)
                        .map_or(tool, |known| known.title.to_owned());
                }
                run.said = false;
            }
            Event::Done { reply, session } => {
                log::info!("ask: done in {} steps", self.steps);
                self.sessions.insert(run.ask.project.clone(), session);
                self.run = None;
                self.failed = false;
                self.status = if reply.is_empty() {
                    t("ask.done")
                } else {
                    reply
                };
            }
            Event::Failed(why) => {
                log::warn!("ask: {why}");
                let run = self.run.take().expect("the run is this one");
                // A session Claude Code no longer has - cleared, or from
                // another computer's sign-in - is started afresh, once.
                if run.ask.resume.is_some() && why.contains("No conversation found") {
                    self.sessions.remove(&run.ask.project);
                    let mut ask = run.ask;
                    ask.resume = None;
                    self.start(run.claude, ask);
                    return;
                }
                if why == "stopped" {
                    self.failed = false;
                    self.status = t("ask.stopped");
                } else if why.contains("/login") || why.contains("Not logged in") {
                    self.fail(t("ask.signIn"));
                } else {
                    self.fail(tf("ask.failed", &[&why]));
                }
            }
        }
    }

    fn fail(&mut self, why: String) {
        self.failed = true;
        self.status = why;
    }

    /// The card as Slint shows it.
    pub fn data(&self, studio: &Studio) -> AskData {
        let (ready, blocked) = if studio.session.is_none() {
            (false, t("ask.noProject"))
        } else if self.claude.is_none() {
            (false, t("ask.noClaude"))
        } else {
            (true, String::new())
        };
        AskData {
            open: self.open,
            running: self.run.is_some(),
            pace: Pace::ALL
                .iter()
                .position(|pace| *pace == self.pace)
                .unwrap_or(1) as i32,
            asked: if self.asked.is_empty() {
                Default::default()
            } else {
                tf("ask.you", &[&self.asked]).into()
            },
            status: self.status.as_str().into(),
            failed: self.failed,
            steps: self.steps as i32,
            ready,
            blocked: blocked.into(),
        }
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
