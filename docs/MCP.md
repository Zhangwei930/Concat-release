# Concat for AI agents (MCP)

Concat ships an [MCP](https://modelcontextprotocol.io) server inside the app. An agent - Claude Code, Claude Desktop, or any other MCP client - starts it as `concat --mcp` and can then create projects, import media, cut, add titles and captions, keyframe, apply effects, look at frames and export, with the same edit commands the window uses. Nothing extra to install.

## Set it up

Point your client at the Concat binary with the one argument `--mcp`.

| System | Command |
| --- | --- |
| macOS | `/Applications/Concat.app/Contents/MacOS/concat` |
| Windows (installed for you) | `%LOCALAPPDATA%\Programs\Concat\concat.exe` |
| Windows (installed for everyone, or the .msi) | `C:\Program Files\Concat\concat.exe` |
| Linux (.deb, .rpm, Arch) | `/usr/bin/concat` |
| Linux (AppImage) | the `.AppImage` file itself |

**Claude Code:**

```sh
claude mcp add concat -- /Applications/Concat.app/Contents/MacOS/concat --mcp
```

**Claude Desktop** (Settings > Developer > Edit Config, `claude_desktop_config.json`), and most other clients, which take the same shape:

```json
{
  "mcpServers": {
    "concat": {
      "command": "/Applications/Concat.app/Contents/MacOS/concat",
      "args": ["--mcp"]
    }
  }
}
```

On Windows, write the path with doubled backslashes in JSON: `"C:\\Program Files\\Concat\\concat.exe"`.

## How it reaches Concat

`concat --mcp` works one of two ways, and the `concat_version` tool says which (`mcp.mode`):

- **Through the window** (`window`). When Concat is open with **Settings > Automation > Scripts and apps** on, the window writes where its server is, and its token, to `automation.json` in Concat's config folder (readable only by you). The MCP server finds it and goes through the window's server. This is the safer way while you are editing: the project you have on screen is edited by the window itself, never opened behind its back and saved over, and exports take turns with yours.
- **On its own** (`headless`). Otherwise the MCP server runs Concat's engine itself, with no window. Nothing has to be open. Every Concat process locks the project folders it has open (`concat.lock`, let go on close or when the process dies), so a project open in the window is refused here with a note to turn on Automation and use `--mcp window`, and the window refuses a project an agent has open.

Choose explicitly with `--mcp window` (fail rather than run on its own) or `--mcp headless`; the default is `--mcp auto`. To reach a server elsewhere, set `CONCAT_API_ADDRESS` (e.g. `127.0.0.1:7420`) and `CONCAT_API_TOKEN` in the client's `env` for the server.

Either way the agent writes files - projects, exports, frames - only under your home folder. Set `CONCAT_MCP_ROOTS` (a path list, `:`-separated, `;` on Windows) to allow other folders in headless mode.

### Live mode: the project on screen

Through the window, the agent can also edit the project you have open, while you watch ([#337](https://github.com/jub0t/Concat/issues/337)). `concat_version` lists it under `live`; the agent opens it with `project_open` like any other. Each of its requests is then handed to the window and run on the window's own copy of the project, so:

- every edit shows on the timeline and in the monitor as it is made;
- every edit is a step of the window's undo: ⌘Z / Ctrl+Z takes back what the agent did;
- it is autosaved like your own edits, and `project_save` is the window's save. Renaming happens in the window;
- `project_close` only lets go: the project stays open on your screen.

Each agent also shows on the timeline as a cursor of its own: a pointer in its colour with its name on a tag, gliding to the clip its last edit touched, outlining that clip for a moment and saying what it did ("Codex · Split"). Several agents at once - each through its own `concat --mcp` - each get one, so you can see whose hand every edit is. The name is what the MCP client calls itself, tidied (`codex-mcp-client` shows as Codex); set `CONCAT_AGENT_NAME` in the server's `env` to choose another. A script on the JSON-RPC socket gives its name as `"agent": "..."` beside the method.

The agent's other projects are still its own, apart from the window, as before.

## What the agent can do

Tools are named for what they do, and their argument schemas are generated from the Concat API's own types, so they carry the same limits and descriptions the engine does.

| Area | Tools |
| --- | --- |
| Projects | `project_list`, `project_create`, `project_open`, `project_save`, `project_close`, `project_set_video` |
| Reading | `timeline_read` (compact: lanes, clips in time order, media, ids), `project_get` (everything), `concat_version` |
| Media | `media_probe`, `media_import`, `media_look` (pictures of a file at chosen instants, as one sheet to look at before cutting), `media_beats` (a song's tempo, beats and downbeats, to cut on the music), `media_speech` (where a file is speech, by the voice detector the captions are timed by) |
| Editing | `clip_add`, `clips_add_sequence`, `clips_add_ranges`, `clip_trim`, `clips_split`, `clips_move`, `clips_move_to_new_lane`, `clips_remove`, `clip_update`, `clip_transform`, `clip_speed`, `clip_frame`, `track_add`, `timeline_linkage` |
| Picture | `clip_masks`, `mask_key_set`, `clip_stabilize`, `timeline_background` |
| Titles and captions | `title_add`, `shapes_list` (the Stickers cards and the style each places), `title_style_words` (some words in another colour, weight, size...), `title_clear_word_styles`, `captions_add` (on a caption lane of their own; restyle them all with `edit_apply` and `setCaptionLook`) |
| Keyframes and effects | `keyframe_set`, `keyframe_clear`, `effects_list`, `effect_layer_add`, `effect_key_set` |
| Transitions | `transitions_set` (one transition on every cut of a lane in one step - a cross-fade unless another is named - shortened where a clip is short; `id: "none"` takes them off) |
| Talk | `pauses_remove` (a talking clip's pauses cut in one step, the "um"s and "嗯"s too with `fillers: true`; what follows closes up and captions stay on their words), `music_duck` (a song turned down wherever someone speaks over it, and back up between) |
| Voice | `narration_add` (words read aloud and laid on the timeline in one call, the music under it turned down when asked; on a Mac, Chinese, Japanese and Korean are read in the Mac's own voice, with nothing to download), `models_list`, `models_download` |
| Anything else | `edit_apply` (any edit command, or a batch of them as one undo step), `edit_undo`, `edit_redo` |
| Templates | `template_list`, `template_instantiate` |
| Export | `export_start`, `export_status`, `export_wait` (with progress), `export_cancel` |
| Looking | `preview_frame` (the composited frame as an image), `project_cover` (the project's cover as a PNG), `clips_bounds` (where each title and shape is drawn) |

### Pictures to a video

An agent that makes pictures - Codex, Antigravity, any that can write image files - can turn them into a video in a few calls: `project_create`, `media_import` for each picture (and a song, if there is one), then `quick_cut` with the brief in the person's words, such as `20 s vertical, dissolve transitions, title: Kyoto, narration: Autumn in Kyoto, when the maples turn red.`, then `export_start` and `export_wait`. The narration is read aloud, the cut made as long as it needs and the song turned down under it; on a Mac a Chinese narration is read in the Mac's own voice. Captions of it go on as for any speech, with `captions_transcribe` and `captions_place`.

Edits stay in memory until `project_save`, as in the window. Times are seconds; a keyframe's position is a fraction of its clip (0 to 1); sizes and offsets are fractions of the frame.

## Protocol

MCP over stdio, newline-delimited JSON-RPC 2.0. Both protocol eras are served: the `initialize` handshake (2025-11-25, 2025-06-18, 2025-03-26, 2024-11-05) and the per-request `_meta` of 2026-07-28 with `server/discover`. `ping`, `tools/list`, `tools/call`, progress notifications for `export_wait`, and `notifications/cancelled` are supported. Standard output carries only protocol; the server logs to standard error.

For scripts that do not speak MCP, the same API is served as JSON-RPC lines on a socket from Settings > Automation; see [the developer docs](https://concatapp.com/docs).
