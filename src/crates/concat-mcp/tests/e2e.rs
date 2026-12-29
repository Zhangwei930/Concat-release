// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! The MCP server as an agent meets it: a process spoken to over its
//! standard input and output, from the handshake through edits, a frame
//! and an export to the end of the session - headless, and through a
//! running server as the window's Automation page runs one.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{Value, json};

/// The server process and its two pipes.
struct Agent {
    child: Child,
    input: ChildStdin,
    lines: mpsc::Receiver<Value>,
    next: i64,
}

impl Agent {
    /// The MCP server with a scratch folder for a home, so it reads and
    /// writes nowhere real.
    fn spawn(home: &Path, mode: &str, extra: &[(&str, String)]) -> Agent {
        let mut command = Command::new(env!("CARGO_BIN_EXE_concat-mcp"));
        command
            .arg(mode)
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("APPDATA", home.join("AppData"))
            .env("LOCALAPPDATA", home.join("LocalAppData"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env_remove("CONCAT_API_ADDRESS")
            .env_remove("CONCAT_API_TOKEN")
            .env_remove("CONCAT_MCP_ROOTS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for (key, value) in extra {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("the MCP server starts");
        let input = child.stdin.take().expect("stdin");
        let output: ChildStdout = child.stdout.take().expect("stdout");
        let (send, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { return };
                let value: Value = serde_json::from_str(&line)
                    .unwrap_or_else(|_| panic!("stdout carries only JSON-RPC: {line:?}"));
                if send.send(value).is_err() {
                    return;
                }
            }
        });
        Agent {
            child,
            input,
            lines,
            next: 1,
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.input, "{message}").expect("writes");
        self.input.flush().expect("flushes");
    }

    fn line(&self) -> Value {
        self.lines
            .recv_timeout(Duration::from_secs(120))
            .expect("the server answers")
    }

    /// A request, and every line up to its answer: the notifications on
    /// the way, then the answer.
    fn ask(&mut self, method: &str, params: Value) -> (Vec<Value>, Value) {
        let id = self.next;
        self.next += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let mut notes = Vec::new();
        loop {
            let line = self.line();
            if line.get("id") == Some(&json!(id)) {
                return (notes, line);
            }
            notes.push(line);
        }
    }

    /// A tool's result: its structured content when it has some, its text
    /// otherwise. Fails on a protocol error.
    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let (_, reply) = self.ask(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let result = reply
            .get("result")
            .unwrap_or_else(|| panic!("{name}: {reply}"))
            .clone();
        assert_eq!(result["isError"], false, "{name}: {result}");
        result
    }

    /// Closes the server's input and waits for it to go.
    fn end(mut self) {
        drop(self.input);
        for _ in 0..200 {
            if let Ok(Some(status)) = self.child.try_wait() {
                assert!(status.success(), "{status}");
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        panic!("the server did not exit when its input closed");
    }
}

#[test]
fn an_agent_edits_previews_and_exports_a_project_headless() {
    let scratch = tempfile::tempdir().expect("scratch");
    let home = scratch.path();
    let mut agent = Agent::spawn(home, "headless", &[]);

    let (_, welcome) = agent.ask(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "e2e", "version": "1" },
        }),
    );
    let welcome = &welcome["result"];
    assert_eq!(welcome["protocolVersion"], "2025-06-18");
    assert_eq!(welcome["serverInfo"]["name"], "concat");
    assert!(welcome["capabilities"]["tools"].is_object());
    assert!(
        welcome["instructions"]
            .as_str()
            .is_some_and(|text| text.contains("project"))
    );
    agent.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    let (_, listed) = agent.ask("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().expect("tools");
    for name in [
        "project_create",
        "edit_apply",
        "title_add",
        "preview_frame",
        "export_wait",
    ] {
        let tool = tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("no {name}"));
        assert_eq!(tool["inputSchema"]["type"], "object");
    }

    let version = agent.tool("concat_version", json!({}));
    assert_eq!(version["structuredContent"]["mcp"]["mode"], "headless");

    let created = agent.tool(
        "project_create",
        json!({
            "location": home.to_string_lossy(),
            "name": "Agent Cut",
            "video": { "width": 320, "height": 180, "rateNum": 30, "rateDen": 1 },
        }),
    );
    assert_eq!(created["structuredContent"]["project"]["name"], "Agent Cut");
    let path = home.join("Agent Cut").to_string_lossy().into_owned();

    let titled = agent.tool(
        "title_add",
        json!({
            "path": path,
            "start": 0.0,
            "duration": 1.0,
            "above": true,
            "style": { "content": "Hello, agent", "background": "#202020ff" },
        }),
    );
    let title = titled["structuredContent"]["createdId"].clone();
    assert!(title.is_string(), "{titled}");

    // "agent" in yellow, and the reply says which words wear what: the
    // title is among what the edit `updated`, as it now is.
    let styled = agent.tool(
        "title_style_words",
        json!({
            "path": path,
            "clipId": title,
            "start": 7,
            "end": 12,
            "patch": { "color": "#ffd400" },
        }),
    );
    let clips = styled["structuredContent"]["updated"]
        .as_array()
        .expect("the clips the edit changed");
    assert!(
        styled["structuredContent"].get("media").is_none(),
        "an edit tells only what it changed: {styled}"
    );
    let runs = clips
        .iter()
        .find(|clip| clip["id"] == title)
        .map(|clip| clip["textRuns"].clone())
        .expect("the title");
    assert_eq!(
        runs,
        json!([{ "start": 7, "end": 12, "color": "#ffd400" }]),
        "{styled}"
    );

    let captioned = agent.tool(
        "captions_add",
        json!({
            "path": path,
            "captions": [
                { "start": 0.0, "end": 0.5, "text": "one" },
                { "start": 0.5, "end": 1.0, "text": "two" },
            ],
        }),
    );
    assert_eq!(captioned["structuredContent"]["canUndo"], true);

    let keyed = agent.tool(
        "keyframe_set",
        json!({ "path": path, "clipId": title, "property": "opacity", "at": 1.0, "value": 0.25 }),
    );
    let read = agent.tool("timeline_read", json!({ "path": path }));
    let clips = read["structuredContent"]["timeline"]["clips"]
        .as_array()
        .expect("clips")
        .clone();
    assert_eq!(clips.len(), 3, "{read}");
    let first = clips
        .iter()
        .find(|clip| clip["id"] == title)
        .expect("the title");
    assert_eq!(first["text"], "Hello, agent");
    assert_eq!(first["keyframed"], json!(["opacity"]));
    // The key's edit told the title as the read shows it, and the
    // timeline's length.
    let keyed_title = keyed["structuredContent"]["updated"]
        .as_array()
        .and_then(|clips| clips.iter().find(|clip| clip["id"] == title))
        .expect("the keyed title");
    assert_eq!(keyed_title, first);
    assert_eq!(
        keyed["structuredContent"]["timeline"]["duration"],
        read["structuredContent"]["timeline"]["duration"]
    );

    // A wrong argument is the agent's to correct: a tool error, not a
    // protocol one.
    let (_, wrong) = agent.ask(
        "tools/call",
        json!({ "name": "clip_speed", "arguments": { "path": path, "clipId": title, "speed": "fast" } }),
    );
    assert_eq!(wrong["result"]["isError"], true, "{wrong}");
    let (_, unknown) = agent.ask(
        "tools/call",
        json!({ "name": "make_it_pop", "arguments": {} }),
    );
    assert_eq!(unknown["error"]["code"], -32602);

    let undone = agent.tool("edit_undo", json!({ "path": path }));
    let after_undo = undone["structuredContent"]["updated"]
        .as_array()
        .and_then(|clips| clips.iter().find(|clip| clip["id"] == title))
        .expect("the title")
        .clone();
    assert!(
        after_undo.get("keyframed").is_none(),
        "the key is undone: {after_undo}"
    );

    let frame = agent.tool("preview_frame", json!({ "path": path, "time": 0.25 }));
    let image = &frame["content"][0];
    assert_eq!(image["type"], "image");
    assert_eq!(image["mimeType"], "image/png");
    assert!(
        image["data"]
            .as_str()
            .is_some_and(|data| data.starts_with("iVBORw0KGgo")),
        "a PNG"
    );
    assert_eq!(
        frame["structuredContent"]["width"], 320,
        "the timeline's own size fits"
    );

    agent.tool("project_save", json!({ "path": path }));
    let saved = std::fs::read_to_string(Path::new(&path).join("project.concat")).expect("saved");
    assert!(saved.contains("Hello, agent"));

    let output = home.join("agent.mp4").to_string_lossy().into_owned();
    let started = agent.tool(
        "export_start",
        json!({ "path": path, "output": output, "preset": "ultrafast" }),
    );
    let job = started["structuredContent"]["job"].clone();
    assert_eq!(job, "j1");
    let (notes, waited) = agent.ask(
        "tools/call",
        json!({
            "name": "export_wait",
            "arguments": { "job": job, "timeoutSeconds": 120 },
            "_meta": { "progressToken": "export" },
        }),
    );
    let status = &waited["result"]["structuredContent"];
    assert_ne!(status["state"], "running", "{waited}");
    assert!(!notes.is_empty(), "progress was reported");
    let mut last = -1.0;
    for note in &notes {
        assert_eq!(note["method"], "notifications/progress");
        assert_eq!(note["params"]["progressToken"], "export");
        let progress = note["params"]["progress"].as_f64().expect("a number");
        assert!(progress > last, "progress rises");
        last = progress;
    }
    if status["state"] == "done" {
        assert!(Path::new(&output).exists());
    }

    // Writes stay under the home this server was given.
    let (_, outside) = agent.ask(
        "tools/call",
        json!({ "name": "project_create", "arguments": { "location": "/", "name": "nope" } }),
    );
    assert_eq!(outside["result"]["isError"], true, "{outside}");

    let (_, pong) = agent.ask("ping", json!({}));
    assert_eq!(pong["result"], json!({}));
    agent.end();
}

#[test]
fn a_modern_client_discovers_and_is_told_which_versions_are_spoken() {
    let scratch = tempfile::tempdir().expect("scratch");
    let mut agent = Agent::spawn(scratch.path(), "headless", &[]);
    let meta = |version: &str| {
        json!({
            "io.modelcontextprotocol/protocolVersion": version,
            "io.modelcontextprotocol/clientInfo": { "name": "e2e", "version": "1" },
            "io.modelcontextprotocol/clientCapabilities": {},
        })
    };
    let (_, discovered) = agent.ask("server/discover", json!({ "_meta": meta("2026-07-28") }));
    let result = &discovered["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["ttlMs"], 0);
    assert_eq!(result["cacheScope"], "public");
    assert!(
        result["supportedVersions"]
            .as_array()
            .is_some_and(|versions| versions.contains(&json!("2026-07-28")))
    );
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "concat"
    );

    let (_, listed) = agent.ask("tools/list", json!({ "_meta": meta("2026-07-28") }));
    assert_eq!(listed["result"]["resultType"], "complete");
    assert_eq!(listed["result"]["ttlMs"], 0);
    assert_eq!(listed["result"]["cacheScope"], "public");
    assert!(
        listed["result"]["tools"]
            .as_array()
            .is_some_and(|tools| tools.len() > 20)
    );

    let (_, refused) = agent.ask("tools/list", json!({ "_meta": meta("1900-01-01") }));
    assert_eq!(refused["error"]["code"], -32022);
    assert_eq!(refused["error"]["data"]["requested"], "1900-01-01");

    let (_, malformed) = agent.ask(
        "tools/list",
        json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": "2026-07-28" } }),
    );
    assert_eq!(malformed["error"]["code"], -32602);

    agent.send(&json!({ "jsonrpc": "2.0", "id": 99, "method": "no/such" }));
    let missing = agent.line();
    assert_eq!(missing["error"]["code"], -32601);
    agent.send(&json!("not an object"));
    assert_eq!(agent.line()["error"]["code"], -32600);
    writeln!(agent.input, "{{ not json").expect("writes");
    assert_eq!(agent.line()["error"]["code"], -32700);
    agent.end();
}

#[test]
fn a_line_that_is_not_text_is_answered_and_the_session_goes_on_to_a_clean_end() {
    let scratch = tempfile::tempdir().expect("scratch");
    let mut agent = Agent::spawn(scratch.path(), "headless", &[]);
    agent
        .input
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"caf\xe9\"}\n")
        .expect("writes");
    let refused = agent.line();
    assert_eq!(refused["error"]["code"], -32700, "{refused}");
    assert_eq!(refused["id"], Value::Null);
    let (_, pong) = agent.ask("ping", json!({}));
    assert_eq!(pong["result"], json!({}));
    // A bad line last, then the end of the input: answered, and the
    // server still ends as a finished session does.
    agent.input.write_all(b"\xc3\n").expect("writes");
    assert_eq!(agent.line()["error"]["code"], -32700);
    agent.end();
}

#[test]
fn through_a_running_server_the_agent_shares_its_api() {
    use concat_api::{Api, AppDirs};
    let scratch = tempfile::tempdir().expect("scratch");
    let home = scratch.path().to_path_buf();
    let dirs = AppDirs {
        config: home.join("server-config"),
        data: home.join("server-data"),
    };
    let server = concat_server::Server::start(
        concat_server::Config {
            json: Some("127.0.0.1:0".parse().expect("an address")),
            roots: vec![home.clone()],
            ..concat_server::Config::default()
        },
        move |events| Ok(Api::with_dirs(dirs, events)),
    )
    .expect("a server");
    let address = server.json_addr().expect("listening").to_string();
    let mut agent = Agent::spawn(
        &home,
        "window",
        &[
            ("CONCAT_API_ADDRESS", address.clone()),
            ("CONCAT_API_TOKEN", server.token()),
        ],
    );
    let version = agent.tool("concat_version", json!({}));
    assert_eq!(version["structuredContent"]["mcp"]["mode"], "window");
    assert_eq!(version["structuredContent"]["mcp"]["address"], address);
    agent.tool(
        "project_create",
        json!({ "location": home.to_string_lossy(), "name": "Shared" }),
    );
    // The project the agent made is open in the server's API: another
    // caller of that server sees it.
    let mut other = concat_server::client::Client::connect(
        server.json_addr().expect("listening"),
        &server.token(),
        Duration::from_secs(5),
    )
    .expect("in");
    let seen = other
        .call(&concat_api::Request::ProjectGet {
            path: home.join("Shared").to_string_lossy().into_owned(),
        })
        .expect("open there");
    assert!(seen["project"].is_object());
    agent.end();
    drop(other);
    server.stop();
}

/// Asked to by the window, the server opens the project before the agent's
/// first call and says so: the agent's first call can be an edit, and that
/// edit is told as what it changed.
#[test]
fn a_project_named_at_start_is_open_before_the_first_call() {
    let scratch = tempfile::tempdir().expect("scratch");
    let home = scratch.path();
    let path = home.join("Ready").to_string_lossy().into_owned();
    let initialize = json!({
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": { "name": "e2e", "version": "1" },
    });

    let mut maker = Agent::spawn(home, "headless", &[]);
    maker.ask("initialize", initialize.clone());
    maker.tool(
        "project_create",
        json!({ "location": home.to_string_lossy(), "name": "Ready" }),
    );
    maker.tool("project_save", json!({ "path": path }));
    maker.end();

    let mut agent = Agent::spawn(home, "headless", &[("CONCAT_MCP_OPEN", path.clone())]);
    let (_, welcome) = agent.ask("initialize", initialize);
    let instructions = welcome["result"]["instructions"]
        .as_str()
        .expect("instructions");
    assert!(
        instructions.contains(&format!("The project `{path}` is open already")),
        "{instructions}"
    );

    let titled = agent.tool(
        "title_add",
        json!({ "path": path, "start": 0.0, "duration": 1.0, "above": true }),
    );
    let told = &titled["structuredContent"];
    assert_eq!(told["created"].as_array().map(Vec::len), Some(1), "{told}");
    assert!(told.get("media").is_none(), "only what changed: {told}");
    agent.end();

    // A folder that is no project is said, and the agent is left to open
    // what it can.
    let missing = home.join("Nothing").to_string_lossy().into_owned();
    let mut agent = Agent::spawn(home, "headless", &[("CONCAT_MCP_OPEN", missing.clone())]);
    let (_, welcome) = agent.ask(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "e2e", "version": "1" },
        }),
    );
    let instructions = welcome["result"]["instructions"]
        .as_str()
        .expect("instructions");
    assert!(
        instructions.contains(&format!("Opening `{missing}` for you did not work")),
        "{instructions}"
    );
    agent.end();
}

/// A quick cut from a sentence, in one call: a timeline of its own at the
/// length and shape asked, the bin's footage taken in turn, the title on
/// top, and the timeline that was showing left as it was. A follow-up
/// changes that cut's settings; a request for what it cannot do makes
/// nothing and says so.
#[test]
fn a_quick_cut_is_made_from_a_sentence_on_a_timeline_of_its_own() {
    let scratch = tempfile::tempdir().expect("scratch");
    let home = scratch.path();
    let mut agent = Agent::spawn(home, "headless", &[]);
    agent.ask(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "e2e", "version": "1" },
        }),
    );
    let made = agent.tool(
        "project_create",
        json!({ "location": home.to_string_lossy(), "name": "Quick" }),
    );
    let first_timeline = made["structuredContent"]["timeline"]["id"].clone();
    let path = home.join("Quick").to_string_lossy().into_owned();
    // Footage described rather than probed: no file is read to cut it.
    for (name, kind, seconds) in [
        ("beach.mp4", "video", Some(6.0)),
        ("city.mp4", "video", Some(6.0)),
        ("dog.png", "image", None),
    ] {
        agent.tool(
            "edit_apply",
            json!({ "path": path, "command": { "op": "addMedia", "item": {
                "path": format!("/nowhere/{name}"), "name": name, "duration": seconds,
                "kind": kind, "width": 1280, "height": 720, "hasAudio": false } } }),
        );
    }

    let cut = agent.tool(
        "quick_cut",
        json!({ "path": path, "request": "12 秒竖版，标题“Hello”，不要 dog", "name": "快剪" }),
    );
    let cut = &cut["structuredContent"];
    assert_eq!(cut["made"], true, "{cut}");
    assert_eq!(cut["seconds"], 12.0);
    // 2.5 s a shot without a song: 0, 2.5, 5, 7.5, 10, 12.
    assert_eq!(cut["shots"], 5);
    assert_eq!(cut["timeline"]["name"], "快剪 1");
    assert_eq!(cut["settings"]["skip"], json!(["dog.png"]));

    let read = agent.tool("timeline_read", json!({ "path": path }));
    let read = &read["structuredContent"];
    assert_eq!(
        read["timeline"]["id"], cut["timeline"]["id"],
        "the cut is showing"
    );
    assert_eq!(read["project"]["width"], 1080);
    assert_eq!(read["project"]["height"], 1920);
    assert_eq!(read["timeline"]["duration"], 12.0);
    let clips = read["timeline"]["clips"].as_array().expect("clips");
    let pictures: Vec<&Value> = clips
        .iter()
        .filter(|clip| clip["kind"] == "video")
        .collect();
    assert_eq!(pictures.len(), 5);
    let media: Vec<&Value> = pictures.iter().map(|clip| &clip["media"]).collect();
    assert_ne!(media[0], media[1], "the footage taken in turn");
    assert!(
        clips
            .iter()
            .any(|clip| clip["kind"] == "text" && clip["text"] == "Hello"),
        "{read}"
    );
    // The timeline that was showing is as it was: empty.
    let timelines = read["timelines"].as_array().expect("two timelines");
    assert!(
        timelines
            .iter()
            .any(|timeline| timeline["id"] == first_timeline)
    );

    // "Faster" changes the last cut; the shape and title stay.
    let faster = agent.tool(
        "quick_cut",
        json!({ "path": path, "request": "再快一点", "previous": cut["settings"], "name": "快剪" }),
    );
    let faster = &faster["structuredContent"];
    assert_eq!(faster["settings"]["pace"], "fast");
    assert_eq!(faster["settings"]["shape"], "vertical");
    assert_eq!(faster["timeline"]["name"], "快剪 2");
    assert_eq!(faster["shots"], 10, "1.2 s a shot over 12 s");

    let captions = agent.tool("quick_cut", json!({ "path": path, "request": "加字幕" }));
    let captions = &captions["structuredContent"];
    assert_eq!(captions["made"], false);
    assert_eq!(captions["cannot"], json!(["字幕"]));
    agent.end();
}

/// A tool call the server refuses: its error, in its words.
fn refused(agent: &mut Agent, name: &str, arguments: Value) -> String {
    let (_, reply) = agent.ask(
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    );
    let result = &reply["result"];
    assert_eq!(result["isError"], true, "{name} was not refused: {reply}");
    result["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn every_cut_takes_a_transition_and_a_narration_is_read_over_the_music() {
    let scratch = tempfile::tempdir().expect("scratch");
    let home = scratch.path();
    let mut agent = Agent::spawn(home, "headless", &[]);
    agent.ask(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "e2e", "version": "1" },
        }),
    );
    agent.tool(
        "project_create",
        json!({ "location": home.to_string_lossy(), "name": "Story" }),
    );
    let path = home.join("Story").to_string_lossy().into_owned();
    let mut ids = Vec::new();
    for (name, kind) in [
        ("a.mp4", "video"),
        ("b.mp4", "video"),
        ("c.mp4", "video"),
        ("song.mp3", "audio"),
    ] {
        let added = agent.tool(
            "edit_apply",
            json!({ "path": path, "command": { "op": "addMedia", "item": {
                "path": format!("/nowhere/{name}"), "name": name, "duration": 10.0,
                "kind": kind, "width": 1280, "height": 720, "hasAudio": kind == "audio" } } }),
        );
        ids.push(added["structuredContent"]["createdId"].clone());
    }
    let cut = agent.tool(
        "clips_add_ranges",
        json!({ "path": path, "start": 0.0, "ranges": [
            { "mediaId": ids[0], "from": 0.0, "to": 2.0 },
            { "mediaId": ids[1], "from": 0.0, "to": 2.0 },
            { "mediaId": ids[2], "from": 0.0, "to": 2.0 },
        ] }),
    );
    let tracks = cut["structuredContent"]["timeline"]["tracks"].clone();

    // A cross-fade on both cuts, half a second each.
    let set = agent.tool("transitions_set", json!({ "path": path }));
    assert_eq!(set["structuredContent"]["cuts"], 2, "{set}");
    let read = agent.tool("timeline_read", json!({ "path": path }));
    let faded: Vec<&Value> = read["structuredContent"]["timeline"]["clips"]
        .as_array()
        .expect("clips")
        .iter()
        .filter_map(|clip| clip.get("transitionIn"))
        .collect();
    assert_eq!(
        faded,
        [
            &json!({ "id": "concat.dissolve", "duration": 0.5 }),
            &json!({ "id": "concat.dissolve", "duration": 0.5 })
        ]
    );
    // A transition this build does not have is refused, not laid as a cut.
    let why = refused(
        &mut agent,
        "transitions_set",
        json!({ "path": path, "id": "concat.nothing" }),
    );
    assert!(why.contains("effects_list"), "{why}");
    let off = agent.tool("transitions_set", json!({ "path": path, "id": "none" }));
    assert_eq!(off["structuredContent"]["cuts"], 2);
    let read = agent.tool("timeline_read", json!({ "path": path }));
    assert!(
        read["structuredContent"]["timeline"]["clips"]
            .as_array()
            .expect("clips")
            .iter()
            .all(|clip| clip.get("transitionIn").is_none()),
        "{read}"
    );

    // The song under it, on a lane of its own.
    let lane = tracks[1]["id"].clone();
    agent.tool(
        "clip_add",
        json!({ "path": path, "mediaId": ids[3], "trackId": lane, "start": 0.0 }),
    );
    // A Mac reads Chinese in its own voice; elsewhere nothing here does,
    // and the narration is refused saying so.
    let words =
        json!({ "path": path, "text": "秋天的京都，枫叶红了。", "start": 0.5, "musicVolume": 0.3 });
    if cfg!(target_os = "macos") {
        let said = agent.tool("narration_add", words);
        let said = &said["structuredContent"];
        let narration = &said["narration"];
        assert_eq!(narration["model"], "system-voice", "{said}");
        assert_eq!(narration["start"], 0.5);
        assert!(
            narration["duration"].as_f64().unwrap_or(0.0) > 1.0,
            "{said}"
        );
        assert_eq!(narration["turnedDown"], 1);
        let file = narration["file"].as_str().expect("a file");
        assert!(
            Path::new(file).starts_with(home.join("Story")),
            "the narration is the project's: {file}"
        );
        let read = agent.tool("timeline_read", json!({ "path": path }));
        let clips = read["structuredContent"]["timeline"]["clips"]
            .as_array()
            .expect("clips")
            .clone();
        let song = clips
            .iter()
            .find(|clip| clip["media"] == ids[3])
            .expect("the song");
        assert_eq!(song["volume"], 0.3, "the music is under the voice");
        let voice = clips
            .iter()
            .find(|clip| clip["id"] == narration["clipId"])
            .expect("the narration");
        assert_eq!(voice["kind"], "audio");
        assert_ne!(voice["track"], song["track"], "a lane free for it");
    } else {
        let why = refused(&mut agent, "narration_add", words);
        assert!(why.contains("Chinese"), "{why}");
    }
    agent.end();
}

/// Pictures an agent made, a song and a sentence: a cut with a transition
/// on every cut and the narration read over it - on a Mac, whose own
/// voice reads Chinese.
#[test]
fn a_quick_cut_of_pictures_takes_transitions_and_reads_its_narration() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let scratch = tempfile::tempdir().expect("scratch");
    let home = scratch.path();
    let mut agent = Agent::spawn(home, "headless", &[]);
    agent.ask(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "e2e", "version": "1" },
        }),
    );
    agent.tool(
        "project_create",
        json!({ "location": home.to_string_lossy(), "name": "Kyoto" }),
    );
    let path = home.join("Kyoto").to_string_lossy().into_owned();
    for (name, kind, seconds) in [
        ("maple.png", "image", None),
        ("temple.png", "image", None),
        ("street.png", "image", None),
        ("song.mp3", "audio", Some(40.0)),
    ] {
        agent.tool(
            "edit_apply",
            json!({ "path": path, "command": { "op": "addMedia", "item": {
                "path": format!("/nowhere/{name}"), "name": name, "duration": seconds,
                "kind": kind, "width": 1024, "height": 1024, "hasAudio": kind == "audio" } } }),
        );
    }

    let cut = agent.tool(
        "quick_cut",
        json!({ "path": path, "request": "竖版，叠化转场，旁白：秋天的京都，枫叶红了，我们一起去看看吧。" }),
    );
    let cut = cut["structuredContent"].clone();
    assert_eq!(cut["made"], true, "{cut}");
    assert_eq!(cut["transition"], "Dissolve");
    let spoken = cut["narration"].as_f64().expect("a narration");
    assert!(spoken > 2.0, "{cut}");
    // As long as the voice needs: half a second in, a second after.
    let seconds = cut["seconds"].as_f64().expect("seconds");
    assert!(
        (seconds - ((0.5 + spoken + 1.0) * 10.0).ceil() / 10.0).abs() < 1e-6,
        "{cut}"
    );
    let media = cut["settings"]["narrationMedia"].clone();
    assert!(media.is_string(), "{cut}");

    let read = agent.tool("timeline_read", json!({ "path": path }));
    let read = &read["structuredContent"];
    let clips = read["timeline"]["clips"].as_array().expect("clips");
    let pictures: Vec<&Value> = clips
        .iter()
        .filter(|clip| clip["kind"] == "image")
        .collect();
    assert_eq!(pictures.len() as u64, cut["shots"].as_u64().expect("shots"));
    assert!(pictures.len() > 1, "{read}");
    // Every cut has a cross-fade; the first shot has nothing to cross from.
    assert!(pictures[0].get("transitionIn").is_none());
    for picture in &pictures[1..] {
        assert_eq!(
            picture["transitionIn"]["id"], "concat.dissolve",
            "{picture}"
        );
    }
    let voice = clips
        .iter()
        .find(|clip| clip["media"] == media)
        .expect("the narration is laid");
    assert_eq!(voice["start"], 0.5);
    let song = clips
        .iter()
        .find(|clip| clip["kind"] == "audio" && clip["media"] != media)
        .expect("the song");
    assert_eq!(song["volume"], 0.3, "the song is under the voice");
    let bin = read["media"].as_array().expect("bin").len();

    // Faster: the same narration, not read again; shorter cross-fades.
    let faster = agent.tool(
        "quick_cut",
        json!({ "path": path, "request": "再快一点", "previous": cut["settings"] }),
    );
    let faster = &faster["structuredContent"];
    assert_eq!(faster["made"], true, "{faster}");
    assert_eq!(faster["settings"]["narrationMedia"], media);
    let read = agent.tool("timeline_read", json!({ "path": path }));
    let read = &read["structuredContent"];
    assert_eq!(
        read["media"].as_array().expect("bin").len(),
        bin,
        "nothing read again"
    );
    let faded = read["timeline"]["clips"]
        .as_array()
        .expect("clips")
        .iter()
        .filter_map(|clip| clip.get("transitionIn"))
        .map(|transition| transition["duration"].as_f64().unwrap_or(0.0))
        .collect::<Vec<_>>();
    assert!(
        !faded.is_empty() && faded.iter().all(|seconds| *seconds <= 0.25),
        "{faded:?}"
    );
    agent.end();
}

/// `seconds` of a 220 Hz tone at a quarter of full scale, as a 16-bit
/// mono WAV: a song with no one singing in it.
fn tone_wav(path: &Path, seconds: f64) {
    let rate = 44_100u32;
    let samples: Vec<i16> = (0..(seconds * f64::from(rate)) as usize)
        .map(|n| {
            let t = n as f64 / f64::from(rate);
            (0.25 * (std::f64::consts::TAU * 220.0 * t).sin() * f64::from(i16::MAX)) as i16
        })
        .collect();
    let data = (samples.len() * 2) as u32;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(path, out).expect("the tone");
}

/// A reading with its pauses taken out, and a song under it turned down
/// where the words are: each in one call, one step to undo. A clip no
/// one speaks in has no pauses to cut, and fillers want a transcriber.
#[test]
fn a_talk_loses_its_pauses_and_the_song_goes_down_under_the_words() {
    let scratch = tempfile::tempdir().expect("scratch");
    let home = scratch.path();
    let talk_file = home.join("talk.flac");
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../concat-speech/voices/mark-f-smith.flac"
        ),
        &talk_file,
    )
    .expect("the reading");
    let song_file = home.join("song.wav");
    tone_wav(&song_file, 12.0);
    let mut agent = Agent::spawn(home, "headless", &[]);
    agent.ask(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "e2e", "version": "1" },
        }),
    );
    agent.tool(
        "project_create",
        json!({ "location": home.to_string_lossy(), "name": "Talk" }),
    );
    let path = home.join("Talk").to_string_lossy().into_owned();
    let place = |agent: &mut Agent, file: &Path| -> String {
        let imported = agent.tool(
            "media_import",
            json!({ "path": path, "file": file.to_string_lossy() }),
        );
        let media = imported["structuredContent"]["createdId"].clone();
        let placed = agent.tool(
            "edit_apply",
            json!({ "path": path, "command": { "op": "addClipAtFirstFree", "mediaId": media, "start": 0.0 } }),
        );
        placed["structuredContent"]["createdId"]
            .as_str()
            .expect("placed")
            .to_owned()
    };
    let talk = place(&mut agent, &talk_file);
    let song = place(&mut agent, &song_file);

    let read = |agent: &mut Agent| -> Vec<Value> {
        agent.tool("timeline_read", json!({ "path": path }))["structuredContent"]["timeline"]
            ["clips"]
            .as_array()
            .expect("clips")
            .clone()
    };
    let lane_of_talk = read(&mut agent)
        .iter()
        .find(|clip| clip["id"] == talk.as_str())
        .expect("the talk")["track"]
        .clone();

    let cut = agent.tool(
        "pauses_remove",
        json!({ "path": path, "clipId": talk, "longest": 0.2, "keep": 0.05 }),
    );
    let removed = &cut["structuredContent"]["removed"];
    assert!(removed["pauses"].as_u64().unwrap_or(0) >= 1, "{cut}");
    let seconds = removed["seconds"].as_f64().expect("seconds");
    assert!(seconds > 0.0, "{cut}");
    let pieces: Vec<Value> = read(&mut agent)
        .into_iter()
        .filter(|clip| clip["track"] == lane_of_talk)
        .collect();
    assert!(pieces.len() >= 2, "{pieces:?}");
    let left: f64 = pieces
        .iter()
        .map(|clip| clip["end"].as_f64().unwrap() - clip["start"].as_f64().unwrap())
        .sum();
    assert!(
        (10.0 - seconds - left).abs() < 0.05,
        "10 s less {seconds} cut is {left}"
    );

    let ducked = agent.tool("music_duck", json!({ "path": path, "clipId": song }));
    let said = &ducked["structuredContent"]["ducked"];
    assert_eq!(
        said["voices"].as_array().map(Vec::len),
        Some(pieces.len()),
        "each piece of the talk speaks: {said}"
    );
    assert!(said["keys"].as_u64().unwrap_or(0) >= 2, "{said}");

    let why = refused(
        &mut agent,
        "pauses_remove",
        json!({ "path": path, "clipId": song }),
    );
    assert!(why.contains("No one is heard speaking"), "{why}");
    let why = refused(
        &mut agent,
        "pauses_remove",
        json!({ "path": path, "clipId": pieces[0]["id"], "fillers": true }),
    );
    assert!(why.contains("none is downloaded"), "{why}");

    agent.end();
}
