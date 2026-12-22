//! Sound from the microphone, through AVFoundation.

use anyhow::{anyhow, bail, Result};
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2_avf_audio::*;
use std::sync::mpsc::{channel, Receiver};

pub const NOT_ALLOWED: &str = "DeskPincer may not use the microphone. Turn it on in System Settings › Privacy & Security › Microphone.";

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

/// The microphone while it is in use.
pub struct Microphone {
    engine: Retained<AVAudioEngine>,
    input: Retained<AVAudioInputNode>,
    pub sound: Receiver<Vec<f32>>,
    pub rate: usize,
}

impl Microphone {
    pub fn open() -> Result<Self> {
        // AVFoundation raises exceptions where other frameworks return errors.
        objc2::exception::catch(Self::try_open).map_err(|e| anyhow!("The microphone could not be used: {}", e.map(|e| e.to_string()).unwrap_or_default()))?
    }

    fn try_open() -> Result<Self> {
        unsafe {
            let engine = AVAudioEngine::new();
            let input = engine.inputNode();
            let rate = input.outputFormatForBus(0).sampleRate() as usize;
            if rate < 8_000 {
                bail!("No microphone was found. Connect one, or choose it in System Settings › Sound.");
            }
            let (tx, sound) = channel();
            let tap = block2::RcBlock::new(move |buffer: std::ptr::NonNull<AVAudioPCMBuffer>, _: std::ptr::NonNull<AVAudioTime>| {
                let buffer = buffer.as_ref();
                let data = buffer.floatChannelData();
                if !data.is_null() {
                    // The channels of one microphone carry the same sound; the first one is enough.
                    let samples = std::slice::from_raw_parts((*data).as_ptr(), buffer.frameLength() as usize * buffer.stride());
                    let _ = tx.send(samples.iter().step_by(buffer.stride().max(1)).copied().collect());
                }
            });
            input.installTapOnBus_bufferSize_format_block(0, (rate / 10) as u32, None, block2::RcBlock::as_ptr(&tap));
            let mic = Microphone { engine, input, sound, rate };
            mic.engine.prepare();
            mic.engine.startAndReturnError().map_err(|e| anyhow!("The microphone could not be used: {}", e.localizedDescription()))?;
            Ok(mic)
        }
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        unsafe {
            self.input.removeTapOnBus(0);
            self.engine.stop();
        }
    }
}
