//! Sound from the microphone, through WASAPI.

use anyhow::{anyhow, Result};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;
use windows::core::HSTRING;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};

pub const NOT_ALLOWED: &str =
    "DeskPincer may not use the microphone. In Settings › Privacy & security › Microphone, turn on access for desktop apps.";
/// What Whisper listens to. Windows converts whatever the microphone delivers.
const RATE: u32 = 16_000;

/// Windows does not ask for each desktop app. If they are all kept out, `open` finds out.
pub fn allowed() -> Option<bool> {
    Some(true)
}

pub fn request_access(then: impl Fn() + 'static) {
    then()
}

/// A microphone to choose from.
pub struct Input {
    pub id: String,
    pub name: String,
}

/// The microphones that are connected now.
pub fn inputs() -> Vec<Input> {
    unsafe fn list() -> windows::core::Result<Vec<Input>> {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let found = devices.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        Ok((0..found.GetCount()?).filter_map(|n| describe(&found.Item(n).ok()?).ok()).collect())
    }
    unsafe fn describe(device: &IMMDevice) -> windows::core::Result<Input> {
        let name = device.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_Device_FriendlyName)?.to_string();
        let raw = device.GetId()?;
        let id = String::from_utf16_lossy(raw.as_wide());
        CoTaskMemFree(Some(raw.0 as *const _));
        Ok(Input { id, name })
    }
    unsafe { list() }.unwrap_or_default()
}

/// The microphone while it is in use.
pub struct Microphone {
    on: Arc<AtomicBool>,
    pub sound: Receiver<Vec<f32>>,
    pub rate: usize,
}

impl Microphone {
    /// Uses the microphone with this ID or, without one or while it is unplugged, the system's choice.
    pub fn open(input: Option<&str>) -> Result<Self> {
        let input = input.map(HSTRING::from);
        let on = Arc::new(AtomicBool::new(true));
        let (tx, sound) = channel();
        let (opened, result) = channel();
        let still = on.clone();
        std::thread::spawn(move || {
            let stream = match unsafe { start(input.as_ref()) } {
                Ok(s) => s,
                Err(e) => return opened.send(Err(e)).unwrap_or(()),
            };
            let _ = opened.send(Ok(()));
            // Ends with an error when the microphone is unplugged. The listener then opens the next one.
            let _ = unsafe { record(&stream, &still, &tx) };
            let _ = unsafe { stream.0.Stop() };
        });
        match result.recv()? {
            Ok(()) => Ok(Microphone { on, sound, rate: RATE as usize }),
            Err(e) if e.code() == E_ACCESSDENIED => Err(anyhow!(NOT_ALLOWED)),
            Err(e) if e.code().0 as u32 == 0x8007_0490 => Err(anyhow!("No microphone was found. Connect one, or choose it in Settings › System › Sound.")),
            Err(e) => Err(anyhow!("The microphone could not be used: {}", e.message())),
        }
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.on.store(false, SeqCst);
    }
}

unsafe fn start(input: Option<&HSTRING>) -> windows::core::Result<(IAudioClient, IAudioCaptureClient)> {
    let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    if let Some(Ok(stream)) = input.map(|id| stream(&devices.GetDevice(id)?)) {
        return Ok(stream);
    }
    stream(&devices.GetDefaultAudioEndpoint(eCapture, eConsole)?)
}

unsafe fn stream(device: &IMMDevice) -> windows::core::Result<(IAudioClient, IAudioCaptureClient)> {
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: 1,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * 4,
        nBlockAlign: 4,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    // Half a second of room, in units of 100 nanoseconds.
    let room = 5_000_000;
    client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, room, 0, &format, None)?;
    let capture = client.GetService()?;
    client.Start()?;
    Ok((client, capture))
}

unsafe fn record((_, capture): &(IAudioClient, IAudioCaptureClient), on: &AtomicBool, tx: &Sender<Vec<f32>>) -> windows::core::Result<()> {
    while on.load(SeqCst) {
        let mut sound = vec![];
        while capture.GetNextPacketSize()? > 0 {
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
            capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                sound.resize(sound.len() + frames as usize, 0.0);
            } else {
                sound.extend_from_slice(std::slice::from_raw_parts(data as *const f32, frames as usize));
            }
            capture.ReleaseBuffer(frames)?;
        }
        if !sound.is_empty() && tx.send(sound).is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a microphone: cargo test -- --ignored microphones
    #[test]
    #[ignore]
    fn microphones_can_be_chosen() {
        crate::platform::prepare();
        let inputs = inputs();
        assert!(!inputs.is_empty());
        for input in &inputs {
            println!("{} {}", input.name, input.id);
            assert!(!input.name.is_empty());
            assert!(unsafe { start(Some(&HSTRING::from(&input.id))) }.is_ok());
        }
        // One that is gone gives way to the default.
        let mic = Microphone::open(Some("gone")).unwrap();
        assert!(mic.sound.recv_timeout(Duration::from_secs(3)).is_ok());
    }
}
