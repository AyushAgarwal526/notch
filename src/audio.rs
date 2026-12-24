//! System and app volume, and the live bars computed from whatever the speakers are playing.
//! Subscribing to volume or device changes, or just holding a stopped stream, wakes the process for
//! every other app's audio activity (50 times a second on one laptop). So the caller asks for the
//! volume when it matters, and the stream exists only while something plays. Once a stream has been
//! opened, Windows keeps some of those wakeups coming until the process exits.

use windows::Win32::Media::Audio::Endpoints::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows_core::{Interface, Result};

use crate::apps;

pub const BARS: usize = 8;
/// Windows resamples to this for us; the bars need nothing above 8 kHz.
const RATE: f32 = 16_000.0;

pub struct Devices(IMMDeviceEnumerator);

impl Devices {
    pub fn new() -> Result<Self> {
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER).map(Self) }
    }

    /// Id of the default output device, if there is one.
    pub fn current(&self) -> Option<String> {
        unsafe { id(&self.0.GetDefaultAudioEndpoint(eRender, eConsole).ok()?).ok() }
    }

    pub fn open(&self) -> Result<Audio> {
        unsafe {
            let device = self.0.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let mut audio = Audio {
                id: id(&device)?,
                volume: device.Activate(CLSCTX_ALL, None)?,
                device,
                capture: None,
                broken: false,
                bank: Bank::new(),
                system: Volume::default(),
                own: None,
            };
            audio.refresh();
            Ok(audio)
        }
    }
}

unsafe fn id(device: &IMMDevice) -> Result<String> {
    unsafe {
        let raw = device.GetId()?;
        let id = String::from_utf16_lossy(raw.as_wide());
        CoTaskMemFree(Some(raw.as_ptr().cast()));
        Ok(id)
    }
}

pub struct Audio {
    pub id: String,
    device: IMMDevice,
    volume: IAudioEndpointVolume,
    capture: Option<(IAudioClient, IAudioCaptureClient)>,
    /// The stream failed, for example because the device's format changed. Open the device again.
    pub broken: bool,
    bank: Bank,
    pub system: Volume,
    /// The playing app's own volume, once `find_own` found it.
    pub own: Option<Own>,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub struct Volume {
    pub level: f32,
    pub muted: bool,
}

/// An app's volume, as in Windows' volume mixer. Browsers can have several sessions.
pub struct Own {
    sessions: Vec<ISimpleAudioVolume>,
    pub volume: Volume,
}

impl Audio {
    pub fn refresh(&mut self) {
        unsafe {
            let v = &mut self.system;
            v.level = self.volume.GetMasterVolumeLevelScalar().unwrap_or(v.level);
            v.muted = self.volume.GetMute().map_or(v.muted, |m| m.as_bool());
            if let Some(Own { sessions, volume }) = &mut self.own {
                volume.level = sessions[0].GetMasterVolume().unwrap_or(volume.level);
                volume.muted = sessions[0].GetMute().map_or(volume.muted, |m| m.as_bool());
            }
        }
    }

    /// Looks for the volume of the app with this process name. It has one once it made a sound.
    pub fn find_own(&mut self, process: &str) {
        let sessions = unsafe { sessions_of(&self.device, process) }.unwrap_or_default();
        self.own = (!sessions.is_empty()).then(|| Own { sessions, volume: Volume::default() });
        self.refresh();
    }

    /// Sets the app's volume if `own`, and otherwise the system's.
    pub fn set(&mut self, own: bool, to: Volume) {
        unsafe {
            if !own {
                self.system = to;
                let _ = self.volume.SetMasterVolumeLevelScalar(to.level, std::ptr::null());
                let _ = self.volume.SetMute(to.muted, std::ptr::null());
            } else if let Some(own) = &mut self.own {
                own.volume = to;
                for session in &own.sessions {
                    let _ = session.SetMasterVolume(to.level, std::ptr::null());
                    let _ = session.SetMute(to.muted, std::ptr::null());
                }
            }
        }
    }

    pub fn listen(&mut self, on: bool) {
        if !on {
            self.capture = None;
        } else if self.capture.is_none() {
            self.capture = open_loopback(&self.device).ok();
            self.broken = self.capture.is_none();
        }
    }

    /// Reads the sound played since the last call and moves the bars.
    pub fn update_bars(&mut self, bars: &mut [f32; BARS]) {
        if let Some((_, capture)) = &self.capture {
            self.broken |= drain(capture, &mut self.bank).is_err();
        }
        self.bank.settle(bars);
    }
}

unsafe fn sessions_of(device: &IMMDevice, process: &str) -> Result<Vec<ISimpleAudioVolume>> {
    unsafe {
        let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
        let all = manager.GetSessionEnumerator()?;
        let mut found = Vec::new();
        for i in 0..all.GetCount()? {
            let session: IAudioSessionControl2 = all.GetSession(i)?.cast()?;
            if session.GetProcessId().is_ok_and(|id| apps::process(id) == process) {
                found.push(session.cast()?);
            }
        }
        Ok(found)
    }
}

fn open_loopback(device: &IMMDevice) -> Result<(IAudioClient, IAudioCaptureClient)> {
    let format = WAVEFORMATEX {
        wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
        nChannels: 1,
        nSamplesPerSec: RATE as u32,
        nAvgBytesPerSec: RATE as u32 * 4,
        nBlockAlign: 4,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?;
        let capture = client.GetService()?;
        client.Start()?;
        Ok((client, capture))
    }
}

fn drain(capture: &IAudioCaptureClient, bank: &mut Bank) -> Result<()> {
    unsafe {
        while capture.GetNextPacketSize()? > 0 {
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
            capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 == 0 && !data.is_null() {
                bank.feed(std::slice::from_raw_parts(data as *const f32, frames as usize));
            }
            capture.ReleaseBuffer(frames)?;
        }
    }
    Ok(())
}

/// One band-pass filter per bar.
#[derive(Clone, Copy, Default)]
struct Band {
    gain: f32,
    a1: f32,
    a2: f32,
    y1: f32,
    y2: f32,
    /// Loudest output since the bars last moved.
    heard: f32,
    /// Slowly fading maximum, so quiet tracks and weak bands still move their bar.
    peak: f32,
}

struct Bank {
    bands: [Band; BARS],
    x1: f32,
    x2: f32,
}

fn centre(bar: usize) -> f32 {
    60.0 * 100f32.powf(bar as f32 / (BARS - 1) as f32)
}

impl Bank {
    fn new() -> Self {
        let bands = std::array::from_fn(|i| {
            let w = std::f32::consts::TAU * centre(i) / RATE;
            let alpha = w.sin() / (2.0 * 1.3);
            Band {
                gain: alpha / (1.0 + alpha),
                a1: -2.0 * w.cos() / (1.0 + alpha),
                a2: (1.0 - alpha) / (1.0 + alpha),
                ..Default::default()
            }
        });
        Self { bands, x1: 0.0, x2: 0.0 }
    }

    fn feed(&mut self, samples: &[f32]) {
        for &x in samples {
            let dx = x - self.x2;
            for b in &mut self.bands {
                let y = b.gain * dx - b.a1 * b.y1 - b.a2 * b.y2;
                b.y2 = b.y1;
                b.y1 = y;
                b.heard = b.heard.max(y.abs());
            }
            self.x2 = self.x1;
            self.x1 = x;
        }
    }

    fn settle(&mut self, bars: &mut [f32; BARS]) {
        for (b, bar) in self.bands.iter_mut().zip(bars) {
            b.peak = (b.peak * 0.996).max(b.heard).max(0.0003);
            let target = (b.heard / b.peak).powf(1.4);
            *bar += (target - *bar) * if target > *bar { 0.65 } else { 0.28 };
            if *bar < 0.004 {
                *bar = 0.0;
            }
            b.heard = 0.0;
            // Fading filters otherwise sink into denormals, which are very slow to compute.
            if b.y1.abs() < 1e-12 {
                (b.y1, b.y2) = (0.0, 0.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_moves_its_own_band_and_silence_drops_the_bars() {
        let mut bank = Bank::new();
        let tone: Vec<f32> = (0..1600)
            .map(|i| (std::f32::consts::TAU * centre(4) * i as f32 / RATE).sin() * 0.5)
            .collect();
        bank.feed(&tone);
        let loudest = (0..BARS)
            .max_by(|&a, &b| bank.bands[a].heard.total_cmp(&bank.bands[b].heard))
            .unwrap();
        assert_eq!(loudest, 4);

        let mut bars = [0.0; BARS];
        bank.settle(&mut bars);
        assert!(bars[4] > 0.5);
        for _ in 0..60 {
            bank.settle(&mut bars);
        }
        assert_eq!(bars, [0.0; BARS]);
    }
}
