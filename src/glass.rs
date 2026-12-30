//! Shared glass material for Windows controls.
//!
//! Only the small control rectangle is sampled from the current photo/video
//! pixels composited over the opaque viewer canvas. The patch is heavily
//! downsampled (one texel per two logical pixels), locally blurred, and then
//! drawn with a uniform tint and a subtle edge highlight. Nothing reads back
//! the screen or allocates a full-window buffer.
use crate::view::Point;

/// Logical pixels covered by one patch texel. Keeps patches the same size in
/// logical units at every DPI.
pub const CELL_LOGICAL: f32 = 2.;
/// Local blur sigmas in logical pixels for shared frosted surfaces and the
/// LIVE lens respectively.
pub const FROSTED_BLUR_SIGMA: f32 = 4.5;
pub const LENS_BLUR_SIGMA: f32 = 3.0;
/// Rounded-rectangle rim refraction width in logical pixels. The bend offset is
/// driven by the signed distance to each control's rounded shape and scaled by
/// `RIM_REFRACTION_SCALE`, so the center stays flat while the rim bends
/// continuously to the boundary over the full band width.
pub const FROSTED_WARP_LOGICAL: f32 = 4.0;
pub const LENS_WARP_LOGICAL: f32 = 4.5;
/// Refraction bend strength relative to the rim band width (~40% gentler than
/// the first pass) while keeping the wide smooth falloff.
const RIM_REFRACTION_SCALE: f32 = 0.6;

#[derive(Clone, Copy, Debug, Default)]
pub struct GlassRect {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceId {
    Empty,
    Image(u64),
    /// Image generation plus playback frame serial; either changing invalidates
    /// the cached patch, so a new photo can never inherit an old video patch.
    Video(u64, u64),
}

#[derive(Clone, Copy, Debug)]
pub struct BackdropView {
    /// Top-left of the image viewport in physical window coordinates.
    pub origin: Point,
    /// Viewer viewport in physical pixels (excluding the caption and bottom bar in windowed mode).
    pub viewport: Point,
    /// Pan in physical pixels, relative to the viewport center.
    pub pan: Point,
    /// Physical pixels per pre-view base unit.
    pub scale: f32,
}

#[derive(Clone, Copy)]
pub struct Drawable<'a> {
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
    /// Destination size before the view scale, matching the Direct2D draw path.
    pub base: Point,
    pub turns: u8,
    /// True for 32bpp PBGRA photos (alpha composited with canvas); false for opaque video frames.
    pub alpha: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlassKey {
    pub slot: u8,
    pub source: SourceId,
    pub base: (u32, u32),
    pub turns: u8,
    pub origin: (u32, u32),
    pub viewport: (u32, u32),
    pub pan: (u32, u32),
    pub scale: u32,
    pub dpi: u32,
    pub rect: (u32, u32, u32, u32),
    pub radius: u32,
    pub canvas: u32,
    pub blur: u32,
    pub warp: u32,
}

pub struct GlassSpec<'a> {
    pub slot: u8,
    pub source: SourceId,
    pub view: BackdropView,
    pub drawable: Option<Drawable<'a>>,
    pub canvas: [u8; 3],
    pub dpi: f32,
    /// Physical pixel rectangle of the control in window coordinates.
    pub rect: GlassRect,
    /// Corner radius in logical pixels, used for rounded-rect rim refraction.
    pub radius_logical: f32,
    pub blur_logical: f32,
    /// 0 for flat shared frosted glass; nonzero adds rim refraction driven by
    /// the signed distance to the rounded rectangle.
    pub warp_logical: f32,
}

impl GlassSpec<'_> {
    pub fn key(&self) -> GlassKey {
        let (base, turns) = match self.drawable {
            Some(d) => (d.base, d.turns & 3),
            None => (Point(0., 0.), 0),
        };
        let r = self.rect;
        GlassKey {
            slot: self.slot,
            source: self.source,
            base: (base.0.to_bits(), base.1.to_bits()),
            turns,
            origin: (self.view.origin.0.to_bits(), self.view.origin.1.to_bits()),
            viewport: (
                self.view.viewport.0.to_bits(),
                self.view.viewport.1.to_bits(),
            ),
            pan: (self.view.pan.0.to_bits(), self.view.pan.1.to_bits()),
            scale: self.view.scale.to_bits(),
            dpi: self.dpi.to_bits(),
            rect: (
                r.left.to_bits(),
                r.top.to_bits(),
                r.width.to_bits(),
                r.height.to_bits(),
            ),
            radius: self.radius_logical.to_bits(),
            canvas: ((self.canvas[0] as u32) << 16)
                | ((self.canvas[1] as u32) << 8)
                | self.canvas[2] as u32,
            blur: self.blur_logical.to_bits(),
            warp: self.warp_logical.to_bits(),
        }
    }

    pub fn sample(&self) -> GlassPatch {
        sample_patch(self)
    }
}

#[derive(Clone, Debug)]
pub struct GlassPatch {
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA (alpha is 255 because the patch is already composited
    /// over the opaque canvas).
    pub pixels: Vec<u8>,
}

struct Placement<'a> {
    pixels: &'a [u8],
    width: u32,
    height: u32,
    px: f32,
    py: f32,
    left: f32,
    top: f32,
    dw: f32,
    dh: f32,
    cos: f32,
    sin: f32,
    alpha: bool,
}

impl<'a> Placement<'a> {
    fn new(d: Drawable<'a>, view: &BackdropView, source: (u32, u32)) -> Option<Self> {
        let (w, h) = source;
        if w == 0 || h == 0 || d.pixels.len() < (w as usize * h as usize * 4) {
            return None;
        }
        let cx = view.origin.0 + view.viewport.0 / 2.;
        let cy = view.origin.1 + view.viewport.1 / 2.;
        let px = (cx + view.pan.0).round();
        let py = (cy + view.pan.1).round();
        let dw = (d.base.0 * view.scale).round().max(1.);
        let dh = (d.base.1 * view.scale).round().max(1.);
        let left = (-dw / 2.).round();
        let top = (-dh / 2.).round();
        let theta = (d.turns & 3) as f32 * std::f32::consts::FRAC_PI_2;
        let (sin, cos) = theta.sin_cos();
        Some(Self {
            pixels: d.pixels,
            width: w,
            height: h,
            px,
            py,
            left,
            top,
            dw,
            dh,
            cos,
            sin,
            alpha: d.alpha,
        })
    }

    fn read(&self, x: u32, y: u32) -> [f32; 4] {
        let o = ((y * self.width + x) * 4) as usize;
        let px = &self.pixels[o..o + 4];
        let b = px[0] as f32 / 255.;
        let g = px[1] as f32 / 255.;
        let r = px[2] as f32 / 255.;
        let a = if self.alpha { px[3] as f32 / 255. } else { 1. };
        [r, g, b, a]
    }

    fn bilinear(&self, fx: f32, fy: f32) -> [f32; 4] {
        let max_x = (self.width - 1) as f32;
        let max_y = (self.height - 1) as f32;
        let x = fx.clamp(0., max_x);
        let y = fy.clamp(0., max_y);
        let x0 = x.floor() as u32;
        let y0 = y.floor() as u32;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = x - x0 as f32;
        let ty = y - y0 as f32;
        let p00 = self.read(x0, y0);
        let p10 = self.read(x1, y0);
        let p01 = self.read(x0, y1);
        let p11 = self.read(x1, y1);
        let mut out = [0.; 4];
        for c in 0..4 {
            let top = p00[c] + (p10[c] - p00[c]) * tx;
            let bottom = p01[c] + (p11[c] - p01[c]) * tx;
            out[c] = top + (bottom - top) * ty;
        }
        out
    }

    fn sample(&self, sx: f32, sy: f32, canvas: [f32; 3]) -> [f32; 3] {
        let dx = sx - self.px;
        let dy = sy - self.py;
        let lx = dx * self.cos + dy * self.sin;
        let ly = -dx * self.sin + dy * self.cos;
        let u = (lx - self.left) / self.dw;
        let v = (ly - self.top) / self.dh;
        if !(0. ..=1.).contains(&u) || !(0. ..=1.).contains(&v) {
            return canvas;
        }
        let fx = u * self.width as f32 - 0.5;
        let fy = v * self.height as f32 - 0.5;
        let src = self.bilinear(fx, fy);
        if self.alpha {
            let inv = 1. - src[3];
            [
                src[0] + canvas[0] * inv,
                src[1] + canvas[1] * inv,
                src[2] + canvas[2] * inv,
            ]
        } else {
            [src[0], src[1], src[2]]
        }
    }
}

/// Signed distance to a rounded rectangle in physical pixels; negative inside.
fn rounded_rect_sdf(x: f32, y: f32, rect: GlassRect, radius: f32) -> f32 {
    let cx = rect.left + rect.width * 0.5;
    let cy = rect.top + rect.height * 0.5;
    let hx = (rect.width * 0.5).max(0.);
    let hy = (rect.height * 0.5).max(0.);
    let r = radius.clamp(0., hx.min(hy));
    let qx = (x - cx).abs() - (hx - r);
    let qy = (y - cy).abs() - (hy - r);
    let outside = (qx.max(0.).powi(2) + qy.max(0.).powi(2)).sqrt();
    outside + qx.max(qy).min(0.) - r
}

/// Outward rim refraction offset for a sample inside (or at) the rounded
/// rectangle. The band weight is 1 on the boundary, eases to 0 at `warp`
/// pixels inside, and stays zero through the center so content does not swim.
fn rim_refraction_offset(x: f32, y: f32, rect: GlassRect, radius: f32, warp: f32) -> (f32, f32) {
    if warp <= 0. || rect.width <= 0. || rect.height <= 0. {
        return (0., 0.);
    }
    let sdf = rounded_rect_sdf(x, y, rect, radius);
    let depth = (-sdf).max(0.);
    let t = (1. - depth / warp).clamp(0., 1.);
    if t <= 0. {
        return (0., 0.);
    }
    let weight = t * t * (3. - 2. * t) * RIM_REFRACTION_SCALE;
    let hx = rect.width * 0.5;
    let hy = rect.height * 0.5;
    let r = radius.clamp(0., hx.min(hy));
    let dx = x - (rect.left + hx);
    let dy = y - (rect.top + hy);
    let qx = dx.abs() - (hx - r);
    let qy = dy.abs() - (hy - r);
    let sx = if dx >= 0. { 1. } else { -1. };
    let sy = if dy >= 0. { 1. } else { -1. };
    let (nx, ny) = if qx > 0. && qy > 0. {
        let len = (qx * qx + qy * qy).sqrt().max(1e-6);
        (sx * qx / len, sy * qy / len)
    } else if (qx - qy).abs() < 1e-4 {
        // Exact diagonal tie (square inner corner): ease outward on both axes
        // instead of snapping discontinuously to a single edge.
        let inv = std::f32::consts::FRAC_1_SQRT_2;
        (sx * inv, sy * inv)
    } else if qx > qy {
        (sx, 0.)
    } else {
        (0., sy)
    };
    (nx * warp * weight, ny * warp * weight)
}

pub fn sample_patch(spec: &GlassSpec<'_>) -> GlassPatch {
    let r = spec.rect;
    let canvas = [
        spec.canvas[0] as f32 / 255.,
        spec.canvas[1] as f32 / 255.,
        spec.canvas[2] as f32 / 255.,
    ];
    let valid_rect = r.width.is_finite()
        && r.height.is_finite()
        && r.left.is_finite()
        && r.top.is_finite()
        && r.width > 0.1
        && r.height > 0.1;
    let dpi = if spec.dpi.is_finite() {
        spec.dpi.clamp(0.25, 8.)
    } else {
        1.
    };
    let cell = CELL_LOGICAL * dpi;
    let (pw, ph) = if valid_rect {
        (
            ((r.width / cell).ceil() as usize).clamp(1, 512),
            ((r.height / cell).ceil() as usize).clamp(1, 512),
        )
    } else {
        (1, 1)
    };
    let canvas_bytes = [spec.canvas[2], spec.canvas[1], spec.canvas[0], 255];
    if !valid_rect {
        return GlassPatch {
            width: 1,
            height: 1,
            pixels: canvas_bytes.to_vec(),
        };
    }
    let placement = spec.drawable.and_then(|d| match spec.source {
        SourceId::Empty => None,
        _ => Placement::new(d, &spec.view, (d.width, d.height)),
    });
    let mut rgb = vec![[0f32; 3]; pw * ph];
    if let Some(p) = placement {
        let texel_w = r.width / pw as f32;
        let texel_h = r.height / ph as f32;
        let offsets = [0.25f32, 0.75f32];
        let warp_logical = if spec.warp_logical.is_finite() {
            spec.warp_logical.max(0.)
        } else {
            0.
        };
        let radius_logical = if spec.radius_logical.is_finite() {
            spec.radius_logical.max(0.)
        } else {
            0.
        };
        let warp = (warp_logical * dpi).clamp(0., 64.);
        let radius = (radius_logical * dpi).clamp(0., r.width.min(r.height) * 0.5);
        for j in 0..ph {
            let y0 = r.top + j as f32 * texel_h;
            for i in 0..pw {
                let x0 = r.left + i as f32 * texel_w;
                let mut sum = [0f32; 3];
                for &oy in &offsets {
                    for &ox in &offsets {
                        let mut sx = x0 + ox * texel_w;
                        let mut sy = y0 + oy * texel_h;
                        if warp > 0. {
                            let (bx, by) = rim_refraction_offset(sx, sy, r, radius, warp);
                            sx += bx;
                            sy += by;
                        }
                        let c = p.sample(sx, sy, canvas);
                        sum[0] += c[0];
                        sum[1] += c[1];
                        sum[2] += c[2];
                    }
                }
                let idx = j * pw + i;
                rgb[idx] = [sum[0] * 0.25, sum[1] * 0.25, sum[2] * 0.25];
            }
        }
    } else {
        rgb.fill(canvas);
    }
    if spec.blur_logical > 0. {
        let texel_w_logical = r.width / (pw as f32 * dpi);
        let texel_h_logical = r.height / (ph as f32 * dpi);
        let texel_logical = ((texel_w_logical + texel_h_logical) * 0.5).max(0.05);
        let sigma = (spec.blur_logical / texel_logical).clamp(0., 24.);
        blur_rgb(&mut rgb, pw, ph, sigma);
    }
    let mut pixels = Vec::with_capacity(pw * ph * 4);
    for p in rgb {
        pixels.push((p[2].clamp(0., 1.) * 255.).round() as u8);
        pixels.push((p[1].clamp(0., 1.) * 255.).round() as u8);
        pixels.push((p[0].clamp(0., 1.) * 255.).round() as u8);
        pixels.push(255);
    }
    GlassPatch {
        width: pw as u32,
        height: ph as u32,
        pixels,
    }
}

fn blur_rgb(pixels: &mut [[f32; 3]], width: usize, height: usize, sigma: f32) {
    if sigma < 0.15 || width * height <= 1 {
        return;
    }
    let radius = ((sigma * 3.).ceil() as i32).clamp(1, 24);
    let mut kernel = Vec::with_capacity((radius * 2 + 1) as usize);
    let mut total = 0.;
    for i in -radius..=radius {
        let v = (-(i * i) as f32 / (2. * sigma * sigma)).exp();
        kernel.push(v);
        total += v;
    }
    for v in &mut kernel {
        *v /= total;
    }
    let mut tmp = vec![[0f32; 3]; width * height];
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0f32; 3];
            for (ki, &weight) in kernel.iter().enumerate() {
                let k = ki as i32 - radius;
                let xx = (x as i32 + k).clamp(0, width as i32 - 1) as usize;
                let src = pixels[y * width + xx];
                sum[0] += src[0] * weight;
                sum[1] += src[1] * weight;
                sum[2] += src[2] * weight;
            }
            tmp[y * width + x] = sum;
        }
    }
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0f32; 3];
            for (ki, &weight) in kernel.iter().enumerate() {
                let k = ki as i32 - radius;
                let yy = (y as i32 + k).clamp(0, height as i32 - 1) as usize;
                let src = tmp[yy * width + x];
                sum[0] += src[0] * weight;
                sum[1] += src[1] * weight;
                sum[2] += src[2] * weight;
            }
            pixels[y * width + x] = sum;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_bgra(w: u32, h: u32, b: u8, g: u8, r: u8, a: u8) -> Vec<u8> {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..w * h {
            data.extend_from_slice(&[b, g, r, a]);
        }
        data
    }

    fn half_split(w: u32, h: u32) -> Vec<u8> {
        let mut data = vec![0; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                let right = x >= w / 2;
                data[o] = if right { 255 } else { 0 };
                data[o + 1] = 0;
                data[o + 2] = if right { 0 } else { 255 };
                data[o + 3] = 255;
            }
        }
        data
    }

    fn spec<'a>(
        drawable: Option<Drawable<'a>>,
        source: SourceId,
        rect: GlassRect,
        dpi: f32,
        view: BackdropView,
    ) -> GlassSpec<'a> {
        GlassSpec {
            slot: 0,
            source,
            view,
            drawable,
            canvas: [12, 34, 56],
            dpi,
            rect,
            radius_logical: 0.,
            blur_logical: 0.,
            warp_logical: 0.,
        }
    }

    fn rgb_at(patch: &GlassPatch, x: u32, y: u32) -> [u8; 3] {
        let o = ((y * patch.width + x) * 4) as usize;
        [patch.pixels[o + 2], patch.pixels[o + 1], patch.pixels[o]]
    }

    #[test]
    fn letterbox_and_alpha_composite_use_opaque_canvas() {
        let pixels = solid_bgra(4, 4, 0, 0, 255, 255); // pure red BGR
        let d = Drawable {
            pixels: &pixels,
            width: 4,
            height: 4,
            base: Point(4., 4.),
            turns: 0,
            alpha: true,
        };
        let view = BackdropView {
            origin: Point(0., 0.),
            viewport: Point(100., 100.),
            pan: Point(0., 0.),
            scale: 1.,
        };
        // Completely outside the image: exact opaque canvas color.
        let outside = sample_patch(&spec(
            Some(d),
            SourceId::Image(1),
            GlassRect {
                left: 0.,
                top: 0.,
                width: 10.,
                height: 10.,
            },
            1.,
            view,
        ));
        assert_eq!(rgb_at(&outside, 0, 0), [12, 34, 56]);
        // Inside the image: red.
        let inside = sample_patch(&spec(
            Some(d),
            SourceId::Image(1),
            GlassRect {
                left: 48.,
                top: 48.,
                width: 4.,
                height: 4.,
            },
            1.,
            view,
        ));
        assert_eq!(rgb_at(&inside, 0, 0), [255, 0, 0]);
        // Semi-transparent white PBGRA premultiplied over the canvas.
        let half = solid_bgra(4, 4, 128, 128, 128, 128);
        let dh = Drawable {
            pixels: &half,
            width: 4,
            height: 4,
            base: Point(4., 4.),
            turns: 0,
            alpha: true,
        };
        let composited = sample_patch(&spec(
            Some(dh),
            SourceId::Image(2),
            GlassRect {
                left: 48.,
                top: 48.,
                width: 4.,
                height: 4.,
            },
            1.,
            view,
        ));
        let [r, g, b] = rgb_at(&composited, 0, 0);
        assert!(((r as i32) - (128 + 12 / 2)).abs() <= 1);
        assert!(((g as i32) - (128 + 34 / 2)).abs() <= 1);
        assert!(((b as i32) - (128 + 56 / 2)).abs() <= 1);
        // Video ignores its alpha byte and fills the frame.
        let video = solid_bgra(4, 4, 20, 220, 40, 0);
        let dv = Drawable {
            pixels: &video,
            width: 4,
            height: 4,
            base: Point(4., 4.),
            turns: 0,
            alpha: false,
        };
        let v = sample_patch(&spec(
            Some(dv),
            SourceId::Video(1, 1),
            GlassRect {
                left: 48.,
                top: 48.,
                width: 4.,
                height: 4.,
            },
            1.,
            view,
        ));
        assert_eq!(rgb_at(&v, 0, 0), [40, 220, 20]);
    }

    #[test]
    fn sampling_adapts_rotation_zoom_pan_and_dpi() {
        let pixels = half_split(64, 32);
        let make = |turns, scale, pan, dpi| {
            let d = Drawable {
                pixels: &pixels,
                width: 64,
                height: 32,
                base: Point(64., 32.),
                turns,
                alpha: true,
            };
            let view = BackdropView {
                origin: Point(0., 0.),
                viewport: Point(200. * dpi, 200. * dpi),
                pan,
                scale,
            };
            // Rect is defined in logical units scaled by DPI to physical pixels.
            let rect = GlassRect {
                left: 98. * dpi,
                top: 98. * dpi,
                width: 4. * dpi,
                height: 4. * dpi,
            };
            sample_patch(&spec(Some(d), SourceId::Image(3), rect, dpi, view))
        };
        // Left half red, right half blue in the source.
        let unrotated = make(0, 1., Point(0., 0.), 1.);
        assert_eq!((unrotated.width, unrotated.height), (2, 2));
        assert_eq!(rgb_at(&unrotated, 0, 0), [255, 0, 0]);
        assert_eq!(rgb_at(&unrotated, 1, 1), [0, 0, 255]);
        // 180 degree rotation mirrors both axes: top-left becomes blue.
        let rotated = make(2, 1., Point(0., 0.), 1.);
        assert_eq!(rgb_at(&rotated, 0, 0), [0, 0, 255]);
        assert_eq!(rgb_at(&rotated, 1, 1), [255, 0, 0]);
        // 90 degree rotation maps the vertical axis to the horizontal one.
        let quarter = make(1, 1., Point(0., 0.), 1.);
        assert_eq!(rgb_at(&quarter, 0, 0), [255, 0, 0]);
        assert_eq!(rgb_at(&quarter, 1, 1), [0, 0, 255]);
        // Same logical rect at 2x DPI produces the same small patch and colors.
        let hidpi = make(0, 1., Point(0., 0.), 2.);
        assert_eq!(
            (hidpi.width, hidpi.height),
            (unrotated.width, unrotated.height)
        );
        assert_eq!(rgb_at(&hidpi, 0, 0), [255, 0, 0]);
        assert_eq!(rgb_at(&hidpi, 1, 1), [0, 0, 255]);
        // Panning moves the visible content under the fixed control.
        let panned = make(0, 1., Point(-3., 0.), 1.);
        assert_eq!(rgb_at(&panned, 0, 0), [0, 0, 255]);
        assert_eq!(rgb_at(&panned, 1, 1), [0, 0, 255]);
        // Panning past the image reveals the opaque canvas, never stale pixels.
        let away = make(0, 1., Point(200., 0.), 1.);
        assert_eq!(rgb_at(&away, 0, 0), [12, 34, 56]);
        // At 2x zoom the same control rect still straddles the seam (antialiased).
        let zoomed = make(0, 2., Point(0., 0.), 1.);
        let [zr, _, zb] = rgb_at(&zoomed, 0, 0);
        assert!(zr > 200 && zb < 60);
        let [zr, _, zb] = rgb_at(&zoomed, 1, 1);
        assert!(zr < 60 && zb > 200);
    }

    #[test]
    fn local_blur_downsample_is_bounded_and_softens_edges() {
        let pixels = half_split(64, 32);
        let d = Drawable {
            pixels: &pixels,
            width: 64,
            height: 32,
            base: Point(64., 32.),
            turns: 0,
            alpha: true,
        };
        let view = BackdropView {
            origin: Point(0., 0.),
            viewport: Point(200., 200.),
            pan: Point(0., 0.),
            scale: 2.,
        };
        let rect = GlassRect {
            left: 40.,
            top: 72.,
            width: 80.,
            height: 20.,
        };
        let mut s = spec(Some(d), SourceId::Image(4), rect, 1., view);
        let sharp = sample_patch(&s);
        assert!(sharp.width <= 40 && sharp.height <= 10);
        s.blur_logical = FROSTED_BLUR_SIGMA;
        let blurred = sample_patch(&s);
        assert_eq!((blurred.width, blurred.height), (sharp.width, sharp.height));
        // Blur creates intermediate colors across the red/blue seam.
        let mut intermediate = 0;
        for y in 0..blurred.height {
            for x in 0..blurred.width {
                let [r, _, b] = rgb_at(&blurred, x, y);
                if r > 5 && r < 250 && b > 5 && b < 250 {
                    intermediate += 1;
                }
            }
        }
        assert!(intermediate > 0, "blur must soften the seam");
        // Large control stay small; no full-window patch is ever allocated.
        let wide = GlassRect {
            left: 0.,
            top: 0.,
            width: 4000.,
            height: 200.,
        };
        let bounded = sample_patch(&spec(None, SourceId::Empty, wide, 2., view));
        assert!(bounded.width <= 512 && bounded.height <= 512);
        assert_eq!(rgb_at(&bounded, 0, 0), [12, 34, 56]);
    }

    #[test]
    fn lens_warp_bends_only_the_rim_and_is_cached_in_key() {
        let pixels = half_split(64, 32);
        let d = Drawable {
            pixels: &pixels,
            width: 64,
            height: 32,
            base: Point(64., 32.),
            turns: 0,
            alpha: true,
        };
        let view = BackdropView {
            origin: Point(0., 0.),
            viewport: Point(200., 200.),
            pan: Point(0., 0.),
            scale: 1.,
        };
        // Left rim sits on the red/blue seam; warping pulls blue underneath it.
        let rect = GlassRect {
            left: 99.,
            top: 96.,
            width: 16.,
            height: 8.,
        };
        let flat = sample_patch(&spec(Some(d), SourceId::Image(5), rect, 1., view));
        let mut lens = spec(Some(d), SourceId::Image(5), rect, 1., view);
        lens.warp_logical = LENS_WARP_LOGICAL;
        let warped = sample_patch(&lens);
        assert_eq!((flat.width, flat.height), (warped.width, warped.height));
        assert_ne!(rgb_at(&flat, 0, 0), rgb_at(&warped, 0, 0));
        // Center texels remain untouched, so content does not swim.
        assert_eq!(
            rgb_at(&flat, flat.width / 2, flat.height / 2),
            rgb_at(&warped, warped.width / 2, warped.height / 2)
        );
    }

    #[test]
    fn cache_key_tracks_source_geometry_theme_and_dpi() {
        let pixels = solid_bgra(4, 4, 0, 0, 255, 255);
        let d = Drawable {
            pixels: &pixels,
            width: 4,
            height: 4,
            base: Point(4., 4.),
            turns: 0,
            alpha: true,
        };
        let view = BackdropView {
            origin: Point(0., 0.),
            viewport: Point(100., 80.),
            pan: Point(0., 0.),
            scale: 1.,
        };
        let rect = GlassRect {
            left: 10.,
            top: 10.,
            width: 20.,
            height: 10.,
        };
        let base_spec = spec(Some(d), SourceId::Image(7), rect, 1., view);
        let base = base_spec.key();
        let mut changed = spec(Some(d), SourceId::Image(8), rect, 1., view);
        assert_ne!(base, changed.key());
        changed = spec(Some(d), SourceId::Video(7, 1), rect, 1., view);
        assert_ne!(base, changed.key());
        changed = spec(Some(d), SourceId::Image(7), rect, 1.5, view);
        assert_ne!(base, changed.key());
        changed = spec(Some(d), SourceId::Image(7), rect, 1., view);
        changed.view.pan = Point(3., 0.);
        assert_ne!(base, changed.key());
        changed = spec(Some(d), SourceId::Image(7), rect, 1., view);
        changed.view.scale = 2.;
        assert_ne!(base, changed.key());
        changed = spec(Some(d), SourceId::Image(7), rect, 1., view);
        changed.view.viewport = Point(100., 120.);
        assert_ne!(base, changed.key());
        changed = spec(Some(d), SourceId::Image(7), rect, 1., view);
        changed.canvas = [0, 0, 0];
        assert_ne!(base, changed.key());
        changed = spec(Some(d), SourceId::Image(7), rect, 1., view);
        changed.slot = 1;
        assert_ne!(base, changed.key());
        changed = spec(Some(d), SourceId::Image(7), rect, 1., view);
        changed.blur_logical = 2.;
        assert_ne!(base, changed.key());
        changed = spec(Some(d), SourceId::Image(7), rect, 1., view);
        changed.warp_logical = LENS_WARP_LOGICAL;
        assert_ne!(base, changed.key());
        changed = spec(Some(d), SourceId::Image(7), rect, 1., view);
        changed.radius_logical = 8.;
        assert_ne!(base, changed.key());
        let rotated = Drawable { turns: 1, ..d };
        assert_ne!(
            base,
            spec(Some(rotated), SourceId::Image(7), rect, 1., view).key()
        );
        let mut shifted = view;
        shifted.origin = Point(0., 36.);
        assert_ne!(
            base,
            spec(Some(d), SourceId::Image(7), rect, 1., shifted).key()
        );
        assert_eq!(base, base_spec.key());
    }

    #[test]
    fn caption_offset_moves_sampled_photo_without_changing_geometry() {
        let pixels = half_split(64, 32);
        let d = Drawable {
            pixels: &pixels,
            width: 64,
            height: 32,
            base: Point(64., 32.),
            turns: 0,
            alpha: true,
        };
        let view = BackdropView {
            origin: Point(0., 36.),
            viewport: Point(200., 160.),
            pan: Point(0., 0.),
            scale: 1.,
        };
        // Viewport center is at window y = 36 + 80 = 116; the seam is x = 100.
        let rect = GlassRect {
            left: 98.,
            top: 114.,
            width: 4.,
            height: 4.,
        };
        let patch = sample_patch(&spec(Some(d), SourceId::Image(9), rect, 1., view));
        assert_eq!((patch.width, patch.height), (2, 2));
        assert_eq!(rgb_at(&patch, 0, 0), [255, 0, 0]);
        assert_eq!(rgb_at(&patch, 1, 1), [0, 0, 255]);
        // The same window rectangle above the shifted viewport sees canvas,
        // proving sampling follows the caption offset rather than a stale top.
        let above = GlassRect {
            left: 98.,
            top: 78.,
            width: 4.,
            height: 4.,
        };
        let empty = sample_patch(&spec(Some(d), SourceId::Image(9), above, 1., view));
        assert_eq!(rgb_at(&empty, 0, 0), [12, 34, 56]);
    }

    #[test]
    fn rounded_rim_refraction_stays_centered_and_continuous() {
        let rect = GlassRect {
            left: 80.,
            top: 88.,
            width: 48.,
            height: 24.,
        };
        let radius = 10.;
        let warp = FROSTED_WARP_LOGICAL;
        let cx = rect.left + rect.width * 0.5;
        let cy = rect.top + rect.height * 0.5;
        // Center is deeper than the rim band and never moves.
        assert_eq!(rim_refraction_offset(cx, cy, rect, radius, warp), (0., 0.));
        assert!((rounded_rect_sdf(cx, cy, rect, radius) + 12.).abs() < 1e-4);
        // Rounded corners follow the arc: the box corner is outside the shape,
        // and a diagonal inward sample bends along both axes.
        assert!(rounded_rect_sdf(rect.left + 0.5, rect.top + 0.5, rect, radius) > 0.);
        let corner = rim_refraction_offset(rect.left + 4., rect.top + 4., rect, radius, warp);
        assert!(corner.0 < -1. && corner.1 < -1.);
        // Boundary weight is continuous: moving inward eases monotonically with
        // no jump back to zero, and stops at the rim band depth.
        let edge = rim_refraction_offset(rect.left, cy, rect, radius, warp);
        assert!((edge.0 + RIM_REFRACTION_SCALE * warp).abs() < 1e-3);
        assert!(edge.1.abs() < 1e-4);
        let mut prev = edge.0;
        for step in [0.05, 0.25, 0.65, 1.25, 2.05, 2.95, 3.8] {
            let (ox, oy) = rim_refraction_offset(rect.left + step, cy, rect, radius, warp);
            assert!(ox > prev, "offset must ease monotonically inward");
            assert!((ox - prev).abs() < 0.35 * warp, "no jump at inset {step}");
            assert!(oy.abs() < 1e-4);
            prev = ox;
        }
        assert_eq!(
            rim_refraction_offset(rect.left + warp, cy, rect, radius, warp),
            (0., 0.)
        );

        // Every source pixel is distinct: center texels stay identical to the
        // unwarped patch while rim texels bend, and radius alone changes only
        // the refraction, never the flat sample.
        let mut pixels = Vec::with_capacity(64 * 32 * 4);
        for y in 0..32u32 {
            for x in 0..64u32 {
                pixels.extend_from_slice(&[(x * 3) as u8, (y * 6) as u8, ((x + y) * 2) as u8, 255]);
            }
        }
        let drawable = Drawable {
            pixels: &pixels,
            width: 64,
            height: 32,
            base: Point(64., 32.),
            turns: 0,
            alpha: true,
        };
        let view = BackdropView {
            origin: Point(0., 0.),
            viewport: Point(200., 200.),
            pan: Point(0., 0.),
            scale: 1.,
        };
        let mut s = spec(Some(drawable), SourceId::Image(11), rect, 1., view);
        let flat = sample_patch(&s);
        let mut plain = spec(Some(drawable), SourceId::Image(11), rect, 1., view);
        plain.radius_logical = radius;
        assert_eq!(flat.pixels, sample_patch(&plain).pixels);
        s.warp_logical = warp;
        s.radius_logical = radius;
        let bent = sample_patch(&s);
        assert_eq!((flat.width, flat.height), (bent.width, bent.height));
        let (mx, my) = (flat.width / 2, flat.height / 2);
        assert_eq!(rgb_at(&flat, mx, my), rgb_at(&bent, mx, my));
        assert_ne!(rgb_at(&flat, 0, 0), rgb_at(&bent, 0, 0));
        assert_ne!(
            rgb_at(&flat, flat.width - 1, my),
            rgb_at(&bent, bent.width - 1, my)
        );
    }

    #[test]
    fn frosted_warp_scales_with_dpi_and_handles_degenerate_rects() {
        let rect = GlassRect {
            left: 80.,
            top: 88.,
            width: 48.,
            height: 24.,
        };
        assert_eq!(rounded_rect_sdf(80., 88., rect, 0.), 0.);
        assert!(rim_refraction_offset(80., 88., rect, 10., 0.).0 == 0.);
        // Same logical point at 2x DPI gets the same logical offset.
        let at_1x = rim_refraction_offset(82., 100., rect, 10., FROSTED_WARP_LOGICAL);
        let rect_2x = GlassRect {
            left: 160.,
            top: 176.,
            width: 96.,
            height: 48.,
        };
        let at_2x = rim_refraction_offset(164., 200., rect_2x, 20., FROSTED_WARP_LOGICAL * 2.);
        assert!((at_1x.0 * 2. - at_2x.0).abs() < 1e-3);
        assert!((at_1x.1 * 2. - at_2x.1).abs() < 1e-3);
    }
}
