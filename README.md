# DeskCaptain

Tell Claude what to do on your Mac or Windows PC, and watch it happen. Written in Rust, with a native interface on each.

It runs on your Claude subscription by starting the Claude Code you already have installed and signed in to. DeskCaptain never sees your login.

## Set up on macOS

You need macOS 14 or later, Rust, the Xcode command line tools, and Claude Code (run `claude` once to sign in).

```sh
scripts/bundle.sh
cp -R dist/DeskCaptain.app /Applications/
open /Applications/DeskCaptain.app
```

On first launch, allow DeskCaptain under System Settings › Privacy & Security, in both **Accessibility** (to click and type) and **Screen Recording** (to see). Then quit it from the menu bar and open it again.

## Set up on Windows

You need Windows 10 version 2004 or later, Rust, and Claude Code (run `claude` once to sign in).

```powershell
cargo build --release
.\target\release\deskcaptain.exe
```

It sits in the notification area: click the icon to open the panel, right-click it for the menu. There are no permissions to grant. Windows keeps DeskCaptain away from programs that run as administrator, so it asks you to do those parts.

## Use

| | |
|---|---|
| Open or hide the panel | Control-Option-Space (Ctrl+Alt+Space on Windows) |
| Speak instead of typing (macOS) | The microphone in the panel, or Control-Option-V. Return sends what you said, a second click shows it first, Esc cancels |
| Stop | Esc, or Stop |
| See the conversation so far (Windows) | The arrow in the panel. Right-click a message to copy it |
| Change model, start a new conversation, quit | Menu bar icon (right-click the tray icon on Windows) |

You can type another message while it works, to correct or add something. An amber edge around the screen means it has the mouse.

## Voice (macOS)

Speech is turned into text on your Mac by [Whisper](https://github.com/ggml-org/whisper.cpp). Nothing you say is uploaded, and each recording is deleted once it has been read; only the text goes to Claude when you send it.

1. `brew install whisper-cpp`
2. Choose a model under **Voice** in the menu bar icon. It is downloaded once from Hugging Face, checked, and kept in `~/Library/Application Support/DeskCaptain/voice`.
3. Click the microphone and allow access when macOS asks.

It works out the language by itself. If it guesses wrong, set `"voice_language"` to a code such as `"en"` in the settings. `"voice_hotkey"` changes the shortcut. On Windows, use the system's own dictation (Win+H) in the panel.

## What it will not do on its own

These rules are in the app (`src/guard.rs`), not only in Claude's instructions:

- It asks before it clicks things named Send, Delete, Buy, Pay and similar, before Return in a chat app or terminal, and before anything Claude itself marks as hard to undo. No answer counts as no.
- It never types into password fields, and stays out of password managers, system permission prompts and privacy and security settings. On Windows it also asks before every click in Settings, and before Enter in File Explorer, search or the Run box, because those can start programs.
- Claude gets three tools (`look`, `act`, `point`) and no shell or file access.

The rules go by the names on screen, so an unlabelled button can slip through. Web pages and emails can also contain text written to mislead an AI. Keep an eye on it around money, private messages and anything you cannot undo.

While it works, screenshots and window text go to Anthropic through Claude Code, like anything else you send Claude. DeskCaptain leaves its own windows out and does not save screenshots. The conversation history is kept in memory only and is gone when you quit.

## Settings

`~/Library/Application Support/DeskCaptain/settings.json`, or `%APPDATA%\DeskCaptain\settings.json` on Windows:

```json
{ "model": "sonnet", "effort": "medium", "hotkey": "ctrl+alt+Space", "takeover": false }
```

Add `"claude_path"` if Claude Code is somewhere unusual. `"effort"` can be `low`, `medium` or `high`: lower is quicker, higher makes fewer mistakes. Set `"takeover"` to `true` to stop it whenever you move the mouse, click or type. Quit and reopen to apply changes. If the file has a mistake in it, DeskCaptain says so, uses the defaults and keeps a copy in `settings.broken.json`.

## Known limits

- On macOS, shortcuts such as Command-A assume a US-style keyboard layout.
- It sees one display at a time: the one with the front window.
- Many Windows apps have no classic menu bar, so choosing menu items by name works in fewer of them.
- It works on the visible desktop, so you cannot use the computer for something else meanwhile.

## Sharing it

This is meant for your own use with your own plan. Anthropic does not let developers offer Claude.ai login in their apps or route other people's requests through subscription plans; a product would need API keys. See [Claude Code's legal page](https://code.claude.com/docs/en/legal-and-compliance).

## Code

| File | Job |
|---|---|
| `agent.rs` | Starts Claude Code and exchanges messages with it |
| `mcp.rs` | Offers the tools to Claude Code, and only to the copy it started |
| `desktop.rs` | The three tools |
| `tree.rs` | Turns a window into the text list Claude reads |
| `guard.rs` | What needs a yes, and what is refused |
| `takeover.rs` | Decides when your mouse or keyboard takes over |
| `macos/`, `windows/` | The same modules for each system: `apps.rs` (front app, opening things), `ax.rs` (reading windows), `capture.rs` (screenshots), `input.rs` and `hooks.rs` (mouse and keyboard), `process.rs` (starting Claude Code), `voice.rs` (speech to text, macOS), `ui.rs` (panel, overlay and icon) |

`cargo test` runs the tests. `cargo run -- tool look '{}'` tries a tool from a terminal (debug builds only).
