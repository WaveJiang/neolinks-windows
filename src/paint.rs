use crate::{
    glass::{
        BackdropView, Drawable, GlassKey, GlassRect, GlassSpec, SourceId, FROSTED_BLUR_SIGMA,
        FROSTED_WARP_LOGICAL, LENS_BLUR_SIGMA, LENS_WARP_LOGICAL,
    },
    photos,
    strings::*,
    view::*,
    Model,
};
use std::{
    collections::HashMap,
    mem::ManuallyDrop,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::{Duration, Instant},
};
use windows::{
    core::{w, Interface, Result},
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        },
    },
};
use windows_numerics::{Matrix3x2, Vector2};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Palette {
    pub(crate) canvas: u32,
    pub(crate) backdrop: u32,
    pub(crate) divider: u32,
    pub(crate) ink: u32,
    pub(crate) muted: u32,
    pub(crate) disabled: u32,
    pub(crate) accent: u32,
    pub(crate) brand: u32,
    pub(crate) brand_hover: u32,
    pub(crate) on_brand: u32,
    pub(crate) hover: u32,
    pub(crate) live_ink: u32,
}

const LIGHT: Palette = Palette {
    canvas: 0xf5fafb,
    backdrop: 0xe9edf2,
    divider: 0xe2e7ee,
    ink: 0x202b38,
    muted: 0x667486,
    disabled: 0xb7c0cd,
    accent: 0x166edc,
    brand: 0x166edc,
    brand_hover: 0x0f62c7,
    on_brand: 0xffffff,
    hover: 0xf0f3f8,
    live_ink: 0xffffff,
};

const DARK: Palette = Palette {
    canvas: 0x14171c,
    backdrop: 0x0b0d10,
    divider: 0x303846,
    ink: 0xe7ecf3,
    muted: 0x99a5b5,
    disabled: 0x566170,
    accent: 0x66adff,
    brand: 0x1c72df,
    brand_hover: 0x2b82ef,
    on_brand: 0xffffff,
    hover: 0x2a313c,
    live_ink: 0xeef3f9,
};

pub(crate) fn palette(theme: Theme) -> Palette {
    if theme.dark() {
        DARK
    } else {
        LIGHT
    }
}

pub(crate) fn high_contrast_palette(c: &crate::accessibility::HighContrastColors) -> Palette {
    Palette {
        canvas: c.window,
        backdrop: c.window,
        divider: c.text,
        ink: c.text,
        muted: c.text,
        disabled: c.gray_text,
        accent: c.hotlight,
        brand: c.highlight,
        brand_hover: c.highlight,
        on_brand: c.highlight_text,
        hover: c.button_face,
        live_ink: c.text,
    }
}

pub(crate) fn palette_for(m: &Model) -> Palette {
    m.hc_palette.unwrap_or_else(|| palette(m.theme))
}

fn color(c: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: (c >> 16) as f32 / 255.,
        g: ((c >> 8) & 255) as f32 / 255.,
        b: (c & 255) as f32 / 255.,
        a: 1.,
    }
}
fn color_alpha(c: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a, ..color(c) }
}
fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x - w / 2.,
        top: y - h / 2.,
        right: x + w / 2.,
        bottom: y + h / 2.,
    }
}

/// Tight UI shadow like a desktop image viewer: about 7 logical pixels of
/// spread regardless of photo size, measured at ~10-11 physical pixels at 150%.
const IMAGE_SHADOW_BLUR_LOGICAL: f32 = 7.;

fn image_shadow_blur(dpi: f32) -> f32 {
    IMAGE_SHADOW_BLUR_LOGICAL * dpi.max(0.01)
}

const SMALL: usize = 0;
const NORMAL: usize = 1;
const TITLE: usize = 2;
const VALUE: usize = 3;
const BUTTON: usize = 4;

const I_FOLDER: usize = 0;
const I_CHEVRON_LEFT: usize = 1;
const I_CHEVRON_RIGHT: usize = 2;
const I_MINUS: usize = 3;
const I_PLUS: usize = 4;
const I_FIT: usize = 5;
const I_ROTATE: usize = 6;
const I_MOON: usize = 7;
const I_SUN: usize = 8;
const I_FULL: usize = 9;
const I_EXIT: usize = 10;
const I_FILM: usize = 11;
const I_INFO: usize = 12;

pub(crate) const CAPTION_FILE_FONT: usize = 5;
pub(crate) const CAPTION_INFO_FONT: usize = 6;
pub(crate) const TIP_FONT: usize = 7;
pub(crate) const INFO_TITLE_FONT: usize = 8;
pub(crate) const INFO_SECTION_FONT: usize = 9;
pub(crate) const INFO_LABEL_FONT: usize = 10;
pub(crate) const INFO_VALUE_FONT: usize = 11;
pub(crate) const INFO_TAG_FONT: usize = 12;
pub(crate) const INFO_HINT_FONT: usize = 13;

fn arc_points(
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    start: f32,
    end: f32,
    steps: usize,
) -> Vec<(f32, f32)> {
    (0..=steps)
        .map(|i| {
            let a = (start + (end - start) * i as f32 / steps as f32).to_radians();
            (cx + rx * a.cos(), cy + ry * a.sin())
        })
        .collect()
}
fn circle_points(cx: f32, cy: f32, r: f32, steps: usize) -> Vec<(f32, f32)> {
    (0..steps)
        .map(|i| {
            let a = 360. * i as f32 / steps as f32;
            let a = a.to_radians();
            (cx + r * a.cos(), cy + r * a.sin())
        })
        .collect()
}
fn figure(sink: &ID2D1GeometrySink, pts: &[(f32, f32)], closed: bool) -> Result<()> {
    if pts.is_empty() {
        return Ok(());
    }
    unsafe {
        sink.BeginFigure(Vector2::new(pts[0].0, pts[0].1), D2D1_FIGURE_BEGIN_HOLLOW);
        for &(x, y) in &pts[1..] {
            sink.AddLine(Vector2::new(x, y));
        }
        sink.EndFigure(if closed {
            D2D1_FIGURE_END_CLOSED
        } else {
            D2D1_FIGURE_END_OPEN
        });
    }
    Ok(())
}
fn path(
    factory: &ID2D1Factory,
    build: impl FnOnce(&ID2D1GeometrySink) -> Result<()>,
) -> Result<ID2D1PathGeometry> {
    let geometry = unsafe { factory.CreatePathGeometry() }?;
    unsafe {
        let sink = geometry.Open()?;
        build(&sink)?;
        sink.Close()?;
    }
    Ok(geometry)
}

fn make_icons(factory: &ID2D1Factory) -> Result<Vec<ID2D1PathGeometry>> {
    let folder = path(factory, |s| {
        figure(
            s,
            &[
                (-8., -5.),
                (-3.4, -5.),
                (-1.8, -3.2),
                (8., -3.2),
                (8., 6.),
                (-8., 6.),
            ],
            true,
        )
    })?;
    let chevron_left = path(factory, |s| {
        figure(s, &[(3., -6.), (-3.4, 0.), (3., 6.)], false)
    })?;
    let chevron_right = path(factory, |s| {
        figure(s, &[(-3., -6.), (3.4, 0.), (-3., 6.)], false)
    })?;
    let minus = path(factory, |s| figure(s, &[(-6.5, 0.), (6.5, 0.)], false))?;
    let plus = path(factory, |s| {
        figure(s, &[(-6.5, 0.), (6.5, 0.)], false)?;
        figure(s, &[(0., -6.5), (0., 6.5)], false)
    })?;
    let fit = path(factory, |s| {
        for pts in [
            &[(-7., -2.8), (-7., -7.), (-2.8, -7.)][..],
            &[(2.8, -7.), (7., -7.), (7., -2.8)][..],
            &[(7., 2.8), (7., 7.), (2.8, 7.)][..],
            &[(-2.8, 7.), (-7., 7.), (-7., 2.8)][..],
        ] {
            figure(s, pts, false)?;
        }
        figure(
            s,
            &[(-2.4, -2.4), (2.4, -2.4), (2.4, 2.4), (-2.4, 2.4)],
            true,
        )
    })?;
    let rotate = path(factory, |s| {
        let mut arc = arc_points(0., 0., 6.2, 6.2, 0., 300., 28);
        let end = arc.pop().unwrap();
        figure(s, &arc, false)?;
        let back = 300_f32.to_radians() + 90_f32.to_radians() + std::f32::consts::PI;
        let len = 2.9;
        let b1 = (
            end.0 + len * (back - 0.60).cos(),
            end.1 + len * (back - 0.60).sin(),
        );
        let b2 = (
            end.0 + len * (back + 0.60).cos(),
            end.1 + len * (back + 0.60).sin(),
        );
        figure(s, &[b1, end, b2], false)
    })?;
    let moon = path(factory, |s| {
        let mut pts = arc_points(0., 0., 7., 7., -87., -343., 24);
        pts.extend(arc_points(2.8, -2., 5.6, 5.6, 45., 243., 16));
        figure(s, &pts, true)
    })?;
    let sun = path(factory, |s| {
        figure(s, &circle_points(0., 0., 2.9, 28), true)?;
        for k in 0..8 {
            let a = (k as f32 * 45.).to_radians();
            figure(
                s,
                &[
                    (5.3 * a.cos(), 5.3 * a.sin()),
                    (7.2 * a.cos(), 7.2 * a.sin()),
                ],
                false,
            )?;
        }
        Ok(())
    })?;
    let full = path(factory, |s| {
        for pts in [
            &[(-7., -2.6), (-7., -7.), (-2.6, -7.)][..],
            &[(2.6, -7.), (7., -7.), (7., -2.6)][..],
            &[(7., 2.6), (7., 7.), (2.6, 7.)][..],
            &[(-2.6, 7.), (-7., 7.), (-7., 2.6)][..],
        ] {
            figure(s, pts, false)?;
        }
        Ok(())
    })?;
    let exit = path(factory, |s| {
        for pts in [
            &[(-7., -2.6), (-2.6, -2.6), (-2.6, -7.)][..],
            &[(2.6, -7.), (2.6, -2.6), (7., -2.6)][..],
            &[(7., 2.6), (2.6, 2.6), (2.6, 7.)][..],
            &[(-2.6, 7.), (-2.6, 2.6), (-7., 2.6)][..],
        ] {
            figure(s, pts, false)?;
        }
        Ok(())
    })?;
    let film = path(factory, |s| {
        // Linear film strip: outer rounded frame, inner rails and sprocket holes.
        figure(s, &[(-8., -6.), (8., -6.), (8., 6.), (-8., 6.)], true)?;
        for x in [-5., 5.] {
            figure(s, &[(x, -6.), (x, 6.)], false)?;
        }
        for y in [-3.4, 0., 3.4] {
            figure(s, &[(-7.1, y), (-5.9, y)], false)?;
            figure(s, &[(5.9, y), (7.1, y)], false)?;
        }
        Ok(())
    })?;
    let info = path(factory, |s| {
        figure(s, &circle_points(0., 0., 7., 32), true)?;
        figure(s, &circle_points(0., -3.4, 0.9, 12), true)?;
        figure(s, &[(0., -0.6), (0., 4.4)], false)
    })?;
    Ok(vec![
        folder,
        chevron_left,
        chevron_right,
        minus,
        plus,
        fit,
        rotate,
        moon,
        sun,
        full,
        exit,
        film,
        info,
    ])
}

fn action_icon(action: Action, full: bool, dark: bool) -> Option<usize> {
    match action {
        Action::Open => Some(I_FOLDER),
        Action::Film => Some(I_FILM),
        Action::Prev => Some(I_CHEVRON_LEFT),
        Action::Next => Some(I_CHEVRON_RIGHT),
        Action::Out => Some(I_MINUS),
        Action::In => Some(I_PLUS),
        Action::Fit => Some(I_FIT),
        Action::Rotate => Some(I_ROTATE),
        Action::Full if full => Some(I_EXIT),
        Action::Full => Some(I_FULL),
        Action::Theme if dark => Some(I_SUN),
        Action::Theme => Some(I_MOON),
        Action::Info => Some(I_INFO),
        Action::Live
        | Action::Mute
        | Action::Gif
        | Action::Actual
        | Action::More
        | Action::CopyImage
        | Action::OpenFolder
        | Action::Sort
        | Action::CopyName
        | Action::CopyPath
        | Action::RevealFile
        | Action::Slideshow
        | Action::Delete
        | Action::Rename
        | Action::CloseInfo
        | Action::OpenMap
        | Action::Retry => None,
        Action::Back => Some(I_CHEVRON_LEFT),
        Action::Forward => Some(I_CHEVRON_RIGHT),
    }
}

const GLASS_SLOTS: usize = 7;
const G_FULLSCREEN_EXIT: usize = 6;
const G_TOOLBAR: usize = 0;
const G_TOAST: usize = 1;
const G_EDGE_LEFT: usize = 2;
const G_EDGE_RIGHT: usize = 3;
const G_LIVE: usize = 4;
pub(crate) const G_FILMSTRIP: usize = 5;

#[derive(Default)]
struct GlassEntry {
    key: Option<GlassKey>,
    bitmap: Option<ID2D1Bitmap>,
    sampled_at: Option<Instant>,
}

const FILM_BITMAP_LIMIT: usize = 128;

struct FilmBitmap {
    pixels: Weak<photos::Pixels>,
    bitmap: ID2D1Bitmap,
    used: u64,
}

pub(crate) fn frosted_tint(dark: bool) -> (u32, f32) {
    if dark {
        (0x141a23, 0.64)
    } else {
        (0xe8eef6, 0.62)
    }
}

fn canvas_rgb(l: Layout, p: &Palette) -> [u8; 3] {
    let c = if l.full { p.backdrop } else { p.canvas };
    [
        ((c >> 16) & 255) as u8,
        ((c >> 8) & 255) as u8,
        (c & 255) as u8,
    ]
}

fn backdrop_source(m: &Model) -> (SourceId, Option<Drawable<'_>>) {
    if let Some(frame) = &m.live.frame {
        let p = &frame.pixels;
        let (w, h) = (m.view.size.0, m.view.size.1);
        let (fw, fh) = (p.w as f32, p.h as f32);
        let (cw, ch) = if frame.turns % 2 == 1 { (h, w) } else { (w, h) };
        let fit = (cw / fw).min(ch / fh);
        (
            SourceId::Video(m.generation, m.live.serial),
            Some(Drawable {
                pixels: &p.data,
                width: p.w,
                height: p.h,
                base: Point(fw * fit, fh * fit),
                turns: (m.view.turns + frame.turns) % 4,
                alpha: false,
            }),
        )
    } else if let Some(p) = &m.pixels {
        (
            SourceId::Image(m.image_serial),
            Some(Drawable {
                pixels: &p.data,
                width: p.w,
                height: p.h,
                base: m.view.size,
                turns: m.view.turns,
                alpha: true,
            }),
        )
    } else {
        (SourceId::Empty, None)
    }
}

pub struct Painter {
    d2d: ID2D1Factory,
    rt: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
    sheen: ID2D1LinearGradientBrush,
    shade: ID2D1LinearGradientBrush,
    edge: ID2D1LinearGradientBrush,
    shadow_edge: ID2D1LinearGradientBrush,
    shadow_corner: ID2D1RadialGradientBrush,
    lens_dark: ID2D1RadialGradientBrush,
    lens_spec: ID2D1RadialGradientBrush,
    glass: [GlassEntry; GLASS_SLOTS],
    alpha: f32,
    dw: IDWriteFactory,
    fonts: Vec<IDWriteTextFormat>,
    logo: ID2D1Bitmap,
    wordmark: ID2D1Bitmap,
    icons: Vec<ID2D1PathGeometry>,
    stroke: ID2D1StrokeStyle,
    image: Option<(u64, ID2D1Bitmap)>,
    image_serial: u64,
    video: Option<(u64, ID2D1Bitmap)>,
    film_bitmaps: HashMap<PathBuf, FilmBitmap>,
    film_tick: u64,
    text_cache: HashMap<(usize, u32, u32), HashMap<String, CachedText>>,
    text_entries: usize,
    text_tick: u64,
    mip_worker: crate::mip::MipWorker,
    mip_bitmaps: Vec<ID2D1Bitmap>,
    mip_serial: Option<u64>,
    mip_requested_serial: Option<u64>,
}

const TEXT_CACHE_LIMIT: usize = 512;

struct CachedText {
    layout: IDWriteTextLayout,
    used: u64,
}

impl Painter {
    pub unsafe fn new(hwnd: HWND) -> Result<Self> {
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let rt = d2d.CreateHwndRenderTarget(
            &D2D1_RENDER_TARGET_PROPERTIES {
                dpiX: 96.,
                dpiY: 96.,
                ..Default::default()
            },
            &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U {
                    width: 1,
                    height: 1,
                },
                ..Default::default()
            },
        )?;
        let brush = rt.CreateSolidColorBrush(&color(LIGHT.ink), None)?;
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let mut fonts = Vec::new();
        for (index, sz) in [12.5, 14., 30., 13., 15.].into_iter().enumerate() {
            let weight = if matches!(index, TITLE | VALUE | BUTTON) {
                DWRITE_FONT_WEIGHT_SEMI_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            };
            let font = dw.CreateTextFormat(
                w!("Segoe UI"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                sz,
                w!("zh-CN"),
            )?;
            font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            font.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            fonts.push(font);
        }
        for (sz, weight) in [
            (13., DWRITE_FONT_WEIGHT_MEDIUM),
            (11.5, DWRITE_FONT_WEIGHT_NORMAL),
        ] {
            let font = dw.CreateTextFormat(
                w!("Segoe UI"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                sz,
                w!("zh-CN"),
            )?;
            font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
            font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            font.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            fonts.push(font);
        }
        let tip_font = dw.CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            11.5,
            w!("zh-CN"),
        )?;
        tip_font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        tip_font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        tip_font.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        fonts.push(tip_font);
        for (size, weight, alignment) in [
            (
                15.5,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            ),
            (
                12.5,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            ),
            (
                11.5,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            ),
            (
                13.,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            ),
            (
                10.5,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            ),
            (
                12.5,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            ),
        ] {
            let font = dw.CreateTextFormat(
                w!("Segoe UI"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("zh-CN"),
            )?;
            font.SetTextAlignment(alignment)?;
            font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            font.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            fonts.push(font);
        }
        let stroke = d2d.CreateStrokeStyle(
            &D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 2.,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.,
            },
            None,
        )?;
        let icons = make_icons(&d2d)?;
        let logo = rt.CreateBitmapFromWicBitmap(&photos::logo()?, None)?;
        let wordmark = rt.CreateBitmapFromWicBitmap(&photos::wordmark()?, None)?;
        let edge_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.,
                color: color_alpha(0xffffff, 0.62),
            },
            D2D1_GRADIENT_STOP {
                position: 0.34,
                color: color_alpha(0xffffff, 0.22),
            },
            D2D1_GRADIENT_STOP {
                position: 0.70,
                color: color_alpha(0xffffff, 0.07),
            },
            D2D1_GRADIENT_STOP {
                position: 1.,
                color: color_alpha(0xffffff, 0.035),
            },
        ];
        let edge_stops =
            rt.CreateGradientStopCollection(&edge_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let edge = rt.CreateLinearGradientBrush(
            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2::new(0., 0.),
                endPoint: Vector2::new(0., 1.),
            },
            None,
            &edge_stops,
        )?;
        let sheen_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.,
                color: color_alpha(0xffffff, 0.30),
            },
            D2D1_GRADIENT_STOP {
                position: 0.36,
                color: color_alpha(0xffffff, 0.10),
            },
            D2D1_GRADIENT_STOP {
                position: 0.72,
                color: color_alpha(0xffffff, 0.03),
            },
            D2D1_GRADIENT_STOP {
                position: 1.,
                color: color_alpha(0xffffff, 0.),
            },
        ];
        let sheen_stops =
            rt.CreateGradientStopCollection(&sheen_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let sheen = rt.CreateLinearGradientBrush(
            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2::new(0., 0.),
                endPoint: Vector2::new(0., 1.),
            },
            None,
            &sheen_stops,
        )?;
        let shade_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.,
                color: color_alpha(0x000000, 0.),
            },
            D2D1_GRADIENT_STOP {
                position: 0.60,
                color: color_alpha(0x000000, 0.),
            },
            D2D1_GRADIENT_STOP {
                position: 0.86,
                color: color_alpha(0x000000, 0.45),
            },
            D2D1_GRADIENT_STOP {
                position: 1.,
                color: color_alpha(0x000000, 1.),
            },
        ];
        let shade_stops =
            rt.CreateGradientStopCollection(&shade_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let shade = rt.CreateLinearGradientBrush(
            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2::new(0., 0.),
                endPoint: Vector2::new(0., 1.),
            },
            None,
            &shade_stops,
        )?;
        let shadow_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.,
                color: color_alpha(0x000000, 1.),
            },
            D2D1_GRADIENT_STOP {
                position: 0.18,
                color: color_alpha(0x000000, 0.80),
            },
            D2D1_GRADIENT_STOP {
                position: 0.40,
                color: color_alpha(0x000000, 0.50),
            },
            D2D1_GRADIENT_STOP {
                position: 0.60,
                color: color_alpha(0x000000, 0.25),
            },
            D2D1_GRADIENT_STOP {
                position: 0.80,
                color: color_alpha(0x000000, 0.09),
            },
            D2D1_GRADIENT_STOP {
                position: 1.,
                color: color_alpha(0x000000, 0.),
            },
        ];
        let shadow_stops =
            rt.CreateGradientStopCollection(&shadow_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let shadow_edge = rt.CreateLinearGradientBrush(
            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2::new(0., 0.),
                endPoint: Vector2::new(0., 1.),
            },
            None,
            &shadow_stops,
        )?;
        let radial = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: Vector2::new(0., 0.),
            gradientOriginOffset: Vector2::new(0., 0.),
            radiusX: 1.,
            radiusY: 1.,
        };
        let shadow_corner = rt.CreateRadialGradientBrush(&radial, None, &shadow_stops)?;
        let lens_dark_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.,
                color: color_alpha(0x000000, 0.),
            },
            D2D1_GRADIENT_STOP {
                position: 0.60,
                color: color_alpha(0x000000, 0.),
            },
            D2D1_GRADIENT_STOP {
                position: 1.,
                color: color_alpha(0x000000, 0.24),
            },
        ];
        let lens_dark_stops = rt.CreateGradientStopCollection(
            &lens_dark_stops,
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
        )?;
        let lens_dark = rt.CreateRadialGradientBrush(&radial, None, &lens_dark_stops)?;
        let lens_spec_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.,
                color: color_alpha(0xffffff, 0.18),
            },
            D2D1_GRADIENT_STOP {
                position: 0.50,
                color: color_alpha(0xffffff, 0.048),
            },
            D2D1_GRADIENT_STOP {
                position: 1.,
                color: color_alpha(0xffffff, 0.),
            },
        ];
        let lens_spec_stops = rt.CreateGradientStopCollection(
            &lens_spec_stops,
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
        )?;
        let lens_spec = rt.CreateRadialGradientBrush(&radial, None, &lens_spec_stops)?;
        Ok(Self {
            d2d,
            rt,
            brush,
            sheen,
            shade,
            edge,
            shadow_edge,
            shadow_corner,
            lens_dark,
            lens_spec,
            glass: std::array::from_fn(|_| GlassEntry::default()),
            alpha: 1.,
            dw,
            fonts,
            logo,
            wordmark,
            icons,
            stroke,
            image: None,
            image_serial: 0,
            video: None,
            film_bitmaps: HashMap::new(),
            film_tick: 0,
            text_cache: HashMap::new(),
            text_entries: 0,
            text_tick: 0,
            mip_worker: crate::mip::MipWorker::new(hwnd),
            mip_bitmaps: Vec::new(),
            mip_serial: None,
            mip_requested_serial: None,
        })
    }
    #[allow(clippy::too_many_arguments)]
    unsafe fn text_in(
        &self,
        s: &str,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        font: usize,
        c: u32,
    ) {
        self.brush.SetColor(&color_alpha(c, self.alpha));
        self.rt.DrawText(
            &s.encode_utf16().collect::<Vec<_>>(),
            &self.fonts[font],
            &rect(x, y, width, height),
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
    unsafe fn text(&self, s: &str, x: f32, y: f32, width: f32, font: usize, c: u32) {
        self.text_in(s, x, y, width, 48., font, c);
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn text_scaled_in(
        &self,
        s: &str,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        font: usize,
        c: u32,
        dpi: f32,
        scale: f32,
    ) {
        if (scale - 1.).abs() < 0.0001 {
            self.text_in(s, x, y, width, height, font, c);
            return;
        }
        self.brush.SetColor(&color_alpha(c, self.alpha));
        self.rt.SetTransform(
            &(Matrix3x2::scale(scale, scale)
                * Matrix3x2::translation(x, y)
                * Matrix3x2::scale(dpi, dpi)),
        );
        self.rt.DrawText(
            &s.encode_utf16().collect::<Vec<_>>(),
            &self.fonts[font],
            &rect(0., 0., width, height),
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
        self.rt.SetTransform(&Matrix3x2::scale(dpi, dpi));
    }
    unsafe fn fill(&self, r: D2D_RECT_F, radius: f32, c: u32) {
        self.brush.SetColor(&color_alpha(c, self.alpha));
        self.rt.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: radius,
                radiusY: radius,
            },
            &self.brush,
        );
    }
    pub(crate) unsafe fn fill_alpha(&self, r: D2D_RECT_F, radius: f32, c: u32, a: f32) {
        self.brush.SetColor(&color_alpha(c, a * self.alpha));
        self.rt.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: radius,
                radiusY: radius,
            },
            &self.brush,
        );
    }
    pub(crate) unsafe fn stroke_alpha(
        &self,
        r: D2D_RECT_F,
        radius: f32,
        c: u32,
        a: f32,
        width: f32,
    ) {
        self.brush.SetColor(&color_alpha(c, a * self.alpha));
        self.rt.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: radius,
                radiusY: radius,
            },
            &self.brush,
            width,
            None,
        );
    }
    pub(crate) fn alpha(&self) -> f32 {
        self.alpha
    }
    pub(crate) fn set_alpha(&mut self, alpha: f32) {
        self.alpha = alpha.clamp(0., 1.);
    }
    pub(crate) unsafe fn push_clip(&self, r: D2D_RECT_F) {
        self.rt
            .PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    }
    pub(crate) unsafe fn pop_clip(&self) {
        self.rt.PopAxisAlignedClip();
    }
    unsafe fn film_bitmap(
        &mut self,
        path: &Path,
        pixels: &Arc<photos::Pixels>,
    ) -> Option<ID2D1Bitmap> {
        self.film_tick = self.film_tick.wrapping_add(1);
        let tick = self.film_tick;
        let same = self.film_bitmaps.get(path).is_some_and(|entry| {
            entry
                .pixels
                .upgrade()
                .is_some_and(|old| Arc::ptr_eq(&old, pixels))
        });
        if same {
            let entry = self.film_bitmaps.get_mut(path)?;
            entry.used = tick;
            return Some(entry.bitmap.clone());
        }
        self.film_bitmaps.remove(path);
        while self.film_bitmaps.len() >= FILM_BITMAP_LIMIT {
            let oldest = self
                .film_bitmaps
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(path, _)| path.clone());
            let Some(oldest) = oldest else {
                break;
            };
            self.film_bitmaps.remove(&oldest);
        }
        let properties = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.,
            dpiY: 96.,
        };
        let bitmap = self
            .rt
            .CreateBitmap(
                D2D_SIZE_U {
                    width: pixels.w,
                    height: pixels.h,
                },
                Some(pixels.data.as_ptr().cast()),
                pixels.w * 4,
                &properties,
            )
            .ok()?;
        self.film_bitmaps.insert(
            path.to_path_buf(),
            FilmBitmap {
                pixels: Arc::downgrade(pixels),
                bitmap: bitmap.clone(),
                used: tick,
            },
        );
        Some(bitmap)
    }
    pub(crate) unsafe fn draw_film_thumb(
        &mut self,
        path: &Path,
        pixels: &Arc<photos::Pixels>,
        dest: D2D_RECT_F,
        source: D2D_RECT_F,
        radius: f32,
    ) -> bool {
        let Some(bitmap) = self.film_bitmap(path, pixels) else {
            return false;
        };
        let shape = D2D1_ROUNDED_RECT {
            rect: dest,
            radiusX: radius,
            radiusY: radius,
        };
        let Ok(geometry) = self.d2d.CreateRoundedRectangleGeometry(&shape) else {
            return false;
        };
        let Ok(geometry) = geometry.cast::<ID2D1Geometry>() else {
            return false;
        };
        let mut params = D2D1_LAYER_PARAMETERS {
            contentBounds: dest,
            geometricMask: ManuallyDrop::new(Some(geometry)),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity: self.alpha,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS_NONE,
        };
        self.rt.PushLayer(&params, None);
        drop(ManuallyDrop::take(&mut params.geometricMask));
        drop(ManuallyDrop::take(&mut params.opacityBrush));
        self.rt.DrawBitmap(
            &bitmap,
            Some(&dest),
            1.,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            Some(&source),
        );
        self.rt.PopLayer();
        true
    }
    pub(crate) unsafe fn icon_scaled(
        &self,
        kind: usize,
        x: f32,
        y: f32,
        c: u32,
        dpi: f32,
        scale: f32,
    ) {
        self.brush.SetColor(&color_alpha(c, self.alpha));
        self.rt.SetTransform(
            &(Matrix3x2::scale(scale, scale)
                * Matrix3x2::translation(x, y)
                * Matrix3x2::scale(dpi, dpi)),
        );
        self.rt
            .DrawGeometry(&self.icons[kind], &self.brush, 1.6, Some(&self.stroke));
        self.rt.SetTransform(&Matrix3x2::scale(dpi, dpi));
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn line(
        &self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        c: u32,
        alpha: f32,
        width: f32,
    ) {
        self.brush.SetColor(&color_alpha(c, alpha * self.alpha));
        self.rt.DrawLine(
            Vector2::new(x1, y1),
            Vector2::new(x2, y2),
            &self.brush,
            width,
            Some(&self.stroke),
        );
    }
    pub(crate) unsafe fn draw_logo(&self, x: f32, y: f32, size: f32) {
        let dest = D2D_RECT_F {
            left: x,
            top: y,
            right: x + size,
            bottom: y + size,
        };
        self.rt.DrawBitmap(
            &self.logo,
            Some(&dest),
            1.,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            None,
        );
    }
    /// Use the official, transparent color wordmark. Its source artwork has
    /// deliberate transparent insets, so the visible lettering fits the slot.
    pub(crate) unsafe fn draw_wordmark(&self, x: f32, y: f32, width: f32, height: f32) {
        let source_size = self.wordmark.GetSize();
        let source = D2D_RECT_F {
            left: source_size.width * (70. / 1200.),
            top: source_size.height * (46. / 288.),
            right: source_size.width * (1139. / 1200.),
            bottom: source_size.height * (243. / 288.),
        };
        let aspect = (source.right - source.left) / (source.bottom - source.top);
        let draw_width = width.min(height * aspect);
        let draw_height = draw_width / aspect;
        if draw_width <= 0. || draw_height <= 0. {
            return;
        }
        let dest = D2D_RECT_F {
            left: x,
            top: y + (height - draw_height) / 2.,
            right: x + draw_width,
            bottom: y + (height + draw_height) / 2.,
        };
        self.rt.DrawBitmap(
            &self.wordmark,
            Some(&dest),
            1.,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            Some(&source),
        );
    }

    /// Flat, square-ended title bar strokes, separate from rounded toolbar icons.
    pub(crate) unsafe fn caption_line(
        &self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        c: u32,
        width: f32,
    ) {
        self.brush.SetColor(&color_alpha(c, self.alpha));
        self.rt.DrawLine(
            Vector2::new(x1, y1),
            Vector2::new(x2, y2),
            &self.brush,
            width,
            None,
        );
    }

    pub(crate) unsafe fn measure_text(&self, s: &str, font: usize) -> f32 {
        if s.is_empty() {
            return 0.;
        }
        let text: Vec<u16> = s.encode_utf16().collect();
        let Ok(layout) = self
            .dw
            .CreateTextLayout(&text, &self.fonts[font], 4096., 64.)
        else {
            return 0.;
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        if layout.GetMetrics(&mut metrics).is_ok() {
            metrics
                .widthIncludingTrailingWhitespace
                .max(metrics.width)
                .ceil()
        } else {
            0.
        }
    }
    fn evict_text_cache(&mut self) {
        let mut oldest: Option<((usize, u32, u32), String, u64)> = None;
        for (group_key, group) in &self.text_cache {
            for (text, entry) in group {
                if oldest
                    .as_ref()
                    .is_none_or(|(_, _, used)| entry.used < *used)
                {
                    oldest = Some((*group_key, text.clone(), entry.used));
                }
            }
        }
        if let Some((group_key, text, _)) = oldest {
            if let Some(group) = self.text_cache.get_mut(&group_key) {
                if group.remove(&text).is_some() {
                    self.text_entries = self.text_entries.saturating_sub(1);
                }
                // Dragging the sidebar creates many short-lived column widths.
                if group.is_empty() {
                    self.text_cache.remove(&group_key);
                }
            }
        }
    }
    /// Draws text with a reusable per-content DWrite layout. Info panel labels
    /// and values stay identical while scrolling or animating, so rebuilding
    /// every layout each frame otherwise causes visible dropped frames.
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn info_text(
        &mut self,
        s: &str,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        font: usize,
        c: u32,
    ) {
        if s.is_empty() || width <= 0.5 || height <= 0.5 {
            return;
        }
        let group_key = (font, width.to_bits(), height.to_bits());
        self.text_tick = self.text_tick.wrapping_add(1);
        let tick = self.text_tick;
        let layout = if let Some(entry) = self
            .text_cache
            .get_mut(&group_key)
            .and_then(|group| group.get_mut(s))
        {
            entry.used = tick;
            entry.layout.clone()
        } else {
            let text: Vec<u16> = s.encode_utf16().collect();
            let Ok(layout) = self
                .dw
                .CreateTextLayout(&text, &self.fonts[font], width, height)
            else {
                return;
            };
            if let Ok(sign) = self.dw.CreateEllipsisTrimmingSign(&self.fonts[font]) {
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = layout.SetTrimming(&trimming, &sign);
            }
            let group = self.text_cache.entry(group_key).or_default();
            group.insert(
                s.to_string(),
                CachedText {
                    layout: layout.clone(),
                    used: tick,
                },
            );
            self.text_entries += 1;
            if self.text_entries > TEXT_CACHE_LIMIT {
                self.evict_text_cache();
            }
            layout
        };
        self.brush.SetColor(&color_alpha(c, self.alpha));
        self.rt.DrawTextLayout(
            Vector2::new(x, y),
            &layout,
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        );
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn caption_text(
        &self,
        s: &str,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        font: usize,
        c: u32,
    ) {
        if s.is_empty() || width <= 0.5 {
            return;
        }
        let text: Vec<u16> = s.encode_utf16().collect();
        let Ok(layout) = self
            .dw
            .CreateTextLayout(&text, &self.fonts[font], width, height)
        else {
            return;
        };
        if let Ok(sign) = self.dw.CreateEllipsisTrimmingSign(&self.fonts[font]) {
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            let _ = layout.SetTrimming(&trimming, &sign);
        }
        self.brush.SetColor(&color_alpha(c, self.alpha));
        self.rt.DrawTextLayout(
            Vector2::new(x, y),
            &layout,
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        );
    }
    #[allow(clippy::too_many_arguments)]
    unsafe fn text_in_alpha(
        &self,
        s: &str,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        font: usize,
        c: u32,
        alpha: f32,
    ) {
        self.brush.SetColor(&color_alpha(c, alpha * self.alpha));
        self.rt.DrawText(
            &s.encode_utf16().collect::<Vec<_>>(),
            &self.fonts[font],
            &rect(x, y, width, height),
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
    unsafe fn glass_fill(&self, r: D2D_RECT_F, radius: f32, c: u32, a: f32) {
        self.brush.SetColor(&color_alpha(c, a));
        self.rt.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: radius,
                radiusY: radius,
            },
            &self.brush,
        );
    }
    /// Top-biased sheen, soft bottom shade and a single vertical rim stroke.
    /// Called inside the pushed glass layer so fade opacity applies uniformly.
    unsafe fn glass_material(&self, r: D2D_RECT_F, radius: f32, sheen: f32, shade: f32, rim: f32) {
        let shape = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: radius,
            radiusY: radius,
        };
        let w = r.right - r.left;
        if sheen > 0. {
            self.sheen
                .SetStartPoint(Vector2::new(r.left + w * 0.30, r.top));
            self.sheen
                .SetEndPoint(Vector2::new(r.left + w * 0.46, r.bottom));
            self.sheen.SetOpacity(sheen);
            self.rt.FillRoundedRectangle(&shape, &self.sheen);
        }
        if shade > 0. {
            self.shade
                .SetStartPoint(Vector2::new(r.left + w * 0.50, r.top));
            self.shade
                .SetEndPoint(Vector2::new(r.left + w * 0.50, r.bottom));
            self.shade.SetOpacity(shade);
            self.rt.FillRoundedRectangle(&shape, &self.shade);
        }
        if rim > 0. {
            let inset = 0.5;
            let rim_rect = D2D_RECT_F {
                left: r.left + inset,
                top: r.top + inset,
                right: r.right - inset,
                bottom: r.bottom - inset,
            };
            let rim_shape = D2D1_ROUNDED_RECT {
                rect: rim_rect,
                radiusX: (radius - inset).max(0.),
                radiusY: (radius - inset).max(0.),
            };
            self.edge
                .SetStartPoint(Vector2::new(r.left + w * 0.50, r.top));
            self.edge
                .SetEndPoint(Vector2::new(r.left + w * 0.50, r.bottom));
            self.edge.SetOpacity(rim);
            self.rt
                .DrawRoundedRectangle(&rim_shape, &self.edge, 1., None);
        }
        self.sheen.SetOpacity(1.);
        self.shade.SetOpacity(1.);
        self.edge.SetOpacity(1.);
    }
    unsafe fn ensure_glass(&mut self, slot: usize, spec: &GlassSpec<'_>, zooming: bool) -> bool {
        let key = spec.key();
        let entry = &self.glass[slot];
        if entry.bitmap.is_some() {
            if entry.key == Some(key) {
                return true;
            }
            // Glass is a small decorative patch, not the photo itself. During a
            // transform, reuse it for up to 40ms only for the same image/surface.
            if zooming
                && entry
                    .sampled_at
                    .is_some_and(|at| at.elapsed() < Duration::from_millis(40))
            {
                if let Some(old) = entry.key {
                    let mut stable = key;
                    stable.scale = old.scale;
                    stable.pan = old.pan;
                    if stable == old {
                        return true;
                    }
                }
            }
        }
        let patch = spec.sample();
        let size = D2D_SIZE_U {
            width: patch.width,
            height: patch.height,
        };
        let pitch = patch.width * 4;
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.,
            dpiY: 96.,
        };
        let mut reused = false;
        if let Some(old) = self.glass[slot].bitmap.as_ref() {
            if old.GetPixelSize() == size
                && old
                    .CopyFromMemory(None, patch.pixels.as_ptr().cast(), pitch)
                    .is_ok()
            {
                reused = true;
            }
        }
        if !reused {
            let bitmap =
                match self
                    .rt
                    .CreateBitmap(size, Some(patch.pixels.as_ptr().cast()), pitch, &props)
                {
                    Ok(bitmap) => bitmap,
                    Err(_) => return false,
                };
            self.glass[slot].bitmap = Some(bitmap);
        }
        self.glass[slot].key = Some(key);
        self.glass[slot].sampled_at = Some(Instant::now());
        true
    }
    /// Samples only this control's local backdrop patch, clips to the rounded
    /// shape, and leaves the layer pushed so the caller can add tint/highlight.
    /// `sample` anchors the cached backdrop patch; `draw` is where the cached
    /// patch is painted (they differ while a sheet slides so the blurred patch
    /// is reused instead of resampled on every animation frame).
    #[allow(clippy::too_many_arguments)]
    unsafe fn begin_glass(
        &mut self,
        slot: usize,
        m: &Model,
        l: Layout,
        p: &Palette,
        sample: D2D_RECT_F,
        r: D2D_RECT_F,
        radius: f32,
        blur: f32,
        warp: f32,
    ) -> bool {
        let (source, drawable) = backdrop_source(m);
        let dpi = m.dpi;
        let rect = GlassRect {
            left: sample.left * dpi,
            top: sample.top * dpi,
            width: (sample.right - sample.left) * dpi,
            height: (sample.bottom - sample.top) * dpi,
        };
        let spec = GlassSpec {
            slot: slot as u8,
            source,
            view: BackdropView {
                origin: Point(
                    m.view_left,
                    m.view_margin
                        + if l.full {
                            0.
                        } else {
                            crate::caption::HEIGHT * dpi
                        },
                ),
                viewport: m.view.viewport,
                pan: m.view.pan,
                scale: m.view.scale(),
            },
            drawable,
            canvas: canvas_rgb(l, p),
            dpi,
            rect,
            radius_logical: radius,
            blur_logical: blur,
            warp_logical: warp,
        };
        if !self.ensure_glass(slot, &spec, m.zoom_motion.active()) {
            return false;
        }
        let bitmap = match self.glass[slot].bitmap.clone() {
            Some(bitmap) => bitmap,
            None => return false,
        };
        let shape = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: radius,
            radiusY: radius,
        };
        let geometry = match self.d2d.CreateRoundedRectangleGeometry(&shape) {
            Ok(geometry) => geometry,
            Err(_) => return false,
        };
        let geometry: ID2D1Geometry = match geometry.cast() {
            Ok(geometry) => geometry,
            Err(_) => return false,
        };
        let mut params = D2D1_LAYER_PARAMETERS {
            contentBounds: r,
            geometricMask: ManuallyDrop::new(Some(geometry)),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity: self.alpha,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS_NONE,
        };
        self.rt.PushLayer(&params, None);
        drop(ManuallyDrop::take(&mut params.geometricMask));
        drop(ManuallyDrop::take(&mut params.opacityBrush));
        let size = bitmap.GetSize();
        let source = D2D_RECT_F {
            left: 0.,
            top: 0.,
            right: size.width,
            bottom: size.height,
        };
        self.rt.DrawBitmap(
            &bitmap,
            Some(&r),
            1.,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            Some(&source),
        );
        true
    }
    /// Shared light/dark frosted glass: sampled blurred backdrop under a theme
    /// tint, directional top sheen, soft bottom shade and one rim stroke.
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn draw_frosted(
        &mut self,
        slot: usize,
        m: &Model,
        l: Layout,
        p: &Palette,
        r: D2D_RECT_F,
        radius: f32,
        tint: u32,
        tint_alpha: f32,
        hover: Option<(u32, f32)>,
    ) -> bool {
        self.draw_frosted_at(slot, m, l, p, r, r, radius, tint, tint_alpha, hover)
    }
    /// Same frosted material, sampling the cached backdrop at `sample` and
    /// painting it at `draw`. Used for sliding sheets to keep the glass cache
    /// stable during the reveal transition.
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn draw_frosted_at(
        &mut self,
        slot: usize,
        m: &Model,
        l: Layout,
        p: &Palette,
        sample: D2D_RECT_F,
        draw: D2D_RECT_F,
        radius: f32,
        tint: u32,
        tint_alpha: f32,
        hover: Option<(u32, f32)>,
    ) -> bool {
        let dark = m.theme.dark();
        if m.high_contrast {
            // High contrast disables glass blur and soft translucency.
            self.fill_alpha(draw, radius, p.canvas, 1.);
            if let Some((color, alpha)) = hover {
                self.fill_alpha(draw, radius, color, alpha);
            }
            self.stroke_alpha(draw, radius, p.divider, 1., 1.);
            return false;
        }
        // No photo exists beneath the windowed bottom dock. During sidebar
        // transforms, avoid CPU resampling changing glass patches every frame.
        // The themed material retains the same shape and contrast.
        let docked = !l.full && (slot == G_TOOLBAR || slot == G_FILMSTRIP);
        if docked || m.info.is_animating() || m.info.is_resizing() {
            self.fill_alpha(draw, radius, tint, if dark { 0.90 } else { 0.96 });
            if let Some((color, alpha)) = hover {
                self.fill_alpha(draw, radius, color, alpha);
            }
            self.stroke_alpha(draw, radius, p.divider, 0.85, 1.);
            return false;
        }
        if !self.begin_glass(
            slot,
            m,
            l,
            p,
            sample,
            draw,
            radius,
            FROSTED_BLUR_SIGMA,
            FROSTED_WARP_LOGICAL,
        ) {
            self.fill_alpha(draw, radius, tint, tint_alpha);
            if let Some((color, alpha)) = hover {
                self.fill_alpha(draw, radius, color, alpha);
            }
            self.stroke_alpha(draw, radius, 0xffffff, if dark { 0.20 } else { 0.42 }, 0.9);
            return false;
        }
        self.glass_fill(draw, radius, tint, tint_alpha);
        if let Some((color, alpha)) = hover {
            self.glass_fill(draw, radius, color, alpha);
        }
        let dark_surface = dark || tint <= 0x303030;
        self.glass_material(
            draw,
            radius,
            if dark_surface { 0.19 } else { 0.50 },
            if dark_surface { 0.28 } else { 0.044 },
            if dark_surface { 0.31 } else { 0.44 },
        );
        self.rt.PopLayer();
        true
    }
    /// LIVE capsule: sampled local backdrop under a smoked lens tint, radial
    /// lens edge darkening, a soft fading top-left specular and the shared
    /// bottom shade/rim, with no hard arc strokes.
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_live_glass(
        &mut self,
        m: &Model,
        l: Layout,
        p: &Palette,
        b: Button,
        active: bool,
        hover: bool,
        radius: f32,
    ) -> bool {
        let r = rect(b.x, b.y, b.width, b.height);
        if m.high_contrast {
            self.fill_alpha(r, radius, if active { p.brand } else { p.canvas }, 1.);
            self.stroke_alpha(r, radius, p.divider, 1., 1.);
            return false;
        }
        let (base, base_alpha) = if active {
            (p.brand, 0.84)
        } else if hover {
            (0x1b2533, 0.64)
        } else {
            (0x101721, 0.60)
        };
        if !self.begin_glass(
            G_LIVE,
            m,
            l,
            p,
            r,
            r,
            radius,
            LENS_BLUR_SIGMA,
            LENS_WARP_LOGICAL,
        ) {
            self.fill_alpha(r, radius, base, base_alpha);
            self.stroke_alpha(r, radius, 0xffffff, 0.16, 0.8);
            return false;
        }
        self.glass_fill(r, radius, base, base_alpha);
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        let shape = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: radius,
            radiusY: radius,
        };
        // Lens thickness: clear through the center, easing dark toward the rim.
        self.lens_dark
            .SetCenter(Vector2::new(r.left + w * 0.44, r.top + h * 0.36));
        self.lens_dark.SetRadiusX(w * 0.72);
        self.lens_dark.SetRadiusY(h * 1.08);
        self.rt.FillRoundedRectangle(&shape, &self.lens_dark);
        // Small soft specular that fades out instead of a hard upper arc.
        self.lens_spec
            .SetCenter(Vector2::new(r.left + w * 0.30, r.top + h * 0.22));
        self.lens_spec.SetRadiusX(w * 0.42);
        self.lens_spec.SetRadiusY(h * 1.05);
        self.rt.FillRoundedRectangle(&shape, &self.lens_spec);
        self.glass_material(r, radius, 0., 0.30, 0.36);
        self.rt.PopLayer();
        true
    }
    unsafe fn live_glyph(&self, m: &Model, x: f32, y: f32, c: u32, scale: f32) {
        let pose = live_badge_pose(m.live_badge_elapsed);
        let ring_radius = 2.575;
        let stroke_full = 1.55;
        let fill_radius = (ring_radius + stroke_full / 2.) * scale * pose.fill;
        if fill_radius > 0.01 {
            self.fill(
                rect(x, y, fill_radius * 2., fill_radius * 2.),
                fill_radius,
                c,
            );
        }
        if pose.open > 0.001 {
            self.brush.SetColor(&color_alpha(c, self.alpha));
            self.rt.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2::new(x, y),
                    radiusX: ring_radius * scale,
                    radiusY: ring_radius * scale,
                },
                &self.brush,
                stroke_full * scale * pose.open,
                None,
            );
        }
        if pose.dots > 0.001 {
            let orbit = 4.9 * scale * pose.dots;
            let dot_radius = 0.65 * scale * pose.dots;
            for index in 0..14 {
                let angle = 2. * std::f32::consts::PI * index as f32 / 14. + pose.spin;
                let dx = x + angle.cos() * orbit;
                let dy = y + angle.sin() * orbit;
                self.fill(
                    rect(dx, dy, dot_radius * 2., dot_radius * 2.),
                    dot_radius,
                    c,
                );
            }
        }
    }
    pub(crate) unsafe fn tooltip(&self, l: Layout, p: &Palette, cx: f32, cy: f32, text: &str) {
        // Small text-fitting flat hint; no extra shadow, blur or large capsule.
        let area_left = l.left;
        let area_width = (l.w - area_left).max(1.);
        let w = (self.measure_text(text, TIP_FONT) + 16.).clamp(40., (area_width - 16.).max(40.));
        let h = 22.;
        let min_y = l.caption_height() + h / 2. + 5.;
        let min_x = area_left + w / 2. + 8.;
        let max_x = (l.w - w / 2. - 8.).max(min_x);
        let x = cx.clamp(min_x, max_x);
        let y = cy.clamp(min_y, (l.h - h / 2. - 5.).max(min_y));
        self.fill_alpha(rect(x, y, w, h), 4., p.canvas, 0.96);
        self.text_in(text, x, y, w - 10., h, TIP_FONT, p.muted);
    }
    unsafe fn welcome(&self, m: &Model, l: Layout, p: &Palette) {
        let Point(x, y) = l.content_center();
        let content_width = (l.w - l.left).max(1.);
        let lang = m.lang;
        if m.error {
            let (title, body) = m.error_text();
            let name = m
                .files
                .get(m.index)
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.text(&name, x, y - 98., content_width - 24., SMALL, p.muted);
            self.text(title, x, y - 54., content_width - 24., TITLE, p.ink);
            self.text(body, x, y - 10., content_width - 24., NORMAL, p.muted);
            let retry = l.retry();
            let hovered = m.hover() == Some(Action::Retry) && retry.contains(m.mouse);
            let bg = if hovered { p.brand_hover } else { p.brand };
            self.fill(rect(retry.x, retry.y, retry.width, retry.height), 10., bg);
            self.text_in(
                RETRY_ACTION[lang],
                retry.x,
                retry.y,
                retry.width - 20.,
                retry.height,
                BUTTON,
                p.on_brand,
            );
            if l.multiple {
                let next = l.error_next();
                let hovered = m.hover() == Some(Action::Next) && next.contains(m.mouse);
                self.fill(
                    rect(next.x, next.y, next.width, next.height),
                    10.,
                    if hovered { p.hover } else { p.canvas },
                );
                self.stroke_alpha(
                    rect(next.x, next.y, next.width, next.height),
                    10.,
                    p.divider,
                    1.,
                    1.2,
                );
                self.text_in(
                    NEXT[lang],
                    next.x,
                    next.y,
                    next.width - 20.,
                    next.height,
                    BUTTON,
                    p.ink,
                );
            }
        } else {
            let b = l.start();
            // A flat horizontal lockup from the existing NeoLinks brand assets.
            let scale = ((content_width - 48.) / 326.).clamp(0.5, 1.);
            let mark = 72. * scale;
            let gap = 16. * scale;
            let word = 238. * scale;
            let left = x - (mark + gap + word) / 2.;
            let center_y = y - 48.;
            self.draw_logo(left, center_y - mark / 2., mark);
            self.draw_wordmark(left + mark + gap, center_y - 22. * scale, word, 44. * scale);
            self.text(HINT[lang], x, y + 10., content_width, NORMAL, p.muted);
            let hovered = m.hover() == Some(Action::Open) && b.contains(m.mouse);
            let scale = m.press_scale(Action::Open);
            let (bg, fg) = if hovered {
                (p.brand_hover, p.on_brand)
            } else {
                (p.brand, p.on_brand)
            };
            self.fill(rect(b.x, b.y, b.width, b.height), 10., bg);
            self.icon_scaled(I_FOLDER, b.x - 46., b.y, fg, m.dpi, scale);
            self.text_in(OPEN[lang], b.x + 16., b.y, 128., b.height, BUTTON, fg);
            if m.files.is_empty() {
                let folder = l.folder();
                let hovered = m.hover() == Some(Action::OpenFolder);
                self.text_scaled_in(
                    &Action::OpenFolder.label(lang, false, false),
                    folder.x,
                    folder.y,
                    folder.width,
                    folder.height,
                    SMALL,
                    if hovered { p.ink } else { p.accent },
                    m.dpi,
                    m.press_scale(folder.action),
                );
            }
        }
        if let Some(fb) = m.focused_button().filter(|fb| {
            m.files.is_empty() || matches!(fb.id, ControlId::ErrorRetry | ControlId::ErrorNext)
        }) {
            self.stroke_alpha(
                rect(fb.x, fb.y, fb.width + 8., fb.height + 8.),
                14.,
                p.accent,
                1.,
                2.,
            );
        }
    }
    unsafe fn controls(&mut self, m: &Model, l: Layout, p: &Palette) {
        if self.alpha <= 0.004 {
            return;
        }
        let hovered = m.hover();
        let dark = m.theme.dark();
        let (tint, tint_alpha) = frosted_tint(dark);
        let bottom_visible = m.bottom_chrome_near(m.mouse) || m.focus.is_some();
        if bottom_visible {
            crate::filmstrip::draw(self, m, l, p);
        }
        if m.live.clip.is_some() {
            let b = l.live();
            let active = m.live.active();
            let hover = hovered == Some(Action::Live) && b.contains(m.mouse);
            let fg = if active { p.on_brand } else { p.live_ink };
            self.draw_live_glass(m, l, p, b, active, hover, 16.);
            let cx = b.x - 27.;
            let glyph_scale = m.press_scale(Action::Live);
            if active {
                let size = 9. * glyph_scale;
                self.fill(rect(cx, b.y, size, size), 2. * glyph_scale, fg);
            } else {
                self.live_glyph(m, cx, b.y, fg, 1.25 * glyph_scale);
            }
            self.text_in_alpha(
                "LIVE",
                b.x + 11.,
                b.y + 0.7,
                54.,
                b.height,
                VALUE,
                0x000000,
                0.38,
            );
            self.text_in("LIVE", b.x + 11., b.y, 54., b.height, VALUE, fg);
            if hover && m.tip.visible() {
                let label = if active { LIVE_STOP } else { LIVE_PLAY };
                self.tooltip(l, p, b.x, b.y + 32., &format!("{}   L", label[m.lang]));
            }
        }
        if let Some(exit) = l.fullscreen_exit(m.mouse) {
            let hover = hovered == Some(Action::Full) && exit.contains(m.mouse);
            self.draw_frosted(
                G_FULLSCREEN_EXIT,
                m,
                l,
                p,
                rect(exit.x, exit.y, exit.width, exit.height),
                12.,
                tint,
                tint_alpha,
                hover.then_some((p.hover, 0.30)),
            );
            self.icon_scaled(
                I_EXIT,
                exit.x,
                exit.y,
                if hover { p.accent } else { p.ink },
                m.dpi,
                m.press_scale(Action::Full),
            );
        }
        if let Some(edge) = l
            .edge(m.mouse)
            .filter(|_| !m.photo.active || (m.edge_press.is_some() && !m.photo.moved))
        {
            let hover = hovered == Some(edge.action) || m.edge_press == Some(edge.action);
            let slot = if edge.action == Action::Prev {
                G_EDGE_LEFT
            } else {
                G_EDGE_RIGHT
            };
            self.draw_frosted(
                slot,
                m,
                l,
                p,
                rect(edge.x, edge.y, 40., 40.),
                20.,
                tint,
                tint_alpha,
                hover.then_some((p.hover, 0.30)),
            );
            let fg = if hover { p.accent } else { p.ink };
            let kind = if edge.action == Action::Prev {
                I_CHEVRON_LEFT
            } else {
                I_CHEVRON_RIGHT
            };
            self.icon_scaled(kind, edge.x, edge.y, fg, m.dpi, m.press_scale(edge.action));
            if hover && m.tip.visible() {
                self.tooltip(
                    l,
                    p,
                    edge.x,
                    edge.y - 46.,
                    &edge.action.label(m.lang, l.full, dark),
                );
            }
        }
        if !bottom_visible {
            return;
        }
        let tb = l.toolbar();
        let cx = tb.left + tb.width / 2.;
        let cy = tb.top + tb.height / 2.;
        self.draw_frosted(
            G_TOOLBAR,
            m,
            l,
            p,
            rect(cx, cy, tb.width, tb.height),
            16.,
            tint,
            tint_alpha,
            None,
        );
        for dx in &tb.dividers {
            self.fill_alpha(rect(*dx, cy, 1., 20.), 0.5, p.divider, 0.55);
        }
        for b in &tb.buttons {
            let a = b.action;
            let disabled = (!l.multiple && matches!(a, Action::Prev | Action::Next | Action::Film))
                || (m.error
                    && !matches!(
                        a,
                        Action::Open | Action::Prev | Action::Next | Action::Film | Action::More
                    ));
            let hover = !disabled && hovered == Some(a) && b.contains(m.mouse);
            let active =
                (a == Action::Film && m.film.is_open()) || (a == Action::Info && m.info.is_open());
            if !disabled && active {
                self.fill_alpha(
                    rect(b.x, b.y, b.width, b.height),
                    10.,
                    p.accent,
                    if hover { 0.18 } else { 0.12 },
                );
                self.stroke_alpha(rect(b.x, b.y, b.width, b.height), 10., p.accent, 0.35, 1.);
            } else if !disabled && hover {
                self.fill_alpha(rect(b.x, b.y, b.width, b.height), 10., p.hover, 0.55);
            }
            let fg = if disabled {
                p.disabled
            } else if hover || active {
                p.accent
            } else {
                p.ink
            };
            let scale = m.press_scale(a);
            if a == Action::Actual {
                let value = if m.error {
                    "—".to_string()
                } else {
                    format!("{}%", (m.view.scale() * 100.).round() as u32)
                };
                self.text_scaled_in(
                    &value,
                    b.x,
                    b.y,
                    b.width - 4.,
                    b.height,
                    VALUE,
                    fg,
                    m.dpi,
                    scale,
                );
            } else if a == Action::More {
                for dx in [-6., 0., 6.] {
                    self.fill_alpha(
                        rect(b.x + dx * scale, b.y, 3.2 * scale, 3.2 * scale),
                        2.,
                        fg,
                        1.,
                    );
                }
            } else if let Some(kind) = action_icon(a, l.full, dark) {
                self.icon_scaled(kind, b.x, b.y, fg, m.dpi, scale);
            }
            if hover && m.tip.visible() {
                self.tooltip(l, p, b.x, b.y - 40., &a.label(m.lang, l.full, dark));
            }
        }
        if let Some(fb) = m.focused_button().filter(|fb| {
            !matches!(fb.id, ControlId::ErrorRetry | ControlId::ErrorNext)
                && !matches!(
                    fb.action,
                    Action::CloseInfo
                        | Action::CopyName
                        | Action::CopyPath
                        | Action::RevealFile
                        | Action::OpenMap
                )
        }) {
            let radius = if fb.action == Action::Live { 19. } else { 12. };
            self.stroke_alpha(
                rect(fb.x, fb.y, fb.width + 6., fb.height + 6.),
                radius,
                p.accent,
                1.,
                2.,
            );
        }
    }
    unsafe fn toast(&mut self, m: &Model, l: Layout, p: &Palette, text: &str, width: f32) {
        let x = l.content_center().0;
        let y = l.caption_height() + 32.;
        let width = width.min((l.w - l.left - 16.).max(60.));
        let (tint, tint_alpha) = frosted_tint(m.theme.dark());
        self.draw_frosted(
            G_TOAST,
            m,
            l,
            p,
            rect(x, y, width, 36.),
            12.,
            tint,
            tint_alpha,
            None,
        );
        self.text_in(text, x, y, width - 16., 36., SMALL, p.ink);
    }
    unsafe fn overlays(&mut self, m: &Model, l: Layout, p: &Palette) {
        if let Some(text) = m.skipped_notice.as_deref() {
            let width = (self.measure_text(text, SMALL) + 36.).clamp(120., 360.);
            self.toast(m, l, p, text, width);
        } else if let Some(text) = m.file_notice {
            self.toast(m, l, p, text, 176.);
        } else if let Some(text) = m.updates.notice {
            self.toast(m, l, p, text, 260.);
        } else if m.live.failed {
            self.toast(m, l, p, LIVE_FAILED[m.lang], 332.);
        } else if m.slow {
            self.toast(m, l, p, LOADING[m.lang], 190.);
        } else if m.sort_slow {
            self.toast(m, l, p, SORTING[m.lang], 176.);
        }
    }

    /// Soft elevation shadow around the photo like a desktop image viewer.
    /// Four edge linear gradients plus four corner radial gradients fill only
    /// the ring outside the image, so no full-area blur pass is needed.
    unsafe fn image_shadow(&self, cx: f32, cy: f32, w: f32, h: f32, dpi: f32, dark: bool) {
        if w <= 1. || h <= 1. {
            return;
        }
        let blur = image_shadow_blur(dpi);
        if blur < 0.5 {
            return;
        }
        let left = cx - w / 2.;
        let right = cx + w / 2.;
        let top = cy - h / 2.;
        let bottom = cy + h / 2.;
        let opacity = if dark { 0.50 } else { 0.26 };
        self.shadow_edge.SetOpacity(opacity);
        self.shadow_corner.SetOpacity(opacity);
        let area = |left: f32, top: f32, right: f32, bottom: f32| D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        };
        self.shadow_edge.SetStartPoint(Vector2::new(cx, top));
        self.shadow_edge.SetEndPoint(Vector2::new(cx, top - blur));
        self.rt
            .FillRectangle(&area(left, top - blur, right, top), &self.shadow_edge);
        self.shadow_edge.SetStartPoint(Vector2::new(cx, bottom));
        self.shadow_edge
            .SetEndPoint(Vector2::new(cx, bottom + blur));
        self.rt
            .FillRectangle(&area(left, bottom, right, bottom + blur), &self.shadow_edge);
        self.shadow_edge.SetStartPoint(Vector2::new(left, cy));
        self.shadow_edge.SetEndPoint(Vector2::new(left - blur, cy));
        self.rt
            .FillRectangle(&area(left - blur, top, left, bottom), &self.shadow_edge);
        self.shadow_edge.SetStartPoint(Vector2::new(right, cy));
        self.shadow_edge.SetEndPoint(Vector2::new(right + blur, cy));
        self.rt
            .FillRectangle(&area(right, top, right + blur, bottom), &self.shadow_edge);
        self.shadow_corner.SetRadiusX(blur);
        self.shadow_corner.SetRadiusY(blur);
        for (corner_x, corner_y, corner_left, corner_top) in [
            (left, top, left - blur, top - blur),
            (right, top, right, top - blur),
            (left, bottom, left - blur, bottom),
            (right, bottom, right, bottom),
        ] {
            self.shadow_corner
                .SetCenter(Vector2::new(corner_x, corner_y));
            self.rt.FillRectangle(
                &area(
                    corner_left,
                    corner_top,
                    corner_left + blur,
                    corner_top + blur,
                ),
                &self.shadow_corner,
            );
        }
    }

    pub unsafe fn draw(&mut self, m: &Model) -> Result<()> {
        let size = D2D_SIZE_U {
            width: m.window.0 as u32,
            height: m.window.1 as u32,
        };
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }
        if self.rt.GetPixelSize() != size {
            self.rt.Resize(&size)?;
        }
        // Progressive previews and full images can share `m.shown` within one
        // generation, so also recreate the texture when pixel dimensions differ.
        let bitmap_mismatch = match (&self.image, &m.pixels) {
            (Some((_, bmp)), Some(p)) => {
                bmp.GetPixelSize().width != p.w || bmp.GetPixelSize().height != p.h
            }
            (None, Some(_)) => true,
            _ => false,
        };
        if self.image.as_ref().map(|p| p.0) != m.shown || bitmap_mismatch {
            if let (Some(id), Some(p)) = (m.shown, &m.pixels) {
                let properties = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.,
                    dpiY: 96.,
                };
                let bmp = self.rt.CreateBitmap(
                    D2D_SIZE_U {
                        width: p.w,
                        height: p.h,
                    },
                    Some(p.data.as_ptr().cast()),
                    p.w * 4,
                    &properties,
                )?;
                self.image = Some((id, bmp));
                self.image_serial = m.image_serial;
            }
        } else if self.image_serial != m.image_serial {
            if let (Some((_, bmp)), Some(p)) = (&self.image, &m.pixels) {
                bmp.CopyFromMemory(None, p.data.as_ptr().cast(), p.w * 4)?;
                self.image_serial = m.image_serial;
            }
        }
        // Invalidate mip levels as soon as the base texture changes (new photo,
        // preview -> full replacement or GIF frame) so a previous photo's mips
        // can never be drawn over the current one.
        if self.mip_serial != Some(self.image_serial) {
            self.mip_bitmaps.clear();
            self.mip_serial = None;
        }
        if !m.gif.animated && !m.preview_only && m.live.frame.is_none() && m.shown.is_some() {
            if let Some(p) = &m.pixels {
                if self.mip_requested_serial != Some(m.image_serial) {
                    self.mip_worker.submit(m.image_serial, p);
                    self.mip_requested_serial = Some(m.image_serial);
                }
            }
        }
        for (token, mips) in self.mip_worker.drain() {
            if !crate::mip::mip_serial_valid(
                Some(token),
                self.image_serial,
                m.image_serial,
                m.shown.is_some(),
                m.gif.animated,
                m.live.frame.is_some(),
            ) || self.mip_requested_serial != Some(token)
            {
                continue;
            }
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.,
                dpiY: 96.,
            };
            let mut built = Vec::with_capacity(mips.len());
            for mp in mips {
                if let Ok(bmp) = self.rt.CreateBitmap(
                    D2D_SIZE_U {
                        width: mp.w,
                        height: mp.h,
                    },
                    Some(mp.data.as_ptr().cast()),
                    mp.w * 4,
                    &props,
                ) {
                    built.push(bmp);
                }
            }
            self.mip_bitmaps = built;
            self.mip_serial = if self.mip_bitmaps.is_empty() {
                None
            } else {
                Some(token)
            };
        }
        if let Some(frame) = &m.live.frame {
            let p = &frame.pixels;
            let size = D2D_SIZE_U {
                width: p.w,
                height: p.h,
            };
            if let Some((serial, bmp)) = self
                .video
                .as_mut()
                .filter(|(_, bmp)| bmp.GetPixelSize() == size)
            {
                if *serial != m.live.serial {
                    bmp.CopyFromMemory(None, p.data.as_ptr().cast(), p.w * 4)?;
                    *serial = m.live.serial;
                }
            } else {
                let properties = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_IGNORE,
                    },
                    dpiX: 96.,
                    dpiY: 96.,
                };
                let bitmap = self.rt.CreateBitmap(
                    size,
                    Some(p.data.as_ptr().cast()),
                    p.w * 4,
                    &properties,
                )?;
                self.video = Some((m.live.serial, bitmap));
            }
        } else {
            self.video = None;
        }
        let l = m.layout();
        let pal = palette_for(m);
        let view_top = if l.full {
            0.
        } else {
            crate::caption::HEIGHT * m.dpi
        };
        self.rt.BeginDraw();
        self.rt.SetTransform(&Matrix3x2::identity());
        self.rt
            .Clear(Some(&color(if l.full { pal.backdrop } else { pal.canvas })));
        let clip_left = m.content_left;
        let bottom = m.photo_bottom();
        let clipped = view_top > 0. || clip_left > 0. || bottom < m.window.1;
        if clipped {
            self.rt.PushAxisAlignedClip(
                &D2D_RECT_F {
                    left: clip_left,
                    top: view_top,
                    right: m.window.0,
                    bottom,
                },
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }
        if let Some((_, image)) = self.video.as_ref().or(self.image.as_ref()) {
            let v = &m.view;
            let Point(cx, cy) = v.center();
            let zooming = m.zoom_motion.active();
            let snap = |p: f32| if zooming { p } else { p.round() };
            let x = snap(m.view_left + cx + v.pan.0);
            let y = snap(view_top + m.view_margin + cy + v.pan.1);
            let (mut w, mut h, mut turns) = (v.size.0, v.size.1, v.turns);
            if let Some(frame) = &m.live.frame {
                let (fw, fh) = (frame.pixels.w as f32, frame.pixels.h as f32);
                let (cw, ch) = if frame.turns % 2 == 1 { (h, w) } else { (w, h) };
                let scale = (cw / fw).min(ch / fh);
                w = fw * scale;
                h = fh * scale;
                turns += frame.turns;
            }
            let w = snap(w * v.scale()).max(1.);
            let h = snap(h * v.scale()).max(1.);
            if !l.full && !m.high_contrast {
                let (ow, oh) = if turns % 2 == 1 { (h, w) } else { (w, h) };
                self.image_shadow(x, y, ow, oh, m.dpi, m.theme.dark());
            }
            self.rt.SetTransform(
                &(Matrix3x2::rotation(turns as f32 * 90.) * Matrix3x2::translation(x, y)),
            );
            let mut dest = rect(0., 0., w, h);
            dest.left = snap(dest.left);
            dest.top = snap(dest.top);
            dest.right = dest.left + w;
            dest.bottom = dest.top + h;
            let chosen = if !self.mip_bitmaps.is_empty()
                && crate::mip::mip_serial_valid(
                    self.mip_serial,
                    self.image_serial,
                    m.image_serial,
                    m.shown.is_some(),
                    m.gif.animated,
                    m.live.frame.is_some(),
                ) {
                let base = image.GetPixelSize();
                let dims: Vec<(u32, u32)> = self
                    .mip_bitmaps
                    .iter()
                    .map(|b| (b.GetPixelSize().width, b.GetPixelSize().height))
                    .collect();
                crate::mip::select_mip((base.width, base.height), &dims, w, h)
                    .and_then(|i| self.mip_bitmaps.get(i))
                    .unwrap_or(image)
            } else {
                image
            };
            self.rt.DrawBitmap(
                chosen,
                Some(&dest),
                1.,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        if clipped {
            self.rt.SetTransform(&Matrix3x2::identity());
            self.rt.PopAxisAlignedClip();
        }
        self.rt.SetTransform(&Matrix3x2::scale(m.dpi, m.dpi));
        self.alpha = 1.;
        if l.empty && !m.loading {
            self.welcome(m, l, &pal);
        }
        if !m.files.is_empty() {
            crate::info::draw(self, m, l, &pal);
            self.alpha = m.chrome_alpha();
            self.controls(m, l, &pal);
            self.alpha = 1.;
        }
        self.overlays(m, l, &pal);
        self.alpha = 1.;
        crate::caption::draw(self, m, l, &pal);
        self.rt.EndDraw(None, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_shadow_blur_scales_with_dpi_only() {
        assert_eq!(IMAGE_SHADOW_BLUR_LOGICAL, 7.);
        assert!((image_shadow_blur(1.) - 7.).abs() < 1e-4);
        assert!((image_shadow_blur(1.5) - 10.5).abs() < 1e-4);
        assert!((image_shadow_blur(2.) - 14.).abs() < 1e-4);
        assert!((image_shadow_blur(0.) - 0.07).abs() < 1e-4);
    }

    #[test]
    fn windowed_margin_leaves_room_for_the_full_shadow() {
        const _: () = assert!(crate::view::IMAGE_MARGIN > IMAGE_SHADOW_BLUR_LOGICAL);
    }
}
