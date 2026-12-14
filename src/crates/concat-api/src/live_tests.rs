// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Live mode (#337): a request for the project on the window's screen goes
//! to the window's desk, and the window's side runs it on the session the
//! window lends, then gives the session back.

use std::sync::Mutex;

use super::*;

/// An API with config and data folders of its own under `scratch`, and a
/// sink that drops events.
fn scratch_api(scratch: &tempfile::TempDir, name: &str) -> Api {
    let dirs = AppDirs {
        config: scratch.path().join(name).join("config"),
        data: scratch.path().join(name).join("data"),
    };
    Api::with_dirs(dirs, Arc::new(|_event: Event| {}))
}

fn answered(response: Response) -> Reply {
    match response {
        Response::Result(reply) => reply,
        Response::Error(error) => panic!("refused: {error}"),
    }
}

fn refusal(response: Response) -> ErrorCode {
    match response {
        Response::Error(error) => error.code,
        Response::Result(_) => panic!("answered, where a refusal was wanted"),
    }
}

/// A project made, saved and closed by an API of its own: a folder that
/// nobody holds.
fn made_project(scratch: &tempfile::TempDir, name: &str) -> String {
    let mut maker = scratch_api(scratch, &format!("maker-{name}"));
    answered(maker.dispatch(Request::ProjectCreate {
        location: scratch.path().to_string_lossy().into_owned(),
        name: name.to_owned(),
        video: None,
    }));
    let path = scratch.path().join(name).to_string_lossy().into_owned();
    answered(maker.dispatch(Request::ProjectClose {
        path: path.clone(),
        save: true,
    }));
    path
}

/// How many lanes the timeline showing has.
fn lanes(session: &Session) -> usize {
    let document = session.document();
    let model = document.tables();
    let showing = model.view.showing.expect("a timeline shows");
    model.lanes.index().of(showing).count()
}

fn add_track(path: &str) -> Request {
    Request::EditApply {
        path: path.to_owned(),
        command: Box::new(Command::AddTrack { bottom: false }),
    }
}

#[test]
fn a_request_for_the_project_on_screen_goes_to_the_window() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = made_project(&scratch, "Cut");
    let open = OpenProjects::default();
    open.claim(&path, Holder::Window)
        .expect("the window holds it");
    let mut api = scratch_api(&scratch, "server");
    api.share_open_projects(open.clone());
    let handed = Arc::new(Mutex::new(Vec::new()));
    let desk: WindowDesk = {
        let handed = Arc::clone(&handed);
        Arc::new(move |request: Request, agent: Option<String>| {
            handed.lock().expect("the list").push((request, agent));
            Response::Result(Reply::Done(Done {}))
        })
    };
    api.reach_window_through(desk);

    answered(api.dispatch(Request::ProjectOpen { path: path.clone() }));
    answered(api.dispatch_as(add_track(&path), Some("Codex".to_owned())));
    answered(api.dispatch(Request::ExportStatus {
        job: format!("{WINDOW_JOBS}1"),
    }));
    // A job of the server's own, and a project nobody has open, are not
    // the window's.
    assert_eq!(
        refusal(api.dispatch(Request::ExportStatus { job: "j1".into() })),
        ErrorCode::NotFound
    );
    let elsewhere = made_project(&scratch, "Elsewhere");
    answered(api.dispatch(Request::ProjectOpen {
        path: elsewhere.clone(),
    }));
    answered(api.dispatch(add_track(&elsewhere)));

    let handed = handed.lock().expect("the list");
    assert_eq!(handed.len(), 3, "{handed:?}");
    assert!(matches!(handed[1].0, Request::EditApply { .. }));
    // Who asked goes with what was asked, and nobody when nobody said.
    assert_eq!(handed[0].1, None);
    assert_eq!(handed[1].1.as_deref(), Some("Codex"));
    let version = api.version();
    assert!(version.capabilities.iter().any(|name| name == "live"));
    assert_eq!(version.live, vec![key_of(&path)]);
}

#[test]
fn without_the_window_the_project_on_screen_is_refused() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = made_project(&scratch, "Cut");
    let open = OpenProjects::default();
    open.claim(&path, Holder::Window)
        .expect("the window holds it");
    let mut api = scratch_api(&scratch, "server");
    api.share_open_projects(open);

    assert_eq!(
        refusal(api.dispatch(Request::ProjectOpen { path })),
        ErrorCode::Refused
    );
    let version = api.version();
    assert!(version.live.is_empty());
    assert!(!version.capabilities.iter().any(|name| name == "live"));
}

#[test]
fn a_lent_session_is_edited_and_given_back() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = made_project(&scratch, "Cut");
    let info = projects::open(&path).expect("the project");
    let session = Session::open_info(&info).expect("a session on it");
    let tracks = lanes(&session);
    let mut window = scratch_api(&scratch, "window");
    window.name_jobs_for_window();

    let (session, response) = window.dispatch_lent(session, add_track(&path));
    answered(response);
    assert_eq!(
        lanes(&session),
        tracks + 1,
        "the edit landed on the lent session"
    );

    let (session, response) =
        window.dispatch_lent(session, Request::ProjectOpen { path: path.clone() });
    answered(response);

    // Closing is the window's; the session comes back all the same.
    let (session, response) = window.dispatch_lent(
        session,
        Request::ProjectClose {
            path: path.clone(),
            save: false,
        },
    );
    assert_eq!(refusal(response), ErrorCode::Refused);

    // Another folder is refused, not opened on the window's side.
    let other = made_project(&scratch, "Other");
    let (session, response) = window.dispatch_lent(session, Request::ProjectOpen { path: other });
    assert_eq!(refusal(response), ErrorCode::Refused);
    assert!(window.sessions.is_empty(), "nothing stays behind");

    let (session, response) = window.dispatch_lent(session, Request::EditUndo { path });
    answered(response);
    assert_eq!(lanes(&session), tracks, "the edit was one step of its undo");
}

#[test]
fn the_windows_jobs_are_named_apart() {
    let mut own = Jobs::default();
    assert_eq!(own.mint(), "j1");
    let mut window = Jobs {
        prefix: WINDOW_JOBS,
        ..Jobs::default()
    };
    assert_eq!(window.mint(), "w1");
    assert_eq!(window.mint(), "w2");
}
