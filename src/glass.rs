//! Everything that moves, drawn on the graphics chip by Windows' compositor: the frosted glass, the
//! colour drifting in it and the audio bars. They live in a click-through window under the main one,
//! and this process only hands over a few numbers per step.

use windows::Graphics::{IGeometrySource2D, IGeometrySource2D_Impl};
use windows::System::DispatcherQueueController;
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::{ID2D1Factory, ID2D1Geometry, ID2D1PathGeometry};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    IGeometrySource2DInterop, IGeometrySource2DInterop_Impl,
};
use windows::Win32::System::WinRT::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{BOOL, Interface, Ref, Result, implement, w};
use windows_numerics::{Vector2, Vector3};

use crate::audio::BARS;
use crate::media::Media;
use crate::render::{Form, OPEN, bars_place};

const BLOBS: usize = 3;
/// Shapes are cut off at their visual's edge, so the visuals start this far left of the body.
const MARGIN: f32 = OPEN.ear;
/// How dark the glass is. Dark enough that white text stays readable over a white window.
const TINT: f32 = 0.62;
/// The idle tab is only a hint of a shadow.
const REST_TINT: f32 = 0.15;

struct Blob {
    visual: SpriteVisual,
    middle: CompositionColorGradientStop,
    edge: CompositionColorGradientStop,
}

struct Bar {
    shape: CompositionSpriteShape,
    size: CompositionRoundedRectangleGeometry,
}

pub struct Glass {
    pub hwnd: HWND,
    root: ContainerVisual,
    /// Blurred desktop and colour; hidden when Windows' transparency effects are off.
    behind: ContainerVisual,
    backdrop: SpriteVisual,
    blobs: [Blob; BLOBS],
    outline: CompositionPathGeometry,
    tint: CompositionColorBrush,
    bars_visual: ShapeVisual,
    bars: [Bar; BARS],
    accent: CompositionColorBrush,
    solid: bool,
    /// Must outlive the visuals.
    _target: DesktopWindowTarget,
}

/// The compositor sends its changes from this thread's message loop. Create once and keep it.
pub fn start_queue() -> Result<DispatcherQueueController> {
    unsafe {
        CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_NONE,
        })
    }
}

fn color([r, g, b]: [f32; 3], a: f32) -> Color {
    let byte = |c: f32| (c * 255.0).round() as u8;
    Color { A: byte(a), R: byte(r), G: byte(g), B: byte(b) }
}

fn at(x: f32, y: f32) -> Vector3 {
    Vector3 { x, y, z: 0.0 }
}

impl Glass {
    pub fn new() -> Result<Self> {
        let hwnd = create_window()?;
        let compositor = Compositor::new()?;
        let target = unsafe {
            compositor.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, true)?
        };
        let root = compositor.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let outline = compositor.CreatePathGeometry()?;

        let behind = compositor.CreateContainerVisual()?;
        behind.SetClip(&compositor.CreateGeometricClipWithGeometry(&outline)?)?;
        root.Children()?.InsertAtTop(&behind)?;
        let backdrop = compositor.CreateSpriteVisual()?;
        backdrop.SetBrush(&compositor.CreateHostBackdropBrush()?)?;
        behind.Children()?.InsertAtTop(&backdrop)?;
        let mut blobs = Vec::new();
        for _ in 0..BLOBS {
            let brush = compositor.CreateRadialGradientBrush()?;
            let (middle, edge) =
                (compositor.CreateColorGradientStop()?, compositor.CreateColorGradientStop()?);
            edge.SetOffset(1.0)?;
            brush.ColorStops()?.Append(&middle)?;
            brush.ColorStops()?.Append(&edge)?;
            let visual = compositor.CreateSpriteVisual()?;
            visual.SetBrush(&brush)?;
            behind.Children()?.InsertAtTop(&visual)?;
            blobs.push(Blob { visual, middle, edge });
        }

        let layer = || -> Result<ShapeVisual> {
            let visual = compositor.CreateShapeVisual()?;
            visual.SetOffset(at(-MARGIN, 0.0))?;
            visual.SetSize(Vector2 { x: OPEN.w + 2.0 * MARGIN, y: OPEN.h * 2.0 })?;
            root.Children()?.InsertAtTop(&visual)?;
            Ok(visual)
        };
        let tint = compositor.CreateColorBrush()?;
        let cover = compositor.CreateSpriteShapeWithGeometry(&outline)?;
        cover.SetFillBrush(&tint)?;
        cover.SetOffset(Vector2 { x: MARGIN, y: 0.0 })?;
        layer()?.Shapes()?.Append(&cover)?;

        let accent = compositor.CreateColorBrush()?;
        let bars_visual = layer()?;
        let mut bars = Vec::new();
        for _ in 0..BARS {
            let size = compositor.CreateRoundedRectangleGeometry()?;
            size.SetCornerRadius(Vector2 { x: 1.5, y: 1.5 })?;
            let shape = compositor.CreateSpriteShapeWithGeometry(&size)?;
            shape.SetFillBrush(&accent)?;
            bars_visual.Shapes()?.Append(&shape)?;
            bars.push(Bar { shape, size });
        }
        Ok(Self {
            hwnd,
            root,
            behind,
            backdrop,
            blobs: blobs.try_into().unwrap_or_else(|_| unreachable!()),
            outline,
            tint,
            bars_visual,
            bars: bars.try_into().unwrap_or_else(|_| unreachable!()),
            accent,
            solid: false,
            _target: target,
        })
    }

    /// Covers `size` from the point `at`, right below the window `above`.
    pub fn place(&self, above: HWND, at: POINT, size: SIZE, scale: f32) -> Result<()> {
        self.root.SetScale(Vector3 { x: scale, y: scale, z: 1.0 })?;
        unsafe {
            SetWindowPos(self.hwnd, Some(above), at.x, at.y, size.cx, size.cy, SWP_NOACTIVATE)
        }
    }

    /// Plain black instead of glass.
    pub fn set_solid(&mut self, solid: bool) -> Result<()> {
        self.solid = solid;
        self.behind.SetIsVisible(!solid)
    }

    pub fn set_colors(&self, accent: [f32; 3], glow: [[f32; 3]; 2]) -> Result<()> {
        self.accent.SetColor(color(accent, 1.0))?;
        for (i, blob) in self.blobs.iter().enumerate() {
            blob.middle.SetColor(color(glow[i % 2], 0.92))?;
            blob.edge.SetColor(color(glow[i % 2], 0.0))?;
        }
        Ok(())
    }

    /// `path` draws `form` in DIPs, and `left` is where its body starts, in pixels.
    /// `seen` goes from 0, the idle tab, to 1, and `bars` is how visible the bars are.
    pub fn set_shape(
        &self,
        path: &ID2D1PathGeometry,
        form: &Form,
        left: f32,
        seen: f32,
        bars: f32,
    ) -> Result<()> {
        let source: IGeometrySource2D = Outline(path.cast()?).into();
        self.outline.SetPath(&CompositionPath::Create(&source)?)?;
        self.root.SetOffset(at(left, 0.0))?;
        self.backdrop.SetOffset(at(-form.ear, 0.0))?;
        let size = Vector2 { x: form.w + 2.0 * form.ear, y: form.h + form.sag.max(0.0) };
        self.backdrop.SetSize(size)?;
        let full = if self.solid { 1.0 } else { TINT };
        self.tint.SetColor(color([0.0; 3], REST_TINT + (full - REST_TINT) * seen))?;
        self.bars_visual.SetOpacity(bars)
    }

    /// Moves the colour. `time` is in seconds of flow, `beat` is how hard the bass hits, 0 to 1.
    pub fn flow(&self, time: f32, beat: f32, &Form { w, h, .. }: &Form, opacity: f32) -> Result<()> {
        for (i, blob) in self.blobs.iter().enumerate() {
            let k = i as f32;
            // Unrelated speeds, so the pattern does not visibly repeat.
            let x = w * (0.5 + 0.46 * (time * (0.31 + 0.13 * k) + k * 2.1).sin());
            let y = h * (0.55 + 0.45 * (time * (0.43 - 0.09 * k) + k * 1.3).cos());
            let size = w * (0.55 + 0.08 * k) * (1.0 + 0.22 * beat);
            blob.visual.SetSize(Vector2 { x: size, y: size * 0.8 })?;
            blob.visual.SetOffset(at(x - size / 2.0, y - size * 0.4))?;
            blob.visual.SetOpacity(opacity)?;
        }
        Ok(())
    }

    pub fn set_bars(&self, m: &Media, levels: &[f32; BARS], w: f32, open: f32) -> Result<()> {
        // Neighbouring frequencies move together; shuffled, the row reads as a waveform.
        const ORDER: [usize; BARS] = [3, 1, 5, 0, 4, 2, 6, 7];
        let (right, cy, tall, width) = bars_place(m, w, open);
        for (i, (bar, band)) in self.bars.iter().zip(ORDER).enumerate() {
            let x = right - 3.0 - i as f32 * 5.0;
            // Bars that do not fit yet have no height.
            let fits = x >= right - width - 0.5;
            let h = if fits { (levels[band] * tall).max(3.0) } else { 0.0 };
            bar.size.SetSize(Vector2 { x: 3.0, y: h })?;
            bar.shape.SetOffset(Vector2 { x: x + MARGIN, y: cy - h / 2.0 })?;
        }
        Ok(())
    }
}

fn create_window() -> Result<HWND> {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("NotchGlass");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(pass_through),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            // Layered and transparent together let clicks through to other apps.
            WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE,
            class,
            w!("Notch glass"),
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
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
        let on = BOOL(1);
        let bytes = size_of::<BOOL>() as u32;
        DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as _, bytes)?;
        Ok(hwnd)
    }
}

extern "system" fn pass_through(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Hands a Direct2D outline to the compositor.
#[implement(IGeometrySource2D, IGeometrySource2DInterop)]
struct Outline(ID2D1Geometry);

impl IGeometrySource2D_Impl for Outline_Impl {}

impl IGeometrySource2DInterop_Impl for Outline_Impl {
    fn GetGeometry(&self) -> Result<ID2D1Geometry> {
        Ok(self.0.clone())
    }
    fn TryGetGeometryUsingFactory(&self, _: Ref<ID2D1Factory>) -> Result<ID2D1Geometry> {
        Err(E_NOTIMPL.into())
    }
}
