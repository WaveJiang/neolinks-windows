//! Self-drawn window caption.
//!
//! The window keeps `WS_OVERLAPPEDWINDOW`, but `WM_NCCALCSIZE` gives the whole
//! window rectangle to the client area and this module paints the seamless
//! compact title strip in the same neutral light / charcoal language as the
//! canvas. Pure layout and hit geometry live here with unit tests; drawing
//! only uses small Direct2D primitives from the shared painter.
use crate::{
    paint::{self, Painter},
    view::{Layout, Point},
    Model,
};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

pub const HEIGHT: f32 = 32.;
pub const BUTTON_WIDTH: f32 = 36.;

const LOGO_SIZE: f32 = 16.;
const LOGO_LEFT: f32 = 10.;
const CONTENT_GAP: f32 = 8.;
const RIGHT_PAD: f32 = 8.;
const ITEM_GAP: f32 = 8.;
const TITLE_COMFORT: f32 = 120.;
const ZOOM_SLOT: f32 = 42.;

const CLOSE_HOVER: u32 = 0xe81123;
const CLOSE_PRESSED: u32 = 0xb3261a;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionAction {
    Minimize,
    Maximize,
    Restore,
    Close,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn center(self) -> Point {
        Point(self.x + self.width / 2., self.y + self.height / 2.)
    }
    pub fn contains(self, p: Point) -> bool {
        p.0 >= self.x && p.0 < self.x + self.width && p.1 >= self.y && p.1 < self.y + self.height
    }
    pub fn right(self) -> f32 {
        self.x + self.width
    }
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptionButton {
    pub action: CaptionAction,
    pub rect: Rect,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CaptionState {
    pub hover: Option<CaptionAction>,
    pub pressed: Option<CaptionAction>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CaptionMetrics {
    pub file: f32,
    pub dims: Option<f32>,
    pub index: Option<f32>,
    pub zoom: bool,
}

#[derive(Clone, Debug)]
pub struct CaptionLayout {
    pub logo: Rect,
    pub title: Rect,
    // The caption no longer shows the resolution; the slot and layout rules
    // stay exercised by tests in case it is restored later.
    #[cfg_attr(not(test), allow(dead_code))]
    pub dims: Option<Rect>,
    pub index: Option<Rect>,
    pub zoom: Option<Rect>,
    pub buttons: [CaptionButton; 3],
}

pub fn buttons(w: f32, zoomed: bool) -> [CaptionButton; 3] {
    let left = w - BUTTON_WIDTH * 3.;
    let make = |index: usize, action: CaptionAction| CaptionButton {
        action,
        rect: Rect {
            x: left + index as f32 * BUTTON_WIDTH,
            y: 0.,
            width: BUTTON_WIDTH,
            height: HEIGHT,
        },
    };
    [
        make(0, CaptionAction::Minimize),
        make(
            1,
            if zoomed {
                CaptionAction::Restore
            } else {
                CaptionAction::Maximize
            },
        ),
        make(2, CaptionAction::Close),
    ]
}

pub fn button_at(w: f32, zoomed: bool, p: Point) -> Option<CaptionAction> {
    if p.1 < 0. || p.1 >= HEIGHT {
        return None;
    }
    buttons(w, zoomed)
        .into_iter()
        .find(|b| b.rect.contains(p))
        .map(|b| b.action)
}

#[cfg(test)]
pub fn dimensions_text((w, h): (u32, u32)) -> String {
    format!("{w} × {h}")
}

pub fn index_text(index: usize, total: usize) -> Option<String> {
    if total == 0 {
        None
    } else {
        Some(format!("{} / {}", index.min(total - 1) + 1, total))
    }
}

/// Responsive left-to-right flat title layout. Filename keeps priority; the
/// index label stays through the narrowest widths while dimensions and the
/// fixed-width zoom slot yield first, so changing percentage digits never
/// shifts neighboring items.
pub fn layout(w: f32, zoomed: bool, metrics: CaptionMetrics) -> CaptionLayout {
    let w = w.max(0.);
    let controls = buttons(w, zoomed);
    let logo = Rect {
        x: LOGO_LEFT,
        y: (HEIGHT - LOGO_SIZE) / 2.,
        width: LOGO_SIZE,
        height: LOGO_SIZE,
    };
    let title_x = LOGO_LEFT + LOGO_SIZE + CONTENT_GAP;
    let content_right = (w - BUTTON_WIDTH * 3. - RIGHT_PAD).max(title_x);
    let available = (content_right - title_x).max(0.);
    let dims_width = metrics.dims.filter(|v| v.is_finite() && *v > 0.);
    let index_width = metrics.index.filter(|v| v.is_finite() && *v > 0.);
    let has_zoom = metrics.zoom;

    let meta_width = |show_dims: bool, show_index: bool, show_zoom: bool| -> f32 {
        let mut total = 0.;
        if show_dims {
            if let Some(d) = dims_width {
                total += ITEM_GAP + d;
            }
        }
        if show_index {
            if let Some(i) = index_width {
                total += ITEM_GAP + i;
            }
        }
        if show_zoom {
            total += ITEM_GAP + ZOOM_SLOT;
        }
        total
    };

    let mut candidates: Vec<(bool, bool, bool)> = Vec::new();
    if index_width.is_some() {
        if dims_width.is_some() && has_zoom {
            candidates.push((true, true, true));
        }
        if has_zoom {
            candidates.push((false, true, true));
        }
        if dims_width.is_some() {
            candidates.push((true, true, false));
        }
        candidates.push((false, true, false));
    } else {
        if dims_width.is_some() && has_zoom {
            candidates.push((true, false, true));
        }
        if has_zoom {
            candidates.push((false, false, true));
        }
        if dims_width.is_some() {
            candidates.push((true, false, false));
        }
        candidates.push((false, false, false));
    }

    let desired_title = metrics.file.max(0.).min(TITLE_COMFORT);
    let mut chosen = (false, false, false);
    let mut used = 0.;
    let mut found = false;
    for &(show_dims, show_index, show_zoom) in &candidates {
        let width = meta_width(show_dims, show_index, show_zoom);
        if available >= desired_title + width {
            chosen = (show_dims, show_index, show_zoom);
            used = width;
            found = true;
            break;
        }
    }
    if !found {
        if index_width.is_some() {
            // Narrow windows keep the index label even when the filename has
            // to ellipsize; secondary metadata and zoom have already yielded.
            let width = meta_width(false, true, false);
            if available >= width {
                chosen = (false, true, false);
                used = width;
                found = true;
            }
        }
        if !found {
            for &(show_dims, show_index, show_zoom) in &candidates {
                let width = meta_width(show_dims, show_index, show_zoom);
                if available >= width {
                    chosen = (show_dims, show_index, show_zoom);
                    used = width;
                    break;
                }
            }
        }
    }

    let capacity = (available - used).max(0.);
    let title_width = metrics.file.max(0.).min(capacity).max(0.);
    let title = Rect {
        x: title_x,
        y: 4.,
        width: title_width,
        height: HEIGHT - 8.,
    };

    let mut cursor = title.right();
    let mut meta = |width: f32| -> Rect {
        cursor += ITEM_GAP;
        let rect = Rect {
            x: cursor,
            y: 5.,
            width,
            height: HEIGHT - 10.,
        };
        cursor = rect.right();
        rect
    };
    let dims = if chosen.0 {
        dims_width.map(&mut meta)
    } else {
        None
    };
    let index = if chosen.1 {
        index_width.map(&mut meta)
    } else {
        None
    };
    let zoom = if chosen.2 {
        Some(meta(ZOOM_SLOT))
    } else {
        None
    };

    CaptionLayout {
        logo,
        title,
        dims,
        index,
        zoom,
        buttons: controls,
    }
}

struct Colors {
    text: u32,
    muted: u32,
    button_hover: u32,
    button_pressed: u32,
}

fn colors(dark: bool) -> Colors {
    if dark {
        Colors {
            text: 0xe7e7ea,
            muted: 0x9a9aa1,
            button_hover: 0x2b2b2e,
            button_pressed: 0x3a3a3e,
        }
    } else {
        Colors {
            text: 0x25262a,
            muted: 0x77787d,
            button_hover: 0xededf0,
            button_pressed: 0xdedee2,
        }
    }
}

fn d2d_rect(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    }
}

unsafe fn glyph(painter: &Painter, button: CaptionButton, color: u32, dpi: f32) {
    let Point(cx, cy) = button.rect.center();
    let physical_stroke = dpi.round().max(1.);
    let stroke = physical_stroke / dpi;
    let offset = if physical_stroke as u32 % 2 == 1 { 0.5 } else { 0. };
    // Snap every endpoint, not only the center, so horizontal and vertical
    // strokes stay sharp at 100%, 125%, 150% and 200% display scaling.
    let align = |v: f32| ((v * dpi - offset).round() + offset) / dpi;
    let line = |x1, y1, x2, y2| {
        painter.caption_line(align(x1), align(y1), align(x2), align(y2), color, stroke);
    };
    match button.action {
        CaptionAction::Minimize => {
            line(cx - 4.5, cy + 1.5, cx + 4.5, cy + 1.5);
        }
        CaptionAction::Maximize => {
            let half = 4.;
            let (l, t, r, b) = (cx - half, cy - half, cx + half, cy + half);
            line(l, t, r, t);
            line(r, t, r, b);
            line(r, b, l, b);
            line(l, b, l, t);
        }
        CaptionAction::Restore => {
            let total = 9.;
            let offset = 2.;
            let size = total - offset;
            let left = cx - total / 2.;
            let top = cy - total / 2.;
            let front_left = left;
            let front_top = top + offset;
            let front_right = front_left + size;
            let front_bottom = front_top + size;
            let back_left = left + offset;
            let back_right = back_left + size;
            let back_bottom = top + size;
            line(back_left, top, back_right, top);
            line(back_right, top, back_right, back_bottom);
            line(front_left, front_top, front_right, front_top);
            line(front_right, front_top, front_right, front_bottom);
            line(front_right, front_bottom, front_left, front_bottom);
            line(front_left, front_bottom, front_left, front_top);
        }
        CaptionAction::Close => {
            let half = 4.25;
            line(cx - half, cy - half, cx + half, cy + half);
            line(cx + half, cy - half, cx - half, cy + half);
        }
    }
}

pub(crate) unsafe fn draw(painter: &mut Painter, m: &Model, l: Layout, palette: &paint::Palette) {
    if l.full {
        return;
    }
    let dark = m.theme.dark();
    let colors = colors(dark);
    let (path, index, total) = m.caption_file();
    let file = path
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let index_label = index_text(index, total);
    let zoom_text = if m.error {
        Some("—".to_string())
    } else if m.pixels.is_some() {
        Some(format!("{}%", (m.view.scale() * 100.).round() as u32))
    } else {
        None
    };

    let file_width = if file.is_empty() {
        76.
    } else {
        painter.measure_text(&file, paint::CAPTION_FILE_FONT)
    };
    let index_width = index_text(total.saturating_sub(1), total)
        .map(|s| painter.measure_text(&s, paint::CAPTION_INFO_FONT));
    let zoom_text_width = zoom_text
        .as_ref()
        .map(|s| painter.measure_text(s, paint::CAPTION_INFO_FONT));
    let caption = layout(
        l.w,
        m.zoomed,
        CaptionMetrics {
            file: file_width,
            dims: None,
            index: index_width,
            zoom: zoom_text.is_some(),
        },
    );

    painter.fill_alpha(
        D2D_RECT_F {
            left: 0.,
            top: 0.,
            right: l.w,
            bottom: HEIGHT,
        },
        0.,
        palette.canvas,
        1.,
    );

    painter.draw_logo(caption.logo.x, caption.logo.y, caption.logo.width);
    if file.is_empty() && caption.title.width >= 28. {
        painter.draw_wordmark(
            caption.title.x, caption.title.y, caption.title.width, caption.title.height,
        );
    } else if caption.title.width > 0.5 {
        painter.caption_text(
            &file,
            caption.title.x,
            caption.title.y,
            caption.title.width,
            caption.title.height,
            paint::CAPTION_FILE_FONT,
            colors.text,
        );
    }
    if let (Some(rect), Some(text)) = (caption.index, index_label.as_deref()) {
        if rect.width > 0.5 {
            painter.caption_text(
                text,
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                paint::CAPTION_INFO_FONT,
                colors.muted,
            );
        }
    }
    if let (Some(rect), Some(text)) = (caption.zoom, zoom_text.as_deref()) {
        let text_width = zoom_text_width.unwrap_or(0.);
        let offset = (rect.width - text_width).max(0.);
        let x = rect.x + offset;
        let available = (rect.width - offset).max(0.);
        if available > 0.5 {
            painter.caption_text(
                text,
                x,
                rect.y,
                available,
                rect.height,
                paint::CAPTION_INFO_FONT,
                colors.muted,
            );
        }
    }

    for button in caption.buttons {
        let hovered = m.caption.hover == Some(button.action);
        let pressed = hovered && m.caption.pressed == Some(button.action);
        if hovered {
            let close = button.action == CaptionAction::Close;
            let fill = if close {
                if pressed {
                    CLOSE_PRESSED
                } else {
                    CLOSE_HOVER
                }
            } else if pressed {
                colors.button_pressed
            } else {
                colors.button_hover
            };
            let visual = Rect {
                x: button.rect.x + 3.,
                y: button.rect.y + 4.,
                width: button.rect.width - 6.,
                height: button.rect.height - 8.,
            };
            painter.fill_alpha(d2d_rect(visual), 4., fill, 1.);
        }
        let color = if button.action == CaptionAction::Close && hovered {
            0xffffff
        } else {
            colors.text
        };
        glyph(painter, button, color, m.dpi);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_no_overlap(a: Rect, b: Rect) {
        let overlap = a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom();
        assert!(!overlap, "rects overlap: {a:?} {b:?}");
    }

    #[test]
    fn caption_is_compact_32px_with_16px_mark_and_proportional_buttons() {
        assert_eq!(HEIGHT, 32.);
        assert_eq!(LOGO_SIZE, 16.);
        assert_eq!(BUTTON_WIDTH, 36.);
        let bs = buttons(800., false);
        for b in bs {
            assert_eq!(b.rect.height, 32.);
            assert_eq!(b.rect.width, 36.);
            assert!(b.rect.width / b.rect.height < 1.5);
        }
        assert_eq!(bs[0].rect.x, 800. - 108.);
        for pair in bs.windows(2) {
            assert_eq!(pair[0].rect.right(), pair[1].rect.x);
        }
    }

    #[test]
    fn buttons_stay_right_aligned_at_min_width_and_all_dpi_scales() {
        for dpi in [1.0_f32, 1.25, 1.5, 2.0] {
            for w in [560., 430.] {
                for zoomed in [false, true] {
                    let bs = buttons(w, zoomed);
                    assert_eq!(bs[0].action, CaptionAction::Minimize);
                    assert_eq!(
                        bs[1].action,
                        if zoomed {
                            CaptionAction::Restore
                        } else {
                            CaptionAction::Maximize
                        }
                    );
                    assert_eq!(bs[2].action, CaptionAction::Close);
                    assert!((bs[2].rect.right() - w).abs() < 0.001);
                    for b in bs {
                        assert!(b.rect.x >= 0. && b.rect.right() <= w);
                        let c = b.rect.center();
                        let physical = Point(c.0 * dpi, c.1 * dpi);
                        let logical = Point(physical.0 / dpi, physical.1 / dpi);
                        assert_eq!(button_at(w, zoomed, logical), Some(b.action));
                        assert_eq!(button_at(w, zoomed, Point(c.0, HEIGHT + 1.)), None);
                    }
                }
            }
        }
    }

    #[test]
    fn layout_keeps_filename_and_index_while_secondary_metadata_yields() {
        let metrics = CaptionMetrics {
            file: 300.,
            dims: Some(72.),
            index: Some(30.),
            zoom: true,
        };
        // Wide window shows every item flat in order without a heavy capsule.
        let wide = layout(800., false, metrics);
        let dims = wide.dims.unwrap();
        let index = wide.index.unwrap();
        let zoom = wide.zoom.unwrap();
        assert_eq!(zoom.width, ZOOM_SLOT);
        assert!(wide.title.x + wide.title.width <= 800.);
        assert_no_overlap(wide.logo, wide.title);
        assert_no_overlap(wide.title, dims);
        assert_no_overlap(dims, index);
        assert_no_overlap(index, zoom);
        assert_no_overlap(zoom, wide.buttons[0].rect);
        assert!(dims.x >= wide.title.right() + ITEM_GAP - 0.001);
        assert!(index.x >= dims.right() + ITEM_GAP - 0.001);
        assert!(zoom.x >= index.right() + ITEM_GAP - 0.001);
        assert!(wide.title.width <= metrics.file);

        // Minimum width drops only the dimensions first; filename keeps its
        // comfortable width while the index and fixed zoom slot remain.
        let compact = layout(430., false, metrics);
        assert!(compact.dims.is_none());
        let ci = compact.index.unwrap();
        let cz = compact.zoom.unwrap();
        assert_eq!(cz.width, ZOOM_SLOT);
        assert!(compact.title.width >= TITLE_COMFORT - 0.001);
        assert_no_overlap(compact.title, ci);
        assert_no_overlap(ci, cz);
        assert_no_overlap(cz, compact.buttons[0].rect);

        // Squeezed further: zoom yields too, the index stays with the name.
        let narrow = layout(340., false, metrics);
        assert!(narrow.dims.is_none());
        assert!(narrow.zoom.is_none());
        let ni = narrow.index.unwrap();
        assert!(narrow.title.width >= TITLE_COMFORT - 0.001);
        assert_no_overlap(narrow.title, ni);
        assert_no_overlap(ni, narrow.buttons[0].rect);
        assert_no_overlap(narrow.logo, narrow.title);
        assert!((narrow.buttons[2].rect.right() - 340.).abs() < 0.001);

        // Very narrow test window still keeps the index and all controls.
        let tiny = layout(300., false, metrics);
        assert!(tiny.dims.is_none());
        assert!(tiny.zoom.is_none());
        let ti = tiny.index.unwrap();
        assert!(ti.width >= 30. - 0.001);
        assert!(tiny.title.width > 0.);
        assert_no_overlap(tiny.logo, tiny.title);
        assert_no_overlap(tiny.title, ti);
        assert_no_overlap(ti, tiny.buttons[0].rect);
        for b in tiny.buttons {
            assert!(b.rect.x >= 0. && b.rect.right() <= 300.);
            assert_eq!(button_at(300., false, b.rect.center()), Some(b.action));
        }
    }

    #[test]
    fn short_filename_keeps_inline_metadata_compact() {
        let text = dimensions_text((1024, 968));
        assert_eq!(text, "1024 × 968");
        let m = CaptionMetrics {
            file: 64.,
            dims: Some(74.),
            index: Some(30.),
            zoom: true,
        };
        let l = layout(560., false, m);
        let dims = l.dims.unwrap();
        let index = l.index.unwrap();
        let zoom = l.zoom.unwrap();
        assert_eq!(l.title.width, 64.);
        assert_eq!(zoom.width, ZOOM_SLOT);
        assert!(dims.x >= l.title.right() + ITEM_GAP - 0.001);
        assert!(index.x >= dims.right() + ITEM_GAP - 0.001);
        assert!(zoom.x >= index.right() + ITEM_GAP - 0.001);
        assert!(zoom.right() <= 560. - BUTTON_WIDTH * 3. - RIGHT_PAD + 0.001);

        // When space tightens the dimensions yield before filename or index.
        let compact = layout(350., false, m);
        assert!(compact.dims.is_none());
        assert!(compact.index.is_some());
        assert!(compact.zoom.is_some());
        assert_eq!(compact.title.width, 64.);
    }

    #[test]
    fn zoom_slot_keeps_fixed_width_and_layout_anchor() {
        let base = CaptionMetrics {
            file: 180.,
            dims: Some(72.),
            index: Some(30.),
            zoom: true,
        };
        let a = layout(640., false, base);
        let b = layout(640., false, base);
        let za = a.zoom.unwrap();
        let zb = b.zoom.unwrap();
        assert_eq!(za.x, zb.x);
        assert_eq!(za.width, ZOOM_SLOT);
        assert_eq!(za.width, zb.width);
        // Hiding the fixed slot never moves the filename, dimensions or index.
        let without = layout(
            640.,
            false,
            CaptionMetrics {
                zoom: false,
                ..base
            },
        );
        assert_eq!(without.title.x, a.title.x);
        assert_eq!(without.dims.unwrap().x, a.dims.unwrap().x);
        assert_eq!(without.index.unwrap().x, a.index.unwrap().x);
        assert_eq!(without.index.unwrap().width, a.index.unwrap().width);
    }

    #[test]
    fn index_label_tracks_async_directory_scan_in_place() {
        assert_eq!(index_text(0, 0), None);
        assert_eq!(index_text(0, 1).as_deref(), Some("1 / 1"));
        assert_eq!(index_text(1, 3).as_deref(), Some("2 / 3"));
        assert_eq!(index_text(9, 3).as_deref(), Some("3 / 3"));
        // Before the scan returns (1 / 1) and after it returns (2 / 3) the same
        // flat slot carries the measured label; only its inner width changes.
        let before = CaptionMetrics {
            file: 180.,
            dims: None,
            index: Some(24.),
            zoom: true,
        };
        let after = CaptionMetrics {
            index: Some(30.),
            ..before
        };
        let a = layout(560., false, before);
        let b = layout(560., false, after);
        assert!(a.index.is_some() && b.index.is_some());
        let ai = a.index.unwrap();
        let bi = b.index.unwrap();
        assert!(bi.width > ai.width);
        assert_eq!(bi.width, 30.);
        assert_eq!(a.zoom.unwrap().x, ai.right() + ITEM_GAP);
        assert_eq!(b.zoom.unwrap().x, bi.right() + ITEM_GAP);
    }

    #[test]
    fn caption_text_and_controls_contrast_with_the_shared_canvas() {
        let light = paint::palette(crate::view::Theme::Light);
        let dark = paint::palette(crate::view::Theme::Dark);
        assert_eq!(light.canvas, 0xf5fafb);
        assert_eq!(dark.canvas, 0x14171c);
        assert!(colors(false).text < 0x505050);
        assert!(colors(true).text > 0xc0c0c0);
        assert_ne!(colors(false).button_hover, light.canvas);
        assert_ne!(colors(true).button_hover, dark.canvas);
    }

    #[test]
    fn caption_hit_region_stays_inside_header() {
        let max_x = 560. - BUTTON_WIDTH * 1.5;
        let min_x = 560. - BUTTON_WIDTH * 2.5;
        let close_x = 560. - BUTTON_WIDTH / 2.;
        let p = Point(max_x, HEIGHT / 2.);
        assert_eq!(button_at(560., false, p), Some(CaptionAction::Maximize));
        assert_eq!(button_at(560., true, p), Some(CaptionAction::Restore));
        assert_eq!(
            button_at(560., false, Point(min_x, 0.)),
            Some(CaptionAction::Minimize)
        );
        assert_eq!(
            button_at(560., false, Point(close_x, HEIGHT - 1.)),
            Some(CaptionAction::Close)
        );
        assert_eq!(button_at(560., false, Point(20., 20.)), None);
        assert_eq!(button_at(560., false, Point(-1., 10.)), None);
        assert_eq!(button_at(560., false, Point(max_x, HEIGHT)), None);
    }
}
