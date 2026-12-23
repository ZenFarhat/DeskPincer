//! Speaking instead of typing: listens to the microphone and turns speech into text with Whisper.
//!
//! Everything runs on this computer. The work is done by `whisper-server` from whisper.cpp, which runs only
//! while the microphone is on. Sound is kept in memory and goes nowhere else.

use crate::mic::Microphone;
use crate::process::{self, Helper};
use crate::settings::Settings;
use anyhow::{bail, Context, Result};
use std::collections::VecDeque;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Something to download once.
pub struct Download {
    pub url: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

pub struct Model {
    pub id: &'static str,
    title: &'static str,
    file: &'static str,
    from: Download,
}

pub const MODELS: [Model; 3] = [
    Model {
        id: "turbo",
        title: "Whisper Large Turbo (very accurate, 574 MB)",
        file: "ggml-large-v3-turbo-q5_0.bin",
        from: Download {
            url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin",
            bytes: 574_041_195,
            sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        },
    },
    Model {
        id: "large",
        title: "Whisper Large (most accurate, slow, 1.1 GB)",
        file: "ggml-large-v3-q5_0.bin",
        from: Download {
            url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-q5_0.bin",
            bytes: 1_081_140_203,
            sha256: "d75795ecff3f83b5faa89d1900604ad8c780abd5739fae406de19f23ecd98ad1",
        },
    },
    Model {
        id: "small",
        title: "Whisper Small (fastest, 190 MB)",
        file: "ggml-small-q5_1.bin",
        from: Download {
            url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin",
            bytes: 190_085_487,
            sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
        },
    },
];
/// Macs run Whisper on the graphics chip. On Windows it runs on the processor, where the large models lag.
const RECOMMENDED: &str = if cfg!(windows) { "small" } else { "turbo" };

/// The microphone turns itself off after this long without a word, in case it is forgotten.
const FORGOTTEN: Duration = Duration::from_secs(600);
/// How often the words so far are written out while the user speaks.
const REFRESH: Duration = Duration::from_millis(600);

/// Frames per second in which loudness is judged.
const FRAMES: usize = 20;
/// Loudness that speech reaches and a quiet room does not (full scale is 1).
const AUDIBLE: f64 = 0.005;
/// Frames of speech before it counts, so that a click or a cough does not.
const ONSET: u32 = 4;
/// Frames of quiet that end a message: long enough to breathe or think for a moment.
const PAUSE: u32 = 24;
/// Frames kept from before the speech was noticed, or its first sound would be missing.
const LEAD: usize = 10;
/// Longest message, in frames.
const LONGEST: usize = 60 * FRAMES;

/// The download in progress, so that quitting can end it.
static DOWNLOAD: Mutex<Option<Child>> = Mutex::new(None);

pub fn model(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.id == id)
}

fn size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// The folder for everything voice needs.
pub fn folder() -> Result<PathBuf> {
    let dir = Settings::folder()?.join("voice");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Fetches a file, going on from where an earlier try ended. `progress` gets percentages.
pub fn fetch(from: &Download, to: &Path, progress: &impl Fn(u64)) -> Result<()> {
    let part = to.with_extension("part");
    if size(&part) < from.bytes {
        let child = process::curl()
            .args(["-sfL", "--retry", "3", "--connect-timeout", "20", "-C", "-", "-o"])
            .arg(&part)
            .arg(from.url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        *DOWNLOAD.lock().unwrap() = Some(child);
        let status = loop {
            match DOWNLOAD.lock().unwrap().as_mut() {
                Some(c) => {
                    if let Some(status) = c.try_wait()? {
                        break status;
                    }
                }
                None => bail!("The download was cancelled."),
            }
            progress(size(&part) * 100 / from.bytes);
            std::thread::sleep(Duration::from_millis(300));
        };
        *DOWNLOAD.lock().unwrap() = None;
        if !status.success() {
            bail!("The download for voice did not work. Check the internet connection and choose the model again to go on.");
        }
    }
    progress(100);
    if process::sha256(&part)? != from.sha256 {
        let _ = std::fs::remove_file(&part);
        bail!("The download for voice arrived damaged. Choose the model again to download it once more.");
    }
    Ok(std::fs::rename(part, to)?)
}

impl Model {
    pub fn title(&self) -> String {
        if self.id == RECOMMENDED { format!("{} – recommended", self.title) } else { self.title.into() }
    }

    fn path(&self) -> Result<PathBuf> {
        Ok(folder()?.join(self.file))
    }

    pub fn installed(&self) -> bool {
        self.path().is_ok_and(|p| size(&p) == self.from.bytes)
    }

    pub fn download(&self, progress: impl Fn(u64)) -> Result<()> {
        fetch(&self.from, &self.path()?, &progress)
    }
}

pub fn shut_down() {
    if let Some(mut c) = DOWNLOAD.lock().unwrap().take() {
        let _ = c.kill();
    }
}

/// Finds the messages in a stream of sound.
struct Ear {
    /// Samples per frame.
    frame: usize,
    /// Samples that do not fill a frame yet.
    rest: Vec<f32>,
    /// Loudness of the last few seconds. The quietest moment in it is the room itself.
    recent: VecDeque<f64>,
    /// The message so far or, before it starts, the last moments.
    sound: Vec<f32>,
    speaking: bool,
    loud: u32,
    quiet: u32,
}

#[derive(Debug, PartialEq)]
enum Cue {
    Started,
    Ended(Vec<f32>),
}

impl Ear {
    fn new(rate: usize) -> Self {
        Ear { frame: rate / FRAMES, rest: vec![], recent: VecDeque::new(), sound: vec![], speaking: false, loud: 0, quiet: 0 }
    }

    fn hear(&mut self, samples: &[f32]) -> Vec<Cue> {
        self.rest.extend_from_slice(samples);
        let rest = std::mem::take(&mut self.rest);
        let mut frames = rest.chunks_exact(self.frame);
        let cues = frames.by_ref().filter_map(|f| self.judge(f)).collect();
        self.rest = frames.remainder().to_vec();
        cues
    }

    fn judge(&mut self, frame: &[f32]) -> Option<Cue> {
        let level = (frame.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / frame.len() as f64).sqrt();
        self.recent.push_back(level);
        if self.recent.len() > 4 * FRAMES {
            self.recent.pop_front();
        }
        let room = self.recent.iter().copied().fold(f64::MAX, f64::min);
        let needed = (room * 3.0).clamp(AUDIBLE, 0.06);
        self.sound.extend_from_slice(frame);
        if self.speaking {
            // Words trail off, so going on takes less than starting.
            self.quiet = if level > needed * 0.6 { 0 } else { self.quiet + 1 };
            if self.quiet < PAUSE && self.sound.len() < LONGEST * self.frame {
                return None;
            }
            self.speaking = false;
            self.loud = 0;
            return Some(Cue::Ended(std::mem::take(&mut self.sound)));
        }
        self.loud = if level > needed { self.loud + 1 } else { self.loud.saturating_sub(1) };
        if self.loud >= ONSET {
            self.speaking = true;
            self.quiet = 0;
            return Some(Cue::Started);
        }
        let extra = self.sound.len().saturating_sub(LEAD * self.frame);
        self.sound.drain(..extra);
        None
    }
}

/// A running `whisper-server`, which keeps the model loaded.
struct Whisper {
    _server: Helper,
    port: u16,
    language: String,
}

impl Whisper {
    fn start(engine: &Path, model: &Path, language: &str) -> Result<Self> {
        // Taken and given back at once; whisper-server cannot choose a free port itself.
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let port_text = port.to_string();
        let args = ["--host", "127.0.0.1", "--port", &port_text, "--language", language, "--suppress-nst", "--no-timestamps", "--model"];
        // It would use four threads. On the processor, one for each real core is much quicker; more than that is not.
        let cores = std::thread::available_parallelism().map_or(4, |n| (n.get() / 2).max(4)).to_string();
        let threads: &[&str] = if cfg!(windows) { &["--threads", &cores] } else { &[] };
        let mut server = Helper::start(engine, threads.iter().chain(&args).map(|a| a.as_ref()).chain([model.as_os_str()])).context("The speech engine could not be started")?;
        let end = Instant::now() + Duration::from_secs(30);
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            if Instant::now() > end || !server.running() {
                bail!("The speech engine did not start. {}", process::WHISPER_HELP);
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        let whisper = Whisper { _server: server, port, language: language.into() };
        Ok(whisper)
    }

    /// `hint` holds names that are likely to come up. Returns nothing if there are no words.
    fn read(&self, sound: &[f32], rate: usize, hint: &str) -> Result<Option<String>> {
        let mut curl = process::curl()
            .args(["-sf", "--noproxy", "*", "--max-time", "60", "-F", "file=@-;filename=speech.wav"])
            .args(["--form-string", "response_format=text", "--form-string", &format!("language={}", self.language)])
            .args(["--form-string", &format!("prompt={hint}")])
            .arg(format!("http://127.0.0.1:{}/inference", self.port))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        // Curl reads all of it before it answers, so this cannot block both sides.
        curl.stdin.take().unwrap().write_all(&wav(sound, rate))?;
        let out = curl.wait_with_output()?;
        if !out.status.success() {
            bail!("The speech engine stopped working. Click the microphone to start it again.");
        }
        Ok(words(&String::from_utf8_lossy(&out.stdout)))
    }
}

fn wav(sound: &[f32], rate: usize) -> Vec<u8> {
    let length = sound.len() as u32 * 2;
    let mut w = Vec::with_capacity(44 + length as usize);
    w.extend(b"RIFF");
    w.extend((36 + length).to_le_bytes());
    w.extend(b"WAVEfmt ");
    w.extend(16u32.to_le_bytes());
    // Uncompressed, one channel.
    w.extend([1, 0, 1, 0]);
    w.extend((rate as u32).to_le_bytes());
    w.extend((rate as u32 * 2).to_le_bytes());
    // Two bytes per sample, 16 bits.
    w.extend([2, 0, 16, 0]);
    w.extend(b"data");
    w.extend(length.to_le_bytes());
    w.extend(sound.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()));
    w
}

fn bare(text: &str) -> String {
    let words: Vec<String> = text.split_whitespace().map(|w| w.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()).collect();
    words.into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Tidies up what Whisper wrote, and drops what it makes up when it hears only noise.
fn words(text: &str) -> Option<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    // Such as [BLANK_AUDIO] or (wind blowing).
    let aside = text.starts_with(['[', '(', '*']) && text.ends_with([']', ')', '*']);
    let made_up = matches!(bare(&text).as_str(), "" | "you" | "thank you" | "thanks for watching" | "thank you for watching" | "bye");
    (!aside && !made_up).then_some(text)
}

/// Whether this means "stop working" and nothing else.
pub fn means_stop(text: &str) -> bool {
    matches!(bare(text).as_str(), "stop" | "stop stop" | "stop it" | "stop that" | "stop now" | "please stop" | "no stop" | "wait" | "wait stop" | "hold on" | "cancel" | "cancel that")
}

/// Whether this turns down an open question. A yes has to be clicked: anyone in the room,
/// or a video, can say yes.
pub fn means_no(text: &str) -> bool {
    means_stop(text) || matches!(bare(text).as_str(), "no" | "no no" | "nope" | "dont" | "dont allow" | "no dont" | "no thanks" | "dont do that")
}

pub enum Heard {
    /// The microphone is on.
    Ready,
    /// The user began to speak.
    Started,
    /// The words so far.
    Partly(String),
    /// A whole message, or nothing if it was only noise.
    Said(Option<String>),
    /// The microphone went off by itself.
    Ended(String),
}

/// Listens until dropped.
pub struct Listener(Arc<AtomicBool>);

impl Listener {
    /// `tell` runs on the listener's own thread.
    pub fn start(engine: PathBuf, model: &'static Model, language: String, input: Option<String>, hint: impl Fn() -> String + Send + 'static, tell: impl Fn(Heard) + Send + 'static) -> Self {
        let on = Arc::new(AtomicBool::new(true));
        let still = on.clone();
        std::thread::spawn(move || {
            if let Err(e) = listen(&still, &engine, model, &language, input.as_deref(), hint, &tell) {
                tell(Heard::Ended(e.to_string()));
            }
        });
        Listener(on)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.0.store(false, SeqCst);
    }
}

fn listen(on: &AtomicBool, engine: &Path, model: &Model, language: &str, input: Option<&str>, hint: impl Fn() -> String, tell: &impl Fn(Heard)) -> Result<()> {
    let mut mic = Microphone::open(input)?;
    let mut ear = Ear::new(mic.rate);
    // What is said while the model loads waits in the channel.
    let whisper = Whisper::start(engine, &model.path()?, language)?;
    tell(Heard::Ready);
    let mut last_sound = Instant::now();
    let mut last_words = Instant::now();
    let mut last_read = Instant::now();
    // The latest text, and how many samples it covers.
    let mut draft: (usize, Option<String>) = (0, None);
    let mut slow = false;
    while on.load(SeqCst) {
        let mut samples = match mic.sound.recv_timeout(Duration::from_millis(100)) {
            Ok(s) => s,
            Err(why) => {
                if why == std::sync::mpsc::RecvTimeoutError::Disconnected {
                    std::thread::sleep(Duration::from_millis(100));
                }
                // Plugging in headphones ends the stream. Start over with whatever is there now.
                if last_sound.elapsed() > Duration::from_secs(2) {
                    mic = Microphone::open(input)?;
                    if ear.speaking {
                        tell(Heard::Said(None));
                    }
                    ear = Ear::new(mic.rate);
                    last_sound = Instant::now();
                }
                continue;
            }
        };
        last_sound = Instant::now();
        samples.extend(mic.sound.try_iter().flatten());
        for cue in ear.hear(&samples) {
            match cue {
                Cue::Started => {
                    draft = (0, None);
                    last_read = Instant::now();
                    tell(Heard::Started);
                }
                Cue::Ended(sound) => {
                    // The pause itself has no words, so a draft from after the last one is already complete.
                    let spoken = sound.len().saturating_sub(PAUSE as usize * ear.frame);
                    let text = if draft.0 > spoken { draft.1.take() } else { whisper.read(&sound, mic.rate, &hint())? };
                    if text.is_some() {
                        last_words = Instant::now();
                    }
                    tell(Heard::Said(text));
                }
            }
        }
        // Once quiet, one draft is enough; before that, keep the words coming if the computer is quick enough.
        let covered = draft.0 > ear.sound.len().saturating_sub(ear.quiet as usize * ear.frame);
        if ear.speaking && !covered && (ear.quiet > 4 || (!slow && last_read.elapsed() > REFRESH)) {
            let begun = Instant::now();
            draft = (ear.sound.len(), whisper.read(&ear.sound, mic.rate, &hint())?);
            last_read = Instant::now();
            slow = begun.elapsed() > Duration::from_millis(1200);
            if let (Some(text), true) = (&draft.1, on.load(SeqCst)) {
                tell(Heard::Partly(text.clone()));
            }
        }
        if last_words.elapsed() > FORGOTTEN && !ear.speaking {
            bail!("The microphone was turned off after ten minutes without a word.");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: usize = 16_000;

    fn noise(seconds: f64, level: f32) -> Vec<f32> {
        (0..(seconds * RATE as f64) as usize).map(|i| if i % 7 < 3 { level } else { -level }).collect()
    }

    #[test]
    fn a_pause_ends_a_message_and_a_breath_does_not() {
        let mut ear = Ear::new(RATE);
        assert!(ear.hear(&noise(2.0, 0.001)).is_empty());
        assert_eq!(ear.hear(&noise(1.0, 0.05)), [Cue::Started]);
        assert!(ear.hear(&noise(0.6, 0.001)).is_empty());
        assert!(ear.hear(&noise(1.0, 0.05)).is_empty());
        let cues = ear.hear(&noise(2.0, 0.001));
        let [Cue::Ended(sound)] = &cues[..] else { panic!("{} cues", cues.len()) };
        // Both parts, the breath, the pause and a little from before.
        let seconds = sound.len() as f64 / RATE as f64;
        assert!((3.9..4.4).contains(&seconds), "{seconds}");
    }

    #[test]
    fn clicks_and_steady_noise_are_not_speech() {
        let mut ear = Ear::new(RATE);
        assert!(ear.hear(&noise(1.0, 0.001)).is_empty());
        assert!(ear.hear(&noise(0.1, 0.3)).is_empty());
        assert!(ear.hear(&noise(1.0, 0.001)).is_empty());
        // A fan, from the start.
        let mut ear = Ear::new(RATE);
        assert!(ear.hear(&noise(10.0, 0.02)).is_empty());
    }

    #[test]
    fn made_up_words_are_dropped() {
        for t in ["", " [BLANK_AUDIO]\n", "(wind blowing)", "Thank you.", "you"] {
            assert_eq!(words(t), None, "{t}");
        }
        assert_eq!(words(" Open\n Lightroom. \n").as_deref(), Some("Open Lightroom."));
    }

    #[test]
    fn short_commands() {
        assert!(means_stop("Stop!") && means_stop("Wait, stop.") && !means_stop("Stop the timer in Clock"));
        assert!(means_no("No.") && means_no("Don’t!") && means_no("stop") && !means_no("No, the other one") && !means_no("Yes"));
    }

    /// Needs a model and a 16 kHz recording: VOICE_MODEL=… VOICE_WAV=… cargo test -- --ignored speech
    #[test]
    #[ignore]
    fn speech_becomes_text() {
        let path = |name| PathBuf::from(std::env::var(name).unwrap());
        let whisper = Whisper::start(&process::find_whisper(&Settings::default()).unwrap(), &path("VOICE_MODEL"), "auto").unwrap();
        let file = std::fs::read(path("VOICE_WAV")).unwrap();
        let mut sound = noise(1.0, 0.0005);
        sound.extend(file[44..].chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0));
        sound.extend(noise(2.0, 0.0005));
        let mut texts = vec![];
        let mut ear = Ear::new(RATE);
        for part in sound.chunks(RATE / 10) {
            for cue in ear.hear(part) {
                if let Cue::Ended(sound) = cue {
                    let start = Instant::now();
                    let text = whisper.read(&sound, RATE, "DeskPincer, Claude, Lightroom.").unwrap();
                    println!("{} ms: {text:?}", start.elapsed().as_millis());
                    texts.extend(text);
                }
            }
        }
        assert!(texts.concat().contains("Lightroom"));
        let port = whisper.port;
        drop(whisper);
        std::thread::sleep(Duration::from_millis(500));
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "the server must end with us");
    }
}
