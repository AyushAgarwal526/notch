//! Draws the text, icons, cover and sliders with Direct2D's software rasteriser, and only when one of
//! them changes. Everything that moves all the time is in `glass`, on the graphics chip.
//! Drawing into a memory bitmap and copying it to GDI is much faster than Direct2D's own GDI target.

use std::sync::Arc;

use windows::Media::MediaPlaybackAutoRepeatMode as Repeat;
use windows::Win32::Foundation::{RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows_core::{PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::apps;
use crate::audio::Volume;
use crate::media::{ART, Art, Media, PLAIN, Player, SECOND};

// All sizes are in DIPs, measured from the left edge of the notch's body.
pub struct Size {
    pub w: f32,
    pub h: f32,
    radius: f32,
    pub ear: f32,
}
const REST: Size = Size { w: 48.0, h: 3.0, radius: 2.0, ear: 1.0 };
const COMPACT: Size = Size { w: 136.0, h: 24.0, radius: 10.0, ear: 6.0 };
pub const OPEN: Size = Size { w: 264.0, h: 90.0, radius: 18.0, ear: 8.0 };
/// Open with nothing playing: one row of shortcuts and volume.
const IDLE: Size = Size { w: 208.0, h: 40.0, radius: 15.0, ear: 8.0 };

const PAD: f32 = 12.0;
const COVER: f32 = 32.0;
const RIGHT: f32 = OPEN.w - PAD;
const SEEK_ROW: f32 = 56.0;
const BUTTON_ROW: f32 = 75.0;
/// Half the area that takes a click; the icon in it is much smaller.
const BUTTON: f32 = 12.0;
/// All icons have this size, relative to the icon font's 16.
const ICON: f32 = 0.64;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    Prev,
    Play,
    Next,
    Shuffle,
    Repeat,
    Mute,
    Seek,
    Volume,
    Cover,
    /// Not a control: a long title glides while the pointer is on it.
    Title,
    /// Switches to another open player.
    Player(usize),
    /// Switches the slider between the system's and the app's volume.
    Scope,
    /// Lists the sound outputs.
    Output,
    Spotify,
    YouTube,
}

/// The buttons for what is playing, with their centres. Shuffle and repeat only where the app has them.
fn buttons(m: &Media) -> Vec<(Hit, f32, f32)> {
    if !m.active {
        let y = IDLE.h / 2.0;
        return vec![
            (Hit::Spotify, 21.0, y),
            (Hit::YouTube, 48.0, y),
            (Hit::Mute, 86.0, y),
            (Hit::Output, IDLE.w - PAD - 6.0, y),
        ];
    }
    let mut row = vec![Hit::Prev, Hit::Play, Hit::Next];
    if m.can_shuffle || m.can_repeat {
        row.insert(0, Hit::Shuffle);
        row.push(Hit::Repeat);
    }
    let mut all: Vec<_> = row
        .into_iter()
        .enumerate()
        .map(|(i, hit)| (hit, 17.0 + 23.0 * i as f32, BUTTON_ROW))
        .collect();
    all.push((Hit::Mute, 137.0, BUTTON_ROW));
    all.push((Hit::Output, RIGHT - 26.0, BUTTON_ROW));
    all.push((Hit::Scope, RIGHT - 6.0, BUTTON_ROW));
    // With several players open, their icons sit above the bars, like tabs.
    for (i, player) in shown_players(m).rev().enumerate() {
        all.push((Hit::Player(player), RIGHT - 7.0 - PLAYER_GAP * i as f32, 18.0));
    }
    all
}

const PLAYER_GAP: f32 = 22.0;

/// Up to three players, including the current one. One alone needs no icon.
fn shown_players(m: &Media) -> std::ops::Range<usize> {
    let count = m.players.len();
    if count < 2 {
        return 0..0;
    }
    let first = m.current.saturating_sub(2).min(count.saturating_sub(3));
    first..count.min(first + 3)
}

/// Left and right end of the title.
fn title_place(m: &Media) -> (f32, f32) {
    let icons = shown_players(m).len() as f32 * PLAYER_GAP;
    (PAD + COVER + 10.0, RIGHT - icons.max(38.0) - 10.0)
}

/// Left end, right end and centre y of a slider.
fn line(slider: Hit, m: &Media) -> (f32, f32, f32) {
    if slider == Hit::Seek {
        // Room for the times on both sides.
        let label = match m.length / SECOND {
            ..=0 => 0.0,
            1..3600 => 34.0,
            _ => 48.0,
        };
        (PAD + label, RIGHT - label, SEEK_ROW)
    } else if m.active {
        (151.0, RIGHT - 39.0, BUTTON_ROW)
    } else {
        (100.0, IDLE.w - PAD - 19.0, IDLE.h / 2.0)
    }
}

/// What lies under a point of the open notch.
pub fn hit(m: &Media, x: f32, y: f32) -> Option<Hit> {
    let on = |slider| {
        let (left, right, cy) = line(slider, m);
        x >= left - 4.0 && x <= right + 4.0 && (y - cy).abs() <= 7.0
    };
    let inside = |from: f32| (PAD..=PAD + COVER).contains(&from);
    if m.active && on(Hit::Seek) {
        Some(Hit::Seek)
    } else if on(Hit::Volume) {
        Some(Hit::Volume)
    } else if m.active && inside(x) && inside(y) {
        Some(Hit::Cover)
    } else {
        // Where two are close together, the nearer one counts.
        let away = |b: &(Hit, f32, f32)| (x - b.1).abs().max((y - b.2).abs());
        let (left, right) = title_place(m);
        let title = m.active && x >= left && x <= right && y > 9.0 && y < 31.0;
        let near = buttons(m).into_iter().filter(|b| away(b) <= BUTTON);
        let button = near.min_by(|a, b| away(a).total_cmp(&away(b))).map(|(hit, ..)| hit);
        button.or(title.then_some(Hit::Title))
    }
}

/// Whether the app allows a control right now.
pub fn usable(hit: Hit, m: &Media) -> bool {
    match hit {
        Hit::Prev => m.can_prev,
        Hit::Play => m.can_toggle,
        Hit::Next => m.can_next,
        Hit::Shuffle => m.can_shuffle,
        Hit::Repeat => m.can_repeat,
        Hit::Seek => m.can_seek && m.length > 0,
        _ => true,
    }
}

/// Where along a slider `x` falls, from 0 to 1.
pub fn fraction(slider: Hit, m: &Media, x: f32) -> f32 {
    let (left, right, _) = line(slider, m);
    ((x - left) / (right - left)).clamp(0.0, 1.0)
}

/// How far the bottom edge can hang down, in DIPs.
pub const MAX_SAG: f32 = 10.0;

pub struct View<'a> {
    /// How far the bottom edge hangs down like a drop, in DIPs.
    pub sag: f32,
    pub media: &'a Media,
    pub position: i64,
    pub system: Volume,
    /// The app's own volume, if it has one, and whether the slider sets that.
    pub own: Option<Volume>,
    pub use_own: bool,
    /// Whether the output is headphones.
    pub headphones: bool,
    /// How far a long title has moved, in DIPs.
    pub glide: f32,
    /// 1 shows the volume in the medium notch, after a volume key.
    pub pop: f32,
    /// 0 is the idle sliver, 1 the compact notch.
    pub show: f32,
    /// 1 is fully open.
    pub open: f32,
    /// What it opens to: 0 the shortcuts, 1 the player.
    pub full: f32,
    pub hot: Option<Hit>,
    pub down: Option<Hit>,
}

/// What to redraw. The parts change often, and cost a fraction of everything.
#[derive(Clone, Copy, PartialEq)]
pub enum Part {
    All,
    Title,
    Progress,
}

const EVERYWHERE: D2D_RECT_F =
    D2D_RECT_F { left: f32::MIN, top: f32::MIN, right: f32::MAX, bottom: f32::MAX };

/// The notch's outline.
pub struct Form {
    pub w: f32,
    pub h: f32,
    r: f32,
    pub ear: f32,
    pub sag: f32,
}

pub fn form(show: f32, open: f32, full: f32, sag: f32) -> Form {
    let between = |f: fn(&Size) -> f32| {
        mix(mix(f(&REST), f(&COMPACT), show), mix(f(&IDLE), f(&OPEN), full), open)
    };
    let h = between(|s| s.h);
    // A small notch can only hold a small drop.
    let sag = sag.clamp(-0.3 * h, MAX_SAG.min(0.4 * h));
    let r = (between(|s| s.radius) + sag).clamp(1.0, h - 1.0);
    Form { w: between(|s| s.w), h, r, ear: between(|s| s.ear), sag }
}

/// Right edge, centre y, height and width of the waveform. With several players, their icons take
/// the upper half of its place.
pub fn bars_place(m: &Media, w: f32, open: f32) -> (f32, f32, f32, f32) {
    let (cy, tall) = if m.players.len() > 1 { (38.0, 12.0) } else { (PAD + COVER / 2.0, 26.0) };
    (w - mix(10.0, PAD, open), mix(12.0, cy, open), mix(12.0, tall, open), mix(23.0, 38.0, open))
}

pub fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F { left, top, right, bottom }
}

fn point(x: f32, y: f32) -> Vector2 {
    Vector2 { x, y }
}

fn clock(ticks: i64) -> String {
    let s = ticks / SECOND;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub const WHITE: [f32; 3] = [1.0; 3];
const SPOTIFY: [f32; 3] = [0.114, 0.725, 0.329];
const YOUTUBE: [f32; 3] = [1.0, 0.0, 0.0];

pub struct Renderer {
    factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    target: ID2D1RenderTarget,
    canvas: IWICBitmap,
    brush: ID2D1SolidColorBrush,
    title: IDWriteTextFormat,
    artist: IDWriteTextFormat,
    time: IDWriteTextFormat,
    time_end: IDWriteTextFormat,
    icon: IDWriteTextFormat,
    cover: Option<(Arc<Art>, ID2D1BitmapBrush)>,
    /// The area being redrawn; texts outside it are skipped.
    clip: D2D_RECT_F,
    pub dc: HDC,
    bitmap: HBITMAP,
    /// The memory behind `bitmap`, `stride` bytes per row.
    bits: *mut u8,
    stride: usize,
    pub size: SIZE,
    pub scale: f32,
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

impl Renderer {
    /// For the notch at its largest.
    pub fn new(scale: f32) -> Result<Self> {
        // An even width, so that the middle falls between two pixels.
        let width = ((OPEN.w / 2.0 + OPEN.ear) * scale).ceil() as u32 * 2 + 2;
        let height = ((OPEN.h + MAX_SAG) * scale).ceil() as u32;
        Self::sized(scale, width, height)
    }

    /// For anything else of this size, in pixels.
    pub fn sized(scale: f32, width: u32, height: u32) -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None)?; // the compositor reads outlines too
            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let canvas =
                wic.CreateBitmap(width, height, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
            let target = factory.CreateWicBitmapRenderTarget(
                &canvas,
                &D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                    pixelFormat: PIXELS,
                    dpiX: 96.0 * scale,
                    dpiY: 96.0 * scale,
                    ..Default::default()
                },
            )?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = target.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)?;

            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let format = |font: PCWSTR, weight, size, align| -> Result<IDWriteTextFormat> {
                let f = dwrite.CreateTextFormat(
                    font,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!(""),
                )?;
                f.SetTextAlignment(align)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let cut = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                };
                f.SetTrimming(&cut, &dwrite.CreateEllipsisTrimmingSign(&f)?)?;
                Ok(f)
            };
            let text = w!("Segoe UI Variable Text");
            let (left, right) = (DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING);
            let title = format(text, DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.0, left)?;
            let artist = format(text, DWRITE_FONT_WEIGHT_NORMAL, 11.5, left)?;
            let small = w!("Segoe UI Variable Small");
            let time = format(small, DWRITE_FONT_WEIGHT_NORMAL, 10.5, left)?;
            let time_end = format(small, DWRITE_FONT_WEIGHT_NORMAL, 10.5, right)?;
            let icon = format(
                w!("Segoe Fluent Icons"),
                DWRITE_FONT_WEIGHT_NORMAL,
                16.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;

            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // negative: top row first
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            SelectObject(dc, bitmap.into());

            Ok(Self {
                factory,
                dwrite,
                target,
                canvas,
                brush,
                title,
                artist,
                time,
                time_end,
                icon,
                cover: None,
                clip: EVERYWHERE,
                dc,
                bitmap,
                bits: bits.cast(),
                stride: width as usize * 4,
                size: SIZE { cx: width as i32, cy: height as i32 },
                scale,
            })
        }
    }

    /// Draws into the top-left of `dc`. Returns the size used and the area that changed, in pixels.
    /// If only a `part` is drawn, the rest must be as it was in the previous call.
    pub fn draw(&mut self, v: &View, part: Part) -> Result<(SIZE, RECT)> {
        let form = form(v.show, v.open, v.full, v.sag);
        let Form { w, h, ear, sag, .. } = form;
        // An even width keeps the notch exactly centred while it changes size.
        let half = ((w / 2.0 + ear) * self.scale).ceil() as i32;
        let size = SIZE { cx: half * 2, cy: ((h + sag.max(0.0)) * self.scale).ceil() as i32 };
        let left = half as f32 / self.scale - w / 2.0;
        self.clip = match part {
            Part::All => EVERYWHERE,
            Part::Title => {
                let (from, to) = title_place(v.media);
                rect(from, 9.0, to, 39.0)
            }
            Part::Progress => rect(PAD - 6.0, SEEK_ROW - 9.0, RIGHT + 6.0, SEEK_ROW + 9.0),
        };
        // Whole pixels, so that parts meet the rest without a seam.
        let px = |dip: f32, max: i32| (dip * self.scale).clamp(0.0, max as f32);
        let area = RECT {
            left: px(self.clip.left + left, size.cx).floor() as i32,
            top: px(self.clip.top, size.cy).floor() as i32,
            right: px(self.clip.right + left, size.cx).ceil() as i32,
            bottom: px(self.clip.bottom, size.cy).ceil() as i32,
        };
        if area.right <= area.left || area.bottom <= area.top {
            return Ok((size, area)); // the notch is too small to show this part
        }

        let _ = self.load_cover(v.media.art.as_ref()); // without it there is still the rest
        let accent = v.media.art.as_ref().map_or(PLAIN.0, |a| a.accent);
        unsafe {
            let t = &self.target;
            t.BeginDraw();
            t.SetTransform(&Matrix3x2::identity());
            let dip = |px: i32| px as f32 / self.scale;
            let changed = rect(dip(area.left), dip(area.top), dip(area.right), dip(area.bottom));
            t.PushAxisAlignedClip(&changed, D2D1_ANTIALIAS_MODE_ALIASED);
            t.Clear(None);
            t.SetTransform(&Matrix3x2::translation(left, 0.0));
            // Too faint to see, but Windows sends the mouse only to pixels that are not empty.
            t.FillGeometry(&self.shape(&form)?, self.paint([0.0; 3], 1.0 / 255.0), None);

            t.PushAxisAlignedClip(&rect(0.0, 0.0, w, h), D2D1_ANTIALIAS_MODE_ALIASED);
            let seen = v.show.max(v.open);
            // The shortcuts have no cover.
            let pop = v.pop * (1.0 - v.open);
            let cover = seen * mix(1.0, v.full, v.open) * (1.0 - pop);
            if cover > 0.01 {
                self.draw_cover(v, cover);
            }
            if pop > 0.01 {
                self.draw_volume(v, w, pop * v.show);
            }
            // Before this point the controls would be cut off at the bottom edge.
            let reveal = ((v.open - 0.8) / 0.2).clamp(0.0, 1.0);
            if reveal > 0.0 {
                self.draw_player(v, accent, reveal * v.full);
                self.draw_controls(v, accent, reveal);
            }
            t.PopAxisAlignedClip();
            t.PopAxisAlignedClip();
            t.EndDraw(None, None)?;

            let (cols, rows) = (area.right - area.left, area.bottom - area.top);
            let source = WICRect { X: area.left, Y: area.top, Width: cols, Height: rows };
            let first = self.bits.add(area.top as usize * self.stride + area.left as usize * 4);
            let bytes = (rows as usize - 1) * self.stride + cols as usize * 4;
            let copy = std::slice::from_raw_parts_mut(first, bytes);
            self.canvas.CopyPixels(&source, self.stride as u32, copy)?;
        }
        Ok((size, area))
    }

    /// Clears everything and lets `draw` fill it.
    pub fn fill(&self, draw: impl FnOnce(&Self)) -> Result<()> {
        unsafe {
            self.target.BeginDraw();
            self.target.Clear(None);
            draw(self);
            self.target.EndDraw(None, None)?;
            let all = std::slice::from_raw_parts_mut(self.bits, self.stride * self.size.cy as usize);
            self.canvas.CopyPixels(std::ptr::null(), self.stride as u32, all)
        }
    }

    /// A box with round corners, or a pill or a dot if `r` is half its height.
    pub fn block(&self, [left, top, right, bottom]: [f32; 4], r: f32, color: [f32; 3], a: f32) {
        let block = rounded(rect(left, top, right, bottom), r);
        unsafe { self.target.FillRoundedRectangle(&block, self.paint(color, a)) };
    }

    /// One line of the smaller text, cut short with an ellipsis if it does not fit.
    pub fn label(&self, s: &str, left: f32, right: f32, cy: f32, at_end: bool, a: f32) {
        let format = if at_end { &self.time_end } else { &self.artist };
        self.text(s, format, rect(left, cy - 9.0, right, cy + 9.0), self.paint(WHITE, a));
    }

    fn paint(&self, [r, g, b]: [f32; 3], a: f32) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&D2D1_COLOR_F { r, g, b, a }) };
        &self.brush
    }

    /// Flat top with flared ears, rounded bottom that can hang down in the middle.
    pub fn shape(&self, &Form { w, h, r, ear, sag }: &Form) -> Result<ID2D1PathGeometry> {
        unsafe {
            let path = self.factory.CreatePathGeometry()?;
            let sink = path.Open()?;
            let arc = |x, y, r, sweep| {
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: point(x, y),
                    size: D2D_SIZE_F { width: r, height: r },
                    rotationAngle: 0.0,
                    sweepDirection: sweep,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                })
            };
            let (cw, ccw) = (D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE);
            sink.BeginFigure(point(-ear, 0.0), D2D1_FIGURE_BEGIN_FILLED);
            arc(0.0, ear, ear, cw);
            sink.AddLine(point(0.0, h - r));
            arc(r, h, r, ccw);
            let (middle, low) = (w / 2.0, h + sag);
            let reach = (middle - r) * 0.5;
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: point(r + reach, h),
                point2: point(middle - reach, low),
                point3: point(middle, low),
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: point(middle + reach, low),
                point2: point(w - r - reach, h),
                point3: point(w - r, h),
            });
            arc(w, h - r, r, ccw);
            sink.AddLine(point(w, ear));
            arc(w + ear, 0.0, ear, cw);
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            Ok(path)
        }
    }

    fn load_cover(&mut self, art: Option<&Arc<Art>>) -> Result<()> {
        let same = match (&self.cover, art) {
            (Some((old, _)), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        if same {
            return Ok(());
        }
        self.cover = None;
        if let Some(art) = art {
            let size = D2D_SIZE_U { width: ART, height: ART };
            let props = D2D1_BITMAP_PROPERTIES { pixelFormat: PIXELS, dpiX: 96.0, dpiY: 96.0 };
            let brush = unsafe {
                let bitmap =
                    self.target.CreateBitmap(size, Some(art.pixels.as_ptr().cast()), ART * 4, &props)?;
                self.target.CreateBitmapBrush(&bitmap, None, None)?
            };
            self.cover = Some((art.clone(), brush));
        }
        Ok(())
    }

    fn draw_cover(&self, v: &View, alpha: f32) {
        let open = v.open;
        let (x, y, side) = (mix(6.0, PAD, open), mix(4.0, PAD, open), mix(16.0, COVER, open));
        let frame = rounded(rect(x, y, x + side, y + side), mix(4.0, OPEN.radius - PAD, open));
        unsafe {
            if let Some((_, brush)) = &self.cover {
                let k = side / ART as f32;
                brush.SetTransform(&Matrix3x2 { m11: k, m12: 0.0, m21: 0.0, m22: k, m31: x, m32: y });
                brush.SetOpacity(alpha);
                self.target.FillRoundedRectangle(&frame, brush);
            } else {
                self.target.FillRoundedRectangle(&frame, self.paint(WHITE, 0.10 * alpha));
                self.glyph('\u{EC4F}', x + side / 2.0, y + side / 2.0, side / COVER * 0.9, WHITE, 0.6 * alpha);
            }
            if v.hot == Some(Hit::Cover) {
                self.target.FillRoundedRectangle(&frame, self.paint([0.0; 3], 0.55 * alpha));
                self.glyph('\u{E8A7}', x + side / 2.0, y + side / 2.0, 0.8, WHITE, alpha);
            }
        }
    }

    /// How much of a title does not fit, in DIPs.
    pub fn title_overflow(&self, m: &Media) -> f32 {
        let (from, to) = title_place(m);
        let text: Vec<u16> = m.title.encode_utf16().collect();
        let mut size = DWRITE_TEXT_METRICS::default();
        unsafe {
            if let Ok(layout) = self.dwrite.CreateTextLayout(&text, &self.title, f32::MAX, 20.0) {
                let _ = layout.GetMetrics(&mut size);
            }
        }
        (size.width - (to - from)).max(0.0)
    }

    /// The level after a volume key, in the medium notch.
    fn draw_volume(&self, v: &View, w: f32, a: f32) {
        let (level, cy) = (if v.system.muted { 0.0 } else { v.system.level }, COMPACT.h / 2.0);
        let line = |to| rounded(rect(27.0, cy - 1.25, to, cy + 1.25), 1.25);
        let end = w - 34.0;
        self.glyph(if v.system.muted { '\u{E74F}' } else { '\u{E767}' }, 14.0, cy, ICON, WHITE, a);
        unsafe {
            self.target.FillRoundedRectangle(&line(end), self.paint(WHITE, 0.24 * a));
            if level > 0.0 {
                let fill = line(mix(29.5, end, level));
                self.target.FillRoundedRectangle(&fill, self.paint([0.92; 3], a));
            }
        }
        let number = format!("{:.0}", level * 100.0);
        self.text(&number, &self.time_end, rect(end, cy - 8.0, w - 11.0, cy + 8.0), self.paint(WHITE, 0.9 * a));
    }

    /// An app's icon, or a note if it has none.
    fn draw_icon(&self, player: &Player, cx: f32, cy: f32, side: f32, a: f32) {
        let area = rect(cx - side / 2.0, cy - side / 2.0, cx + side / 2.0, cy + side / 2.0);
        let size = D2D_SIZE_U { width: apps::ICON, height: apps::ICON };
        let props = D2D1_BITMAP_PROPERTIES { pixelFormat: PIXELS, dpiX: 96.0, dpiY: 96.0 };
        let bitmap = player.icon.as_ref().and_then(|icon| unsafe {
            self.target.CreateBitmap(size, Some(icon.as_ptr().cast()), apps::ICON * 4, &props).ok()
        });
        match bitmap {
            Some(bitmap) => unsafe {
                let smooth = D2D1_BITMAP_INTERPOLATION_MODE_LINEAR;
                self.target.DrawBitmap(&bitmap, Some(&area), a, smooth, None);
            },
            None => self.glyph('\u{EC4F}', cx, cy, side / 16.0, WHITE, a),
        }
    }

    fn draw_player(&self, v: &View, accent: [f32; 3], a: f32) {
        let m = v.media;
        if !m.active {
            return;
        }
        let ink = |x| self.paint(WHITE, x * a);
        let title = if m.title.is_empty() { "Unknown title" } else { &m.title };
        // With no second line, centre the title against the cover.
        let top = if m.artist.is_empty() { 19.0 } else { 11.0 };
        let (from, to) = title_place(m);
        let area = rect(from, top, to, top + 18.0);
        if v.glide > 0.0 {
            // Wide enough not to be cut short; the clip hides the rest.
            let moved = rect(from - v.glide, top, from + 4000.0, top + 18.0);
            unsafe { self.target.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_ALIASED) };
            self.text(title, &self.title, moved, ink(0.96));
            unsafe { self.target.PopAxisAlignedClip() };
        } else {
            self.text(title, &self.title, area, ink(0.96));
        }
        self.text(&m.artist, &self.artist, rect(from, 28.0, to, 44.0), ink(0.80));

        let timed = m.length > 0;
        let done = if timed { v.position as f32 / m.length as f32 } else { 0.0 };
        self.slider(v, Hit::Seek, done, accent, a);
        if timed {
            let row = |left, right| rect(left, SEEK_ROW - 8.0, right, SEEK_ROW + 8.0);
            self.text(&clock(v.position), &self.time, row(PAD, PAD + 48.0), ink(0.80));
            self.text(&clock(m.length), &self.time_end, row(RIGHT - 48.0, RIGHT), ink(0.80));
        }
    }

    /// The row of buttons, and the volume.
    fn draw_controls(&self, v: &View, accent: [f32; 3], a: f32) {
        let m = v.media;
        let volume = v.own.filter(|_| v.use_own).unwrap_or(v.system);
        for (hit, cx, cy) in buttons(m) {
            let on = usable(hit, m);
            let hot = on && v.hot == Some(hit);
            // No circles: a control brightens and grows a little under the pointer.
            let size = match (on && v.down == Some(hit), hot) {
                (true, _) => 0.92,
                (false, true) => 1.1,
                _ => 1.0,
            };
            let lit = match (on, hot) {
                (false, _) => 0.30,
                (true, true) => 1.0,
                (true, false) => 0.85,
            } * a;
            let glyph = |c, color| self.glyph(c, cx, cy, ICON * size, color, lit);
            // Modes that are on get the accent colour, and a dot for those who cannot see it.
            let mode = |c, active: bool| {
                glyph(c, if active { accent } else { WHITE });
                if active {
                    let dot = D2D1_ELLIPSE { point: point(cx, cy + 9.0), radiusX: 1.2, radiusY: 1.2 };
                    unsafe { self.target.FillEllipse(&dot, self.paint(accent, a)) };
                }
            };
            match hit {
                Hit::Prev => glyph('\u{F8AC}', WHITE),
                Hit::Next => glyph('\u{F8AD}', WHITE),
                Hit::Play => glyph(if m.playing { '\u{F8AE}' } else { '\u{F5B0}' }, WHITE),
                Hit::Mute => glyph(if volume.muted { '\u{E74F}' } else { '\u{E767}' }, WHITE),
                Hit::Output => glyph(if v.headphones { '\u{E7F6}' } else { '\u{E7F5}' }, WHITE),
                Hit::Shuffle => mode('\u{E8B1}', m.shuffle),
                Hit::Repeat if m.repeat == Repeat::Track => mode('\u{E8ED}', true),
                Hit::Repeat => mode('\u{E8EE}', m.repeat == Repeat::List),
                Hit::Player(i) => {
                    let a = if i == m.current { a } else if hot { 0.8 * a } else { 0.4 * a };
                    self.draw_icon(&m.players[i], cx, cy, 14.0 * size, a);
                }
                // Lit while the slider sets this app's volume only.
                Hit::Scope => {
                    let on = v.own.is_some() && v.use_own;
                    let a = if on { a } else if v.own.is_none() { 0.2 * a } else if hot { 0.75 * a } else { 0.4 * a };
                    if let Some(player) = m.players.get(m.current) {
                        self.draw_icon(player, cx, cy, 12.0 * size, a);
                    }
                }
                _ => {
                    let _ = self.logo(hit, cx, cy, 0.82 * size, if hot { a } else { 0.9 * a });
                }
            }
        }
        let level = if volume.muted { 0.0 } else { volume.level };
        // The accent colour marks the app's own volume, like its other settings.
        let color = if v.own.is_some() && v.use_own { accent } else { [0.92; 3] };
        self.slider(v, Hit::Volume, level, color, a);
    }

    /// The Spotify or YouTube mark, simplified for this size.
    fn logo(&self, hit: Hit, cx: f32, cy: f32, size: f32, a: f32) -> Result<()> {
        let at = |x: f32, y: f32| point(cx + x * size, cy + y * size);
        unsafe {
            if hit == Hit::YouTube {
                let (x, y) = (11.0 * size, 7.75 * size);
                let body = rounded(rect(cx - x, cy - y, cx + x, cy + y), 4.5 * size);
                self.target.FillRoundedRectangle(&body, self.paint(YOUTUBE, a));
                let path = self.factory.CreatePathGeometry()?;
                let sink = path.Open()?;
                sink.BeginFigure(at(-2.4, -3.7), D2D1_FIGURE_BEGIN_FILLED);
                sink.AddLine(at(4.0, 0.0));
                sink.AddLine(at(-2.4, 3.7));
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                sink.Close()?;
                self.target.FillGeometry(&path, self.paint(WHITE, a), None);
                return Ok(());
            }
            let r = 9.0 * size;
            let disc = D2D1_ELLIPSE { point: point(cx, cy), radiusX: r, radiusY: r };
            self.target.FillEllipse(&disc, self.paint(SPOTIFY, a));
            // Three waves: start, bend, end and thickness.
            for [x0, y0, x1, y1, x2, y2, thick] in [
                [-5.3, -2.3, 0.4, -4.7, 5.5, -1.4, 1.7],
                [-4.6, 0.6, 0.3, -1.3, 4.6, 1.4, 1.4],
                [-4.0, 3.2, 0.3, 1.8, 3.7, 3.8, 1.2],
            ] {
                let path = self.factory.CreatePathGeometry()?;
                let sink = path.Open()?;
                sink.BeginFigure(at(x0, y0), D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: at(x1, y1), point2: at(x2, y2) });
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                sink.Close()?;
                self.target.DrawGeometry(&path, self.paint([0.05; 3], a), thick * size, None);
            }
        }
        Ok(())
    }

    fn slider(&self, v: &View, hit: Hit, value: f32, color: [f32; 3], a: f32) {
        let (left, right, cy) = line(hit, v.media);
        let held = v.down == Some(hit) || (v.down.is_none() && v.hot == Some(hit));
        let active = held && usable(hit, v.media);
        let half = if active { 2.0 } else { 1.25 };
        let x = mix(left, right, value.clamp(0.0, 1.0));
        let line = |to| rounded(rect(left, cy - half, to, cy + half), half);
        unsafe {
            self.target.FillRoundedRectangle(&line(right), self.paint(WHITE, 0.24 * a));
            if value > 0.0 {
                self.target.FillRoundedRectangle(&line(x.max(left + 2.0 * half)), self.paint(color, a));
            }
            if active {
                let knob = D2D1_ELLIPSE { point: point(x, cy), radiusX: 4.0, radiusY: 4.0 };
                self.target.FillEllipse(&knob, self.paint(WHITE, a));
            }
        }
    }

    fn text(&self, s: &str, format: &IDWriteTextFormat, area: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        let clip = self.clip;
        if area.right < clip.left || area.left > clip.right || area.bottom < clip.top || area.top > clip.bottom {
            return;
        }
        let s: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.target.DrawText(
                &s,
                format,
                &area,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            )
        };
    }

    pub fn glyph(&self, c: char, x: f32, y: f32, scale: f32, color: [f32; 3], alpha: f32) {
        unsafe {
            let mut old = Matrix3x2::default();
            self.target.GetTransform(&mut old);
            let zoom = Matrix3x2::scale_around(scale, scale, point(x, y));
            self.target.SetTransform(&(zoom * old));
            let area = rect(x - 16.0, y - 16.0, x + 16.0, y + 16.0);
            self.text(c.encode_utf8(&mut [0; 4]), &self.icon, area, self.paint(color, alpha));
            self.target.SetTransform(&old);
        }
    }
}

const PIXELS: D2D1_PIXEL_FORMAT = D2D1_PIXEL_FORMAT {
    format: DXGI_FORMAT_B8G8R8A8_UNORM,
    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
};

fn rounded(rect: D2D_RECT_F, r: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect, radiusX: r, radiusY: r }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    #[test]
    fn clock_formats() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(65 * SECOND), "1:05");
        assert_eq!(clock(3723 * SECOND), "1:02:03");
    }

    fn players(count: usize) -> Vec<Player> {
        (0..count).map(|i| Player { app: i.to_string(), icon: None }).collect()
    }

    fn spotify() -> Media {
        Media {
            active: true,
            can_toggle: true,
            can_prev: true,
            can_next: true,
            can_seek: true,
            can_shuffle: true,
            can_repeat: true,
            length: 243 * SECOND,
            ..Default::default()
        }
    }

    #[test]
    fn each_app_gets_its_own_buttons() {
        let row = |m: &Media| buttons(m).into_iter().map(|b| b.0).collect::<Vec<_>>();
        use Hit::*;
        assert_eq!(row(&spotify()), [Shuffle, Prev, Play, Next, Repeat, Mute, Output, Scope]);
        let youtube = Media { can_shuffle: false, can_repeat: false, ..spotify() };
        assert_eq!(row(&youtube), [Prev, Play, Next, Mute, Output, Scope]);
        let two = Media { players: players(2), ..spotify() };
        assert!(row(&two).ends_with(&[Scope, Player(1), Player(0)]));
        let many = Media { players: players(5), current: 4, ..spotify() };
        assert!(row(&many).ends_with(&[Scope, Player(4), Player(3), Player(2)]));
        assert_eq!(row(&Media::default()), [Spotify, YouTube, Mute, Output]);
    }

    #[test]
    fn every_control_can_be_hit_and_sliders_clamp() {
        let long = Media { length: 9000 * SECOND, ..spotify() };
        for m in [spotify(), long, Media { players: players(3), ..spotify() }, Media::default()] {
            for (h, x, y) in buttons(&m) {
                assert_eq!(hit(&m, x, y), Some(h));
            }
            for slider in [Hit::Seek, Hit::Volume] {
                let (left, right, y) = line(slider, &m);
                if m.active || slider == Hit::Volume {
                    assert_eq!(hit(&m, (left + right) / 2.0, y), Some(slider));
                }
                assert_eq!((fraction(slider, &m, -50.0), fraction(slider, &m, 999.0)), (0.0, 1.0));
                assert_eq!(fraction(slider, &m, (left + right) / 2.0), 0.5);
            }
        }
        assert_eq!(hit(&spotify(), 30.0, 30.0), Some(Hit::Cover));
        assert_eq!(hit(&spotify(), 120.0, 20.0), Some(Hit::Title));
        assert_eq!(hit(&spotify(), 120.0, 40.0), None);
    }

    #[test]
    fn mouse_reaches_the_whole_body_and_nothing_around_it() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let media = Media::default();
        for scale in [1.0, 1.25, 2.0] {
            let mut r = Renderer::new(scale).unwrap();
            for (show, open) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)] {
                let v = View {
                    media: &media,
                    position: 0,
                    system: Volume::default(),
                    own: None,
                    use_own: false,
                    headphones: false,
                    glide: 0.0,
                    pop: 0.0,
                    show,
                    open,
                    full: 1.0,
                    sag: 0.0,
                    hot: None,
                    down: None,
                };
                let (size, _) = r.draw(&v, Part::All).unwrap();
                let alpha = |x: i32, y: i32| unsafe { *r.bits.add(y as usize * r.stride + x as usize * 4 + 3) };
                assert!((0..size.cy - 1).all(|y| alpha(size.cx / 2, y) > 0), "{scale} {show} {open}");
                assert_eq!(alpha(0, size.cy - 1), 0, "bottom corner is outside");
            }
        }
    }

    #[test]
    fn every_part_can_be_drawn_in_every_state() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let mut r = Renderer::new(1.25).unwrap();
        for media in [Media::default(), spotify()] {
            for step in 0..=40 {
                let t = step as f32 / 20.0;
                // From the tab to the medium size, and on to the open one.
                let (show, open) = (t.min(1.0), (t - 1.0).max(0.0));
                for full in [0.0, 0.5, 1.0] {
                    for part in [Part::All, Part::Title, Part::Progress] {
                        let v = View {
                            media: &media,
                            position: 0,
                            system: Volume::default(),
                            own: None,
                            use_own: false,
                            headphones: false,
                            glide: 3.0,
                            pop: 0.0,
                            show,
                            open,
                            full,
                            sag: 0.0,
                            hot: None,
                            down: None,
                        };
                        r.draw(&v, part).unwrap();
                    }
                }
            }
        }
    }

    #[test]
    fn redrawing_a_part_gives_the_same_picture_as_redrawing_all() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let title = "A title that is much too long to fit in here".to_string();
        let song = Media { title, artist: "Someone".into(), ..spotify() };
        let hours = Media { length: 9000 * SECOND, players: players(3), ..song.clone() };
        let view = |media, position: i64, glide| View {
            media,
            position: position * SECOND,
            system: Volume { level: 0.5, muted: false },
            own: None,
            use_own: false,
            headphones: false,
            glide,
            pop: 0.0,
            show: 1.0,
            open: 1.0,
            full: 1.0,
            sag: 0.0,
            hot: Some(Hit::Title),
            down: None,
        };
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            for media in [&song, &hours] {
                for (part, position, glide) in [(Part::Title, 60, 17.3), (Part::Progress, 100, 5.0)] {
                    let mut r = Renderer::new(scale).unwrap();
                    let picture = |r: &Renderer, size: SIZE| unsafe {
                        std::slice::from_raw_parts(r.bits, r.stride * size.cy as usize).to_vec()
                    };
                    let (size, _) = r.draw(&view(media, 60, 5.0), Part::All).unwrap();
                    let before = picture(&r, size);
                    r.draw(&view(media, position, glide), part).unwrap();
                    let partial = picture(&r, size);
                    r.draw(&view(media, position, glide), Part::All).unwrap();
                    assert!(partial != before, "something moved");
                    assert!(partial == picture(&r, size), "scale {scale}");
                }
            }
        }
    }

    /// Renders the main states to `target/preview.bmp`: cargo test preview -- --ignored
    #[test]
    #[ignore = "writes an image for a person to look at"]
    fn preview() {
        let mut pixels = Vec::new();
        for y in 0..ART as i32 {
            for x in 0..ART as i32 {
                let sun = (x - 60).pow(2) + (y - 36).pow(2) < 400;
                pixels.extend(if sun { [90, 190, 255, 255] } else { [150 - y as u8, 40, 70 + y as u8, 255] });
            }
        }
        let (accent, glow) = crate::media::colors(&pixels);
        let song = Media {
            playing: true,
            title: "Midnight City Lights (Extended Remaster)".into(),
            artist: "The Quiet Hours".into(),
            art: Some(Arc::new(Art { pixels, accent, glow })),
            shuffle: true,
            repeat: Repeat::Track,
            ..spotify()
        };
        let video = Media {
            can_shuffle: false,
            can_repeat: false,
            playing: false,
            length: 7805 * SECOND,
            title: "How Glass Is Made".into(),
            artist: "Workshop Weekly".into(),
            ..song.clone()
        };
        let live = Media { can_seek: false, length: 0, can_next: false, artist: String::new(), art: None, ..video.clone() };
        let none = Media::default();
        let base = View {
            media: &song,
            position: 81 * SECOND,
            system: Volume { level: 0.62, muted: false },
            own: Some(Volume { level: 0.35, muted: false }),
            use_own: false,
            headphones: false,
            glide: 0.0,
            pop: 0.0,
            show: 1.0,
            open: 1.0,
            full: 1.0,
            hot: None,
            down: None,
            sag: 0.0,
        };
        let icon = |app| Player { app: String::new(), icon: apps::icon(app).map(Arc::new) };
        let several = Media { players: vec![icon("spotify"), icon("explorer"), icon("none")], current: 1, ..song.clone() };
        let one = Media { players: vec![icon("spotify")], ..song.clone() };
        let views = [
            View { media: &one, ..base },
            View { media: &one, use_own: true, hot: Some(Hit::Scope), ..base },
            View { media: &several, hot: Some(Hit::Player(0)), ..base },
            View { media: &several, hot: Some(Hit::Title), glide: 40.0, ..base },
            View { media: &video, position: 4000 * SECOND, hot: Some(Hit::Cover), ..base },
            View { media: &live, hot: Some(Hit::Volume), headphones: true, ..base },
            View { media: &none, full: 0.0, show: 0.0, ..base },
            View { open: 0.0, pop: 1.0, ..base },
        ];
        let (cell_w, cell_h) = (640usize, 240usize);
        let mut sheet = vec![0u8; cell_w * 2 * cell_h * 4 * 4];
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let mut r = Renderer::new(2.0).unwrap();
        for (n, v) in views.iter().enumerate() {
            let (SIZE { cx: w, cy: h }, _) = r.draw(v, Part::All).unwrap();
            let left = (n % 2) * cell_w + (cell_w - w as usize) / 2;
            for y in 0..cell_h {
                for x in 0..cell_w {
                    let at = ((n / 2 * cell_h + y) * cell_w * 2 + n % 2 * cell_w + x) * 4;
                    let shade = 62; // about what the glass looks like
                    sheet[at..at + 4].copy_from_slice(&[shade, shade, shade, 255]);
                }
            }
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let px = unsafe { *r.bits.add(y * r.stride + x * 4).cast::<[u8; 4]>() };
                    let at = ((n / 2 * cell_h + y) * cell_w * 2 + left + x) * 4;
                    for k in 0..3 {
                        let under = sheet[at + k] as u32 * (255 - px[3] as u32) / 255;
                        sheet[at + k] = (px[k] as u32 + under).min(255) as u8;
                    }
                }
            }
        }
        let (w, h) = (cell_w as u32 * 2, cell_h as i32 * 4);
        let mut file = b"BM".to_vec();
        file.extend((54 + sheet.len() as u32).to_le_bytes());
        file.extend([0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0]);
        file.extend(w.to_le_bytes());
        file.extend((-h).to_le_bytes());
        file.extend([1, 0, 32, 0]);
        file.extend([0; 24]);
        file.extend(sheet);
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/target/preview.bmp"), file).unwrap();
    }
}
