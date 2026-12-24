//! Makes `assets/notch.res`: the app's icon, and the name Windows shows for the program. Only needed
//! again after a change here: cargo test make_icon -- --ignored

use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows_core::{HSTRING, Result};
use windows_numerics::Vector2;

/// Side, and then bar width, gap and margin, which are whole pixels so that small icons are crisp.
const SIZES: [(u32, f32, f32, f32); 8] = [
    (16, 2.0, 3.0, 2.0),
    (20, 4.0, 2.0, 2.0),
    (24, 4.0, 3.0, 3.0),
    (32, 6.0, 4.0, 3.0),
    (40, 8.0, 4.0, 4.0),
    (48, 10.0, 4.0, 5.0),
    (64, 12.0, 7.0, 7.0),
    (256, 52.0, 25.0, 25.0),
];

/// An equaliser that hangs from the top edge like the notch, and drips. Premultiplied BGRA.
fn draw(wic: &IWICImagingFactory, (side, w, gap, margin): (u32, f32, f32, f32)) -> Result<Vec<u8>> {
    let (s, point) = (side as f32, |x, y| Vector2 { x, y });
    let color = |r: u8, g: u8, b: u8| D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    };
    let part = |of: f32| (s * of).round();
    unsafe {
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let canvas = wic.CreateBitmap(side, side, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let target = factory.CreateWicBitmapRenderTarget(&canvas, &props)?;
        let stops = [
            D2D1_GRADIENT_STOP { position: 0.0, color: color(0x2F, 0xE3, 0xC0) },
            D2D1_GRADIENT_STOP { position: 1.0, color: color(0x2B, 0x5B, 0xFF) },
        ];
        let stops = target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let line = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: point(0.0, 0.0), endPoint: point(s, s) };
        let back = target.CreateLinearGradientBrush(&line, None, &stops)?;
        let white = target.CreateSolidColorBrush(&color(255, 255, 255), None)?;
        let tile = factory.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F { left: 0.0, top: 0.0, right: s, bottom: s },
            radiusX: s * 0.235,
            radiusY: s * 0.235,
        })?;

        // The top edge, with bars that flow out of it.
        let bars = factory.CreatePathGeometry()?;
        let sink = bars.Open()?;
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
        let (edge, bend, r) = (part(0.09).max(1.0), gap / 2.0, w / 2.0);
        sink.BeginFigure(point(0.0, 0.0), D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLine(point(0.0, edge));
        for (i, length) in [0.52, 0.80, 0.36].into_iter().enumerate() {
            let (x, end) = (margin + i as f32 * (w + gap), part(length));
            sink.AddLine(point(x - bend, edge));
            arc(x, edge + bend, bend, cw);
            sink.AddLine(point(x, end - r));
            arc(x + r, end, r, ccw);
            arc(x + w, end - r, r, ccw);
            sink.AddLine(point(x + w, edge + bend));
            arc(x + w + bend, edge, bend, cw);
        }
        sink.AddLine(point(s, edge));
        sink.AddLine(point(s, 0.0));
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        let inside = factory.CreatePathGeometry()?;
        let sink = inside.Open()?;
        bars.CombineWithGeometry(&tile, D2D1_COMBINE_MODE_INTERSECT, None, 0.02, &sink)?;
        sink.Close()?;

        target.BeginDraw();
        target.Clear(None);
        target.FillGeometry(&tile, &back, None);
        target.FillGeometry(&inside, &white, None);
        let drop = point(margin + 2.5 * w + 2.0 * gap, part(0.36) + part(0.12) + r);
        target.FillEllipse(&D2D1_ELLIPSE { point: drop, radiusX: r, radiusY: r }, &white);
        target.EndDraw(None, None)?;
        let mut pixels = vec![0; (side * side * 4) as usize];
        canvas.CopyPixels(std::ptr::null(), side * 4, &mut pixels)?;
        Ok(pixels)
    }
}

fn words(values: &[u16]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// Small sizes are plain bitmaps, bottom row first, followed by an unused mask.
fn bitmap(side: u32, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for value in [40, side, side * 2, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
        out.extend(value.to_le_bytes());
    }
    for row in pixels.chunks_exact(side as usize * 4).rev() {
        for p in row.chunks_exact(4) {
            // Icons want colours that are not multiplied by alpha.
            let full = |c: u8| (c as u32 * 255 / (p[3] as u32).max(1)).min(255) as u8;
            out.extend([full(p[0]), full(p[1]), full(p[2]), p[3]]);
        }
    }
    out.resize(out.len() + (side.div_ceil(32) * 4 * side) as usize, 0);
    out
}

fn png(wic: &IWICImagingFactory, side: u32, pixels: &[u8]) -> Result<Vec<u8>> {
    let path = std::env::temp_dir().join("notch-icon.png");
    unsafe {
        let stream = wic.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(path.as_path()), 0x4000_0000)?; // GENERIC_WRITE
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.unwrap();
        frame.Initialize(None)?;
        let format = &GUID_WICPixelFormat32bppPBGRA;
        let image = wic.CreateBitmapFromMemory(side, side, format, side * 4, pixels)?;
        frame.WriteSource(&image, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
    }
    let data = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_file(path);
    Ok(data)
}

/// One node of the version information: its key, value and children, each padded to 4 bytes.
fn node(key: &str, text: bool, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let length = if text { value.len() / 2 } else { value.len() };
    let mut out = words(&[0, length as u16, text as u16]);
    out.extend(words(&key.encode_utf16().chain([0]).collect::<Vec<_>>()));
    for part in std::iter::once(value).chain(children.iter().map(|c| c.as_slice())) {
        out.resize(out.len().next_multiple_of(4), 0);
        out.extend(part);
    }
    let size = out.len() as u16;
    out[..2].copy_from_slice(&size.to_le_bytes());
    out
}

fn version() -> Vec<u8> {
    let numbers: Vec<u32> = env!("CARGO_PKG_VERSION").split('.').map(|n| n.parse().unwrap()).collect();
    let (high, low) = (numbers[0] << 16 | numbers[1], numbers[2] << 16);
    let fixed = [0xFEEF_04BD, 0x1_0000, high, low, high, low, 0x3F, 0, 0x4_0004, 1, 0, 0, 0];
    let fixed: Vec<u8> = fixed.iter().flat_map(|v: &u32| v.to_le_bytes()).collect();
    let text = |key, value: &str| {
        node(key, true, &words(&value.encode_utf16().chain([0]).collect::<Vec<_>>()), &[])
    };
    let strings = [
        text("FileDescription", "Notch"),
        text("ProductName", "Notch"),
        text("InternalName", "notch"),
        text("OriginalFilename", "notch.exe"),
        text("FileVersion", env!("CARGO_PKG_VERSION")),
        text("ProductVersion", env!("CARGO_PKG_VERSION")),
    ];
    let table = node("040904B0", true, &[], &strings);
    let languages = node("Translation", false, &words(&[0x409, 1200]), &[]);
    let children = [node("StringFileInfo", true, &[], &[table]), node("VarFileInfo", true, &[], &[languages])];
    node("VS_VERSION_INFO", false, &fixed, &children)
}

/// Adds one resource in the format of a .res file.
fn add(file: &mut Vec<u8>, kind: u16, name: u16, data: &[u8]) {
    file.extend((data.len() as u32).to_le_bytes());
    file.extend(32u32.to_le_bytes());
    file.extend(words(&[0xFFFF, kind, 0xFFFF, name, 0, 0, 0x1030, 0x409, 0, 0, 0, 0]));
    file.extend(data);
    file.resize(file.len().next_multiple_of(4), 0);
}

#[test]
#[ignore = "writes assets/notch.res"]
fn make_icon() {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let wic: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.unwrap();
    let mut file = Vec::new();
    add(&mut file, 0, 0, &[]); // every .res file starts with an empty one
    let (icon, group, info) = (3, 14, 16);
    let mut list = words(&[0, 1, SIZES.len() as u16]);
    for (i, size) in SIZES.into_iter().enumerate() {
        let (side, pixels) = (size.0, draw(&wic, size).unwrap());
        let data = if side == 256 { png(&wic, side, &pixels).unwrap() } else { bitmap(side, &pixels) };
        list.extend([side as u8, side as u8, 0, 0, 1, 0, 32, 0]); // 256 is written as 0
        list.extend((data.len() as u32).to_le_bytes());
        list.extend((i as u16 + 1).to_le_bytes());
        add(&mut file, icon, i as u16 + 1, &data);
    }
    add(&mut file, group, 1, &list);
    add(&mut file, info, 1, &version());
    std::fs::write("assets/notch.res", file).unwrap();
}
