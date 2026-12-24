#![windows_subsystem = "windows"]
//! A media notch at the top centre of the main screen.
//! One loop drives everything and sleeps without a timeout whenever nothing on screen can change.

mod apps;
mod audio;
mod glass;
mod media;
mod render;
mod settings;

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Power::{POWERBROADCAST_SETTING, RegisterPowerSettingNotification};
use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCSTR, PCWSTR, Result, w};

use audio::{Audio, BARS, Devices};
use glass::Glass;
use media::{Cmd, MEDIA, Media};
use render::{Hit, Renderer, View, mix};
use settings::Settings;

const CLASS: PCWSTR = w!("NotchMediaPlayer");

// Our own messages. Everything from other threads or the system arrives as one of these.
const MEDIA_CHANGED: u32 = WM_APP;
const SCREEN_CHANGED: u32 = WM_APP + 1;
const DISPLAY_POWER: u32 = WM_APP + 2;
const FULLSCREEN: u32 = WM_APP + 3;
const APPBAR: u32 = WM_APP + 4;
const TURN_ON: u32 = WM_APP + 5;
const TRAY: u32 = WM_APP + 6;
const MOUSE_LEAVE: u32 = 0x02A3; // WM_MOUSELEAVE

// Timers.
const OPEN: usize = 1;
const CLOSE: usize = 2;
const REST: usize = 3;
/// Keeps things moving while the menu runs its own message loop.
const MENU: usize = 4;

/// How long the medium notch stays after a song starts or the pointer leaves, in milliseconds.
const SHOW_FOR: u32 = 10_000;
/// The same once playback stops. Apps also report a short pause between tracks.
const STOPPED_FOR: u32 = 1_500;

/// How often the open player's clock, seek bar and volume are brought up to date.
const PROGRESS: Duration = Duration::from_millis(250);
/// How often to look for a new output device while playing or open.
const DEVICE_CHECK: Duration = Duration::from_secs(2);
/// Just under two system clock ticks, which wakes us about 32 times a second.
const FRAME: Duration = Duration::from_millis(28);

static WINDOW: AtomicIsize = AtomicIsize::new(0);

fn post(msg: u32, value: usize) {
    let hwnd = HWND(WINDOW.load(Ordering::Relaxed) as _);
    let _ = unsafe { PostMessageW(Some(hwnd), msg, WPARAM(value), LPARAM(0)) };
}

/// Critically damped, so it can change direction midway without a jump.
struct Spring {
    x: f32,
    v: f32,
    to: f32,
}

impl Spring {
    fn at(x: f32) -> Self {
        Self { x, v: 0.0, to: x }
    }

    fn moving(&self) -> bool {
        self.x != self.to
    }

    fn step(&mut self, dt: f32) {
        // Closing is quicker than opening.
        let speed = if self.to > self.x { 22.0 } else { 30.0 };
        let gap = self.x - self.to;
        let push = (self.v + speed * gap) * dt;
        let fade = (-speed * dt).exp();
        self.x = self.to + (gap + push) * fade;
        self.v = (self.v - speed * push) * fade;
        if (self.x - self.to).abs() < 0.002 && self.v.abs() < 0.05 {
            (self.x, self.v) = (self.to, 0.0);
        }
    }
}

/// How strongly an opening notch drags its bottom edge down.
const PULL: f32 = 1.1;

/// The hanging bottom edge: a loose spring that swings a little after each move.
#[derive(Default)]
struct Droplet {
    x: f32,
    v: f32,
}

impl Droplet {
    fn moving(&self) -> bool {
        self.x != 0.0 || self.v != 0.0
    }

    /// `pull` is how far the notch's own movement drags the edge down.
    fn step(&mut self, pull: f32, dt: f32) {
        self.v += (600.0 * (pull - self.x) - 17.0 * self.v) * dt;
        self.x += self.v * dt;
        if pull < 0.1 && self.x.abs() < 0.15 && self.v.abs() < 4.0 {
            *self = Self::default();
        }
    }
}

struct App {
    hwnd: HWND,
    settings: Settings,
    glass: Glass,
    renderer: Renderer,
    screen: RECT,
    width: i32,
    media: Media,
    player: Sender<Cmd>,
    devices: Devices,
    audio: Option<Audio>,
    bars: [f32; BARS],
    show: Spring,
    open: Spring,
    /// What it opens to: 0 the shortcuts, 1 the player.
    full: Spring,
    sag: Droplet,
    /// Seconds the glass has flowed, and how fast it flows now, 0 to 1.
    flowed: f32,
    flow: f32,
    stepped: Instant,
    sampled: Instant,
    drawn: Instant,
    checked: Instant,
    /// More than the bars changed since the last frame.
    dirty: bool,
    inside: bool,
    hot: Option<Hit>,
    down: Option<Hit>,
    /// Where the seek knob is held, from 0 to 1.
    seek: f32,
    /// While the notch is dragged: how far the pointer is from its place, in pixels.
    grab: Option<i32>,
    /// Whether the bars were listening on the last step.
    was_live: bool,
    menu_open: bool,
    /// Sent by Windows when the taskbar restarts and has forgotten us.
    taskbar_created: u32,
    display_on: bool,
    fullscreen: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn main() -> Result<()> {
    unsafe {
        if let Ok(running) = FindWindowW(CLASS, None) {
            // Starting it again is a way to turn a disabled notch back on.
            return PostMessageW(Some(running), TURN_ON, WPARAM(0), LPARAM(0));
        }
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;

        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        });
        let _queue = glass::start_queue()?;
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS,
            w!("Notch"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )?;
        WINDOW.store(hwnd.0 as isize, Ordering::Relaxed);

        dark_menus();
        let settings = Settings::load();
        let show = if settings.pinned { 1.0 } else { 0.0 };
        let (screen, scale) = main_screen();
        let mut app = App {
            hwnd,
            settings,
            glass: Glass::new()?,
            renderer: Renderer::new(scale)?,
            screen,
            width: 0,
            media: Media::default(),
            player: media::spawn(|| post(MEDIA_CHANGED, 0)),
            devices: Devices::new()?,
            audio: None,
            bars: [0.0; BARS],
            show: Spring::at(show),
            open: Spring::at(0.0),
            full: Spring::at(0.0),
            sag: Droplet::default(),
            flowed: 0.0,
            flow: 0.0,
            stepped: Instant::now(),
            sampled: Instant::now(),
            drawn: Instant::now(),
            checked: Instant::now(),
            dirty: true,
            inside: false,
            hot: None,
            down: None,
            seek: 0.0,
            grab: None,
            was_live: false,
            menu_open: false,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            display_on: true,
            // Windows only reports changes, so ask once whether we start behind one.
            fullscreen: SHQueryUserNotificationState()
                .is_ok_and(|s| [QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_PRESENTATION_MODE].contains(&s)),
        };
        app.update_glass();
        app.color_glass();
        app.show_windows();
        if !app.settings.enabled {
            tray_icon(hwnd, NIM_ADD);
        }
        APP.set(Some(app));

        watch_fullscreen(hwnd, ABM_NEW);
        let _ = RegisterPowerSettingNotification(
            HANDLE(hwnd.0),
            &GUID_CONSOLE_DISPLAY_STATE,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        );

        loop {
            if !pump() {
                return Ok(());
            }
            match APP.with_borrow_mut(|app| app.as_mut().map_or(Wait::Idle, App::tick)) {
                Wait::NextFrame => {
                    // The glass is sent off by a message; it must make the same frame as the rest.
                    if !pump() {
                        return Ok(());
                    }
                    let _ = DwmFlush();
                }
                Wait::For(ms) => {
                    MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                }
                Wait::Idle => {
                    MsgWaitForMultipleObjectsEx(None, u32::MAX, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                }
            }
        }
    }
}

/// Handles all waiting messages. Returns false when it is time to quit.
fn pump() -> bool {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                return false;
            }
            DispatchMessageW(&msg);
        }
    }
    true
}

enum Wait {
    NextFrame,
    For(u32),
    Idle,
}

fn main_screen() -> (RECT, f32) {
    unsafe {
        let monitor = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let (mut dpi, mut _y) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut _y);
        (info.rcMonitor, dpi as f32 / 96.0)
    }
}

/// Windows tells app bars when a full-screen app opens. We register as one but reserve no space.
fn watch_fullscreen(hwnd: HWND, message: u32) {
    let mut data = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        uCallbackMessage: APPBAR,
        ..Default::default()
    };
    unsafe { SHAppBarMessage(message, &mut data) };
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        // The system can send these in the middle of our own calls, so queue them.
        match msg {
            WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => post(SCREEN_CHANGED, 0),
            APPBAR if wp.0 as u32 == ABN_FULLSCREENAPP => post(FULLSCREEN, lp.0 as usize),
            WM_POWERBROADCAST if wp.0 as u32 == PBT_POWERSETTINGCHANGE => {
                let setting = &*(lp.0 as *const POWERBROADCAST_SETTING);
                post(DISPLAY_POWER, setting.Data[0] as usize);
            }
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_RBUTTONUP => menu(hwnd),
            WM_DESTROY => {
                watch_fullscreen(hwnd, ABM_REMOVE);
                tray_icon(hwnd, NIM_DELETE);
                PostQuitMessage(0);
            }
            _ => {
                let handled = APP.with(|app| {
                    app.try_borrow_mut()
                        .is_ok_and(|mut app| app.as_mut().is_some_and(|app| app.on(msg, wp, lp)))
                });
                if !handled {
                    return DefWindowProcW(hwnd, msg, wp, lp);
                }
            }
        }
        LRESULT(0)
    }
}

impl App {
    fn visible(&self) -> bool {
        self.display_on && !self.fullscreen && self.settings.enabled
    }

    /// Larger than the idle tab, or about to be.
    fn showing(&self) -> bool {
        [&self.show, &self.open].iter().any(|s| s.x > 0.0 || s.to > 0.0)
    }

    /// Whether the bars have something to show. If not, nothing listens and nothing is drawn.
    fn live(&self) -> bool {
        self.media.playing && self.visible() && self.showing()
    }

    /// Handles a message, or returns false to leave it to Windows.
    fn on(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
        // Mouse coordinates are signed: a drag can leave the window.
        let (px, py) = (lp.0 as i16 as f32, (lp.0 >> 16) as i16 as f32);
        let scale = self.renderer.scale;
        let body = self.form().w;
        let (x, y) = ((px - self.width as f32 / 2.0) / scale + body / 2.0, py / scale);
        let hot = self.hot;
        match msg {
            WM_MOUSEMOVE => self.mouse_move(x, y),
            MOUSE_LEAVE => self.mouse_left(),
            WM_LBUTTONDOWN => self.press(x, y),
            WM_LBUTTONUP => self.release(x, y),
            WM_TIMER if wp.0 == MENU => {
                self.tick();
                return true;
            }
            WM_TIMER => self.timer(wp.0),
            TURN_ON => self.enable(true),
            TRAY if matches!(lp.0 as u32, WM_LBUTTONUP | WM_RBUTTONUP) => self.enable(true),
            _ if msg == self.taskbar_created => {
                watch_fullscreen(self.hwnd, ABM_NEW);
                if !self.settings.enabled {
                    tray_icon(self.hwnd, NIM_ADD);
                }
            }
            MEDIA_CHANGED => {
                if let Some(new) = MEDIA.lock().unwrap().take() {
                    let old = std::mem::replace(&mut self.media, new);
                    self.media_changed(&old);
                }
                // Behind the idle tab there is nothing to redraw.
                self.dirty |= self.showing();
                return true;
            }
            SCREEN_CHANGED => {
                let (screen, scale) = main_screen();
                self.screen = screen;
                if scale != self.renderer.scale
                    && let Ok(renderer) = Renderer::new(scale)
                {
                    self.renderer = renderer;
                }
                self.update_glass();
            }
            DISPLAY_POWER => {
                self.display_on = wp.0 != 0;
            }
            FULLSCREEN => {
                self.fullscreen = wp.0 != 0;
                self.show_windows();
            }
            _ => return false,
        }
        // The mouse can report a thousand moves a second; most change nothing on screen.
        let pointer = matches!(msg, WM_MOUSEMOVE | MOUSE_LEAVE);
        self.dirty |= !pointer || self.hot != hot || self.down.is_some() || self.grab.is_some();
        true
    }

    fn media_changed(&mut self, old: &Media) {
        self.color_glass();
        self.full.to = f32::from(self.media.active);
        if self.open.x == 0.0 {
            self.full.x = self.full.to;
        }
        let new = &self.media;
        let new_song = (&new.title, &new.artist) != (&old.title, &old.artist);
        if new.playing != old.playing || (new.playing && new_song) {
            self.linger();
        }
    }

    /// Shows the medium notch for a while, then lets it shrink to the tab.
    fn linger(&mut self) {
        if self.media.playing {
            self.show.to = 1.0;
        }
        self.start_timer(REST, if self.media.playing { SHOW_FOR } else { STOPPED_FOR });
    }

    fn form(&self) -> render::Form {
        render::form(self.show.x, self.open.x, self.full.x, self.sag.x)
    }

    /// Top left corner of a window `width` pixels wide.
    fn corner(&self, width: i32) -> POINT {
        let RECT { left, right, top, .. } = self.screen;
        // The open notch has to fit on the screen too.
        let room = (right - left - self.renderer.size.cx) / 2;
        let aside = (self.settings.place * (right - left) / 10_000).clamp(-room, room);
        POINT { x: (left + right - width) / 2 + aside, y: top }
    }

    /// Follows the pointer along the top edge, and clicks into the middle.
    fn drag(&mut self, grab: i32) {
        let aside = cursor().x - grab;
        let aside = if aside.abs() < (14.0 * self.renderer.scale) as i32 { 0 } else { aside };
        self.settings.place = aside * 10_000 / (self.screen.right - self.screen.left);
        self.place_glass();
    }

    /// Turns the whole notch off or on. While off, only an icon near the clock is left.
    fn enable(&mut self, on: bool) {
        if on != self.settings.enabled {
            self.settings.enabled = on;
            self.settings.save();
            tray_icon(self.hwnd, if on { NIM_DELETE } else { NIM_ADD });
            self.show_windows();
        }
    }

    fn show_windows(&self) {
        let shown = self.settings.enabled && !self.fullscreen;
        let show = if shown { SW_SHOWNOACTIVATE } else { SW_HIDE };
        for hwnd in [self.glass.hwnd, self.hwnd] {
            let _ = unsafe { ShowWindow(hwnd, show) };
        }
    }

    /// Follows the screen, its scale and Windows' transparency setting.
    fn update_glass(&mut self) {
        let _ = self.glass.set_solid(!settings::transparency_on());
        self.place_glass();
    }

    fn place_glass(&self) {
        let size = self.renderer.size;
        let _ = self.glass.place(self.hwnd, self.corner(size.cx), size, self.renderer.scale);
    }

    fn color_glass(&self) {
        let (accent, glow) = self.media.art.as_ref().map_or(media::PLAIN, |a| (a.accent, a.glow));
        let _ = self.glass.set_colors(accent, glow);
    }

    /// Reads the volume, moving to another output device first if the default changed.
    fn update_audio(&mut self) {
        self.checked = Instant::now();
        let id = self.devices.current();
        match &mut self.audio {
            Some(audio) if !audio.broken && id.as_ref() == Some(&audio.id) => audio.refresh(),
            None if id.is_none() => {}
            _ => self.audio = self.devices.open().ok(),
        }
        let live = self.live();
        if let Some(audio) = &mut self.audio {
            audio.listen(live);
        }
    }

    fn start_timer(&self, id: usize, ms: u32) {
        unsafe { SetTimer(Some(self.hwnd), id, ms, None) };
    }

    fn stop_timer(&self, id: usize) {
        let _ = unsafe { KillTimer(Some(self.hwnd), id) };
    }

    fn timer(&mut self, id: usize) {
        self.stop_timer(id);
        match id {
            OPEN => self.start_opening(),
            CLOSE if self.menu_open => {}
            CLOSE => {
                self.open.to = 0.0;
                self.linger();
            }
            REST if self.open.to == 0.0 && !self.settings.pinned => self.show.to = 0.0,
            _ => {}
        }
    }

    fn start_opening(&mut self) {
        if self.open.to == 0.0 {
            self.open.to = 1.0;
            self.update_audio();
        }
    }

    fn mouse_move(&mut self, x: f32, y: f32) {
        if !self.inside {
            self.inside = true;
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            let _ = unsafe { TrackMouseEvent(&mut track) };
            self.stop_timer(CLOSE);
            // A pointer just passing by should not open it.
            self.start_timer(OPEN, 90);
        }
        match self.down {
            Some(Hit::Seek) => self.seek = render::fraction(Hit::Seek, &self.media, x),
            Some(Hit::Volume) => self.set_volume(x),
            _ => self.hot = self.target(x, y),
        }
        if let Some(grab) = self.grab {
            self.drag(grab);
        }
    }

    fn mouse_left(&mut self) {
        self.inside = false;
        self.hot = None;
        self.stop_timer(OPEN);
        if self.down.is_none() && self.grab.is_none() {
            self.start_timer(CLOSE, 250);
        }
    }

    /// The usable control under a point.
    fn target(&self, x: f32, y: f32) -> Option<Hit> {
        if self.open.x < 0.8 {
            return None;
        }
        render::hit(&self.media, x, y).filter(|hit| match hit {
            Hit::Mute | Hit::Volume => self.audio.is_some(),
            _ => render::usable(*hit, &self.media),
        })
    }

    fn press(&mut self, x: f32, y: f32) {
        self.stop_timer(CLOSE); // or it could close under a second click
        self.start_opening();
        self.down = self.target(x, y);
        match self.down {
            Some(Hit::Seek) => self.seek = render::fraction(Hit::Seek, &self.media, x),
            Some(Hit::Volume) => self.set_volume(x),
            None if self.settings.draggable => {
                let middle = (self.screen.left + self.screen.right) / 2;
                self.grab = Some(cursor().x - (self.corner(0).x - middle));
            }
            _ => {}
        }
        if self.down.is_some() || self.grab.is_some() {
            unsafe { SetCapture(self.hwnd) };
        }
    }

    fn release(&mut self, x: f32, y: f32) {
        if self.grab.take().is_some() {
            self.settings.save();
        } else if self.down.is_none() {
            return;
        }
        let _ = unsafe { ReleaseCapture() };
        if !self.inside {
            self.start_timer(CLOSE, 250);
        }
        let Some(down) = self.down.take() else { return };
        let over = self.target(x, y);
        match down {
            Hit::Seek => {
                let at = (self.seek as f64 * self.media.length as f64) as i64;
                // Show the new position now; the app confirms it a moment later.
                self.media.position = at;
                self.media.stamp = media::now();
                self.send(Cmd::Seek(at));
            }
            Hit::Volume => {}
            // The pointer moved off the button: changed their mind.
            _ if over != Some(down) => {}
            Hit::Prev => self.send(Cmd::Prev),
            Hit::Play => self.send(Cmd::Toggle),
            Hit::Next => self.send(Cmd::Next),
            Hit::Shuffle => self.send(Cmd::Shuffle),
            Hit::Repeat => self.send(Cmd::Repeat),
            Hit::Cover => apps::show(self.media.app.clone(), self.media.title.clone()),
            Hit::Spotify => apps::open("spotify:"),
            Hit::YouTube => apps::open("https://www.youtube.com/"),
            Hit::Mute => {
                if let Some(audio) = &mut self.audio {
                    audio.toggle_mute();
                }
            }
        }
        self.hot = over;
    }

    fn send(&self, cmd: Cmd) {
        let _ = self.player.send(cmd);
    }

    fn set_volume(&mut self, x: f32) {
        if let Some(audio) = &mut self.audio {
            audio.set_level(render::fraction(Hit::Volume, &self.media, x));
        }
    }

    /// Moves whatever is moving, redraws if needed, and says how long to sleep.
    fn tick(&mut self) -> Wait {
        let playing = self.live();
        if playing != self.was_live {
            self.was_live = playing;
            self.update_audio();
        }
        if !self.visible() {
            return Wait::Idle;
        }
        let now = Instant::now();

        // After the music stops, the bars and the colour still need a moment to settle.
        let settling = self.flow > 0.0 || self.bars.iter().any(|b| *b > 0.0);
        let live = playing || (settling && self.showing());
        let open = self.open.x > 0.0;
        if (live || open) && now - self.checked >= DEVICE_CHECK {
            self.update_audio();
        }
        if open && now - self.drawn >= PROGRESS {
            if let Some(audio) = &mut self.audio {
                audio.refresh();
            }
            self.dirty = true;
        }

        let sample = live && now - self.sampled >= FRAME;
        if sample {
            // The colour glides to a stop instead of freezing.
            self.flow += (f32::from(playing) - self.flow) * 0.08;
            if !playing && self.flow < 0.03 {
                self.flow = 0.0;
            }
            if self.flow > 0.0 && animations_on() {
                self.flowed += (now - self.sampled).as_secs_f32().min(0.1) * self.flow;
            }
            self.sampled = now;
            match &mut self.audio {
                Some(audio) => audio.update_bars(&mut self.bars),
                None => self.bars = [0.0; BARS],
            }
        }

        if self.moving() {
            if animations_on() {
                // After a sleep the real gap is long; the first step must still be one frame.
                let dt = (now - self.stepped).as_secs_f32().min(1.0 / 60.0);
                self.show.step(dt);
                self.open.step(dt);
                self.full.step(dt);
                let pull = self.open.v.abs() * PULL + self.show.v.abs() * PULL / 3.0;
                self.sag.step(pull, dt);
            } else {
                self.sag = Droplet::default();
                for spring in [&mut self.show, &mut self.open, &mut self.full] {
                    *spring = Spring::at(spring.to);
                }
            }
            self.dirty = true;
        }
        self.stepped = now;

        if sample || self.dirty {
            let _ = self.move_glass(self.dirty);
        }
        let drew = std::mem::take(&mut self.dirty);
        if drew {
            let _ = self.present();
            self.drawn = now;
        }
        // A dragged slider also redraws once per frame at most.
        if self.moving() || (drew && (self.down.is_some() || self.grab.is_some())) {
            Wait::NextFrame
        } else if live {
            let left = FRAME.saturating_sub(self.sampled.elapsed());
            Wait::For(left.as_millis() as u32 + 1)
        } else if self.open.x > 0.0 {
            Wait::For(PROGRESS.as_millis() as u32)
        } else {
            Wait::Idle
        }
    }

    fn moving(&self) -> bool {
        [&self.show, &self.open, &self.full].iter().any(|s| s.moving()) || self.sag.moving()
    }

    fn move_glass(&self, reshape: bool) -> Result<()> {
        let form = self.form();
        let seen = self.show.x.max(self.open.x);
        if reshape {
            let left = (self.renderer.size.cx / 2) as f32 - form.w / 2.0 * self.renderer.scale;
            // The shortcuts have no bars.
            let bars = seen * mix(1.0, self.full.x, self.open.x);
            self.glass.set_shape(&self.renderer.shape(&form)?, &form, left, seen, bars)?;
        }
        self.glass.set_bars(&self.bars, form.w, self.open.x)?;
        let beat = self.bars[..2].iter().copied().fold(0.0, f32::max) * self.flow;
        let color = if self.media.active { seen } else { 0.0 };
        self.glass.flow(self.flowed, beat, &form, color)
    }

    fn present(&mut self) -> Result<()> {
        let position = match self.down {
            Some(Hit::Seek) => (self.seek as f64 * self.media.length as f64) as i64,
            _ => self.media.position_at(media::now()),
        };
        let view = View {
            sag: self.sag.x,
            media: &self.media,
            position,
            level: self.audio.as_ref().map_or(0.0, |a| a.level),
            muted: self.audio.as_ref().is_some_and(|a| a.muted),
            show: self.show.x,
            open: self.open.x,
            full: self.full.x,
            hot: self.hot,
            down: self.down,
        };
        let size = self.renderer.draw(&view)?;
        self.width = size.cx;
        let at = self.corner(size.cx);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&at),
                Some(&size),
                Some(self.renderer.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
    }
}

fn animations_on() -> bool {
    let mut on = windows_core::BOOL(1);
    let _ = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut _ as _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    on.as_bool()
}

fn cursor() -> POINT {
    let mut at = POINT::default();
    let _ = unsafe { GetCursorPos(&mut at) };
    at
}

/// The icon near the clock, there only while the notch is turned off.
fn tray_icon(hwnd: HWND, action: NOTIFY_ICON_MESSAGE) {
    unsafe {
        let mut stock = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
        let _ = SHGetStockIconInfo(SIID_AUDIOFILES, SHGSI_ICON | SHGSI_SMALLICON, &mut stock);
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: TRAY,
            hIcon: stock.hIcon,
            ..Default::default()
        };
        for (to, from) in data.szTip.iter_mut().zip("Notch is off. Click to turn it on.".encode_utf16()) {
            *to = from;
        }
        let _ = Shell_NotifyIconW(action, &data);
        let _ = DestroyIcon(stock.hIcon);
    }
}

/// Lets our menu follow Windows' dark mode. The function has no public name, only a number; many
/// apps rely on it, and without it the menu is simply light.
fn dark_menus() {
    unsafe {
        let Ok(theme) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let Some(set_app_mode) = GetProcAddress(theme, PCSTR(135 as _)) {
            let set_app_mode: extern "system" fn(i32) -> i32 = std::mem::transmute(set_app_mode);
            set_app_mode(1); // allow dark
        }
    }
}

/// The settings, dropping down from the notch.
fn menu(hwnd: HWND) {
    let with = |f: &mut dyn FnMut(&mut App)| APP.with_borrow_mut(|app| app.as_mut().map(f));
    let mut state = None;
    with(&mut |app| {
        app.menu_open = true;
        app.start_opening();
        let form = render::form(1.0, 1.0, app.full.to, 0.0);
        let below = ((form.h + 6.0) * app.renderer.scale) as i32;
        let at = app.corner(0);
        state = Some((at.x, at.y + below, app.settings.pinned, app.settings.draggable));
    });
    let Some((x, y, pinned, draggable)) = state else { return };
    let auto = settings::starts_with_windows();
    let chosen = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let item = |id, on, text| {
            let _ = AppendMenuW(menu, if on { MF_CHECKED } else { MF_STRING }, id, text);
        };
        item(1, pinned, w!("Pin at medium size"));
        item(2, draggable, w!("Draggable"));
        item(3, auto, w!("Start with Windows"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        item(4, false, w!("Turn off notch"));
        item(5, false, w!("Quit"));
        SetTimer(Some(hwnd), MENU, 30, None);
        // Without this the menu would not close when clicking elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_CENTERALIGN, x, y, None, hwnd, None).0;
        let _ = KillTimer(Some(hwnd), MENU);
        let _ = DestroyMenu(menu);
        chosen
    };
    with(&mut |app| {
        app.menu_open = false;
        if !app.inside {
            app.start_timer(CLOSE, 250);
        }
        match chosen {
            1 => {
                app.settings.pinned = !pinned;
                app.show.to = 1.0;
                app.linger();
            }
            2 => app.settings.draggable = !draggable,
            3 => settings::set_start_with_windows(!auto),
            4 => app.enable(false),
            _ => return,
        }
        app.settings.save();
    });
    if chosen == 5 {
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn droplet_swings_and_comes_to_rest() {
        let (mut open, mut drop) = (Spring { to: 1.0, ..Spring::at(0.0) }, Droplet::default());
        let (mut low, mut high, mut frames) = (0f32, 0f32, 0);
        while open.moving() || drop.moving() {
            open.step(1.0 / 60.0);
            drop.step(open.v.abs() * PULL, 1.0 / 60.0);
            (low, high) = (low.min(drop.x), high.max(drop.x));
            frames += 1;
            assert!(frames < 60, "at rest within a second");
        }
        assert!(high > 4.0 && high < 12.0, "visible but not wild: {high}");
        assert!(low < -0.3, "swings back: {low}");
    }

    #[test]
    fn spring_settles_without_overshoot_and_survives_reversal() {
        let mut s = Spring { x: 0.0, v: 0.0, to: 1.0 };
        for _ in 0..5 {
            s.step(1.0 / 60.0);
        }
        let turned_at = s.x;
        s.to = 0.0;
        s.step(1.0 / 60.0);
        assert!((s.x - turned_at).abs() < 0.15, "no jump when reversed");
        s.to = 1.0;
        let mut frames = 0;
        while s.moving() {
            s.step(1.0 / 60.0);
            assert!(s.x <= 1.0001);
            frames += 1;
            assert!(frames < 40);
        }
    }
}
