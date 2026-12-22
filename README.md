# DeskCaptain

Tell Claude what to do on your Mac, and watch it happen. Written in Rust, with a native AppKit interface.

It runs on your Claude subscription by starting the Claude Code you already have installed and signed in to. DeskCaptain never sees your login.

## Set up

You need macOS 14 or later, Rust, the Xcode command line tools, and Claude Code (run `claude` once to sign in).

```sh
scripts/bundle.sh
cp -R dist/DeskCaptain.app /Applications/
open /Applications/DeskCaptain.app
```

On first launch, allow DeskCaptain under System Settings › Privacy & Security, in both **Accessibility** (to click and type) and **Screen Recording** (to see). Then quit it from the menu bar and open it again.

## Use

| | |
|---|---|
| Open or hide the panel | Control-Option-Space |
| Take the mouse back | Just move it, click or type |
| Stop | Esc twice, or Stop |
| Change model, start a new conversation, quit | Menu bar icon |

You can type another message while it works, to correct or add something. An amber edge around the screen means it has the mouse.

## What it will not do on its own

These rules are in the app (`src/guard.rs`), not only in Claude's instructions:

- It asks before it clicks things named Send, Delete, Buy, Pay and similar, before Return in a chat app or terminal, and before anything Claude itself marks as hard to undo. No answer counts as no.
- It never types into password fields, and stays out of password managers, macOS permission prompts and Privacy & Security settings.
- Claude gets three tools (`look`, `act`, `point`) and no shell or file access.

The rules go by the names on screen, so an unlabelled button can slip through. Web pages and emails can also contain text written to mislead an AI. Keep an eye on it around money, private messages and anything you cannot undo.

While it works, screenshots and window text go to Anthropic through Claude Code, like anything else you send Claude. DeskCaptain leaves its own windows out and does not save screenshots.

## Settings

`~/Library/Application Support/DeskCaptain/settings.json`:

```json
{ "model": "sonnet", "effort": "low", "hotkey": "ctrl+alt+Space" }
```

Add `"claude_path"` if Claude Code is somewhere unusual. Quit and reopen to apply changes.

## Known limits

- Shortcuts such as Command-A assume a US-style keyboard layout.
- It sees one display at a time: the one with the front window.
- It works on the visible desktop, so you cannot use the Mac for something else meanwhile.

## Sharing it

This is meant for your own use with your own plan. Anthropic does not let developers offer Claude.ai login in their apps or route other people's requests through subscription plans; a product would need API keys. See [Claude Code's legal page](https://code.claude.com/docs/en/legal-and-compliance).

## Code

| File | Job |
|---|---|
| `agent.rs` | Starts Claude Code and exchanges messages with it |
| `mcp.rs` | Offers the tools to Claude Code, and only to the copy it started |
| `desktop.rs` | The three tools |
| `ax.rs`, `capture.rs`, `input.rs` | Reading windows, screenshots, mouse and keyboard |
| `guard.rs` | What needs a yes, and what is refused |
| `takeover.rs` | Notices when you touch the mouse or keyboard |
| `ui.rs` | Panel, overlay and menu bar item |

`cargo test` runs the tests. `cargo run -- tool look '{}'` tries a tool from a terminal (debug builds only).
