<img src="icons/icon.png" width="128" alt="A crab that is also a monitor">

# DeskPincer

Tell an AI what to do on your Mac or Windows PC, by typing or by voice, and watch it happen. It reads the screen, moves the mouse and types, in the apps you already use.

- **"Edit this photo in Lightroom so the sky looks more dramatic."** It does the whole edit, checks the result and offers a next step.
- **"No, the other one."** Correct it at any time. It drops the steps it had planned and follows you.
- **"Where do I change the font?"** It can circle things on the screen instead of clicking them.

It runs on the subscription you already have, through [Claude Code, Codex or another provider](#providers) installed on your computer. Written in Rust, with a native interface on each system.

[Privacy](#what-stays-on-your-computer-and-what-is-sent) · [macOS setup](#set-up-on-macos) · [Windows setup](#set-up-on-windows) · [Providers](#providers) · [Use](#use) · [Voice](#voice) · [Safety](#safety) · [Settings](#settings) · [Code](#code)

## What stays on your computer and what is sent

DeskPincer itself runs on your computer, but the AI does not. To decide what to do, it has to see your screen, so **screenshots and window text go to your [provider](#providers) while it works**: to Anthropic with Claude Code, OpenAI with Codex, Google with Gemini CLI, GitHub and the maker of the chosen model with Copilot. With OpenCode it depends on the model you choose.

|                                                                                                                              | Where it goes                                                                                                                                                                              |
| ---------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| What you type, or say once it is turned into text                                                                            | **Sent to the provider**                                                                                                                                                                   |
| Screenshots of the display with the front window. That is the whole display, including other windows and notifications on it | **Sent to the provider**                                                                                                                                                                   |
| Text from the front window: its app, title, buttons, fields and what is in them                                              | **Sent to the provider**                                                                                                                                                                   |
| The sound of your voice                                                                                                      | Stays local. Kept in memory while it is turned into text, never saved                                                                                                                      |
| Clicks, key presses and the safety checks                                                                                    | Local                                                                                                                                                                                      |
| Conversation                                                                                                                 | DeskPincer keeps it in memory only and forgets it when you quit. What was already sent is with the provider. Gemini CLI, Copilot CLI and OpenCode also keep their own history on your disk |
| Settings and voice models                                                                                                    | Local, in the [settings folder](#settings)                                                                                                                                                 |
| Your login                                                                                                                   | Handled by the provider's program. DeskPincer never sees it                                                                                                                                |

**When it is sent.** Only while it works on something you asked for: each time it looks at the screen, and after each set of actions. After actions it sends what changed in the window's text, and a screenshot only if that text says too little or the AI asks for one. DeskPincer takes no screenshots while it is idle. With the microphone on, though, anything it hears counts as a request and starts work.

**What is left out.** DeskPincer's own windows are not in the screenshots, and the content of password fields is not in the window text. Anything else you can see, the AI can see, so close what you do not want to share.

**Who it is sent to.** Requests go through the provider you chose, under your own account, so its terms and your account's privacy settings apply. DeskPincer never switches to another provider by itself once you have chosen one. DeskPincer has no server, account or analytics of its own.

**Keeping it out of training.** Each provider has its own rules, so check its privacy settings. For Claude: on a Free, Pro, Max or Ultra plan, your Claude account decides whether Anthropic may train new models on your data, including what DeskPincer sends. Turn it off at [claude.ai/settings/data-privacy-controls](https://claude.ai/settings/data-privacy-controls). Anthropic then keeps the data for 30 days instead of 5 years. It is still sent, because Claude has to see the screen to work. Team, Enterprise and API accounts are not used for training unless the organization opted in. This was the policy in December 2026; [Claude Code's data usage page](https://code.claude.com/docs/en/data-usage) has the current one.

**Other connections.** Choosing a voice model downloads it once from Hugging Face. On Windows, the speech engine comes from the whisper.cpp page on GitHub the same way. Nothing of yours is sent along. Apps and websites that DeskPincer opens for you use the internet as they always do.

## Set up on macOS

The quickest way is a prebuilt release. Download `DeskPincer-<version>-macos-arm64.zip` (for Apple silicon) from the [Releases page](https://github.com/zen-builds/DeskPincer/releases), unzip it and drag DeskPincer.app into Applications. macOS blocks it the first time, because releases are [not notarized by Apple](#macos-security-prompts):

1. Open DeskPincer once and dismiss the warning.
2. Open System Settings, go to Privacy & Security and scroll down to the message about DeskPincer.
3. Click Open Anyway and confirm.

To build it yourself instead, follow the steps below.

You need:

- macOS 14 or later
- Rust and the Xcode command line tools
- One of the [providers](#providers), signed in. For Claude Code, run `claude` once in Terminal

```sh
scripts/bundle.sh
cp -R dist/DeskPincer.app /Applications/
open /Applications/DeskPincer.app
```

Then allow DeskPincer in System Settings › Privacy & Security. It notices by itself, and restarts if it has to:

| Permission       | What for                                             |
| ---------------- | ---------------------------------------------------- |
| Accessibility    | To read windows, click and type                      |
| Screen Recording | To see the screen                                    |
| Microphone       | Only for voice. macOS asks the first time you use it |

DeskPincer [updates itself](#updates). To update a copy you built, quit DeskPincer, delete the old copy in Applications and run the three commands again.

If something is missing, the panel has a button for each page in System Settings. It asks macOS to list DeskPincer before it opens the page.

**DeskPincer is not in the list?** Click + under the list and choose DeskPincer in Applications, or click **Reveal in Finder** in the panel and drag it into the list. If System Settings was already open, quit it and open it again. Keep only one copy of the app: others, such as `dist/DeskPincer.app` from a build or one in the Trash, have the same name and ID and can confuse macOS.

### macOS security prompts

Releases are signed ad hoc, which means without a certificate from Apple, and are not notarized. Doing both properly needs a paid Apple Developer ID, about $99 a year. That is why macOS makes you click Open Anyway.

macOS also ties the Accessibility and Screen Recording permissions to the app's signature. An ad-hoc signature is different in every build, and macOS can leave an old, enabled-looking entry that no longer works. **On the first launch of each new build, DeskPincer resets its own Accessibility and Screen Recording grants**, then asks you to enable them again in Privacy & Security. This covers automatic updates, manual replacements and rebuilds with the same version number. It also runs once when you first install this permission-reset behaviour. Ordinary relaunches and permission-triggered restarts keep your new grants. Other apps' permissions and your microphone grant are untouched. If macOS refuses a reset, DeskPincer reports it so you can remove its entry with the minus button and add it again.

To choose the moment yourself, set [`auto_update`](#settings) to `false`. If you have your own signing certificate, `scripts/bundle.sh` uses it. DeskPincer still resets its two desktop permissions once per new build, including certificate-signed builds.

## Set up on Windows

The quickest way is a prebuilt release. Download `DeskPincer-<version>-windows-x86_64.zip` from the [Releases page](https://github.com/zen-builds/DeskPincer/releases), unzip it and run `deskpincer.exe`. Windows may warn you the first time, because releases are not signed with a certificate it knows: click More info, then Run anyway. Releases before 0.2.1 have no Windows download.

To build it yourself instead, you need:

- Windows 10 version 2004 or later
- Rust
- One of the [providers](#providers), signed in. For Claude Code, run `claude` once in a terminal

```powershell
cargo build --release
.\target\release\deskpincer.exe
```

It sits in the notification area: click the icon to open the panel, right-click it for the menu. There are no permissions to grant, unless you turned off microphone access for desktop apps and want to use voice. Windows keeps DeskPincer away from programs that run as administrator, so it asks you to do those parts.

## Providers

Choose who does the thinking under **Provider** in the icon's menu. The ones that are not installed are greyed out; install one and it becomes available the next time you open the menu. Until you choose, DeskPincer uses the first one in this list that it finds:

| Provider                                                      | Sign in with          | Uses                                                 |
| ------------------------------------------------------------- | --------------------- | ---------------------------------------------------- |
| [Claude Code](https://claude.com/claude-code)                 | `claude`              | Your Claude plan                                     |
| [Codex](https://developers.openai.com/codex)                  | `codex login`         | Your ChatGPT plan                                    |
| [Gemini CLI](https://geminicli.com)                           | `gemini`              | Your Google account or API key                       |
| [GitHub Copilot CLI](https://github.com/features/copilot/cli) | `copilot login`       | Your Copilot plan                                    |
| [OpenCode](https://opencode.ai)                               | `opencode auth login` | Whatever you connected to it, including local models |

**Model** in the same menu lists what the chosen provider offers. Pick one that understands images, because it has to see the screen. Changing the provider or the model starts a new conversation.

DeskPincer starts each provider with its own tools, plugins and MCP servers switched off, so it has only DeskPincer's three. If one reaches for another tool anyway, for example because a new version changed its options, DeskPincer stops it and tells you.

If you correct Claude Code or Codex while it works, it takes that in as it goes. The others have to stop and start again with your message, which takes a moment longer.

**If it seems slow.** The panel says "Thinking" while it waits for the provider, and "Still thinking" after ten seconds without progress. Most steps take a few seconds, but writing a long text or a busy provider can take half a minute or more. Press Esc to stop. For quicker steps, choose a lighter model in the menu or set [`effort`](#settings) to `"low"`.

## Usage and tokens

The line at the bottom of the panel shows how much you have used. Click it for the same numbers with an explanation, and click it again to go back.

| Number                 | What it means                                                                                                                                                                                                  |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Plan used              | How much of your plan's limits is gone, such as the 5-hour and the weekly one. It covers your whole account, so other apps on the same plan count too                                                          |
| Context full           | How much of the model's memory the conversation fills. Shown in the line only if the provider does not report plan limits. It says nothing about your plan                                                      |
| Tokens: task, session  | New input plus output. A task runs from your message until the reply; a session is the conversation, until New Conversation, another provider or model, or a restart                                           |
| Read again from cache  | Only in the explanation. Every step reads the conversation again, mostly from the provider's cache, which usually costs much less than new input                                                               |

DeskPincer shows only what the provider reports, and says so when something is missing:

| Provider                          | Plan limits | Context                          | Tokens |
| --------------------------------- | ----------- | -------------------------------- | ------ |
| Claude Code                       | Yes         | Yes                              | Yes    |
| Codex                             | Yes         | Yes                              | Yes    |
| Gemini CLI, Copilot CLI, OpenCode | No          | If the installed version sends it | No     |

**Low Token Usage** in the icon's menu, or [`low_tokens`](#settings), uses fewer still: low effort, smaller and rarer screenshots, shorter lists and shorter replies. It can miss detail in complex work. Switching it starts a new conversation.

In both modes, the provider sums up a long conversation earlier than it would by itself: at about 160,000 tokens, or 60,000 with low usage. This applies to Claude Code and Codex.

### Measuring token use

Averages of 18 runs for each column: six tasks, three times each, with Claude Code 2.1.358 and Sonnet on a pretend desktop, December 2026.

|                                       | 0.4.1  | 0.5.0         | Low Token Usage |
| ------------------------------------- | ------ | ------------- | --------------- |
| Right results                         | 18/18  | 18/18         | 18/18           |
| New input tokens                      | 6,028  | 2,611 (−57%)  | 1,975 (−67%)    |
| Output tokens                         | 366    | 419 (+14%)    | 367 (0%)        |
| New input and output                  | 6,394  | 3,030 (−53%)  | 2,342 (−63%)    |
| Read again from cache                 | 28,144 | 18,539 (−34%) | 16,712 (−41%)   |
| Tool calls                            | 3.1    | 3.4           | 3.4             |
| Screenshots                           | 2.8    | 1.3           | 0.7             |
| Cost at API prices, *estimated*       | $0.031 | $0.017 (−46%) | $0.013 (−57%)   |

The tokens are what the provider reported and the calls, screenshots and results were counted. Only the cost is an estimate, made by Claude Code. The tasks are short, and real apps and longer work will differ.

To repeat it, which uses real tokens but does not touch your screen:

```sh
cargo build
DESKPINCER_TEST_BRIDGE=$PWD/target/debug/deskpincer DESKPINCER_BENCH_ROUNDS=3 cargo test measure -- --ignored --nocapture
```

`DESKPINCER_TEST_PROVIDER=codex` measures Codex, `DESKPINCER_BENCH_TASK="settings"` runs one task, and `DESKPINCER_BENCH_LOG=file.jsonl` keeps every run. The tasks, and what 0.4.1 sent, are in `src/bench/`. `cargo test bench` compares the size of what is sent without using any tokens.

## Use

|                                              | macOS                                            | Windows                                                  |
| -------------------------------------------- | ------------------------------------------------ | -------------------------------------------------------- |
| Open or hide the panel                       | Control-Option-Space                             | Ctrl+Alt+Space                                           |
| Turn the microphone on or off                | Control-Option-V, or the microphone in the panel | Ctrl+Alt+V, or the microphone in the panel               |
| Send, or start a new line                    | Return, or Shift-Return                          | Enter, or Shift+Enter                                    |
| Stop the work                                | Esc, or Stop                                     | Esc, or Stop                                             |
| Change model, start a new conversation, quit | Menu bar icon                                    | Right-click the tray icon                                |
| See the conversation so far                  | The arrow in the panel. Select text to copy it   | The arrow in the panel. Right-click a message to copy it |

Replies can have headings, lists, code and links. Only web and mail links can be clicked. If a link's text names another address, the real one is shown after it. HTML stays plain text, and pictures are not loaded.

An amber edge around the screen means it has the mouse. You share one pointer, so moving the mouse can knock a click off target, but does not stop the work unless you turn on [`takeover`](#settings).

## Voice

1. On a Mac, run `brew install whisper-cpp`. On Windows there is nothing to install; the next step also downloads the speech engine.
2. Choose a model under **Voice** in the icon's menu:

   | Model               | Download |                                                                   |
   | ------------------- | -------- | ----------------------------------------------------------------- |
   | Whisper Large Turbo | 574 MB   | Very accurate. Recommended on a Mac                               |
   | Whisper Large       | 1.1 GB   | Most accurate, slow                                               |
   | Whisper Small       | 190 MB   | Fastest, but more likely to mishear names. Recommended on Windows |

3. Click the microphone and just talk. It uses the system's default microphone unless you choose another one under **Voice**.

Your words appear as you speak if the computer is quick enough, and a pause of a little over a second sends them. While DeskPincer works, it holds still as soon as you start to speak.

- Say **"stop"** to stop the work.
- Say **"no"** to turn down a question. A yes has to be clicked, because the microphone cannot tell who said it.
- **Everything it hears counts as said to it.** Turn it off for calls, and use headphones when something is playing. It turns itself off after ten minutes without a word.

[Whisper](https://github.com/ggml-org/whisper.cpp) runs on your computer, and only while the microphone is on. Macs run it on the graphics chip. On Windows it runs on the processor, so the large models can lag. If you have a faster build of `whisper-server`, such as one for an NVIDIA card, set [`whisper_path`](#settings) to it. If the engine does not start on Windows, install the [Microsoft Visual C++ Redistributable](https://aka.ms/vs/17/release/vc_redist.x64.exe).

## Safety

These rules are in the app (`src/guard.rs`), not only in the AI's instructions:

- **It asks first** before it clicks things named Send, Delete, Buy, Pay and similar, before Return in a chat app or terminal, and before anything the AI itself marks as hard to undo. No answer counts as no. On Windows it also asks before every click in Settings, and before Enter in File Explorer, search or the Run box, because those can start programs.
- **It stays out of** password fields, password managers, system permission prompts, and privacy and security settings.
- **The AI gets three tools**: `look`, `act` and `point`. It has no shell and cannot change files directly. Codex can still read the instructions of skills you installed for it.

**Dangerously Allow All Actions** in the icon's menu, or **Dangerously allow all…** next to **Allow once** when it asks, turns off the questions, after a warning you have to agree to. DeskPincer then sends, buys, deletes and runs things without asking, so a mistake or a misleading web page can do real harm. It still stays out of everything in the second point above, and Esc still stops it. The panel says so while it is on, with a button to turn it off. It is never saved: it ends when you turn it off, or when DeskPincer quits or restarts, also for an update. You cannot turn it on while the AI is working, so that it cannot do it for you. While DeskPincer waits for your answer to a question, the AI is held still, so then you can.

These rules are a safety net, not a guarantee. They go by the names on screen, so an unlabelled button can slip through, and web pages and emails can contain text written to mislead an AI. Keep an eye on it around money, private messages and anything you cannot undo.

## Settings

| System  | File                                                     |
| ------- | -------------------------------------------------------- |
| macOS   | `~/Library/Application Support/DeskPincer/settings.json` |
| Windows | `%APPDATA%\DeskPincer\settings.json`                     |

The file appears once you choose a provider or model in the menu; you can also create it yourself. Every setting is optional. Quit and reopen to apply changes.

| Setting          | Default            |                                                                                   |
| ---------------- | ------------------ | --------------------------------------------------------------------------------- |
| `provider`       |                    | `"claude"`, `"codex"`, `"gemini"`, `"copilot"` or `"opencode"`. Also in the menu  |
| `model`          | `"sonnet"`         | For Claude Code: `"sonnet"`, `"opus"` or `"haiku"`. Also in the menu              |
| `models`         |                    | For the others, such as `{"codex": "gpt-6-astra"}`. Also in the menu              |
| `effort`         | `"medium"`         | `"low"` is quicker, `"high"` makes fewer mistakes. Claude Code and Codex only     |
| `low_tokens`     | `false`            | `true` uses [fewer tokens](#usage-and-tokens). Also in the menu                   |
| `hotkey`         | `"ctrl+alt+Space"` | Opens or hides the panel                                                          |
| `takeover`       | `false`            | `true` stops the work whenever you move the mouse, click or type                  |
| `auto_update`    | `true`             | `false` stops DeskPincer from [updating itself](#updates)                         |
| `claude_path`    |                    | Where Claude Code is, if DeskPincer cannot find it                                |
| `provider_paths` |                    | The same for the others, such as `{"codex": "/path/to/codex"}`                    |
| `voice_model`    |                    | `"turbo"`, `"large"` or `"small"`. Choose it in the menu, which also downloads it |
| `voice_input`    |                    | The ID of the microphone to use. Choose it in the menu                            |
| `voice_hotkey`   | `"ctrl+alt+KeyV"`  | Turns the microphone on or off                                                    |
| `whisper_path`   |                    | Another `whisper-server` to use for voice                                         |
| `voice_language` | `"auto"`           | A code such as `"en"`, if it guesses your language wrong. Also a little faster    |

If the file has a mistake in it, DeskPincer says so, uses the defaults and keeps a copy in `settings.broken.json`.

To remove everything, delete the app and this folder. Voice models are in its `voice` folder.

## Updates

On macOS, DeskPincer keeps itself up to date from its [GitHub releases](https://github.com/zen-builds/DeskPincer/releases). It looks shortly after it starts and then every six hours, which tells GitHub your IP address but nothing about you or your work. Windows does not have this yet: download the new version, quit DeskPincer and replace the old `deskpincer.exe`.

**Check for Updates** in the icon's menu looks right away, on both systems. On macOS it downloads what it finds, and the menu item then becomes **Restart to Update**. On Windows it opens the download page.

- **Only genuine releases.** Each one is signed, and DeskPincer installs nothing that does not match the public key built into it.
- **Not in your way.** It restarts only while it has nothing to do. If you have a conversation, it waits until the panel has been hidden for half an hour, because a restart forgets the conversation.
- **Never half done.** The new version replaces the old one in a single step. If it does not start, the old one comes back and skips that version.

It needs to be able to change the folder the app is in, which is normally Applications. To turn automatic updates off, set [`auto_update`](#settings) to `false`. You can still check from the menu, and nothing is installed until you choose to restart.

## Known limits

- It works on the visible desktop, so you cannot use the computer for something else meanwhile.
- It sees one display at a time: the one with the front window.
- On macOS, shortcuts such as Command-A assume a US-style keyboard layout.
- Many Windows apps have no classic menu bar, so choosing menu items by name works in fewer of them.

## Sharing it

This is meant for your own use with your own plan. Anthropic does not let developers offer Claude.ai login in their apps or route other people's requests through subscription plans; a product would need API keys. Other providers have rules of their own. See [Claude Code's legal page](https://code.claude.com/docs/en/legal-and-compliance).

## Contributing

Contributions are welcome. The `master` branch is protected, so changes go in through a pull request: fork the repository, make your change on a branch and open a PR. A maintainer has to approve any workflows that run on your first PR. Please report security problems privately through the repository's Security tab rather than in a public issue.

## Code

| File                 | Job                                                                                                                                                                                                                                                                                                           |
| -------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent.rs`           | Starts the provider and exchanges messages with it                                                                                                                                                                                                                                                            |
| `provider.rs`        | The providers, and which are installed                                                                                                                                                                                                                                                                        |
| `wire.rs`, `wire/`   | What to say to each provider, and how to hold it to our tools                                                                                                                                                                                                                                                 |
| `mcp.rs`             | Offers the tools to the provider, and only to the copy it started                                                                                                                                                                                                                                             |
| `desktop.rs`         | The three tools                                                                                                                                                                                                                                                                                               |
| `tree.rs`            | Turns a window into the text list the AI reads                                                                                                                                                                                                                                                                |
| `scene.rs`           | Words that list for the AI, and later only what changed |
| `usage.rs`           | The usage that providers report, and how the panel words it |
| `markdown.rs`        | Reads the Markdown in replies, and lays it out on Windows |
| `voice.rs`           | Turns speech into text                                                                                                                                                                                                                                                                                        |
| `talk.rs`            | What the panel does with the microphone                                                                                                                                                                                                                                                                       |
| `history.rs`         | The conversation so far                                                                                                                                                                                                                                                                                       |
| `guard.rs`           | What needs a yes, and what is refused                                                                                                                                                                                                                                                                         |
| `trust.rs`           | Lets the user switch those questions off, after a warning                                                                                                                                                                                                                                                     |
| `control.rs`         | Stopping, pausing and asking, shared by all the others                                                                                                                                                                                                                                                        |
| `settings.rs`        | The settings file                                                                                                                                                                                                                                                                                             |
| `takeover.rs`        | Decides when your mouse or keyboard takes over                                                                                                                                                                                                                                                                |
| `update.rs`          | Installs new releases                                                                                                                                                                                                                                                                                         |
| `macos/`, `windows/` | The same modules for each system: `apps.rs` (front app, opening things), `ax.rs` (reading windows), `capture.rs` (screenshots), `input.rs` and `hooks.rs` (mouse and keyboard), `mic.rs` (microphone), `process.rs` (finding and starting providers and the speech engine), `ui.rs` (panel, overlay and icon) |

`cargo test` runs the tests. `cargo run -- tool look '{}'` tries a tool from a terminal. This works in debug builds only, and saves its screenshot in the temporary folder.

Desktop actions batch text in short Unicode-safe chunks on both systems, with a stop check before each chunk, Return or Tab. For 1,000 plain-text characters, the deliberate typing pauses total about 0.5 seconds (previously 2 seconds on Windows and 0.76 seconds on macOS). These are pause totals, not end-to-end timings: input delivery, the target app and the provider add their own time.

`wait_for` stops reading the accessibility tree as soon as its text appears. Windows defers child queries until a node is visible, and macOS reuses its accessibility attribute names. Each observation shares one tree-reading time budget across the window and its popups. Actions also reuse the click target already checked by the safety rules, and avoid adding another fixed pause after an explicit readiness wait. `cargo test typing::` and `cargo test tree::` check batching, cancellation, early exits, visibility and password redaction without typing into your apps.

After changing how a provider is started, also run the ignored tests in `agent.rs` against the real program, and check which tools it offers its model. Some providers ignore an option they do not understand, and then have all their own tools.

### Releasing

Raise `version` in `Cargo.toml`, run `cargo build` so that `Cargo.lock` follows, commit, and push a tag with the same number, such as `v0.2.0`. GitHub Actions then builds and signs the macOS and Windows apps, and publishes them together once both have worked.

This needs a signing key, made once with OpenSSL 3 (`brew install openssl@3`; the one that comes with macOS will not do):

```sh
(umask 077; openssl genpkey -algorithm ed25519 -out ~/deskpincer-update-key.pem)
openssl pkey -in ~/deskpincer-update-key.pem -pubout -out scripts/update-public-key.pem
gh secret set UPDATE_SIGNING_KEY --repo zen-builds/DeskPincer < ~/deskpincer-update-key.pem
```

Commit `scripts/update-public-key.pem`. Keep the private key somewhere safe, such as a password manager, and never in the repository. Installed apps trust only this key: if it is lost, they cannot update themselves any more, and if it leaks, someone else could write their updates.

The icons are drawn from `icons/mark.png` with `swift scripts/icon.swift icons`.
