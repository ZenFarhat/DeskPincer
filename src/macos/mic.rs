//! Sound from the microphone, through AVFoundation.

use anyhow::{anyhow, bail, Result};
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2_avf_audio::*;
use objc2_core_audio::*;
use objc2_foundation::NSString;
use std::ptr::{null, NonNull};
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

/// A microphone to choose from.
pub struct Input {
    pub id: String,
    pub name: String,
}

const SYSTEM: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;

fn address(what: AudioObjectPropertySelector, scope: AudioObjectPropertyScope) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress { mSelector: what, mScope: scope, mElement: kAudioObjectPropertyElementMain }
}

/// How many bytes a property of an audio device takes. 0 if it does not have it.
fn length(of: AudioObjectID, mut what: AudioObjectPropertyAddress) -> u32 {
    let mut size = 0;
    let failed = unsafe { AudioObjectGetPropertyDataSize(of, NonNull::from(&mut what), 0, null(), NonNull::from(&mut size)) };
    if failed == 0 { size } else { 0 }
}

/// Fills `into`, and returns how many bytes of it were used.
fn read<T>(of: AudioObjectID, mut what: AudioObjectPropertyAddress, into: &mut [T]) -> Option<usize> {
    let mut size = size_of_val(into) as u32;
    let failed = unsafe { AudioObjectGetPropertyData(of, NonNull::from(&mut what), 0, null(), NonNull::from(&mut size), NonNull::from(into).cast()) };
    (failed == 0).then_some(size as usize)
}

fn text(of: AudioObjectID, what: AudioObjectPropertySelector) -> Option<String> {
    let mut found = [std::ptr::null_mut::<NSString>()];
    read(of, address(what, kAudioObjectPropertyScopeGlobal), &mut found)?;
    // A CFString is an NSString, and this one is ours to release.
    unsafe { Retained::from_raw(found[0]) }.map(|s| s.to_string())
}

/// The connected microphones, with the numbers they have until they are unplugged.
fn devices() -> Vec<(AudioObjectID, Input)> {
    let all = address(kAudioHardwarePropertyDevices, kAudioObjectPropertyScopeGlobal);
    let mut ids = vec![0; length(SYSTEM, all) as usize / size_of::<AudioObjectID>()];
    let used = read(SYSTEM, all, &mut ids).unwrap_or(0);
    ids.truncate(used / size_of::<AudioObjectID>());
    ids.into_iter()
        .filter(|&d| {
            let mut hidden = [0u32];
            read(d, address(kAudioDevicePropertyIsHidden, kAudioObjectPropertyScopeGlobal), &mut hidden);
            hidden[0] == 0 && length(d, address(kAudioDevicePropertyStreams, kAudioObjectPropertyScopeInput)) > 0
        })
        .filter_map(|d| Some((d, Input { id: text(d, kAudioDevicePropertyDeviceUID)?, name: text(d, kAudioObjectPropertyName)? })))
        // AVFoundation makes this one for itself while we listen.
        .filter(|(_, i)| !i.id.starts_with("CADefaultDeviceAggregate"))
        .collect()
}

/// The microphones that are connected now.
pub fn inputs() -> Vec<Input> {
    devices().into_iter().map(|(_, i)| i).collect()
}

/// The microphone while it is in use.
pub struct Microphone {
    engine: Retained<AVAudioEngine>,
    input: Retained<AVAudioInputNode>,
    pub sound: Receiver<Vec<f32>>,
    pub rate: usize,
}

impl Microphone {
    /// Uses the microphone with this ID or, without one or while it is unplugged, the system's choice.
    pub fn open(input: Option<&str>) -> Result<Self> {
        let chosen = input.and_then(|id| devices().into_iter().find(|(_, i)| i.id == id));
        if let Some(Ok(mic)) = chosen.map(|(device, _)| Self::open_device(Some(device))) {
            return Ok(mic);
        }
        Self::open_device(None)
    }

    fn open_device(device: Option<AudioObjectID>) -> Result<Self> {
        // AVFoundation raises exceptions where other frameworks return errors.
        objc2::exception::catch(|| Self::try_open(device)).map_err(|e| anyhow!("The microphone could not be used: {}", e.map(|e| e.to_string()).unwrap_or_default()))?
    }

    fn try_open(device: Option<AudioObjectID>) -> Result<Self> {
        unsafe {
            let engine = AVAudioEngine::new();
            let input = engine.inputNode();
            // The node keeps the default microphone's format on its output, so ask for the new one's own.
            let format = match device {
                Some(d) => {
                    input.AUAudioUnit().setDeviceID_error(d).map_err(|e| anyhow!("{}", e.localizedDescription()))?;
                    Some(input.inputFormatForBus(0))
                }
                None => None,
            };
            let rate = format.as_ref().map_or_else(|| input.outputFormatForBus(0).sampleRate(), |f| f.sampleRate()) as usize;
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
            input.installTapOnBus_bufferSize_format_block(0, (rate / 10) as u32, format.as_deref(), block2::RcBlock::as_ptr(&tap));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Needs a microphone and leave to use it: cargo test -- --ignored microphones
    #[test]
    #[ignore]
    fn microphones_can_be_chosen() {
        let inputs = devices();
        assert!(!inputs.is_empty());
        for (device, input) in &inputs {
            println!("{} {}", input.name, input.id);
            let mic = Microphone::open_device(Some(*device)).unwrap();
            assert_eq!(unsafe { mic.input.AUAudioUnit().deviceID() }, *device);
            assert!(mic.sound.recv_timeout(Duration::from_secs(3)).is_ok());
        }
        // One that is gone gives way to the default.
        let mic = Microphone::open(Some("gone")).unwrap();
        assert!(mic.sound.recv_timeout(Duration::from_secs(3)).is_ok());
    }
}
