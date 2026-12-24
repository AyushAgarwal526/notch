//! The menu: a small frosted panel with one setting per row. It exists only while it is open.

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{BOOL, Result, w};

use crate::render::{Renderer, WHITE};

const WIDTH: f32 = 208.0;
const ROW: f32 = 27.0;
/// Around all rows, and between groups of them. Space separates them well enough without lines.
const PAD: f32 = 6.0;
const INSET: f32 = 10.0;
/// Darkens the glass, so that the text stays readable over a white window.
const TINT: f32 = 0.55;

pub enum Kind {
    Toggle(bool),
    /// One of several, with a tick on the current one.
    Choice(bool),
    /// Leads to more rows; the text says what is chosen there.
    More(String),
    Back,
    Action,
}

pub struct Row {
    pub id: usize,
    pub text: String,
    pub kind: Kind,
    /// Starts a new group.
    pub gap: bool,
}

/// Where the panel hangs or stands, in pixels: below the notch, or above the icon near the clock.
#[derive(Clone, Copy)]
pub enum Place {
    Below(POINT),
    Above(POINT),
}

pub struct Panel {
    pub hwnd: HWND,
    pub rows: Vec<Row>,
    /// The row under the pointer or chosen with the arrow keys.
    pub hot: Option<usize>,
    renderer: Renderer,
    accent: [f32; 3],
    place: Place,
}

impl Drop for Panel {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

/// Upper edge of every row, and of what follows the last one.
fn tops(rows: &[Row]) -> Vec<f32> {
    let mut y = PAD;
    let mut tops = Vec::with_capacity(rows.len() + 1);
    for row in rows {
        if row.gap {
            y += PAD;
        }
        tops.push(y);
        y += ROW;
    }
    tops.push(y);
    tops
}

/// The row at height `y`.
pub fn row_at(rows: &[Row], y: f32) -> Option<usize> {
    tops(rows)[..rows.len()].iter().position(|top| y >= *top && y < top + ROW)
}

impl Panel {
    /// `events` handles the messages of its window. There is room for `more` rows too, because it
    /// keeps its size: a window that changes it shows a frame without its text.
    pub fn open(
        rows: Vec<Row>,
        more: usize,
        scale: f32,
        accent: [f32; 3],
        place: Place,
        events: WNDPROC,
    ) -> Result<Self> {
        let height = tops(&rows)[rows.len()].max(PAD + ROW * more as f32) + PAD;
        let renderer = Renderer::sized(scale, (WIDTH * scale) as u32, (height * scale).ceil() as u32)?;
        let size = renderer.size;
        let hwnd = unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None)?.into();
            let class = w!("NotchMenu");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: events,
                hInstance: instance,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: class,
                ..Default::default()
            });
            let style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
            let hwnd =
                CreateWindowExW(style, class, w!("Notch settings"), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance), None)?;
            // Windows draws the frosted glass, the round corners and the shadow, and here no border.
            for (attribute, value) in [
                (DWMWA_USE_IMMERSIVE_DARK_MODE, 1),
                (DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0 as u32),
                (DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE),
            ] {
                let _ = DwmSetWindowAttribute(hwnd, attribute, &value as *const u32 as _, 4);
            }
            let everywhere = MARGINS { cxLeftWidth: -1, ..Default::default() };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &everywhere);
            hwnd
        };
        let panel = Self { hwnd, rows, hot: None, renderer, accent, place };
        // Shown at once, the bare glass would flash up before the text is on it. So it stays out of
        // sight until both are ready.
        panel.cloak(true);
        panel.arrange(size)?;
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd); // to hear the keyboard, and of clicks elsewhere
            // Only now: a window without the focus gets plain grey, and would keep it.
            let glass = DWMSBT_TRANSIENTWINDOW.0;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &glass as *const i32 as _, 4);
            panel.draw()?;
            let _ = DwmFlush();
        }
        panel.cloak(false);
        Ok(panel)
    }

    fn cloak(&self, on: bool) {
        let on = BOOL::from(on);
        let _ = unsafe { DwmSetWindowAttribute(self.hwnd, DWMWA_CLOAK, &on as *const BOOL as _, 4) };
    }

    /// Shows other rows, or the same with other values.
    pub fn update(&mut self, rows: Vec<Row>) {
        if rows.len() != self.rows.len() {
            self.hot = None;
        }
        self.rows = rows;
        let _ = self.draw();
    }

    pub fn set_hot(&mut self, hot: Option<usize>) {
        if hot != self.hot {
            self.hot = hot;
            let _ = self.draw();
        }
    }

    /// Moves the highlight by one row, around the ends.
    pub fn step(&mut self, by: isize) {
        let count = self.rows.len() as isize;
        let next = self.hot.map_or(if by > 0 { 0 } else { count - 1 }, |hot| (hot as isize + by).rem_euclid(count));
        self.set_hot(Some(next as usize));
    }

    pub fn scale(&self) -> f32 {
        self.renderer.scale
    }

    /// Answers Windows' request to paint.
    pub fn paint(&self) {
        let _ = unsafe { ValidateRect(Some(self.hwnd), None) };
        self.present();
    }

    fn present(&self) {
        let SIZE { cx, cy } = self.renderer.size;
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            let _ = BitBlt(dc, 0, 0, cx, cy, Some(self.renderer.dc), 0, 0, SRCCOPY);
            ReleaseDC(Some(self.hwnd), dc);
        }
    }

    fn arrange(&self, SIZE { cx, cy }: SIZE) -> Result<()> {
        let (at, y) = match self.place {
            Place::Below(at) => (at, at.y),
            Place::Above(at) => (at, at.y - cy),
        };
        unsafe {
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut info);
            let RECT { left, top, right, bottom } = info.rcWork;
            let x = (at.x - cx / 2).min(right - cx).max(left);
            let y = y.min(bottom - cy).max(top);
            SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, cx, cy, SWP_NOACTIVATE | SWP_NOCOPYBITS)
        }
    }

    fn draw(&self) -> Result<()> {
        self.renderer.fill(|r| draw_rows(r, &self.rows, self.hot, self.accent))?;
        self.present();
        Ok(())
    }
}

fn draw_rows(r: &Renderer, rows: &[Row], hot: Option<usize>, accent: [f32; 3]) {
    let end = WIDTH - PAD - INSET;
    r.block([0.0, 0.0, WIDTH, 2000.0], 0.0, [0.0; 3], TINT);
    for (i, (row, top)) in rows.iter().zip(tops(rows)).enumerate() {
        let cy = top + ROW / 2.0;
        if hot == Some(i) {
            r.block([PAD, top, WIDTH - PAD, top + ROW], 5.0, WHITE, 0.09);
        }
        let text = |left, right, a| r.label(&row.text, left, right, cy, false, a);
        let start = PAD + INSET;
        match &row.kind {
            Kind::Toggle(on) => {
                text(start, end - 30.0, 0.95);
                // Dark on the accent, white on grey: the knob stands out on both.
                let (track, a, knob, x) =
                    if *on { (accent, 1.0, [0.06; 3], end - 6.0) } else { (WHITE, 0.22, WHITE, end - 16.0) };
                r.block([end - 22.0, cy - 6.0, end, cy + 6.0], 6.0, track, a);
                r.block([x - 4.0, cy - 4.0, x + 4.0, cy + 4.0], 4.0, knob, 0.95);
            }
            Kind::Choice(on) => {
                text(start, end - 18.0, if *on { 0.95 } else { 0.75 });
                if *on {
                    r.glyph('\u{E73E}', end - 5.0, cy, 0.7, accent, 1.0);
                }
            }
            Kind::More(now) => {
                text(start, start + 60.0, 0.95);
                r.label(now, start + 60.0, end - 13.0, cy, true, 0.70);
                r.glyph('\u{E76C}', end - 3.0, cy, 0.55, WHITE, 0.70);
            }
            Kind::Back => {
                r.glyph('\u{E76B}', start + 3.0, cy, 0.55, WHITE, 0.70);
                text(start + 14.0, end, 0.70);
            }
            Kind::Action => text(start, end, 0.95),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<Row> {
        let row = |id, text: &str, kind, gap| Row { id, text: text.into(), kind, gap };
        vec![
            row(9, "Output", Kind::More("Speakers".into()), false),
            row(1, "Show notch", Kind::Toggle(true), true),
            row(2, "Pin", Kind::Toggle(false), false),
            row(8, "Quit", Kind::Action, true),
        ]
    }

    #[test]
    fn every_row_can_be_hit_and_gaps_belong_to_none() {
        let (rows, tops) = (rows(), tops(&rows()));
        for (i, top) in tops[..rows.len()].iter().enumerate() {
            assert_eq!(row_at(&rows, top + ROW / 2.0), Some(i));
        }
        assert_eq!(row_at(&rows, 1.0), None);
        assert_eq!(row_at(&rows, tops[1] - 1.0), None, "between the groups");
        assert_eq!(row_at(&rows, tops[rows.len()] + 1.0), None);
    }
}
