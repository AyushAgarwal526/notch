//! Reads and controls the app that owns Windows' media session, on its own thread.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Win32::Foundation::{E_FAIL, ERROR_TIMEOUT};
use windows::Foundation::TypedEventHandler;
use windows::Media::MediaPlaybackAutoRepeatMode as Repeat;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::IRandomAccessStreamReference;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IStream};
use windows::Win32::System::WinRT::{
    CreateStreamOverRandomAccessStream, RO_INIT_MULTITHREADED, RoInitialize,
};
use windows_core::{Interface, Result, RuntimeType};
use windows_future::IAsyncOperation;

use crate::apps;

/// Side of the decoded cover, in pixels.
pub const ART: u32 = 96;
/// WinRT times count 100 ns ticks.
pub const SECOND: i64 = 10_000_000;
/// Titles come from web pages too, and one with a million letters would take seconds to draw.
const MAX_TEXT: usize = 300;
/// Covers larger than this, in pixels per side and in bytes, are not worth the memory.
const MAX_COVER: u32 = 8192;
const MAX_COVER_BYTES: u64 = 32 << 20;
/// Streams without an end report absurd lengths.
const MAX_LENGTH: i64 = 100 * 3600 * SECOND;
/// How long to wait for the playing app, which may have stopped responding.
const PATIENCE: Duration = Duration::from_secs(5);

pub struct Art {
    pub pixels: Vec<u8>,
    pub accent: [f32; 3],
    /// Two colours of the cover, for the glass.
    pub glow: [[f32; 3]; 2],
}

/// An app that Windows can control.
#[derive(Clone)]
pub struct Player {
    /// Its id, such as "Spotify.exe".
    pub app: String,
    pub icon: Option<Arc<Vec<u8>>>,
}

#[derive(Clone, Default)]
pub struct Media {
    /// All open players, and which of them the rest is about.
    pub players: Vec<Player>,
    pub current: usize,
    pub active: bool,
    /// Id of the app, such as "Spotify.exe".
    pub app: String,
    pub title: String,
    pub artist: String,
    pub art: Option<Arc<Art>>,
    pub playing: bool,
    pub can_toggle: bool,
    pub can_prev: bool,
    pub can_next: bool,
    pub can_seek: bool,
    pub can_shuffle: bool,
    pub can_repeat: bool,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub start: i64,
    pub length: i64,
    /// Position when the app last reported it, at time `stamp`.
    pub position: i64,
    pub stamp: i64,
    pub rate: f64,
}

impl Media {
    /// Apps report their position only now and then, so extrapolate from the last report.
    pub fn position_at(&self, now: i64) -> i64 {
        let run = if self.playing {
            ((now - self.stamp).max(0) as f64 * self.rate) as i64
        } else {
            0
        };
        self.position.saturating_add(run).clamp(0, self.length.max(0))
    }
}

pub enum Cmd {
    /// Windows moved on to another player.
    CurrentChanged,
    PlayersChanged,
    /// Shows and controls another one of the `players`.
    Pick(usize),
    /// Follow the position, or stop. Only the open player shows it, and some apps report it often.
    Watch(bool),
    TrackChanged,
    PlaybackChanged,
    TimelineChanged,
    Toggle,
    Next,
    Prev,
    Seek(i64),
    Shuffle,
    Repeat,
}

pub static MEDIA: Mutex<Option<Media>> = Mutex::new(None);

pub fn now() -> i64 {
    let since = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
    since.as_nanos() as i64 / 100 + 11_644_473_600 * SECOND
}

/// `changed` is called whenever `MEDIA` holds something new.
pub fn spawn(changed: fn()) -> Sender<Cmd> {
    let (tx, rx) = channel();
    let events = tx.clone();
    std::thread::spawn(move || run(rx, events, changed));
    tx
}

fn run(rx: Receiver<Cmd>, tx: Sender<Cmd>, changed: fn()) {
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    // Right after logon the media service may not be up yet.
    let manager = loop {
        match Manager::RequestAsync().and_then(wait) {
            Ok(manager) => break manager,
            Err(_) => std::thread::sleep(Duration::from_secs(3)),
        }
    };
    let events = tx.clone();
    let _ = manager.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
        let _ = events.send(Cmd::CurrentChanged);
        Ok(())
    }));
    let events = tx.clone();
    let _ = manager.SessionsChanged(&TypedEventHandler::new(move |_, _| {
        let _ = events.send(Cmd::PlayersChanged);
        Ok(())
    }));
    let _ = tx.send(Cmd::CurrentChanged);

    let mut media = Media::default();
    let mut current: Option<(Session, [i64; 2])> = None;
    let mut watching = false;
    let mut timeline = 0;
    let mut icons: HashMap<String, Arc<Vec<u8>>> = HashMap::new();
    // The player chosen by hand, until Windows itself moves on to another one.
    let mut picked: Option<String> = None;
    while let Ok(cmd) = rx.recv() {
        if let Cmd::CurrentChanged | Cmd::PlayersChanged | Cmd::Pick(_) = cmd {
            match cmd {
                Cmd::CurrentChanged => picked = None,
                Cmd::Pick(i) => picked = media.players.get(i).map(|p| p.app.clone()),
                _ => {}
            }
            if let Some((old, tokens)) = current.take() {
                let _ = old.RemoveMediaPropertiesChanged(tokens[0]);
                let _ = old.RemovePlaybackInfoChanged(tokens[1]);
                watch(&old, &tx, &mut timeline, false);
            }
            media = Media::default();
            let mut sessions: Vec<Session> = Vec::new();
            for session in manager.GetSessions().into_iter().flatten() {
                let app = id(&session);
                if media.players.iter().all(|p| p.app != app) {
                    let icon = icons.get(&app).cloned().or_else(|| apps::icon(&app).map(Arc::new));
                    if let Some(icon) = &icon {
                        icons.insert(app.clone(), icon.clone());
                    }
                    media.players.push(Player { app, icon });
                    sessions.push(session);
                }
            }
            let at = |app: &String| media.players.iter().position(|p| p.app == *app);
            let session = match picked.as_ref().and_then(at) {
                Some(i) => Ok(sessions[i].clone()),
                None => manager.GetCurrentSession(),
            };
            if let Ok(session) = session {
                media.active = true;
                media.app = id(&session);
                media.current = at(&media.app).unwrap_or(0);
                let tokens = subscribe(&session, &tx);
                watch(&session, &tx, &mut timeline, watching);
                let _ = read_track(&session, &mut media);
                let _ = read_playback(&session, &mut media);
                let _ = read_timeline(&session, &mut media);
                current = Some((session, tokens));
            }
        } else if let Cmd::Watch(on) = cmd {
            watching = on;
            if let Some((session, _)) = &current {
                watch(session, &tx, &mut timeline, on);
            }
            if on {
                let _ = tx.send(Cmd::TimelineChanged);
            }
            continue;
        } else if let Some((session, _)) = &current {
            // The app reports the outcome through its own change events.
            let _ = match cmd {
                Cmd::TrackChanged => read_track(session, &mut media),
                Cmd::PlaybackChanged => read_playback(session, &mut media),
                // Windows can turn seeking on without a playback event, so check the controls here too.
                Cmd::TimelineChanged => read_timeline(session, &mut media)
                    .and_then(|_| read_playback(session, &mut media)),
                Cmd::Toggle => session.TryTogglePlayPauseAsync().map(drop),
                Cmd::Next => session.TrySkipNextAsync().map(drop),
                Cmd::Prev => session.TrySkipPreviousAsync().map(drop),
                Cmd::Seek(at) => session
                    .TryChangePlaybackPositionAsync(media.start.saturating_add(at))
                    .map(drop),
                Cmd::Shuffle => session.TryChangeShuffleActiveAsync(!media.shuffle).map(drop),
                Cmd::Repeat => session.TryChangeAutoRepeatModeAsync(after(media.repeat)).map(drop),
                Cmd::CurrentChanged | Cmd::PlayersChanged | Cmd::Pick(_) | Cmd::Watch(_) => Ok(()),
            };
        }
        if !matches!(cmd, Cmd::Toggle | Cmd::Next | Cmd::Prev | Cmd::Seek(_) | Cmd::Shuffle | Cmd::Repeat) {
            *MEDIA.lock().unwrap() = Some(media.clone());
            changed();
        }
    }
}

/// Waits for an answer, but not forever: this thread also carries the clicks.
fn wait<T: RuntimeType + 'static>(operation: IAsyncOperation<T>) -> Result<T> {
    let (tx, rx) = channel();
    operation.when(move |_| {
        let _ = tx.send(());
    })?;
    match rx.recv_timeout(PATIENCE) {
        Ok(()) => operation.GetResults(),
        Err(_) => Err(ERROR_TIMEOUT.to_hresult().into()),
    }
}

/// One line of reasonable length.
fn tidy(text: &str) -> String {
    text.chars().take(MAX_TEXT).map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn id(session: &Session) -> String {
    session.SourceAppUserModelId().unwrap_or_default().to_string_lossy()
}

/// Off, then the whole list, then this track.
fn after(mode: Repeat) -> Repeat {
    match mode {
        Repeat::None => Repeat::List,
        Repeat::List => Repeat::Track,
        _ => Repeat::None,
    }
}

fn subscribe(session: &Session, tx: &Sender<Cmd>) -> [i64; 2] {
    let (a, b) = (tx.clone(), tx.clone());
    [
        session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
            let _ = a.send(Cmd::TrackChanged);
            Ok(())
        })),
        session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            let _ = b.send(Cmd::PlaybackChanged);
            Ok(())
        })),
    ]
    .map(|token| token.unwrap_or_default())
}

/// Starts or stops following the position. `token` is the running subscription, or 0.
fn watch(session: &Session, tx: &Sender<Cmd>, token: &mut i64, on: bool) {
    if *token != 0 {
        let _ = session.RemoveTimelinePropertiesChanged(*token);
        *token = 0;
    }
    if on {
        let tx = tx.clone();
        let changed = TypedEventHandler::new(move |_, _| {
            let _ = tx.send(Cmd::TimelineChanged);
            Ok(())
        });
        *token = session.TimelinePropertiesChanged(&changed).unwrap_or_default();
    }
}

fn read_track(session: &Session, media: &mut Media) -> Result<()> {
    let track = wait(session.TryGetMediaPropertiesAsync()?)?;
    media.title = tidy(&track.Title()?.to_string_lossy());
    media.artist = tidy(&track.Artist()?.to_string_lossy());
    media.art = track
        .Thumbnail()
        .and_then(|thumb| decode(&thumb))
        .ok()
        .map(Arc::new);
    Ok(())
}

fn read_playback(session: &Session, media: &mut Media) -> Result<()> {
    let info = session.GetPlaybackInfo()?;
    let playing = info.PlaybackStatus()? == Status::Playing;
    if playing != media.playing {
        // Rebase, or time spent paused would count as played.
        let now = now();
        media.position = media.position_at(now);
        media.stamp = now;
        media.playing = playing;
    }
    media.rate = info.PlaybackRate().and_then(|r| r.Value()).unwrap_or(1.0);
    let can = info.Controls()?;
    media.can_toggle = can.IsPlayPauseToggleEnabled()? || can.IsPlayEnabled()? || can.IsPauseEnabled()?;
    media.can_prev = can.IsPreviousEnabled()?;
    media.can_next = can.IsNextEnabled()?;
    media.can_seek = can.IsPlaybackPositionEnabled()?;
    media.can_shuffle = can.IsShuffleEnabled()?;
    media.can_repeat = can.IsRepeatEnabled()?;
    media.shuffle = info.IsShuffleActive().and_then(|s| s.Value()).unwrap_or(false);
    media.repeat = info.AutoRepeatMode().and_then(|r| r.Value()).unwrap_or(Repeat::None);
    Ok(())
}

fn read_timeline(session: &Session, media: &mut Media) -> Result<()> {
    let line = session.GetTimelineProperties()?;
    media.start = line.StartTime()?.duration;
    let length = line.EndTime()?.duration.saturating_sub(media.start);
    media.length = if length > MAX_LENGTH { 0 } else { length };
    media.position = line.Position()?.duration.saturating_sub(media.start);
    let (stamp, now) = (line.LastUpdatedTime()?.universal_time, now());
    // Some apps never fill the timestamp in.
    media.stamp = if stamp > now - 86_400 * SECOND { stamp } else { now };
    Ok(())
}

fn decode(thumb: &IRandomAccessStreamReference) -> Result<Art> {
    let stream = wait(thumb.OpenReadAsync()?)?;
    if stream.Size()? > MAX_COVER_BYTES {
        return Err(E_FAIL.into());
    }
    let pixels = unsafe {
        let stream: IStream = CreateStreamOverRandomAccessStream(&stream)?;
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let frame = wic
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?
            .GetFrame(0)?;
        square(&wic, &frame.cast()?, ART)?
    };
    let (accent, glow) = colors(&pixels);
    Ok(Art { pixels, accent, glow })
}

/// Centre-crops an image to a square and scales it to `to` pixels, as premultiplied BGRA.
pub fn square(wic: &IWICImagingFactory, image: &IWICBitmapSource, to: u32) -> Result<Vec<u8>> {
    let mut pixels = vec![0; (to * to * 4) as usize];
    unsafe {
        let (mut w, mut h) = (0, 0);
        image.GetSize(&mut w, &mut h)?;
        if w > MAX_COVER || h > MAX_COVER {
            return Err(E_FAIL.into());
        }
        let side = w.min(h) as i32;
        let area = WICRect { X: (w as i32 - side) / 2, Y: (h as i32 - side) / 2, Width: side, Height: side };
        let crop = wic.CreateBitmapClipper()?;
        crop.Initialize(image, &area)?;
        let scaled = wic.CreateBitmapScaler()?;
        scaled.Initialize(&crop, to, to, WICBitmapInterpolationModeFant)?;
        let out = wic.CreateFormatConverter()?;
        out.Initialize(
            &scaled,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        out.CopyPixels(std::ptr::null(), to * 4, &mut pixels)?;
    }
    Ok(pixels)
}

/// For covers without colour, or no cover at all: pale ice.
pub const PLAIN: ([f32; 3], [[f32; 3]; 2]) = ([0.92; 3], [[0.55, 0.68, 0.85], [0.75, 0.80, 0.88]]);

/// The cover's most prominent hue, brightened until it reads well on black, and its two main hues.
pub fn colors(bgra: &[u8]) -> ([f32; 3], [[f32; 3]; 2]) {
    // Weighted colour sum per hue bucket; averaging all hues together would give mud.
    let mut hues = [[0f32; 4]; 12];
    for p in bgra.chunks_exact(4) {
        let [b, g, r] = [p[0], p[1], p[2]].map(|c| c as f32 / 255.0);
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let spread = max - min;
        if spread < 0.12 {
            continue;
        }
        let hue = if max == r {
            (g - b) / spread + 6.0
        } else if max == g {
            (b - r) / spread + 2.0
        } else {
            (r - g) / spread + 4.0
        };
        let bucket = &mut hues[(hue * 2.0) as usize % 12];
        for (sum, c) in bucket.iter_mut().zip([r, g, b, 1.0]) {
            *sum += c * spread;
        }
    }
    hues.sort_by(|a, b| b[3].total_cmp(&a[3]));
    let [best, second, ..] = hues;
    // Under roughly 1% colourful pixels, call the cover grey.
    if best[3] < bgra.len() as f32 / 4.0 * 0.004 {
        return PLAIN;
    }
    let vivid = |[r, g, b, _]: [f32; 4]| [r, g, b].map(|c| c / r.max(g).max(b));
    let mut rgb = vivid(best);
    let [r, g, b] = rgb;
    let other = if second[3] > best[3] * 0.15 {
        vivid(second)
    } else {
        // A one-colour cover: lean towards a neighbouring hue.
        [r * 0.65 + b * 0.35, g * 0.65 + r * 0.35, b * 0.65 + g * 0.35]
    };
    let glow = [rgb, other];
    let luma = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
    let lift = ((0.55 - luma) / (1.0 - luma)).max(0.0);
    rgb.iter_mut().for_each(|c| *c += (1.0 - *c) * lift);
    (rgb, glow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_runs_only_while_playing_and_stays_in_the_track() {
        let mut m = Media {
            playing: true,
            rate: 1.0,
            position: 10 * SECOND,
            length: 60 * SECOND,
            stamp: 0,
            ..Default::default()
        };
        assert_eq!(m.position_at(5 * SECOND), 15 * SECOND);
        assert_eq!(m.position_at(500 * SECOND), 60 * SECOND);
        m.playing = false;
        assert_eq!(m.position_at(5 * SECOND), 10 * SECOND);
        m.length = 0;
        assert_eq!(m.position_at(5 * SECOND), 0);
    }

    #[test]
    fn texts_from_the_web_are_kept_short_and_on_one_line() {
        assert_eq!(tidy("One\r\nTwo"), "One  Two");
        assert_eq!(tidy(&"é".repeat(1_000_000)).chars().count(), MAX_TEXT);
    }

    #[test]
    fn accent_picks_the_main_hue_and_is_readable_on_black() {
        let grey = [90, 90, 90, 255].repeat(100);
        assert_eq!(colors(&grey), PLAIN);
        // Mostly dark blue with some red.
        let mut cover = [120, 20, 10, 255].repeat(80);
        cover.extend([20, 20, 160, 255].repeat(20));
        let ([r, g, b], glow) = colors(&cover);
        assert!(glow[0][2] == 1.0 && glow[1][0] == 1.0, "blue first, then red");
        assert!(b > r && b > g);
        assert!(0.2126 * r + 0.7152 * g + 0.0722 * b > 0.5);
    }
}
