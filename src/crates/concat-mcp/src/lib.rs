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
    let mut backend = backend::open(Mode::Window)?;
    let toolbox = tools::Toolbox::new();
    let cancelled = AtomicBool::new(false);
    let outcome = toolbox.call(
        "project_open",
        json!({ "path": path }),
        tools::Context {
            backend: backend.as_mut(),
            cancelled: &cancelled,
            progress: None,
        },
    );
    backend.finish();
    match outcome {
        Some(tools::Outcome {
            structured: Some(summary),
            is_error: false,
            ..
        }) => Ok(summary),
        Some(outcome) => Err(outcome
            .content
            .first()
            .and_then(|block| block["text"].as_str())
            .unwrap_or("project_open failed")
            .to_owned()),
        None => Err(String::from("there is no project_open")),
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
