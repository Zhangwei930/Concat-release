// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! The AI apps on this computer that can edit in Concat, and pointing them
//! at it with one press.
//!
//! Each of them starts Concat's MCP server (`concat --mcp`, see
//! concat-mcp) from a list of servers it keeps in its own config: Claude
//! Code in `~/.claude.json`, which its own `claude mcp` commands write;
//! the Claude app in `claude_desktop_config.json`; Codex, the agent in the
//! ChatGPT app, in `~/.codex/config.toml`. Connecting is putting Concat on
//! that list under the name `concat`, and disconnecting is taking it off.
//!
//! Nothing else in those files changes. Claude Code's file is written by
//! Claude Code. The Claude app's is JSON that is read and written whole,
//! so the first time it is changed a copy of it as it was is kept beside
//! it. Codex's is TOML that people write by hand, comments and all, so
//! only the lines of the `concat` table are replaced, the result is read
//! back before it is written, and the first change keeps a copy too.
//!
//! Every function here does its work on the calling thread and some of it
//! is a process (`claude mcp add`) or a file of a few megabytes
//! (`~/.claude.json`): the window calls them off its own thread.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The name Concat goes by in every app's list of servers.
pub const SERVER: &str = "concat";

/// The argument that makes the Concat binary an MCP server.
pub const MCP_ARG: &str = "--mcp";

/// An AI app that can be pointed at Concat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum App {
    /// Claude Code, the command-line agent, and the Code tab of the
    /// Claude app, which runs the same thing.
    ClaudeCode,
    /// The Claude app's chat.
    ClaudeApp,
    /// Codex: ChatGPT's coding agent, in the ChatGPT app and on the
    /// command line.
    Codex,
}

impl App {
    /// The apps, in the order a list of them is shown.
    pub const ALL: [App; 3] = [App::ClaudeCode, App::ClaudeApp, App::Codex];

    /// The app's own name for itself. Product names, so never translated.
    pub fn name(self) -> &'static str {
        match self {
            App::ClaudeCode => "Claude Code",
            App::ClaudeApp => "Claude",
            App::Codex => "Codex (ChatGPT)",
        }
    }
}

/// Where an app stands with this Concat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// Not on this computer, as far as can be told.
    Missing,
    /// On this computer, and Concat is not on its list.
    Off,
    /// Concat is on its list, as this binary.
    On,
    /// Concat is on its list as another binary: another install, an older
    /// build, a copy that has since moved. What it starts is given, so the
    /// page can say so; connecting again points it here.
    Elsewhere(String),
}

/// Where the apps keep their things. Its own value so that a test can put
/// all of it in a scratch folder: nothing here reads the environment.
#[derive(Clone, Debug)]
pub struct Places {
    /// The folder Claude Code keeps `.claude.json` in: `CLAUDE_CONFIG_DIR`,
    /// or the home folder.
    pub claude_config: PathBuf,
    /// The Claude app's settings folder: `Claude` under Application
    /// Support on a Mac, `%APPDATA%` on Windows, `~/.config` on Linux.
    pub claude_app: PathBuf,
    /// Where the Claude app itself may be installed, for a computer where
    /// it has never been opened and so has no settings folder yet.
    pub claude_app_bundles: Vec<PathBuf>,
    /// Codex's folder: `CODEX_HOME`, or `~/.codex`.
    pub codex_home: PathBuf,
    /// Where the ChatGPT app may be installed; Codex comes with it.
    pub codex_app_bundles: Vec<PathBuf>,
    /// Folders a command is looked for in, in order: `PATH`'s, then the
    /// places installers put them. An app opened from the Dock or the
    /// Start menu is given a short `PATH` that has none of the second, so
    /// they are listed by hand.
    pub search: Vec<PathBuf>,
}

impl Places {
    /// This computer's places, from the environment. None when there is no
    /// home folder to start from.
    pub fn of_this_computer() -> Option<Places> {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)?;
        let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        let claude_config = var("CLAUDE_CONFIG_DIR").map_or_else(|| home.clone(), PathBuf::from);
        let codex_home = var("CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from);

        let (claude_app, claude_app_bundles, codex_app_bundles) = if cfg!(target_os = "macos") {
            let apps = [PathBuf::from("/Applications"), home.join("Applications")];
            (
                home.join("Library/Application Support/Claude"),
                apps.iter().map(|apps| apps.join("Claude.app")).collect(),
                apps.iter()
                    .flat_map(|apps| [apps.join("ChatGPT.app"), apps.join("Codex.app")])
                    .collect(),
            )
        } else if cfg!(windows) {
            let roaming =
                var("APPDATA").map_or_else(|| home.join("AppData/Roaming"), PathBuf::from);
            let local =
                var("LOCALAPPDATA").map_or_else(|| home.join("AppData/Local"), PathBuf::from);
            (
                roaming.join("Claude"),
                vec![local.join("AnthropicClaude")],
                Vec::new(),
            )
        } else {
            let config = var("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
            (config.join("Claude"), Vec::new(), Vec::new())
        };

        let mut search: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect())
            .unwrap_or_default();
        search.extend([
            home.join(".local/bin"),
            home.join(".claude/local"),
            home.join(".npm-global/bin"),
            home.join(".bun/bin"),
            home.join(".volta/bin"),
        ]);
        if cfg!(windows) {
            if let Some(roaming) = var("APPDATA") {
                search.push(PathBuf::from(roaming).join("npm"));
            }
        } else {
            search.extend([
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
                PathBuf::from("/usr/bin"),
            ]);
        }
        // Codex as the ChatGPT app ships it, last: a codex someone
        // installed themselves is the one they keep signed in and updated.
        search.extend(
            codex_app_bundles
                .iter()
                .map(|app| app.join("Contents/Resources/codex-cli/bin")),
        );
        search.dedup();

        Some(Places {
            claude_config,
            claude_app,
            claude_app_bundles,
            codex_home,
            codex_app_bundles,
            search,
        })
    }

    fn claude_code_file(&self) -> PathBuf {
        self.claude_config.join(".claude.json")
    }

    fn claude_app_file(&self) -> PathBuf {
        self.claude_app.join("claude_desktop_config.json")
    }

    fn codex_file(&self) -> PathBuf {
        self.codex_home.join("config.toml")
    }
}

/// The program an app is to start for Concat: this binary, or the
/// AppImage it was started from. An AppImage runs from a mount that is
/// gone when it quits, so the file a person double-clicked is the one to
/// name.
pub fn this_binary() -> io::Result<PathBuf> {
    if let Some(image) = std::env::var_os("APPIMAGE").filter(|image| !image.is_empty()) {
        return Ok(PathBuf::from(image));
    }
    std::env::current_exe()
}

/// A command found in `places.search`: the first file of that name there.
pub fn find_command(name: &str, places: &Places) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(windows) {
        ["exe", "cmd", "bat"]
            .iter()
            .map(|ext| format!("{name}.{ext}"))
            .collect()
    } else {
        vec![name.to_owned()]
    };
    places
        .search
        .iter()
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|path| is_program(path))
}

#[cfg(unix)]
fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_program(path: &Path) -> bool {
    path.is_file()
}

/// Where `app` stands with the Concat at `exe`.
pub fn link(app: App, places: &Places, exe: &Path) -> Link {
    let installed = match app {
        App::ClaudeCode => find_command("claude", places).is_some(),
        App::ClaudeApp => {
            places.claude_app.is_dir() || places.claude_app_bundles.iter().any(|app| app.exists())
        }
        App::Codex => {
            places.codex_home.is_dir()
                || find_command("codex", places).is_some()
                || places.codex_app_bundles.iter().any(|app| app.exists())
        }
    };
    if !installed {
        return Link::Missing;
    }
    let listed = match app {
        App::ClaudeCode => json_command(&places.claude_code_file()),
        App::ClaudeApp => json_command(&places.claude_app_file()),
        App::Codex => toml_command(&places.codex_file()),
    };
    match listed {
        None => Link::Off,
        Some(command) if Path::new(&command) == exe => Link::On,
        Some(command) => Link::Elsewhere(command),
    }
}

/// Puts the Concat at `exe` on `app`'s list, in place of any Concat that
/// was there.
pub fn connect(app: App, places: &Places, exe: &Path) -> Result<(), String> {
    let program = exe.to_string_lossy().into_owned();
    match app {
        App::ClaudeCode => {
            let claude = find_command("claude", places).ok_or_else(|| missing(app))?;
            if json_command(&places.claude_code_file()).is_some() {
                claude_mcp(&claude, &["remove", "--scope", "user", SERVER])?;
            }
            claude_mcp(
                &claude,
                &["add", "--scope", "user", SERVER, "--", &program, MCP_ARG],
            )
        }
        App::ClaudeApp => {
            fs::create_dir_all(&places.claude_app).map_err(|error| error.to_string())?;
            edit_json(&places.claude_app_file(), Some(&program))
        }
        App::Codex => {
            fs::create_dir_all(&places.codex_home).map_err(|error| error.to_string())?;
            edit_toml(&places.codex_file(), Some(&program))
        }
    }
}

/// Takes Concat off `app`'s list. Taking off what is not there is fine.
pub fn disconnect(app: App, places: &Places) -> Result<(), String> {
    match app {
        App::ClaudeCode => {
            if json_command(&places.claude_code_file()).is_none() {
                return Ok(());
            }
            let claude = find_command("claude", places).ok_or_else(|| missing(app))?;
            claude_mcp(&claude, &["remove", "--scope", "user", SERVER])
        }
        App::ClaudeApp => edit_json(&places.claude_app_file(), None),
        App::Codex => edit_toml(&places.codex_file(), None),
    }
}

fn missing(app: App) -> String {
    format!("{} is not installed", app.name())
}

/// Runs `claude mcp ...`, and says what it said when it fails.
fn claude_mcp(claude: &Path, args: &[&str]) -> Result<(), String> {
    let mut command = Command::new(claude);
    command
        .arg("mcp")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Claude Code's launcher may be a script that wants node beside it,
    // and an app opened from the Dock has a PATH without either.
    if let Some(dir) = claude.parent() {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut joined = OsString::from(dir);
        if !path.is_empty() {
            joined.push(if cfg!(windows) { ";" } else { ":" });
            joined.push(path);
        }
        command.env("PATH", joined);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console flashing up over the window.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command
        .output()
        .map_err(|error| format!("could not run {}: {error}", claude.display()))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said = if said.trim().is_empty() {
        String::from_utf8_lossy(&output.stdout)
    } else {
        said
    };
    Err(said
        .trim()
        .lines()
        .last()
        .unwrap_or("claude mcp failed")
        .to_owned())
}

/// The command a JSON config's `mcpServers.concat` starts, if it lists
/// Concat at all. A file that is not there or does not read lists nothing.
fn json_command(file: &Path) -> Option<String> {
    let text = fs::read_to_string(file).ok()?;
    let root: serde_json::Value = serde_json::from_str(&text).ok()?;
    let server = root.get("mcpServers")?.get(SERVER)?;
    Some(
        server
            .get("command")
            .and_then(|c| c.as_str())
            .unwrap_or_default()
            .to_owned(),
    )
}

/// The command Codex's `mcp_servers.concat` starts, if it lists Concat.
fn toml_command(file: &Path) -> Option<String> {
    let text = fs::read_to_string(file).ok()?;
    let root: toml::Table = text.parse().ok()?;
    let server = root.get("mcp_servers")?.get(SERVER)?;
    Some(
        server
            .get("command")
            .and_then(|c| c.as_str())
            .unwrap_or_default()
            .to_owned(),
    )
}

/// The Claude app's config with Concat listed as `program`, or with it
/// taken off when `program` is None. The rest of the file is kept.
fn edit_json(file: &Path, program: Option<&str>) -> Result<(), String> {
    let before = match fs::read_to_string(file) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("could not read {}: {error}", file.display())),
    };
    let Some(after) = json_with(before.as_deref(), program)? else {
        return Ok(());
    };
    write_keeping_original(file, before.as_deref(), &after)
}

/// What [`edit_json`] writes, or None when there is nothing to change.
fn json_with(before: Option<&str>, program: Option<&str>) -> Result<Option<String>, String> {
    let mut root: serde_json::Value = match before {
        Some(text) if !text.trim().is_empty() => serde_json::from_str(text)
            .map_err(|error| format!("the Claude app's config does not read as JSON: {error}"))?,
        _ if program.is_none() => return Ok(None),
        _ => serde_json::Value::Object(serde_json::Map::new()),
    };
    let object = root
        .as_object_mut()
        .ok_or("the Claude app's config is not a JSON object")?;
    match program {
        Some(program) => {
            let servers = object
                .entry("mcpServers")
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
                .as_object_mut()
                .ok_or("the Claude app's mcpServers is not a JSON object")?;
            servers.insert(
                SERVER.to_owned(),
                serde_json::json!({ "command": program, "args": [MCP_ARG] }),
            );
        }
        None => {
            let Some(servers) = object.get_mut("mcpServers").and_then(|s| s.as_object_mut()) else {
                return Ok(None);
            };
            if servers.remove(SERVER).is_none() {
                return Ok(None);
            }
            // A list that only ever held Concat goes with it.
            if servers.is_empty() {
                object.remove("mcpServers");
            }
        }
    }
    let mut text = serde_json::to_string_pretty(&root).map_err(|error| error.to_string())?;
    text.push('\n');
    Ok(Some(text))
}

/// Codex's config with Concat listed as `program`, or taken off.
fn edit_toml(file: &Path, program: Option<&str>) -> Result<(), String> {
    let before = match fs::read_to_string(file) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("could not read {}: {error}", file.display())),
    };
    let Some(after) = toml_with(before.as_deref().unwrap_or(""), program)? else {
        return Ok(());
    };
    write_keeping_original(file, before.as_deref(), &after)
}

/// What [`edit_toml`] writes, or None when there is nothing to change.
///
/// The `[mcp_servers.concat]` table and any of its own subtables
/// (`[mcp_servers.concat.env]`) are cut out line by line and the new table
/// is put where the old one was, or at the end. Comments and blank lines
/// just above the next table are that table's, and stay. The result must
/// read as TOML and list exactly what was asked, or nothing is written: a
/// file that names Concat some other way (an inline table, dotted keys)
/// is refused rather than half changed.
fn toml_with(before: &str, program: Option<&str>) -> Result<Option<String>, String> {
    if !before.trim().is_empty() {
        before
            .parse::<toml::Table>()
            .map_err(|error| format!("Codex's config.toml does not read as TOML: {error}"))?;
    }
    let listed = |text: &str| -> Option<String> {
        let root: toml::Table = text.parse().ok()?;
        let server = root.get("mcp_servers")?.get(SERVER)?;
        Some(
            server
                .get("command")
                .and_then(|c| c.as_str())
                .unwrap_or_default()
                .to_owned(),
        )
    };
    if program.is_none() && listed(before).is_none() {
        return Ok(None);
    }

    let table = program.map(|program| {
        format!(
            "[mcp_servers.{SERVER}]\ncommand = {}\nargs = [{}]\n",
            toml_string(program),
            toml_string(MCP_ARG)
        )
    });

    let mut out = String::with_capacity(before.len() + 128);
    let mut inside = false;
    let mut placed = false;
    // The lines since our table's last line of its own: blank lines and
    // comments that may turn out to belong to the next table.
    let mut held = String::new();
    for line in before.split_inclusive('\n') {
        let trimmed = line.trim();
        if let Some(name) = table_name(trimmed) {
            let ours = name == format!("mcp_servers.{SERVER}")
                || name.starts_with(&format!("mcp_servers.{SERVER}."));
            if ours {
                if !inside && !placed {
                    if let Some(table) = &table {
                        out.push_str(table);
                    }
                    placed = true;
                }
                inside = true;
                held.clear();
                continue;
            }
            if inside {
                inside = false;
                // The blank line that kept our table apart from this one
                // is kept, once; taking the table out leaves one gap.
                if table.is_some() || !out.is_empty() && !out.ends_with("\n\n") {
                    out.push('\n');
                }
                out.push_str(held.trim_start_matches(['\n', '\r']));
                held.clear();
            }
        } else if inside {
            if trimmed.is_empty() || trimmed.starts_with('#') {
                held.push_str(line);
            } else {
                held.clear();
            }
            continue;
        }
        out.push_str(line);
    }
    if inside {
        // The file ended in our table: a trailing comment is the file's.
        let tail = held.trim_start_matches(['\n', '\r']);
        if !tail.trim().is_empty() {
            out.push('\n');
            out.push_str(tail);
        }
    }
    if !placed && let Some(table) = &table {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str(table);
    }
    if program.is_none() {
        // Nothing but whitespace left at the end where the table was.
        while out.ends_with("\n\n") {
            out.pop();
        }
    }

    let wanted = program.map(str::to_owned);
    let reads = out.trim().is_empty() || out.parse::<toml::Table>().is_ok();
    if !reads || listed(&out) != wanted {
        return Err(
            "Codex's config.toml lists Concat in a way this can't change; \
             edit the [mcp_servers.concat] table in it by hand"
                .to_owned(),
        );
    }
    Ok(Some(out))
}

/// A table header's dotted name with its quotes and spaces taken out:
/// `[ mcp_servers."concat" ]` is `mcp_servers.concat`. An array of
/// tables' `[[...]]` is never ours but still ends our table, so it is a
/// header too, named `[[`. None for any other line.
fn table_name(line: &str) -> Option<String> {
    let line = line.trim();
    if line.starts_with("[[") {
        return Some(String::from("[["));
    }
    let rest = line.strip_prefix('[')?;
    // A header ends at its `]`, with nothing after it but a comment; a
    // line of a multi-line array (`["a"],`) is not one.
    let end = rest.rfind(']')?;
    let after = rest[end + 1..].trim();
    if !after.is_empty() && !after.starts_with('#') {
        return None;
    }
    Some(
        rest[..end]
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '"' && *c != '\'')
            .collect(),
    )
}

/// A TOML basic string holding `text`.
fn toml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Writes `text` to `file` through a file beside it, so a crash halfway
/// never leaves half a config. The first time a file that was there is
/// changed, it is kept as it was in `<name>.before-concat`.
fn write_keeping_original(file: &Path, before: Option<&str>, text: &str) -> Result<(), String> {
    let name = file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(before) = before {
        let keep = file.with_file_name(format!("{name}.before-concat"));
        if !keep.exists() {
            fs::write(&keep, before)
                .map_err(|error| format!("could not keep a copy of {}: {error}", file.display()))?;
        }
    }
    let partial = file.with_file_name(format!("{name}.concat-partial"));
    fs::write(&partial, text)
        .and_then(|()| {
            // Codex's file can hold keys: whoever could not read it
            // before cannot read it now.
            if let Ok(meta) = fs::metadata(file) {
                fs::set_permissions(&partial, meta.permissions())?;
            }
            fs::rename(&partial, file)
        })
        .map_err(|error| {
            let _ = fs::remove_file(&partial);
            format!("could not write {}: {error}", file.display())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "concat-ai-apps-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch folder");
        dir
    }

    fn places(root: &Path) -> Places {
        Places {
            claude_config: root.join("home"),
            claude_app: root.join("claude-app"),
            claude_app_bundles: Vec::new(),
            codex_home: root.join("codex"),
            codex_app_bundles: Vec::new(),
            search: vec![root.join("bin")],
        }
    }

    const EXE: &str = "/Applications/Concat.app/Contents/MacOS/concat";

    #[test]
    fn an_app_that_is_not_here_is_missing() {
        let root = scratch("missing");
        let places = places(&root);
        for app in App::ALL {
            assert_eq!(link(app, &places, Path::new(EXE)), Link::Missing, "{app:?}");
        }
    }

    #[test]
    fn the_claude_app_is_connected_and_disconnected_keeping_its_own_settings() {
        let root = scratch("claude-app");
        let places = places(&root);
        fs::create_dir_all(&places.claude_app).unwrap();
        let file = places.claude_app_file();
        let theirs = r#"{"preferences":{"sidebar":true},"mcpServers":{"files":{"command":"fs"}}}"#;
        fs::write(&file, theirs).unwrap();
        let exe = Path::new(EXE);

        assert_eq!(link(App::ClaudeApp, &places, exe), Link::Off);
        connect(App::ClaudeApp, &places, exe).unwrap();
        assert_eq!(link(App::ClaudeApp, &places, exe), Link::On);

        let written: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(written["preferences"]["sidebar"], true);
        assert_eq!(written["mcpServers"]["files"]["command"], "fs");
        assert_eq!(written["mcpServers"]["concat"]["command"], EXE);
        assert_eq!(written["mcpServers"]["concat"]["args"][0], "--mcp");
        // The file as it was, kept once.
        let kept = root.join("claude-app/claude_desktop_config.json.before-concat");
        assert_eq!(fs::read_to_string(&kept).unwrap(), theirs);

        disconnect(App::ClaudeApp, &places).unwrap();
        assert_eq!(link(App::ClaudeApp, &places, exe), Link::Off);
        let written: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(written["mcpServers"]["files"]["command"], "fs");
        assert!(written["mcpServers"].get("concat").is_none());
        // A second change keeps the first copy, not this one.
        assert_eq!(fs::read_to_string(&kept).unwrap(), theirs);
    }

    #[test]
    fn a_claude_app_that_has_no_config_yet_is_given_one() {
        let root = scratch("claude-app-new");
        let places = places(&root);
        fs::create_dir_all(&places.claude_app).unwrap();
        connect(App::ClaudeApp, &places, Path::new(EXE)).unwrap();
        assert_eq!(link(App::ClaudeApp, &places, Path::new(EXE)), Link::On);
        assert!(
            !root
                .join("claude-app/claude_desktop_config.json.before-concat")
                .exists()
        );
        // Taken off again, the list it was given goes too.
        disconnect(App::ClaudeApp, &places).unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(places.claude_app_file()).unwrap()).unwrap();
        assert_eq!(written, serde_json::json!({}));
    }

    #[test]
    fn a_claude_app_config_that_does_not_read_is_left_alone() {
        let root = scratch("claude-app-broken");
        let places = places(&root);
        fs::create_dir_all(&places.claude_app).unwrap();
        fs::write(places.claude_app_file(), "{ not json").unwrap();
        assert!(connect(App::ClaudeApp, &places, Path::new(EXE)).is_err());
        assert_eq!(
            fs::read_to_string(places.claude_app_file()).unwrap(),
            "{ not json"
        );
    }

    #[test]
    fn another_concat_on_the_list_is_elsewhere_until_connected_again() {
        let root = scratch("elsewhere");
        let places = places(&root);
        fs::create_dir_all(&places.claude_app).unwrap();
        fs::write(
            places.claude_app_file(),
            r#"{"mcpServers":{"concat":{"command":"/old/concat","args":["--mcp"]}}}"#,
        )
        .unwrap();
        let exe = Path::new(EXE);
        assert_eq!(
            link(App::ClaudeApp, &places, exe),
            Link::Elsewhere("/old/concat".into())
        );
        connect(App::ClaudeApp, &places, exe).unwrap();
        assert_eq!(link(App::ClaudeApp, &places, exe), Link::On);
    }

    const CODEX: &str = "\
# my settings
model = \"gpt-5\"

[mcp_servers.node_repl]
command = \"node\"

[mcp_servers.concat]
command = \"/old/concat\"
args = [\"--mcp\"]

[mcp_servers.concat.env]
CONCAT_AGENT_NAME = \"Codex\"

# trusted folders
[projects.\"/Users/me/work\"]
trust_level = \"trusted\"
";

    #[test]
    fn codex_has_its_concat_table_replaced_in_place() {
        let after = toml_with(CODEX, Some(EXE)).unwrap().unwrap();
        assert_eq!(
            after,
            format!(
                "\
# my settings
model = \"gpt-5\"

[mcp_servers.node_repl]
command = \"node\"

[mcp_servers.concat]
command = \"{EXE}\"
args = [\"--mcp\"]

# trusted folders
[projects.\"/Users/me/work\"]
trust_level = \"trusted\"
"
            )
        );
    }

    #[test]
    fn codex_has_its_concat_table_taken_out_leaving_one_gap() {
        let after = toml_with(CODEX, None).unwrap().unwrap();
        assert_eq!(
            after,
            "\
# my settings
model = \"gpt-5\"

[mcp_servers.node_repl]
command = \"node\"

# trusted folders
[projects.\"/Users/me/work\"]
trust_level = \"trusted\"
"
        );
        // Nothing to take out is no change at all.
        assert_eq!(toml_with(&after, None).unwrap(), None);
    }

    #[test]
    fn codex_without_concat_gets_the_table_at_the_end() {
        let theirs = "model = \"gpt-5\"\n\n[projects.\"/a\"]\ntrust_level = \"trusted\"";
        let after = toml_with(theirs, Some(EXE)).unwrap().unwrap();
        assert_eq!(
            after,
            format!("{theirs}\n\n[mcp_servers.concat]\ncommand = \"{EXE}\"\nargs = [\"--mcp\"]\n")
        );
        let empty = toml_with("", Some(EXE)).unwrap().unwrap();
        assert!(empty.starts_with("[mcp_servers.concat]\n"));
    }

    #[test]
    fn codex_listing_concat_inline_is_refused_not_mangled() {
        let inline = "[mcp_servers]\nconcat = { command = \"/old/concat\" }\n";
        assert!(toml_with(inline, Some(EXE)).is_err());
        assert!(toml_with(inline, None).is_err());
        assert!(toml_with("this is = not [toml", Some(EXE)).is_err());
    }

    #[test]
    fn a_windows_path_is_written_as_a_toml_string() {
        let exe = r"C:\Program Files\Concat\concat.exe";
        let after = toml_with("", Some(exe)).unwrap().unwrap();
        assert!(after.contains(r#"command = "C:\\Program Files\\Concat\\concat.exe""#));
        assert_eq!(toml_command_in(&after).as_deref(), Some(exe));
    }

    fn toml_command_in(text: &str) -> Option<String> {
        let root: toml::Table = text.parse().ok()?;
        Some(
            root["mcp_servers"]["concat"]["command"]
                .as_str()?
                .to_owned(),
        )
    }

    #[test]
    fn codex_is_connected_and_disconnected_through_its_file() {
        let root = scratch("codex");
        let places = places(&root);
        fs::create_dir_all(&places.codex_home).unwrap();
        fs::write(places.codex_file(), CODEX).unwrap();
        let exe = Path::new(EXE);
        assert_eq!(
            link(App::Codex, &places, exe),
            Link::Elsewhere("/old/concat".into())
        );
        connect(App::Codex, &places, exe).unwrap();
        assert_eq!(link(App::Codex, &places, exe), Link::On);
        assert_eq!(
            fs::read_to_string(root.join("codex/config.toml.before-concat")).unwrap(),
            CODEX
        );
        disconnect(App::Codex, &places).unwrap();
        assert_eq!(link(App::Codex, &places, exe), Link::Off);
    }

    #[cfg(unix)]
    #[test]
    fn claude_code_is_connected_through_its_own_command() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("claude-code");
        let places = places(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(&places.claude_config).unwrap();
        // A stand-in for `claude` that writes what `claude mcp add` would,
        // and records the arguments it was given.
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> '{log}'\n\
             if [ \"$2\" = add ]; then printf '{{\"mcpServers\":{{\"concat\":{{\"command\":\"%s\"}}}}}}' \"$7\" > '{file}'; fi\n\
             if [ \"$2\" = remove ]; then echo '{{}}' > '{file}'; fi\n",
            log = root.join("calls").display(),
            file = places.claude_code_file().display(),
        );
        let claude = root.join("bin/claude");
        fs::write(&claude, script).unwrap();
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
        let exe = Path::new(EXE);

        assert_eq!(link(App::ClaudeCode, &places, exe), Link::Off);
        connect(App::ClaudeCode, &places, exe).unwrap();
        assert_eq!(link(App::ClaudeCode, &places, exe), Link::On);
        // Connecting again takes the old one off first.
        connect(App::ClaudeCode, &places, exe).unwrap();
        disconnect(App::ClaudeCode, &places).unwrap();
        assert_eq!(link(App::ClaudeCode, &places, exe), Link::Off);
        assert_eq!(
            fs::read_to_string(root.join("calls")).unwrap(),
            format!(
                "mcp add --scope user concat -- {EXE} --mcp\n\
                 mcp remove --scope user concat\n\
                 mcp add --scope user concat -- {EXE} --mcp\n\
                 mcp remove --scope user concat\n"
            )
        );
    }
}
