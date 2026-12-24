#![windows_subsystem = "windows"]
//! A media notch at the top centre of the main screen.
//! One loop drives everything and sleeps without a timeout whenever nothing on screen can change.

mod apps;
mod audio;
mod glass;
#[cfg(test)]
mod icon;
mod media;
mod panel;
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
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::SystemServices::MK_LBUTTON;
use windows::Win32::System::Power::{POWERBROADCAST_SETTING, RegisterPowerSettingNotification};
use windows::Win32::System::SystemServices::{GUID_ACDC_POWER_SOURCE, GUID_CONSOLE_DISPLAY_STATE};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{HSTRING, PCSTR, PCWSTR, Result, w};

use audio::{Audio, BARS, Devices, Output, Volume};
use glass::Glass;
use media::{Cmd, MEDIA, Media};
use panel::{Kind, Panel, Place, Row};
use render::{Hit, Part, Renderer, View, mix};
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
const POWER_SOURCE: u32 = WM_APP + 7;
const OUTPUTS: u32 = WM_APP + 8;
const MOUSE_LEAVE: u32 = 0x02A3; // WM_MOUSELEAVE

// Timers.
const OPEN: usize = 1;
const CLOSE: usize = 2;
const REST: usize = 3;
/// Keeps things moving while the menu runs its own message loop.
const MENU: usize = 4;
const POP: usize = 5;
const KEYS: usize = 6;
const BEHIND: usize = 7;

/// How long the medium notch stays after a song starts or the pointer leaves, in milliseconds.
const SHOW_FOR: u32 = 10_000;
/// The same once playback stops. Apps also report a short pause between tracks.
const STOPPED_FOR: u32 = 1_500;
/// How long the level stays after a volume key.
const POP_FOR: u32 = 1_500;
/// One press of a volume key, or one click of the wheel, like in Windows.
const VOLUME_STEP: f32 = 0.02;
const VOLUME_KEYS: [VIRTUAL_KEY; 3] = [VK_VOLUME_MUTE, VK_VOLUME_DOWN, VK_VOLUME_UP];
/// What the bars look like on battery, where they do not move.
const STILL: [f32; BARS] = [0.4, 0.75, 0.5, 0.95, 0.6, 0.85, 0.35, 0.55];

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
    /// 1 while the medium notch shows the volume.
    pop: Spring,
    /// The notch grew only to show the volume.
    popped: bool,
    /// What the glass was last shaped for; reshaping it costs more than all the rest.
    shaped: Option<[f32; 5]>,
    sag: Droplet,
    /// Seconds the glass has flowed, and how fast it flows now, 0 to 1.
    flowed: f32,
    flow: f32,
    stepped: Instant,
    sampled: Instant,
    drawn: Instant,
    checked: Instant,
    progressed: Instant,
    /// Something other than the bars, the clock or a gliding title changed since the last frame.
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
    /// Since when the pointer is on a title that does not fit, and by how much.
    gliding: Option<(Instant, f32)>,
    /// Whether we want the volume keys, and whether Windows gave them to us.
    want_keys: bool,
    keys: bool,
    /// The menu is open, as our own panel or, for screen readers, as Windows' own.
    menu_open: bool,
    panel: Option<Panel>,
    page: Page,
    /// The sound outputs that the menu lists.
    outputs: Vec<Output>,
    /// The window that had the keyboard before the menu, and when the menu closed.
    before: HWND,
    closed: Instant,
    /// Sent by Windows when the taskbar restarts and has forgotten us.
    taskbar_created: u32,
    display_on: bool,
    on_battery: bool,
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
        // Fails if the compatibility settings already chose, which is no reason to stop.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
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
            pop: Spring::at(0.0),
            popped: false,
            shaped: None,
            sag: Droplet::default(),
            flowed: 0.0,
            flow: 0.0,
            stepped: Instant::now(),
            sampled: Instant::now(),
            drawn: Instant::now(),
            progressed: Instant::now(),
            checked: Instant::now(),
            dirty: true,
            inside: false,
            hot: None,
            down: None,
            seek: 0.0,
            grab: None,
            was_live: false,
            gliding: None,
            want_keys: false,
            keys: false,
            menu_open: false,
            panel: None,
            page: Page::Settings,
            outputs: Vec::new(),
            before: HWND::default(),
            closed: Instant::now(),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            display_on: true,
            on_battery: false,
            fullscreen: false,
        };
        app.check_fullscreen();
        app.update_glass();
        app.color_glass();
        app.show_windows();
        app.add_tray_icon();
        APP.set(Some(app));

        watch_fullscreen(hwnd, ABM_NEW);
        // Windows also reports the current state right away.
        for setting in [&GUID_CONSOLE_DISPLAY_STATE, &GUID_ACDC_POWER_SOURCE] {
            let _ = RegisterPowerSettingNotification(HANDLE(hwnd.0), setting, DEVICE_NOTIFY_WINDOW_HANDLE);
        }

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

fn behind_fullscreen() -> bool {
    unsafe { SHQueryUserNotificationState() }
        .is_ok_and(|s| [QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_PRESENTATION_MODE].contains(&s))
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
            WM_POWERBROADCAST if wp.0 as u32 == PBT_POWERSETTINGCHANGE && lp.0 != 0 => {
                let setting = &*(lp.0 as *const POWERBROADCAST_SETTING);
                let power = setting.PowerSetting == GUID_ACDC_POWER_SOURCE;
                post(if power { POWER_SOURCE } else { DISPLAY_POWER }, setting.Data[0] as usize);
            }
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            OUTPUTS => menu(hwnd, Page::Outputs, false),
            WM_RBUTTONUP => menu(hwnd, Page::Settings, false),
            TRAY if matches!(lp.0 as u32, WM_LBUTTONUP | WM_RBUTTONUP) => menu(hwnd, Page::Settings, true),
            WM_DESTROY => {
                watch_fullscreen(hwnd, ABM_REMOVE);
                tray_icon(hwnd, NIM_DELETE, HICON::default());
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
        self.playing_in_view() && !self.saving()
    }

    fn playing_in_view(&self) -> bool {
        self.media.playing && self.visible() && self.showing() && !self.popped
    }

    /// On battery nothing moves by itself.
    fn saving(&self) -> bool {
        self.on_battery && self.settings.save_power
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
            WM_MOUSEMOVE => {
                if wp.0 as u32 & MK_LBUTTON.0 as u32 == 0 {
                    self.let_go(); // the button came up where we could not see it
                }
                self.mouse_move(x, y);
            }
            // Another window took the mouse in the middle of a drag.
            WM_CAPTURECHANGED => self.let_go(),
            MOUSE_LEAVE => self.mouse_left(),
            WM_LBUTTONDOWN => self.press(x, y),
            WM_LBUTTONUP => self.release(x, y),
            WM_TIMER if wp.0 == MENU => {
                self.tick();
                return true;
            }
            WM_TIMER => self.timer(wp.0),
            TURN_ON => self.enable(true),
            WM_HOTKEY => self.volume_key(VIRTUAL_KEY(wp.0 as u16)),
            WM_MOUSEWHEEL => {
                self.start_opening();
                // Touchpads send small parts of a step.
                let steps = (wp.0 >> 16) as i16 as f32 / WHEEL_DELTA as f32;
                let old = self.volume();
                self.set_volume(old.level + steps * VOLUME_STEP);
            }
            _ if msg == self.taskbar_created => {
                watch_fullscreen(self.hwnd, ABM_NEW);
                self.add_tray_icon();
                self.check_fullscreen();
                self.show_windows();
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
            POWER_SOURCE => self.on_battery = wp.0 != 0,
            FULLSCREEN => {
                self.stop_timer(BEHIND);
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
        let moved = new.playing != old.playing || (new.playing && new_song);
        if new_song {
            // What was held or measured belonged to the old one.
            self.gliding = None;
            if self.down == Some(Hit::Seek) {
                self.down = None;
            }
        }
        if moved {
            self.linger();
        }
    }

    /// Ends a press or drag without doing anything.
    fn let_go(&mut self) {
        if self.down.take().is_some() | self.grab.take().is_some() && !self.inside {
            self.start_timer(CLOSE, 250);
        }
    }

    /// Windows only reports when full-screen apps come and go. When we could have missed that, ask,
    /// and while one is in front ask again now and then until Windows reports by itself.
    fn check_fullscreen(&mut self) {
        self.fullscreen = behind_fullscreen();
        if self.fullscreen {
            self.start_timer(BEHIND, 3000);
        }
    }

    /// Shows the medium notch for a while, then lets it shrink to the tab.
    fn linger(&mut self) {
        if self.media.playing {
            self.show.to = 1.0;
            self.popped = false;
        }
        self.start_timer(REST, if self.media.playing { SHOW_FOR } else { STOPPED_FOR });
    }

    /// Shows the volume for a moment, in the medium notch.
    fn pop_up(&mut self) {
        if self.open.to == 1.0 {
            return; // the slider shows it already
        }
        if self.show.to == 0.0 {
            self.popped = true;
            self.show.to = 1.0;
        }
        self.pop.to = 1.0;
        if self.show.x == 0.0 {
            self.pop.x = 1.0;
        }
        self.start_timer(POP, POP_FOR);
    }

    fn volume_key(&mut self, key: VIRTUAL_KEY) {
        // Headphones may have been plugged in since the last time, but holding a key is one press.
        if self.audio.is_none() || self.checked.elapsed() > Duration::from_secs(1) {
            self.update_audio();
        }
        let Some(audio) = &mut self.audio else { return };
        audio.refresh();
        let Volume { level, muted } = audio.system;
        let to = match key {
            VK_VOLUME_MUTE => Volume { level, muted: !muted },
            VK_VOLUME_UP => Volume { level: next_step(level, true), muted: false },
            _ => Volume { level: next_step(level, false), muted },
        };
        audio.set(false, to);
        self.pop_up();
    }

    /// Takes the volume keys while the notch can show the level, and gives them back otherwise.
    fn update_keys(&mut self) {
        let want = self.settings.volume_keys && self.visible();
        if want != self.want_keys {
            self.want_keys = want;
            if !want {
                self.release_keys();
            } else if !self.take_keys() {
                // Right after an update the previous copy can still have them.
                self.start_timer(KEYS, 1000);
            }
        }
    }

    /// Tries to get the volume keys. Another program may have them.
    fn take_keys(&mut self) -> bool {
        if self.want_keys && !self.keys {
            let take = |key: VIRTUAL_KEY| unsafe {
                RegisterHotKey(Some(self.hwnd), key.0 as i32, HOT_KEY_MODIFIERS(0), key.0 as u32).is_ok()
            };
            self.keys = VOLUME_KEYS.into_iter().all(take);
            if !self.keys {
                self.release_keys();
            }
        }
        self.keys
    }

    fn release_keys(&mut self) {
        self.keys = false;
        for key in VOLUME_KEYS {
            let _ = unsafe { UnregisterHotKey(Some(self.hwnd), key.0 as i32) };
        }
    }

    fn add_tray_icon(&self) {
        unsafe {
            let side = GetSystemMetrics(SM_CXSMICON);
            let this = GetModuleHandleW(None).ok().map(HINSTANCE::from);
            // Resource 1 is the app's icon, see `icon`. Shared icons are not ours to free.
            let icon = LoadImageW(this, PCWSTR(1 as _), IMAGE_ICON, side, side, LR_SHARED);
            tray_icon(self.hwnd, NIM_ADD, HICON(icon.unwrap_or_default().0));
        }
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

    /// Turns the whole notch off or on. While off, only the icon near the clock is left.
    fn enable(&mut self, on: bool) {
        if on != self.settings.enabled {
            self.settings.enabled = on;
            self.settings.save();
            self.show_windows();
        }
    }

    fn show_windows(&mut self) {
        let shown = self.settings.enabled && !self.fullscreen;
        if !shown {
            // A hidden window hears nothing of the pointer leaving, and would wait for it forever.
            self.let_go();
            (self.inside, self.hot, self.gliding) = (false, None, None);
            self.stop_timer(OPEN);
            if self.open.to == 1.0 {
                self.open = Spring::at(0.0);
                self.send(Cmd::Watch(false));
            }
        }
        let show = if shown { SW_SHOWNOACTIVATE } else { SW_HIDE };
        for hwnd in [self.glass.hwnd, self.hwnd] {
            let _ = unsafe { ShowWindow(hwnd, show) };
        }
        self.raise();
    }

    /// Puts the notch above other windows that are always on top, with the glass right below it.
    fn raise(&self) {
        let keep = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        let _ = unsafe { SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, keep) };
        self.place_glass();
    }

    /// Follows the screen, its scale and Windows' transparency setting.
    fn update_glass(&mut self) {
        let _ = self.glass.set_solid(!settings::transparency_on());
        self.shaped = None;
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
        let (live, open) = (self.live(), self.open.to == 1.0 && self.media.active);
        if let Some(audio) = &mut self.audio {
            audio.listen(live);
            if open {
                audio.find_own(&apps::process_of(&self.media.app));
            } else {
                audio.own = None;
            }
        }
    }

    /// Whether the slider sets the playing app's own volume.
    fn use_own(&self) -> bool {
        self.settings.app_volume && self.audio.as_ref().is_some_and(|a| a.own.is_some())
    }

    /// What the slider shows.
    fn volume(&self) -> Volume {
        let audio = self.audio.as_ref();
        let own = audio.and_then(|a| a.own.as_ref()).filter(|_| self.use_own());
        own.map(|own| own.volume).or(audio.map(|a| a.system)).unwrap_or_default()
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
                self.send(Cmd::Watch(false));
                self.linger();
            }
            // The volume is showing: shrink after that.
            REST if self.pop.to == 1.0 => self.popped = !self.settings.pinned,
            REST if self.open.to == 0.0 && !self.settings.pinned => self.show.to = 0.0,
            POP if self.popped && self.open.to == 0.0 => self.show.to = 0.0,
            POP => self.pop.to = 0.0,
            KEYS => {
                self.take_keys();
            }
            BEHIND => {
                self.check_fullscreen();
                self.show_windows();
            }
            _ => {}
        }
    }

    fn start_opening(&mut self) {
        if self.open.to == 0.0 {
            self.open.to = 1.0;
            self.raise();
            self.send(Cmd::Watch(true));
            self.take_keys();
            self.pop.to = 0.0;
            self.popped = false;
            self.update_audio();
        }
    }

    fn mouse_move(&mut self, x: f32, y: f32) {
        if !self.inside {
            self.inside = true;
            track_leaving(self.hwnd);
            self.stop_timer(CLOSE);
            // A pointer just passing by should not open it.
            self.start_timer(OPEN, 90);
        }
        match self.down {
            Some(Hit::Seek) => self.seek = render::fraction(Hit::Seek, &self.media, x),
            Some(Hit::Volume) => self.drag_volume(x),
            _ => self.hot = self.target(x, y),
        }
        if self.hot != Some(Hit::Title) {
            self.gliding = None;
        } else if self.gliding.is_none() {
            let overflow = self.renderer.title_overflow(&self.media);
            self.gliding = (overflow > 0.0 && animations_on()).then(|| (Instant::now(), overflow));
        }
        if let Some(grab) = self.grab {
            self.drag(grab);
        }
    }

    fn mouse_left(&mut self) {
        self.inside = false;
        self.hot = None;
        self.gliding = None;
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
            Hit::Scope => self.audio.as_ref().is_some_and(|a| a.own.is_some()),
            _ => render::usable(*hit, &self.media),
        })
    }

    fn press(&mut self, x: f32, y: f32) {
        if self.panel.is_some() {
            return self.close_panel(true); // a click beside a menu only closes it
        }
        self.stop_timer(CLOSE); // or it could close under a second click
        self.start_opening();
        self.down = self.target(x, y).filter(|hit| *hit != Hit::Title);
        match self.down {
            Some(Hit::Seek) => self.seek = render::fraction(Hit::Seek, &self.media, x),
            Some(Hit::Volume) => self.drag_volume(x),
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
            Hit::Volume | Hit::Title => {}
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
            Hit::Player(i) => self.send(Cmd::Pick(i)),
            Hit::Output => post(OUTPUTS, 0), // a menu runs its own loop, so not from in here
            Hit::Scope => {
                self.settings.app_volume = !self.settings.app_volume;
                self.settings.save();
            }
            Hit::Mute => {
                let (own, Volume { level, muted }) = (self.use_own(), self.volume());
                if let Some(audio) = &mut self.audio {
                    audio.set(own, Volume { level, muted: !muted });
                }
            }
        }
        self.hot = over;
    }

    fn send(&self, cmd: Cmd) {
        let _ = self.player.send(cmd);
    }

    fn drag_volume(&mut self, x: f32) {
        self.set_volume(render::fraction(Hit::Volume, &self.media, x));
    }

    fn set_volume(&mut self, level: f32) {
        let own = self.use_own();
        if let Some(audio) = &mut self.audio {
            audio.set(own, Volume { level: level.clamp(0.0, 1.0), muted: false });
        }
    }

    /// Moves whatever is moving, redraws if needed, and says how long to sleep.
    fn tick(&mut self) -> Wait {
        self.update_keys();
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
        let still = self.saving() && self.playing_in_view();
        if still && self.bars != STILL {
            (self.bars, self.flow, self.dirty) = (STILL, 0.0, true);
        }
        let settling = !still && (self.flow > 0.0 || self.bars.iter().any(|b| *b > 0.0));
        let live = playing || (settling && self.showing());
        let open = self.open.x > 0.0;
        if (live || open) && now - self.checked >= DEVICE_CHECK {
            self.update_audio();
        }
        let mut part = None;
        // On battery once a second is enough.
        let progress = if self.saving() { 4 * PROGRESS } else { PROGRESS };
        if open && now - self.progressed >= progress {
            self.progressed = now;
            part = self.media.active.then_some(Part::Progress);
            let before = self.volume();
            if let Some(audio) = &mut self.audio {
                audio.refresh();
            }
            self.dirty |= self.volume() != before;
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
                self.pop.step(dt);
                let pull = self.open.v.abs() * PULL + self.show.v.abs() * PULL / 3.0;
                self.sag.step(pull, dt);
            } else {
                self.sag = Droplet::default();
                for spring in [&mut self.show, &mut self.open, &mut self.full, &mut self.pop] {
                    *spring = Spring::at(spring.to);
                }
            }
            if self.show.x == 0.0 && self.show.to == 0.0 {
                self.pop = Spring::at(0.0); // only now, or the cover would flash up
            }
            self.dirty = true;
        }
        // Once per frame: the glass answers every step with a message, which wakes this loop again.
        if self.gliding.is_some() && now - self.drawn >= FRAME {
            self.dirty |= part.is_some(); // both at once are rare
            part = Some(Part::Title);
        }
        self.stepped = now;

        if sample || self.dirty {
            let _ = self.move_glass();
        }
        let drew = std::mem::take(&mut self.dirty);
        if drew {
            part = Some(Part::All);
        }
        if let Some(part) = part {
            let _ = self.present(part);
            self.drawn = now;
        }
        // Whatever the mouse does, redraw once per frame at most.
        if self.moving() || (drew && self.inside && self.gliding.is_none()) {
            Wait::NextFrame
        } else if self.gliding.is_some() {
            Wait::For(FRAME.saturating_sub(self.drawn.elapsed()).as_millis() as u32 + 1)
        } else if live {
            let left = FRAME.saturating_sub(self.sampled.elapsed());
            Wait::For(left.as_millis() as u32 + 1)
        } else if self.open.x > 0.0 {
            Wait::For(progress.as_millis() as u32)
        } else {
            Wait::Idle
        }
    }

    fn moving(&self) -> bool {
        [&self.show, &self.open, &self.full, &self.pop].iter().any(|s| s.moving()) || self.sag.moving()
    }

    fn move_glass(&mut self) -> Result<()> {
        let form = self.form();
        let seen = self.show.x.max(self.open.x);
        let shape = [self.show.x, self.open.x, self.full.x, self.pop.x, self.sag.x];
        if self.shaped != Some(shape) {
            self.shaped = Some(shape);
            let left = (self.renderer.size.cx / 2) as f32 - form.w / 2.0 * self.renderer.scale;
            // The shortcuts have no bars.
            let bars = seen * mix(1.0 - self.pop.x, self.full.x, self.open.x);
            self.glass.set_shape(&self.renderer.shape(&form)?, &form, left, seen, bars)?;
        }
        self.glass.set_bars(&self.media, &self.bars, form.w, self.open.x)?;
        let beat = self.bars[..2].iter().copied().fold(0.0, f32::max) * self.flow;
        let color = if self.media.active { seen } else { 0.0 };
        self.glass.flow(self.flowed, beat, &form, color)
    }

    fn present(&mut self, part: Part) -> Result<()> {
        let position = match self.down {
            Some(Hit::Seek) => (self.seek as f64 * self.media.length as f64) as i64,
            _ => self.media.position_at(media::now()),
        };
        let view = View {
            sag: self.sag.x,
            media: &self.media,
            position,
            system: self.audio.as_ref().map_or(Volume::default(), |a| a.system),
            own: self.audio.as_ref().and_then(|a| a.own.as_ref()).map(|own| own.volume),
            use_own: self.settings.app_volume,
            headphones: self.audio.as_ref().is_some_and(|a| a.headphones),
            glide: self.gliding.map_or(0.0, |(since, by)| glide(since.elapsed().as_secs_f32(), by)),
            pop: self.pop.x,
            show: self.show.x,
            open: self.open.x,
            full: self.full.x,
            hot: self.hot,
            down: self.down,
        };
        let (size, changed) = self.renderer.draw(&view, part)?;
        self.width = size.cx;
        let at = self.corner(size.cx);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        unsafe {
            UpdateLayeredWindowIndirect(
                self.hwnd,
                &UPDATELAYEREDWINDOWINFO {
                    cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                    pptDst: &at,
                    psize: &size,
                    hdcSrc: self.renderer.dc,
                    pptSrc: &POINT::default(),
                    pblend: &blend,
                    dwFlags: ULW_ALPHA,
                    prcDirty: &changed,
                    ..Default::default()
                },
            )
            .ok()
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

/// The next even percentage up or down, as the volume keys do in Windows.
fn next_step(level: f32, up: bool) -> f32 {
    let steps = level / VOLUME_STEP;
    // A level that is on a step can read back a hair beside it.
    let next = if up { (steps + 0.05).floor() + 1.0 } else { (steps - 0.05).ceil() - 1.0 };
    (next * VOLUME_STEP).clamp(0.0, 1.0)
}

/// Where a title that is `by` too long is after `t` seconds: it waits, glides to its end, waits and
/// glides back.
fn glide(t: f32, by: f32) -> f32 {
    const REST: f32 = 0.6;
    const SPEED: f32 = 32.0;
    let run = by / SPEED;
    let t = t % (2.0 * (REST + run));
    let there = ((t - REST) * SPEED).clamp(0.0, by);
    let back = ((t - 2.0 * REST - run) * SPEED).max(0.0);
    there - back
}

fn cursor() -> POINT {
    let mut at = POINT::default();
    let _ = unsafe { GetCursorPos(&mut at) };
    at
}

/// Adds or removes the icon near the clock.
fn tray_icon(hwnd: HWND, action: NOTIFY_ICON_MESSAGE, icon: HICON) {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: TRAY,
        hIcon: icon,
        ..Default::default()
    };
    for (to, from) in data.szTip.iter_mut().zip("Notch".encode_utf16()) {
        *to = from;
    }
    let _ = unsafe { Shell_NotifyIconW(action, &data) };
}

/// Lets our menu follow Windows' dark mode. The function has no public name, only a number; many
/// apps rely on it, and without it the menu is simply light.
fn dark_menus() {
    unsafe {
        let theme = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32);
        let Ok(theme) = theme else { return };
        if let Some(set_app_mode) = GetProcAddress(theme, PCSTR(135 as _)) {
            let set_app_mode: extern "system" fn(i32) -> i32 = std::mem::transmute(set_app_mode);
            set_app_mode(1); // allow dark
        }
    }
}

/// Runs `f` on the app. Menus have their own message loop, so nothing may hold the app meanwhile.
fn with_app<T>(f: impl FnOnce(&mut App) -> T) -> T {
    APP.with_borrow_mut(|app| f(app.as_mut().expect("the app outlives its window")))
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Settings,
    /// The sound outputs, opened from the notch.
    Outputs,
    /// The same, opened from the settings, with a way back.
    OutputSettings,
}

// What the rows of the menu do.
const SHOW: usize = 1;
const PIN: usize = 2;
const DRAG: usize = 3;
const VOLUME_KEYS_HERE: usize = 4;
const APP_VOLUME: usize = 5;
const SAVE_POWER: usize = 6;
const AUTOSTART: usize = 7;
const QUIT: usize = 8;
const TO_OUTPUTS: usize = 9;
const BACK: usize = 10;
/// Rows from this number on are sound outputs.
const FIRST_OUTPUT: usize = 100;

impl App {
    fn rows(&mut self, page: Page) -> Vec<Row> {
        self.outputs = self.devices.outputs();
        let current = self.devices.current();
        let is_current = |o: &Output| current.as_ref() == Some(&o.id);
        let row = |id, text: &str, kind| Row { id, text: text.into(), kind, gap: false };
        if page == Page::Settings {
            let now = self.outputs.iter().find(|o| is_current(o)).map_or("None", |o| &o.name);
            // "Speakers (Realtek(R) Audio)" is too long here, and "Speakers" says enough.
            let now = now.split(" (").next().unwrap_or(now).to_string();
            let s = &self.settings;
            let group = |row: Row| Row { gap: true, ..row };
            return vec![
                row(TO_OUTPUTS, "Output", Kind::More(now)),
                group(row(SHOW, "Show notch", Kind::Toggle(s.enabled))),
                row(PIN, "Pin at medium size", Kind::Toggle(s.pinned)),
                row(DRAG, "Draggable", Kind::Toggle(s.draggable)),
                group(row(VOLUME_KEYS_HERE, "Volume keys in notch", Kind::Toggle(s.volume_keys))),
                row(APP_VOLUME, "App volume only", Kind::Toggle(s.app_volume)),
                group(row(SAVE_POWER, "Battery saver", Kind::Toggle(s.save_power))),
                row(AUTOSTART, "Start with Windows", Kind::Toggle(settings::starts_with_windows())),
                group(row(QUIT, "Quit", Kind::Action)),
            ];
        }
        let back = (page == Page::OutputSettings).then(|| row(BACK, "Settings", Kind::Back));
        let outputs = self.outputs.iter().enumerate();
        let outputs = outputs.map(|(i, o)| row(FIRST_OUTPUT + i, &o.name, Kind::Choice(is_current(o))));
        back.into_iter().chain(outputs).collect()
    }

    fn open_panel(&mut self, page: Page, tray: bool) {
        self.before = unsafe { GetForegroundWindow() };
        let scale = self.renderer.scale;
        let place = if tray {
            let at = cursor();
            Place::Above(POINT { y: at.y - (10.0 * scale) as i32, ..at })
        } else {
            self.start_opening();
            Place::Below(self.below())
        };
        let rows = self.rows(page);
        // The settings lead to the outputs, with a row to go back.
        let more = if page == Page::Settings { self.outputs.len() + 1 } else { 0 };
        let accent = self.media.art.as_ref().map_or(media::PLAIN.0, |a| a.accent);
        if let Ok(panel) = Panel::open(rows, more, scale, accent, place, Some(panel_events)) {
            (self.panel, self.page, self.menu_open) = (Some(panel), page, true);
        }
    }

    /// Just below the open notch, in its middle.
    fn below(&self) -> POINT {
        let form = render::form(1.0, 1.0, self.full.to, 0.0);
        let at = self.corner(0);
        POINT { y: at.y + ((form.h + 6.0) * self.renderer.scale) as i32, ..at }
    }

    fn show_page(&mut self, page: Page) {
        let rows = self.rows(page);
        self.page = page;
        if let Some(panel) = &mut self.panel {
            panel.update(rows);
        }
    }

    /// Closes the menu. With `give_back`, typing goes on in the window from before.
    fn close_panel(&mut self, give_back: bool) {
        let Some(panel) = self.panel.take() else { return };
        if give_back && unsafe { GetForegroundWindow() } == panel.hwnd {
            let _ = unsafe { SetForegroundWindow(self.before) };
        }
        drop(panel);
        self.outputs = Vec::new();
        self.menu_closed();
    }

    fn menu_closed(&mut self) {
        (self.menu_open, self.closed) = (false, Instant::now());
        self.raise(); // opening the menu may have raised only the text layer
        if !self.inside {
            self.start_timer(CLOSE, 250);
        }
    }

    /// Does what a row of the menu says.
    fn choose(&mut self, id: usize) {
        let s = &mut self.settings;
        match id {
            SHOW => self.enable(!self.settings.enabled),
            PIN => {
                s.pinned = !s.pinned;
                self.show.to = 1.0;
                self.linger();
            }
            DRAG => s.draggable = !s.draggable,
            VOLUME_KEYS_HERE => s.volume_keys = !s.volume_keys,
            APP_VOLUME => s.app_volume = !s.app_volume,
            SAVE_POWER => s.save_power = !s.save_power,
            AUTOSTART => settings::set_start_with_windows(!settings::starts_with_windows()),
            QUIT => {
                self.close_panel(true);
                return post(WM_CLOSE, 0);
            }
            TO_OUTPUTS => return self.show_page(Page::OutputSettings),
            BACK => return self.show_page(Page::Settings),
            _ => {
                let Some(output) = id.checked_sub(FIRST_OUTPUT).and_then(|i| self.outputs.get(i)) else { return };
                let _ = self.devices.choose(&output.id);
                self.update_audio();
                self.dirty = true;
                return match self.page {
                    Page::OutputSettings => self.show_page(Page::Settings),
                    _ => self.close_panel(true),
                };
            }
        }
        self.settings.save();
        self.dirty = true;
        self.show_page(Page::Settings);
    }

    /// Handles a message of the panel, or returns false to leave it to Windows.
    fn on_panel(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
        let Some(panel) = &mut self.panel else { return false };
        let under = |p: &Panel| panel::row_at(&p.rows, (lp.0 >> 16) as i16 as f32 / p.scale());
        let mut chosen = None;
        match msg {
            WM_PAINT => panel.paint(),
            WM_MOUSEMOVE => {
                if panel.hot.is_none() {
                    track_leaving(panel.hwnd);
                }
                panel.set_hot(under(panel));
            }
            MOUSE_LEAVE => panel.set_hot(None),
            WM_LBUTTONUP | WM_RBUTTONUP => chosen = under(panel),
            WM_KEYDOWN => match VIRTUAL_KEY(wp.0 as u16) {
                VK_DOWN => panel.step(1),
                VK_UP => panel.step(-1),
                VK_RETURN | VK_SPACE => chosen = panel.hot,
                VK_RIGHT => chosen = panel.hot.filter(|i| matches!(panel.rows[*i].kind, Kind::More(_))),
                VK_LEFT | VK_ESCAPE if self.page == Page::OutputSettings => self.choose(BACK),
                VK_ESCAPE => self.close_panel(true),
                _ => return false,
            },
            // Clicked elsewhere, or switched to another window.
            WM_ACTIVATE if wp.0 as u16 as u32 == WA_INACTIVE => self.close_panel(false),
            _ => return false,
        }
        if let (Some(i), Some(panel)) = (chosen, &self.panel) {
            self.choose(panel.rows[i].id);
        }
        true
    }
}

extern "system" fn panel_events(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let handled = APP.with(|app| {
        app.try_borrow_mut()
            .is_ok_and(|mut app| app.as_mut().is_some_and(|app| app.on_panel(msg, wp, lp)))
    });
    if handled { LRESULT(0) } else { unsafe { DefWindowProcW(hwnd, msg, wp, lp) } }
}

/// Asks for a message when the pointer leaves a window.
fn track_leaving(hwnd: HWND) {
    let mut track = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    let _ = unsafe { TrackMouseEvent(&mut track) };
}

/// Opens the menu, or closes it if it is open.
fn menu(hwnd: HWND, page: Page, tray: bool) {
    let mut reader = windows_core::BOOL(0);
    let _ = unsafe {
        let out = Some(&mut reader as *mut _ as _);
        SystemParametersInfoW(SPI_GETSCREENREADER, 0, out, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
    };
    let open_native = with_app(|app| {
        // A click on the icon near the clock first takes the keyboard from the menu, which closes it.
        let just_closed = tray && app.closed.elapsed() < Duration::from_millis(300);
        if app.menu_open {
            app.close_panel(true);
        } else if !just_closed && !reader.as_bool() {
            app.open_panel(page, tray);
        }
        !app.menu_open && !just_closed && reader.as_bool()
    });
    if open_native {
        native_menu(hwnd, page, tray);
    }
}

/// Windows' own menu with the same rows, because screen readers cannot see into our panel.
fn native_menu(hwnd: HWND, page: Page, tray: bool) {
    fn build(rows: &[Row], app: &mut App) -> Result<HMENU> {
        unsafe {
            let menu = CreatePopupMenu()?;
            for Row { id, text, kind, gap } in rows {
                if *gap {
                    AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
                }
                // An ampersand would underline the next letter.
                let text = HSTRING::from(text.replace('&', "&&"));
                match kind {
                    Kind::More(_) => {
                        let rows = app.rows(Page::Outputs);
                        AppendMenuW(menu, MF_POPUP, build(&rows, app)?.0 as usize, &text)?;
                    }
                    Kind::Toggle(true) | Kind::Choice(true) => AppendMenuW(menu, MF_CHECKED, *id, &text)?,
                    _ => AppendMenuW(menu, MF_STRING, *id, &text)?,
                }
            }
            Ok(menu)
        }
    }
    dark_menus();
    let ready = with_app(|app| {
        app.page = page;
        let rows = app.rows(page);
        let menu = build(&rows, app)?;
        app.menu_open = true;
        app.before = unsafe { GetForegroundWindow() };
        if !tray {
            app.start_opening();
        }
        Ok::<_, windows_core::Error>((menu, if tray { cursor() } else { app.below() }, app.before))
    });
    let Ok((menu, at, before)) = ready else { return };
    let chosen = unsafe {
        SetTimer(Some(hwnd), MENU, 30, None);
        // Without this the menu would not close when clicking elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let place = if tray { TPM_BOTTOMALIGN } else { TPM_CENTERALIGN };
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | place, at.x, at.y, None, hwnd, None).0;
        let _ = KillTimer(Some(hwnd), MENU);
        let _ = DestroyMenu(menu);
        if GetForegroundWindow() == hwnd {
            let _ = SetForegroundWindow(before); // typing goes on where it was
        }
        chosen as usize
    };
    with_app(|app| {
        app.menu_closed();
        if chosen != 0 {
            app.choose(chosen);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens, closes and interrupts at random, as a nervous pointer would.
    #[test]
    fn no_sequence_of_moves_breaks_the_shape() {
        let mut seed = 7u32;
        let mut random = |n: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) % n
        };
        let mut springs = [Spring::at(0.0), Spring::at(0.0), Spring::at(0.0)];
        let mut sag = Droplet::default();
        for _ in 0..400_000 {
            for s in &mut springs {
                if random(12) == 0 {
                    s.to = random(2) as f32;
                }
                s.step((1 + random(16)) as f32 / 1000.0);
            }
            sag.step(springs[1].v.abs() * PULL, 1.0 / 60.0);
            let form = render::form(springs[0].x, springs[1].x, springs[2].x, sag.x);
            assert!(form.w > 0.0 && form.h > 0.0, "{} x {}", form.w, form.h);
        }
    }

    #[test]
    fn volume_keys_move_in_even_steps() {
        let percent = |level: f32, up| (next_step(level / 100.0, up) * 100.0).round();
        assert_eq!((percent(65.2, true), percent(65.2, false)), (66.0, 64.0));
        assert_eq!((percent(66.0, true), percent(66.0, false)), (68.0, 64.0));
        assert_eq!((percent(65.9999, true), percent(66.0001, false)), (68.0, 64.0));
        assert_eq!((percent(99.0, true), percent(100.0, true), percent(1.0, false)), (100.0, 100.0, 0.0));
    }

    #[test]
    fn long_titles_glide_to_their_end_and_back() {
        assert_eq!(glide(0.3, 64.0), 0.0);
        assert_eq!(glide(1.6, 64.0), 32.0);
        assert_eq!(glide(2.9, 64.0), 64.0);
        assert!((glide(4.2, 64.0) - 32.0).abs() < 0.01);
        assert!(glide(5.3, 64.0) < 0.01, "starts over");
    }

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
