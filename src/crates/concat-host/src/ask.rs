// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Asking an AI agent for an edit: a sentence typed in the window, carried
//! out by Claude Code through Concat's own MCP server on the project on
//! screen, with the person watching its cursor do it.
//!
//! Claude Code runs as `claude -p`, signed in as the person is on this
//! computer - their own plan, never a key of Concat's. It is given no
//! tools of its own (`--tools ""`) and no MCP server but Concat's
//! (`--strict-mcp-config`), every concat tool is allowed and nothing else
//! can be asked for (`--permission-mode dontAsk`), so a request typed here
//! can edit the project and do nothing else on the computer. The server is
//! this binary through the window (`--mcp window`), which is how every
//! edit lands on screen as one step of the window's undo, with the project
//! open before the agent's first call (`CONCAT_MCP_OPEN`).
//!
//! Its progress comes back as stream-json lines, read into [`Event`]s. A
//! request that follows another on the same project continues the same
//! session (`--resume`), so "now make it shorter" knows what "it" is.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest;

use crate::ai_apps;

/// How the agent weighs speed against care: which model it thinks with,
/// and how long.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Pace {
    /// The fastest model, thinking little: a trim, a title, a quick cut.
    Quick,
    /// The middle model, thinking little: most requests.
    #[default]
    Balanced,
    /// The strongest model, thinking more: a whole video from a brief.
    Careful,
}

impl Pace {
    /// The paces, in the order they are offered.
    pub const ALL: [Pace; 3] = [Pace::Quick, Pace::Balanced, Pace::Careful];

    /// Claude Code's name for the model: an alias, which follows the
    /// newest of its family.
    pub fn model(self) -> &'static str {
        match self {
            Pace::Quick => "haiku",
            Pace::Balanced => "sonnet",
            Pace::Careful => "opus",
        }
    }

    /// Claude Code's `--effort`.
    pub fn effort(self) -> &'static str {
        match self {
            Pace::Quick | Pace::Balanced => "low",
            Pace::Careful => "medium",
        }
    }
}

/// One request.
#[derive(Clone, Debug)]
pub struct Ask {
    /// What the person typed.
    pub request: String,
    /// The project on screen: its folder.
    pub project: PathBuf,
    /// The Concat binary, run as the agent's MCP server.
    pub concat: PathBuf,
    /// Which model, and how long it thinks.
    pub pace: Pace,
    /// The session an earlier request on this project left, to go on
    /// from.
    pub resume: Option<String>,
    /// The project as `timeline_read` gives it, read just before: handed
    /// to the agent so it need not read it itself. None leaves it to.
    pub summary: Option<String>,
}

/// One request and how it went, as the card lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    /// What the person typed.
    pub asked: String,
    /// What the agent said it did, or why it could not.
    pub reply: String,
    /// It could not.
    #[serde(default)]
    pub failed: bool,
}

/// A project's conversation with the agent: the session the next request
/// goes on with, and what was asked and answered, oldest first. Kept in
/// Concat's config folder, a file per project, so a request after Concat
/// was closed and opened again still goes on from the last one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conversation {
    /// The project it is about: a file named by a digest of this, so the
    /// name is checked against it when read.
    #[serde(default)]
    pub project: PathBuf,
    /// Claude Code's session, to `--resume`.
    #[serde(default)]
    pub session: Option<String>,
    /// What was asked and answered, oldest first.
    #[serde(default)]
    pub turns: Vec<Turn>,
    /// The settings the last quick cut was made to, as `quick_cut` gave
    /// them back, for "faster" to change.
    #[serde(default)]
    pub quick: Option<Value>,
}

/// The turns a conversation keeps to show. The agent's session holds the
/// whole of it, and Claude Code folds the oldest into a summary when it
/// grows long, so a long conversation goes on working.
pub const TURNS_KEPT: usize = 100;

impl Conversation {
    /// Where `project`'s conversation is kept, under `config`.
    pub fn file(config: &Path, project: &Path) -> PathBuf {
        let digest = sha2::Sha256::digest(project.to_string_lossy().as_bytes());
        let name: String = digest
            .iter()
            .take(10)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        config.join("ask").join(format!("{name}.json"))
    }

    /// `project`'s conversation, or a new one when there is none to read.
    pub fn load(config: &Path, project: &Path) -> Conversation {
        std::fs::read_to_string(Self::file(config, project))
            .ok()
            .and_then(|text| serde_json::from_str::<Conversation>(&text).ok())
            .filter(|kept| kept.project == project)
            .unwrap_or_else(|| Conversation {
                project: project.to_owned(),
                ..Conversation::default()
            })
    }

    /// Writes it where [`Conversation::load`] reads it, through a file
    /// beside it; an empty one is no file at all.
    pub fn save(&self, config: &Path) -> io::Result<()> {
        let file = Self::file(config, &self.project);
        if self.session.is_none() && self.turns.is_empty() && self.quick.is_none() {
            return match std::fs::remove_file(&file) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        }
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let partial = file.with_extension("json.partial");
        std::fs::write(&partial, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&partial, &file)
    }

    /// A turn more, the oldest let go past [`TURNS_KEPT`].
    pub fn push(&mut self, turn: Turn) {
        self.turns.push(turn);
        let over = self.turns.len().saturating_sub(TURNS_KEPT);
        self.turns.drain(..over);
    }
}

/// What the agent is told besides the requests, after Claude Code's own.
///
/// The same for every request of a conversation, and it has to be:
/// Claude Code records a conversation's system prompt at its first request
/// and sends that record with every later one, whatever a later launch
/// passes. So what changes from request to request - the project as it
/// is now - goes in each request itself ([`message`]).
fn guide(project: &Path) -> String {
    format!(
        "You are editing a video in Concat, the video editor open on this computer, for the \
         person who typed the request. Use only the concat tools. The project on their screen is \
         `{}`, and it is open already. Every edit shows in their window as you make it, with \
         your own cursor, and each is one step they can undo.\n\n\
         They are watching and waiting, so be quick. Make each call count: lay runs of clips with \
         clips_add_sequence or clips_add_ranges, put several commands into one edit_apply batch, \
         and read the timeline again only when you must. Look at footage (media_look) or a frame \
         (preview_frame) only when the request turns on what is in the picture. Do not save, \
         export, close or create projects unless asked: the window saves by itself.\n\n\
         When you are done, reply in one or two short sentences, in the language of the request, \
         saying what you changed. If it cannot be done in Concat, say so in one sentence and \
         change nothing.\n\n\
         Each request comes with the project as it is at that moment - its whole summary, as \
         timeline_read gives it - so start editing at once, without project_open or \
         timeline_read. Trust that summary over anything earlier in the conversation: the person \
         may have changed the project by hand since. A request that comes without one means \
         read the timeline once, then edit.",
        project.display()
    )
}

/// What the agent is sent for `ask`: the project as it is now, when it was
/// read, then the request.
pub fn message(ask: &Ask) -> String {
    match &ask.summary {
        Some(summary) => format!(
            "The project now (timeline_read's summary):\n{summary}\n\nThe request:\n{}",
            ask.request
        ),
        None => ask.request.clone(),
    }
}

/// The `claude` command for `ask`, for the program at `claude`. The
/// request itself is written to its input, not given as an argument: it
/// can be long, and can begin with a dash.
pub fn command(claude: &Path, ask: &Ask) -> Command {
    let servers = json!({
        "mcpServers": {
            ai_apps::SERVER: {
                "command": ask.concat,
                "args": [ai_apps::MCP_ARG, "window"],
                "env": { "CONCAT_MCP_OPEN": ask.project },
            }
        }
    });
    let mut command = Command::new(claude);
    command
        .arg("-p")
        .args(["--output-format", "stream-json", "--verbose"])
        .args(["--model", ask.pace.model()])
        .args(["--effort", ask.pace.effort()])
        .args(["--tools", ""])
        .arg("--strict-mcp-config")
        .arg("--mcp-config")
        .arg(servers.to_string())
        .args(["--allowedTools", "mcp__concat"])
        .args(["--permission-mode", "dontAsk"])
        .arg("--append-system-prompt")
        .arg(guide(&ask.project));
    if let Some(session) = &ask.resume {
        command.args(["--resume", session]);
    }
    command
        .current_dir(&ask.project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // An app opened from the Dock has a PATH without the folder `claude`
    // is in, which its launcher may want for what sits beside it.
    if let Some(dir) = claude.parent() {
        let mut path = std::ffi::OsString::from(dir);
        if let Some(rest) = std::env::var_os("PATH").filter(|rest| !rest.is_empty()) {
            path.push(if cfg!(windows) { ";" } else { ":" });
            path.push(rest);
        }
        command.env("PATH", path);
    }
    // A group of its own, so a stop can end what it started with it: a
    // server, a shell, anything that would hold its output open.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Ends the agent, and on Unix everything in its process group.
fn end(child: &mut std::process::Child) {
    #[cfg(unix)]
    if let Ok(group) = libc::pid_t::try_from(child.id()) {
        // SAFETY: a signal to a process group this module made; a group
        // already gone is an error that changes nothing.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

/// What the agent is doing, as it goes.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// It is up.
    Began {
        /// What a later request passes to continue it.
        session: String,
        /// Whether Concat's server started for it: without, it can only
        /// talk.
        tools: bool,
    },
    /// Something it said on the way: what it is about to do.
    Said(String),
    /// A concat tool it called, by name: `clip_add`.
    Called(String),
    /// It finished.
    Done {
        /// Its last words: what it changed.
        reply: String,
        /// What a later request passes to continue it.
        session: String,
    },
    /// It stopped short, and why, in its words.
    Failed(String),
}

/// The events in one line of Claude Code's stream-json. A line that is
/// not one of its messages - a warning on the way - is none.
pub fn read_line(line: &str) -> Vec<Event> {
    let Ok(message) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let text = |value: &Value| value.as_str().unwrap_or_default().trim().to_owned();
    match message["type"].as_str() {
        Some("system") if message["subtype"] == "init" => {
            let tools = message["mcp_servers"].as_array().is_some_and(|servers| {
                servers.iter().any(|server| {
                    server["name"] == ai_apps::SERVER && server["status"] == "connected"
                })
            });
            vec![Event::Began {
                session: text(&message["session_id"]),
                tools,
            }]
        }
        Some("assistant") => message["message"]["content"]
            .as_array()
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|block| match block["type"].as_str() {
                        Some("text") => Some(text(&block["text"]))
                            .filter(|said| !said.is_empty())
                            .map(Event::Said),
                        Some("tool_use") => block["name"].as_str().map(|name| {
                            Event::Called(
                                name.strip_prefix("mcp__concat__")
                                    .unwrap_or(name)
                                    .to_owned(),
                            )
                        }),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        Some("result") => {
            let reply = text(&message["result"]);
            if message["subtype"] == "success" && message["is_error"] != true {
                vec![Event::Done {
                    reply,
                    session: text(&message["session_id"]),
                }]
            } else {
                let why = if reply.is_empty() {
                    message["errors"]
                        .as_array()
                        .and_then(|errors| errors.first())
                        .map(text)
                        .filter(|error| !error.is_empty())
                        .unwrap_or_else(|| text(&message["subtype"]))
                } else {
                    reply
                };
                vec![Event::Failed(why)]
            }
        }
        _ => Vec::new(),
    }
}

/// `claude`: Claude Code on this computer, where it can be found.
pub fn find_claude() -> Option<PathBuf> {
    ai_apps::find_command("claude", &ai_apps::Places::of_this_computer()?)
}

/// Runs `ask` through the Claude Code at `claude` to its end, handing each
/// event to `on` as it comes, and ending the agent when `stop` is set.
/// Blocks: run it on a thread of its own. Always ends with a
/// [`Event::Done`] or an [`Event::Failed`], whatever the agent did.
pub fn run(claude: &Path, ask: &Ask, stop: &AtomicBool, mut on: impl FnMut(Event)) {
    let mut child = match command(claude, ask).spawn() {
        Ok(child) => child,
        Err(error) => {
            on(Event::Failed(format!(
                "could not start {}: {error}",
                claude.display()
            )));
            return;
        }
    };
    if let Some(mut input) = child.stdin.take() {
        // A request it could not be given is one it will say it lacks.
        let _ = input.write_all(message(ask).as_bytes());
    }
    let output = child.stdout.take();
    let errors = child.stderr.take();
    let child = Mutex::new(child);
    let finished = AtomicBool::new(false);
    let (ended, said, status) = std::thread::scope(|scope| {
        let errors = errors.map(|mut errors| {
            scope.spawn(move || {
                let mut said = String::new();
                let _ = errors.read_to_string(&mut said);
                said
            })
        });
        // The reading below blocks on the agent: a stop asked for
        // meanwhile ends the agent, which ends the reading.
        scope.spawn(|| {
            while !finished.load(Ordering::Acquire) {
                if stop.load(Ordering::Acquire) {
                    end(&mut child.lock().unwrap_or_else(PoisonError::into_inner));
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let mut ended = false;
        if let Some(output) = output {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                for event in read_line(&line) {
                    ended |= matches!(event, Event::Done { .. } | Event::Failed(_));
                    on(event);
                }
            }
        }
        finished.store(true, Ordering::Release);
        let status = child.lock().unwrap_or_else(PoisonError::into_inner).wait();
        let said = errors
            .and_then(|errors| errors.join().ok())
            .unwrap_or_default();
        (ended, said, status)
    });
    if !ended {
        let why = if stop.load(Ordering::Acquire) {
            String::from("stopped")
        } else {
            said.lines()
                .rev()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| match status {
                    Ok(status) => format!("Claude Code ended ({status})"),
                    Err(error) => format!("Claude Code ended: {error}"),
                })
        };
        on(Event::Failed(why));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask() -> Ask {
        Ask {
            request: String::from("-make it 30 seconds"),
            project: PathBuf::from("/Users/me/Cut"),
            concat: PathBuf::from("/Applications/Concat.app/Contents/MacOS/concat"),
            pace: Pace::Balanced,
            resume: None,
            summary: Some(String::from("{\"timeline\":{}}")),
        }
    }

    #[test]
    fn the_agent_starts_up_with_concat_and_nothing_else() {
        let line = r#"{"type":"system","subtype":"init","session_id":"s1","model":"claude-sonnet","mcp_servers":[{"name":"concat","status":"connected"}],"tools":["mcp__concat__clip_add"]}"#;
        assert_eq!(
            read_line(line),
            [Event::Began {
                session: "s1".into(),
                tools: true
            }]
        );
        let failed = r#"{"type":"system","subtype":"init","session_id":"s1","mcp_servers":[{"name":"concat","status":"failed"}]}"#;
        assert_eq!(
            read_line(failed),
            [Event::Began {
                session: "s1".into(),
                tools: false
            }]
        );
    }

    #[test]
    fn what_it_says_and_calls_are_read_in_order() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":" Trimming the intro. "},{"type":"tool_use","name":"mcp__concat__clip_trim","input":{}},{"type":"thinking","thinking":"..."}]}}"#;
        assert_eq!(
            read_line(line),
            [
                Event::Said("Trimming the intro.".into()),
                Event::Called("clip_trim".into())
            ]
        );
        assert!(read_line(r#"{"type":"user","message":{"content":[]}}"#).is_empty());
        assert!(read_line("not json at all").is_empty());
    }

    #[test]
    fn the_end_is_done_or_failed() {
        let done = r#"{"type":"result","subtype":"success","is_error":false,"result":"Cut it to 30 s.","session_id":"s1"}"#;
        assert_eq!(
            read_line(done),
            [Event::Done {
                reply: "Cut it to 30 s.".into(),
                session: "s1".into()
            }]
        );
        let signed_out = r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login"}"#;
        assert_eq!(
            read_line(signed_out),
            [Event::Failed("Not logged in · Please run /login".into())]
        );
        let ran_out = r#"{"type":"result","subtype":"error_max_turns","is_error":true}"#;
        assert_eq!(
            read_line(ran_out),
            [Event::Failed("error_max_turns".into())]
        );
    }

    #[test]
    fn the_command_allows_concat_alone_on_the_project_on_screen() {
        let mut asked = ask();
        asked.resume = Some("s1".into());
        let command = command(Path::new("/usr/local/bin/claude"), &asked);
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let after = |flag: &str| {
            let at = args
                .iter()
                .position(|arg| arg == flag)
                .unwrap_or_else(|| panic!("{flag}"));
            args[at + 1].clone()
        };
        assert_eq!(args[0], "-p");
        assert_eq!(after("--model"), "sonnet");
        assert_eq!(after("--effort"), "low");
        assert_eq!(after("--tools"), "");
        assert_eq!(after("--allowedTools"), "mcp__concat");
        assert_eq!(after("--permission-mode"), "dontAsk");
        assert_eq!(after("--resume"), "s1");
        assert!(args.contains(&"--strict-mcp-config".to_owned()));
        let servers: Value = serde_json::from_str(&after("--mcp-config")).unwrap();
        let concat = &servers["mcpServers"]["concat"];
        assert_eq!(
            concat["command"],
            "/Applications/Concat.app/Contents/MacOS/concat"
        );
        assert_eq!(concat["args"], json!(["--mcp", "window"]));
        assert_eq!(concat["env"]["CONCAT_MCP_OPEN"], "/Users/me/Cut");
        let guide = after("--append-system-prompt");
        assert!(guide.contains("`/Users/me/Cut`"), "{guide}");
        // The project as it is now goes with the request, never in the
        // prompt Claude Code records once per conversation.
        assert!(!guide.contains("\"timeline\""), "{guide}");
        assert_eq!(
            message(&asked),
            "The project now (timeline_read's summary):\n{\"timeline\":{}}\n\nThe request:\n-make it 30 seconds"
        );
        asked.summary = None;
        assert_eq!(message(&asked), "-make it 30 seconds");
        // The request goes in on the input, never as an argument.
        assert!(!args.iter().any(|arg| arg.contains("make it 30 seconds")));
        assert_eq!(command.get_current_dir(), Some(Path::new("/Users/me/Cut")));
    }

    #[test]
    fn a_conversation_is_kept_per_project_and_read_back() {
        let config = tempfile::tempdir().unwrap();
        let project = Path::new("/Users/me/Cut");
        let mut talk = Conversation::load(config.path(), project);
        assert_eq!(talk.project, project);
        assert!(talk.turns.is_empty() && talk.session.is_none());

        talk.session = Some("s1".into());
        talk.push(Turn {
            asked: "red title".into(),
            reply: "Done.".into(),
            failed: false,
        });
        talk.save(config.path()).unwrap();
        assert_eq!(Conversation::load(config.path(), project), talk);
        // Another project has a conversation of its own.
        let other = Conversation::load(config.path(), Path::new("/Users/me/Other"));
        assert!(other.turns.is_empty());

        // Started over, it is gone.
        let fresh = Conversation {
            project: project.to_owned(),
            ..Conversation::default()
        };
        fresh.save(config.path()).unwrap();
        assert!(!Conversation::file(config.path(), project).exists());
    }

    #[test]
    fn a_long_conversation_keeps_its_newest_turns() {
        let mut talk = Conversation::default();
        for n in 0..TURNS_KEPT + 5 {
            talk.push(Turn {
                asked: n.to_string(),
                reply: String::new(),
                failed: false,
            });
        }
        assert_eq!(talk.turns.len(), TURNS_KEPT);
        assert_eq!(talk.turns[0].asked, "5");
    }

    #[cfg(unix)]
    fn stand_in(name: &str, body: &str) -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, path)
    }

    #[cfg(unix)]
    #[test]
    fn a_run_hands_on_each_event_and_ends_once() {
        let (dir, claude) = stand_in(
            "claude",
            r#"read -r asked
echo '{"type":"system","subtype":"init","session_id":"s9","mcp_servers":[{"name":"concat","status":"connected"}]}'
echo "warning: not json"
echo '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"mcp__concat__title_add"}]}}'
printf '{"type":"result","subtype":"success","is_error":false,"result":"heard: %s","session_id":"s9"}\n' "$asked""#,
        );
        let mut asked = ask();
        asked.project = dir.path().to_owned();
        asked.request = String::from("add a title\n");
        asked.summary = None;
        let mut events = Vec::new();
        run(&claude, &asked, &AtomicBool::new(false), |event| {
            events.push(event)
        });
        assert_eq!(
            events,
            [
                Event::Began {
                    session: "s9".into(),
                    tools: true
                },
                Event::Called("title_add".into()),
                Event::Done {
                    reply: "heard: add a title".into(),
                    session: "s9".into()
                },
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_run_that_dies_says_what_it_said_last() {
        let (dir, claude) = stand_in("claude", "echo 'error: something broke' >&2\nexit 3");
        let mut asked = ask();
        asked.project = dir.path().to_owned();
        let mut events = Vec::new();
        run(&claude, &asked, &AtomicBool::new(false), |event| {
            events.push(event)
        });
        assert_eq!(events, [Event::Failed("error: something broke".into())]);
    }

    #[cfg(unix)]
    #[test]
    fn a_stopped_run_ends_at_once() {
        let (dir, claude) = stand_in("claude", "sleep 30");
        let mut asked = ask();
        asked.project = dir.path().to_owned();
        let stop = AtomicBool::new(false);
        let started = std::time::Instant::now();
        let mut events = Vec::new();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                stop.store(true, Ordering::Release);
            });
            run(&claude, &asked, &stop, |event| events.push(event));
        });
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(events, [Event::Failed("stopped".into())]);
    }
}
