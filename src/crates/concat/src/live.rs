// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Live mode (#337): an agent edits the project on the window's screen.
//!
//! The Automation page's server runs its API on a thread of its own, and
//! the window's session lives on the event loop, in a `RefCell` no other
//! thread may touch. So a request for the project on screen is not run on
//! the server's thread: the server's API hands it to the [`desk`], which
//! posts it to the event loop and waits. There the window lends its
//! session to an API of its own ([`Studio::lend_session`],
//! [`Api::dispatch_lent`]), takes it back, and takes what changed the way
//! it takes an undo - so an agent's edit is drawn at once, is one step of
//! the window's own undo, and is autosaved like any other. Saving and
//! closing stay the window's: a save is the window's save, and a close
//! only lets go.
//!
//! The API on the window's side is made at the first such request and
//! kept, so a job it begins - an export, a transcription - can be asked
//! after; its jobs are named from [`concat_api::WINDOW_JOBS`], which is how
//! the server's API knows to send a question about one here.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use concat_api::{
    Api, ApiError, Done, ErrorCode, EventSink, OpenProjects, Reply, Request, Response, WindowDesk,
};
use concat_host::export::Exporter;

use crate::host::Shell;
use crate::studio::Studio;
use crate::studio::agents::Asked;

/// How often a request waiting on the window looks at whether the door
/// was shut behind it.
const TICK: Duration = Duration::from_millis(100);

/// How long a request waits for the window before it gives up. The window
/// answers within a frame or two unless a long callback holds its thread.
const PATIENCE: Duration = Duration::from_secs(60);

/// Where a request handed to the window stands, for the one side that
/// may still act on it: the window, which begins it if it is still
/// waiting, or the server, which gives up on it if it still is. Never
/// both, so a request given up on is never made after, and one the window
/// has begun is waited for to its answer - a caller told it was not made
/// can ask again without it being made twice.
struct Handoff(AtomicU8);

impl Handoff {
    const WAITING: u8 = 0;
    const BEGUN: u8 = 1;
    const GIVEN_UP: u8 = 2;

    fn new() -> Handoff {
        Handoff(AtomicU8::new(Handoff::WAITING))
    }

    /// The window's side: whether it may begin the request, which it then
    /// has.
    fn begin(&self) -> bool {
        self.swap(Handoff::BEGUN)
    }

    /// The server's side: whether it may give up on the request, which is
    /// then never begun.
    fn give_up(&self) -> bool {
        self.swap(Handoff::GIVEN_UP)
    }

    fn swap(&self, to: u8) -> bool {
        self.0
            .compare_exchange(Handoff::WAITING, to, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}

/// What a request for the project on screen takes to the event loop.
#[derive(Clone)]
struct Setup {
    events: EventSink,
    exporter: Exporter,
    open: OpenProjects,
    roots: Vec<PathBuf>,
    door: Arc<AtomicBool>,
}

/// The API on the window's side, and the door it was made for.
type Live = Option<(Arc<AtomicBool>, Api)>;

thread_local! {
    /// The window's side's API: a new server, with a door of its own, gets
    /// a new one.
    static LIVE: RefCell<Live> = const { RefCell::new(None) };
}

/// The desk the server's API hands requests for the project on screen to.
/// `events` is the server's sink, so the jobs begun here are heard by the
/// same callers as the server's own; `exporter` and `open` are the
/// window's; `door` is the host's `live_door` as this server starts.
pub fn desk(
    events: EventSink,
    exporter: Exporter,
    open: OpenProjects,
    door: Arc<AtomicBool>,
) -> WindowDesk {
    let setup = Setup {
        events,
        exporter,
        open,
        roots: concat_server::home_root(),
        door,
    };
    Arc::new(move |request: Request, agent: Option<String>| ask(setup.clone(), request, agent))
}

/// Shuts `door` before its server stops: a request waiting on the window
/// lets go at once, and the jobs begun through it are told to stop. On
/// the event loop.
pub fn shut(door: &AtomicBool) {
    door.store(false, Ordering::SeqCst);
    LIVE.with(|live| {
        if let Ok(mut live) = live.try_borrow_mut()
            && let Some((_, api)) = live.take()
        {
            api.stopper().cancel_all();
        }
    });
}

/// On the server's thread: posts `request` to the event loop and waits for
/// the window's answer, letting go when the door shuts or the window goes.
fn ask(setup: Setup, request: Request, agent: Option<String>) -> Response {
    let door = Arc::clone(&setup.door);
    if !door.load(Ordering::SeqCst) {
        return gone();
    }
    let (send, answer) = mpsc::channel();
    let handoff = Arc::new(Handoff::new());
    let held = Arc::clone(&handoff);
    let posted = slint::invoke_from_event_loop(move || {
        // Given up on while it waited behind something long: not made.
        if held.begin() {
            let _ = send.send(serve(&setup, request, agent.as_deref()));
        }
    });
    if posted.is_err() {
        return gone();
    }
    let asked = Instant::now();
    loop {
        match answer.recv_timeout(TICK) {
            Ok(response) => return response,
            Err(RecvTimeoutError::Disconnected) => return gone(),
            Err(RecvTimeoutError::Timeout) if !door.load(Ordering::SeqCst) => {
                // Shut before the window began it: it is not made either.
                handoff.give_up();
                return gone();
            }
            // Begun already, it is waited for: its answer is the caller's.
            Err(RecvTimeoutError::Timeout) if asked.elapsed() >= PATIENCE && handoff.give_up() => {
                return Response::Error(ApiError::new(
                    ErrorCode::Busy,
                    format!(
                        "The window did not take the request within {} s, so it was not made; ask again when the window is free",
                        PATIENCE.as_secs()
                    ),
                ));
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// How many jobs begun through the window's side are running - an export
/// or a transcription an agent began on the project on screen - which
/// [`shut`] stops along with the server's own. On the event loop.
pub fn running_jobs() -> usize {
    LIVE.with(|live| {
        live.try_borrow()
            .ok()
            .and_then(|live| live.as_ref().map(|(_, api)| api.stopper().running()))
            .unwrap_or(0)
    })
}

/// On the event loop: runs `request` on the window's session, then draws
/// what it changed - and, for an agent that said who it is, its cursor
/// where the edit landed.
fn serve(setup: &Setup, request: Request, agent: Option<&str>) -> Response {
    if !setup.door.load(Ordering::SeqCst) {
        return gone();
    }
    let method = method_of(&request);
    let asked = agent.map(|_| Asked::of(&request));
    let mut answer = None;
    Shell::with(|shell, app| {
        let began = Instant::now();
        let response = {
            let mut studio = shell.studio.borrow_mut();
            let before = asked
                .as_ref()
                .filter(|_| studio.session.is_some())
                .map(|_| studio.agent_before());
            let response = run(&mut studio, setup, request);
            if let (Some(agent), Some(asked), Some(before)) = (agent, &asked, &before) {
                studio.agent_did(agent, asked, before, &response);
            }
            response
        };
        shell.studio.borrow_mut().refresh_art();
        shell.studio.borrow().publish(&app, &shell.models);
        match &response {
            Response::Error(error) => log::info!(
                "live: an agent's {method} on the project on screen was refused in {}: {}",
                concat_log::span(began.elapsed()),
                error.message
            ),
            Response::Result(_) => log::info!(
                "live: an agent's {method} on the project on screen, done in {}",
                concat_log::span(began.elapsed())
            ),
        }
        answer = Some(response);
    });
    answer.unwrap_or_else(gone)
}

/// `request` run on the window: a save or a close as the window does them,
/// anything else on the session lent to the window's side's API.
fn run(studio: &mut Studio, setup: &Setup, request: Request) -> Response {
    match &request {
        Request::ProjectSave { path, name } => {
            if let Some(refusal) = not_on_screen(studio, path) {
                return refusal;
            }
            if name.is_some() {
                return refused("The project on screen is renamed in the window");
            }
            return save_on_screen(studio);
        }
        // Lets go: the project stays open in the window, which is where it
        // is closed.
        Request::ProjectClose { path, save } => {
            if let Some(refusal) = not_on_screen(studio, path) {
                return refusal;
            }
            if *save {
                return save_on_screen(studio);
            }
            return done();
        }
        _ => {}
    }
    LIVE.with(|live| {
        let mut live = live.borrow_mut();
        let api = match api_for(&mut live, setup) {
            Ok(api) => api,
            Err(error) => return Response::Error(ApiError::new(ErrorCode::Failed, error)),
        };
        if request.project().is_none() {
            // A job begun here, asked after or stopped.
            return api.dispatch(request);
        }
        let prepare_edit = !matches!(
            &request,
            Request::ProjectOpen { .. }
                | Request::ProjectGet { .. }
                | Request::ProjectDocument { .. }
                | Request::CaptionsList { .. }
                | Request::ClipsBounds { .. }
                | Request::MediaPeaks { .. }
                | Request::PreviewFrame { .. }
                | Request::ProjectCover { .. }
        );
        studio
            .lend_session(prepare_edit, |session| api.dispatch_lent(session, request))
            .unwrap_or_else(nothing_open)
    })
}

fn save_on_screen(studio: &mut Studio) -> Response {
    match studio.save_live() {
        Ok(()) => done(),
        Err(error) => Response::Error(ApiError::failed(error)),
    }
}

/// The window's side's API for this server, made the first time.
fn api_for<'a>(live: &'a mut Live, setup: &Setup) -> Result<&'a mut Api, String> {
    let current = matches!(live, Some((door, _)) if Arc::ptr_eq(door, &setup.door));
    if !current {
        if let Some((_, old)) = live.take() {
            old.stopper().cancel_all();
        }
        let mut api = Api::new(Arc::clone(&setup.events))?;
        api.share_exporter(setup.exporter.clone());
        api.share_open_projects(setup.open.clone());
        api.restrict_writes_to(setup.roots.clone());
        api.name_jobs_for_window();
        *live = Some((Arc::clone(&setup.door), api));
    }
    match live {
        Some((_, api)) => Ok(api),
        None => Err("The window could not start its side of the API".to_owned()),
    }
}

/// A refusal when `path` is not the project on screen.
fn not_on_screen(studio: &Studio, path: &str) -> Option<Response> {
    match studio.session.as_ref().map(|session| session.path()) {
        Some(folder) if same_folder(folder, path) => None,
        Some(folder) => Some(refused(format!(
            "{path} is not the project open in the window, {folder}"
        ))),
        None => Some(nothing_open()),
    }
}

fn same_folder(a: &str, b: &str) -> bool {
    let canonical =
        |path: &str| std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    canonical(a) == canonical(b)
}

/// The method's name as a caller wrote it, `edit.apply` and the like, for
/// the log.
fn method_of(request: &Request) -> String {
    serde_json::to_value(request)
        .ok()
        .and_then(|value| value.get("method")?.as_str().map(str::to_owned))
        .unwrap_or_else(|| "request".to_owned())
}

fn done() -> Response {
    Response::Result(Reply::Done(Done {}))
}

fn refused(message: impl Into<String>) -> Response {
    Response::Error(ApiError::new(ErrorCode::Refused, message))
}

fn nothing_open() -> Response {
    Response::Error(ApiError::new(
        ErrorCode::NotOpen,
        "The window has no project open",
    ))
}

fn gone() -> Response {
    Response::Error(ApiError::new(
        ErrorCode::Failed,
        "The window is closing, or its Automation server stopped",
    ))
}

#[cfg(test)]
mod tests {
    use super::Handoff;

    /// A request is the window's or given up on, never both: begun, the
    /// server cannot give up on it and waits; given up on, the window
    /// does not begin it.
    #[test]
    fn a_request_is_begun_or_given_up_never_both() {
        let begun = Handoff::new();
        assert!(begun.begin());
        assert!(!begun.give_up(), "begun: waited for, not given up");
        assert!(!begun.begin(), "and begun once");
        let given_up = Handoff::new();
        assert!(given_up.give_up());
        assert!(!given_up.begin(), "given up: never made");
    }
}
