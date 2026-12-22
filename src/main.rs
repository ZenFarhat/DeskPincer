mod agent;
mod ax;
mod capture;
mod control;
mod desktop;
mod guard;
mod input;
mod mcp;
mod settings;
mod takeover;
mod ui;

use control::{Control, Event};
use std::sync::Arc;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("mcp-bridge") => mcp::bridge(args.get(2).map(String::as_str).unwrap_or("")),
        // For debugging: run one tool from a terminal, e.g. `deskcaptain tool look '{}'`.
        // There is nobody to ask here, so anything that needs a yes is refused.
        // Debug builds only: in the real app, other programs could use this to borrow its permissions.
        #[cfg(debug_assertions)]
        Some("tool") => {
            let ctl = Arc::new_cyclic(|me: &std::sync::Weak<Control>| {
                let me = me.clone();
                Control::new(move |e| {
                    if let Event::Confirm(q) = e {
                        eprintln!("would ask: {q}");
                        let me = me.clone();
                        std::thread::spawn(move || me.upgrade().map(|c| c.answer(false)));
                    }
                })
            });
            let desk = desktop::Desktop::new(ctl);
            for call in args[2..].chunks(2) {
                let input = serde_json::from_str(call.get(1).map(String::as_str).unwrap_or("{}"))?;
                let start = std::time::Instant::now();
                let out = desk.call(&call[0], input);
                for (i, part) in out["content"].as_array().into_iter().flatten().enumerate() {
                    if let Some(t) = part["text"].as_str() {
                        println!("{t}");
                    } else if let Some(data) = part["data"].as_str() {
                        use base64::Engine;
                        let file = std::env::temp_dir().join(format!("deskcaptain-look-{i}.jpg"));
                        std::fs::write(&file, base64::engine::general_purpose::STANDARD.decode(data)?)?;
                        println!("image: {}", file.display());
                    }
                }
                println!("({} ms, error: {})\n", start.elapsed().as_millis(), out["isError"] == true);
            }
            Ok(())
        }
        _ => app(),
    }
}

fn app() -> anyhow::Result<()> {
    use global_hotkey::{hotkey::HotKey, GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
    use std::sync::Mutex;

    let settings = Arc::new(Mutex::new(settings::Settings::load()));
    let ctl = Arc::new(Control::new(ui::post));
    let socket = mcp::socket_path();
    if mcp::already_running(&socket) {
        eprintln!("DeskCaptain is already running. Look for it in the menu bar.");
        return Ok(());
    }
    let agent = agent::Agent::new(ctl.clone(), settings.clone(), socket.clone());
    let desk = Arc::new(desktop::Desktop::new(ctl.clone()));
    mcp::serve(&socket, desk, agent.claude_pid.clone())?;

    let stopper = agent.clone();
    takeover::watch(ctl.clone(), move |why| stopper.stop(why));

    // Must stay alive for as long as the app runs.
    let hotkeys = GlobalHotKeyManager::new()?;
    let wanted = settings.lock().unwrap().hotkey.clone();
    let registered = wanted.parse::<HotKey>().map_err(|e| e.to_string()).and_then(|k| hotkeys.register(k).map_err(|e| e.to_string()));
    GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| {
        if e.state == HotKeyState::Pressed {
            ui::toggle();
        }
    }));
    let note = registered.err().map(|e| format!("The shortcut {wanted} is not available ({e}). Open DeskCaptain from the menu bar instead."));
    ui::run(agent, ctl, settings, note);
    Ok(())
}
