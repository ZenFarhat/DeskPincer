//! Speaking instead of typing: records the microphone and turns it into text with Whisper.
//!
//! Everything runs on this Mac. The work is done by `whisper-cli` from whisper.cpp, started for one
//! recording at a time, and the recording is deleted as soon as it has been read.

use crate::settings::Settings;
use anyhow::{anyhow, bail, Context, Result};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::AnyThread;
use objc2_avf_audio::*;
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::Duration;

pub struct Model {
    pub id: &'static str,
    pub title: &'static str,
    file: &'static str,
    bytes: u64,
    sha256: &'static str,
}

pub const MODELS: [Model; 3] = [
    Model {
        id: "turbo",
        title: "Whisper Large Turbo (recommended, 574 MB)",
        file: "ggml-large-v3-turbo-q5_0.bin",
        bytes: 574_041_195,
        sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
    },
    Model {
        id: "large",
        title: "Whisper Large (most accurate, slower, 1.1 GB)",
        file: "ggml-large-v3-q5_0.bin",
        bytes: 1_081_140_203,
        sha256: "d75795ecff3f83b5faa89d1900604ad8c780abd5739fae406de19f23ecd98ad1",
    },
    Model {
        id: "small",
        title: "Whisper Small (fastest, 190 MB)",
        file: "ggml-small-q5_1.bin",
        bytes: 190_085_487,
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
    },
];
const SOURCE: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";
/// Longest recording, in seconds, in case the microphone is forgotten.
const LONGEST: f64 = 300.0;
/// Loudness that a moment of speech reaches and a quiet room does not (full scale is 1).
const AUDIBLE: f64 = 0.003;

/// The download in progress, so that quitting can end it.
static DOWNLOAD: Mutex<Option<Child>> = Mutex::new(None);

pub fn model(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.id == id)
}

fn size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

impl Model {
    fn path(&self) -> Result<PathBuf> {
        Ok(Settings::folder()?.join("voice").join(self.file))
    }

    pub fn installed(&self) -> bool {
        self.path().is_ok_and(|p| size(&p) == self.bytes)
    }

    /// Downloads the model, going on from where an earlier try ended. `progress` gets percentages.
    pub fn download(&self, progress: impl Fn(u64)) -> Result<()> {
        let path = self.path()?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let part = path.with_extension("part");
        if size(&part) < self.bytes {
            let child = Command::new("/usr/bin/curl")
                .args(["-sfL", "--retry", "3", "--connect-timeout", "20", "-C", "-", "-o"])
                .arg(&part)
                .arg(format!("{SOURCE}/{}", self.file))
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
                progress(size(&part) * 100 / self.bytes);
                std::thread::sleep(Duration::from_millis(300));
            };
            *DOWNLOAD.lock().unwrap() = None;
            if !status.success() {
                bail!("The voice model could not be downloaded. Check the internet connection and choose it again to go on.");
            }
        }
        progress(100);
        let sum = Command::new("/usr/bin/shasum").args(["-a", "256"]).arg(&part).output()?;
        if !String::from_utf8_lossy(&sum.stdout).starts_with(self.sha256) {
            let _ = std::fs::remove_file(&part);
            bail!("The voice model arrived damaged. Choose it again to download it once more.");
        }
        Ok(std::fs::rename(part, path)?)
    }
}

pub fn shut_down() {
    if let Some(mut c) = DOWNLOAD.lock().unwrap().take() {
        let _ = c.kill();
    }
}

pub fn engine() -> Result<PathBuf> {
    ["/opt/homebrew/bin/whisper-cli", "/usr/local/bin/whisper-cli"]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.exists())
        .ok_or_else(|| anyhow!("Voice needs whisper.cpp. Run “brew install whisper-cpp” in Terminal, then try again."))
}

/// Whether the microphone may be used, or `None` if the user was never asked.
pub fn allowed() -> Option<bool> {
    match unsafe { AVAudioApplication::sharedInstance().recordPermission() } {
        AVAudioApplicationRecordPermission::Granted => Some(true),
        AVAudioApplicationRecordPermission::Denied => Some(false),
        _ => None,
    }
}

/// Shows the system's question. `then` runs on some other thread.
pub fn request_access(then: impl Fn() + 'static) {
    let done = block2::RcBlock::new(move |_: Bool| then());
    unsafe { AVAudioApplication::requestRecordPermissionWithCompletionHandler(&done) };
}

/// A sound file that is deleted when nothing needs it any more.
pub struct Sound(PathBuf);

impl Drop for Sound {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub struct Recording {
    recorder: Retained<AVAudioRecorder>,
    sound: Option<Sound>,
}

impl Recording {
    pub fn start() -> Result<Self> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!("deskcaptain-voice-{}-{}.wav", std::process::id(), COUNT.fetch_add(1, SeqCst));
        let sound = Sound(std::env::temp_dir().join(name));
        let recorder = Self::recorder(&sound.0)?;
        if !unsafe { recorder.recordForDuration(LONGEST) } {
            bail!("The microphone could not be used. Is one connected?");
        }
        Ok(Recording { recorder, sound: Some(sound) })
    }

    fn recorder(file: &Path) -> Result<Retained<AVAudioRecorder>> {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
        // What Whisper listens to: 16 kHz, one channel, 16 bits.
        let settings: [(Option<&NSString>, Retained<NSNumber>); 5] = unsafe {
            [
                (AVFormatIDKey, NSNumber::new_u32(u32::from_be_bytes(*b"lpcm"))),
                (AVSampleRateKey, NSNumber::new_f64(16_000.0)),
                (AVNumberOfChannelsKey, NSNumber::new_i32(1)),
                (AVLinearPCMBitDepthKey, NSNumber::new_i32(16)),
                (AVLinearPCMIsFloatKey, NSNumber::new_bool(false)),
            ]
        };
        let keys: Vec<&NSString> = settings.iter().filter_map(|(k, _)| *k).collect();
        let values: Vec<&AnyObject> = settings.iter().map(|(_, v)| v.as_ref()).collect();
        let settings = NSDictionary::from_slices(&keys, &values);
        unsafe { AVAudioRecorder::initWithURL_settings_error(AVAudioRecorder::alloc(), &url, &settings) }
            .map_err(|e| anyhow!("The microphone could not be used: {}", e.localizedDescription()))
    }

    pub fn finish(mut self) -> Sound {
        unsafe { self.recorder.stop() };
        self.sound.take().unwrap()
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        unsafe { self.recorder.stop() };
    }
}

/// The loudest twentieth of a second in a 16-bit, 16 kHz, one-channel WAV file.
fn loudest(wav: &[u8]) -> f64 {
    let mut at = 12;
    while let Some(head) = wav.get(at..at + 8) {
        let length = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
        let body = &wav[at + 8..];
        if &head[..4] == b"data" {
            let samples: Vec<f64> = body[..length.min(body.len())].chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]]) as f64 / 32768.0).collect();
            return samples.chunks(800).map(|c| (c.iter().map(|s| s * s).sum::<f64>() / c.len() as f64).sqrt()).fold(0.0, f64::max);
        }
        // Chunks are padded to an even length.
        at += 8 + length + length % 2;
    }
    0.0
}

/// Turns a recording into text. `hint` holds names that are likely to come up.
pub fn transcribe(sound: &Sound, model: &Model, language: &str, hint: &str) -> Result<String> {
    read(&engine()?, &sound.0, &model.path()?, language, hint)
}

fn read(engine: &Path, wav: &Path, model: &Path, language: &str, hint: &str) -> Result<String> {
    // Whisper makes up words when there are none to hear.
    if loudest(&std::fs::read(wav)?) < AUDIBLE {
        bail!("I did not hear anything. Check which microphone is chosen in System Settings › Sound.");
    }
    let out = Command::new(engine)
        .arg("-m")
        .arg(model)
        .arg("-f")
        .arg(wav)
        .args(["-l", language, "--prompt", hint, "--no-timestamps", "--no-prints", "--suppress-nst"])
        .stdin(Stdio::null())
        .output()
        .context("whisper.cpp could not be started")?;
    if !out.status.success() {
        let errors = String::from_utf8_lossy(&out.stderr).into_owned();
        bail!("whisper.cpp could not read the recording: {}", errors.trim().lines().last().unwrap_or("no details given"));
    }
    let text = String::from_utf8_lossy(&out.stdout).split_whitespace().collect::<Vec<_>>().join(" ");
    // Such as [BLANK_AUDIO] or (wind blowing).
    if text.is_empty() || (text.starts_with(['[', '(']) && text.ends_with([']', ')'])) {
        bail!("I did not catch any words. Please try again.");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(samples: &[i16]) -> Vec<u8> {
        let mut w = b"RIFF\0\0\0\0WAVEFLLR\x03\0\0\0abc\0data".to_vec();
        w.extend((samples.len() as u32 * 2).to_le_bytes());
        w.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
        w
    }

    #[test]
    fn silence_is_told_from_speech() {
        assert!(loudest(&wav(&[20; 16_000])) < AUDIBLE);
        let mut spoken = vec![0; 16_000];
        spoken[4_000..5_600].fill(3_000);
        assert!(loudest(&wav(&spoken)) > AUDIBLE);
        assert_eq!(loudest(b"RIFF"), 0.0);
    }

    /// Sets the recorder up without recording anything.
    #[test]
    fn the_recording_format_is_accepted() {
        let sound = Sound(std::env::temp_dir().join(format!("deskcaptain-format-{}.wav", std::process::id())));
        if let Err(e) = Recording::recorder(&sound.0) {
            panic!("{e}");
        }
    }

    /// Needs a model and a recording: VOICE_MODEL=… VOICE_WAV=… cargo test -- --ignored speech
    #[test]
    #[ignore]
    fn speech_becomes_text() {
        let path = |name| PathBuf::from(std::env::var(name).unwrap());
        let start = std::time::Instant::now();
        let text = read(&engine().unwrap(), &path("VOICE_WAV"), &path("VOICE_MODEL"), "auto", "DeskCaptain, Lightroom").unwrap();
        println!("{} ms: {text}", start.elapsed().as_millis());
        assert!(text.to_lowercase().contains("lightroom"));
    }
}
