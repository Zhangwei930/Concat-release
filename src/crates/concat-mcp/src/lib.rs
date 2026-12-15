// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Concat for AI agents: a Model Context Protocol server over standard
//! input and output, shipped inside the app as `concat --mcp`.
//!
//! It is a thin adapter, and deliberately so. Every tool is a
//! [`concat_api::Request`] - a method of the API, or one of its edit
//! commands - and its argument schema is cut out of the schema `schemars`
//! generates from those types ([`schema`]), so an edit means here exactly
//! what it means in the window and over JSON-RPC, and a field
//! added to a command reaches agents on the next build with nothing
//! written for it here. What this crate owns is the protocol
//! ([`protocol`]), the choice of tools and what an agent is told about
//! them ([`tools`]), a compact reading of a project for an agent's context
//! ([`summary`]), and where requests go ([`backend`]): the window's own
//! server when the Automation page has it on, or an API in this process
//! when it does not.

pub mod backend;
pub mod protocol;
pub mod quick;
pub mod schema;
pub mod summary;
pub mod tools;

pub use backend::{Backend, Headless, Mode, Window};

use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};

/// The project at `path` as an agent reads it, through the window's
/// server: what `project_open` and `timeline_read` give. The window hands
/// it to an agent it asks to edit the project on screen, with the
/// request, so the agent's first call can be the edit - where a summary
/// in the server's instructions could be cut short by the client. A
/// project on the window's screen is only lent, so reading it this way
/// changes nothing there. Blocks on the window: never call it from the
/// window's own thread.
pub fn summary_through_window(path: &str) -> Result<Value, String> {
    through_window(None, |toolbox, backend| {
        tool(toolbox, backend, "project_open", json!({ "path": path }))
    })
}

/// A quick cut ([`quick`]) of the project at `path` on the window's screen,
/// through its server, for the window's Ask AI card: what `quick_cut`
/// gives back. `previous` is the settings the last quick cut of it
/// returned; `name` what its timelines are called; `agent` the name its
/// cursor shows. Blocks on the window, like [`summary_through_window`].
pub fn quick_through_window(
    path: &str,
    request: &str,
    previous: Option<Value>,
    name: &str,
    agent: &str,
) -> Result<Value, String> {
    through_window(Some(agent), |toolbox, backend| {
        tool(toolbox, backend, "project_open", json!({ "path": path }))?;
        let mut arguments = json!({ "path": path, "request": request, "name": name });
        if let Some(previous) = previous {
            arguments["previous"] = previous;
        }
        tool(toolbox, backend, "quick_cut", arguments)
    })
}

/// Runs `work` with the tools, through the window's server, as `agent`.
fn through_window(
    agent: Option<&str>,
    work: impl FnOnce(&tools::Toolbox, &mut dyn Backend) -> Result<Value, String>,
) -> Result<Value, String> {
    let mut backend = backend::open(Mode::Window)?;
    if let Some(agent) = agent {
        backend.set_agent(Some(agent.to_owned()));
    }
    let toolbox = tools::Toolbox::new();
    let done = work(&toolbox, backend.as_mut());
    backend.finish();
    done
}

/// One tool's structured result, or the sentence it was refused with.
fn tool(
    toolbox: &tools::Toolbox,
    backend: &mut dyn Backend,
    name: &str,
    arguments: Value,
) -> Result<Value, String> {
    let cancelled = AtomicBool::new(false);
    let outcome = toolbox.call(
        name,
        arguments,
        tools::Context {
            backend,
            cancelled: &cancelled,
            progress: None,
        },
    );
    match outcome {
        Some(tools::Outcome {
            structured: Some(result),
            is_error: false,
            ..
        }) => Ok(result),
        Some(outcome) => Err(outcome
            .content
            .first()
            .and_then(|block| block["text"].as_str())
            .unwrap_or("refused")
            .to_owned()),
        None => Err(format!("there is no {name} tool")),
    }
}

/// Serves MCP on standard input and output until the client closes its
/// end, through the backend `mode` picks. Logs to standard error, which
/// MCP clients show as the server's log; standard output carries nothing
/// but protocol.
pub fn run(mode: Mode) -> Result<(), String> {
    let backend = backend::open(mode)?;
    eprintln!("concat mcp: serving through {}", backend.describe());
    protocol::serve(
        std::io::BufReader::new(std::io::stdin()),
        std::io::stdout(),
        backend,
    );
    Ok(())
}
