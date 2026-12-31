//! Glass over a picture: the picture shows through blurred, bends at the edges and catches light
//! on the rim. Works on plain pixels (0x00RRGGBB, top row first). No Windows calls here.

use crate::layout::Rect;

/// Pictures that come with the browser: name in the settings, name shown, file. They are drawn by
/// `assets/make-backgrounds.ps1`.
pub const PICTURES: [(&str, &str, &[u8]); 5] = [
    ("waves", "Waves", include_bytes!("../assets/backgrounds/waves.jpg")),
    ("fjord", "Fjord", include_bytes!("../assets/backgrounds/fjord.jpg")),
    ("ember", "Ember", include_bytes!("../assets/backgrounds/ember.jpg")),
    ("stone", "Stone", include_bytes!("../assets/backgrounds/stone.jpg")),
    ("dune", "Dune", include_bytes!("../assets/backgrounds/dune.jpg")),
];

pub fn picture(name: &str) -> Option<&'static [u8]> {
    PICTURES.iter().find(|p| p.0 == name).map(|p| p.2)
}

/// The blurred copy is this many times smaller.
const STEP: usize = 8;

type Rgb = [f32; 3];

fn split(p: u32) -> Rgb {
    [(p >> 16 & 255) as f32, (p >> 8 & 255) as f32, (p & 255) as f32]
}

fn join(c: Rgb) -> u32 {
    let b = |v: f32| v.clamp(0.0, 255.0) as u32;
    b(c[0]) << 16 | b(c[1]) << 8 | b(c[2])
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// A picture as pixels. A small copy is enough for everything seen through glass.
pub struct Small {
    pub px: Vec<u32>,
    pub width: usize,
    pub height: usize,
}

impl Small {
    /// Fits it over a window, quickly and a little roughly.
    pub fn rough(&self, width: usize, height: usize) -> Vec<u32> {
        let (left, top, step) = cover(self.width as f32, self.height as f32, width as f32, height as f32);
        let at = |v: usize, from: f32, n: usize| ((from + (v as f32 + 0.5) * step) as usize).min(n - 1);
        let across: Vec<usize> = (0..width).map(|x| at(x, left, self.width)).collect();
        let mut out = Vec::with_capacity(width * height);
        for y in 0..height {
            let row = &self.px[at(y, top, self.height) * self.width..][..self.width];
            out.extend(across.iter().map(|&x| row[x]));
        }
        out
    }

    fn at(&self, x: f32, y: f32) -> Rgb {
        let near = |v: f32, n: usize| {
            let v = (v - 0.5).clamp(0.0, (n - 1) as f32);
            (v as usize, (v as usize + 1).min(n - 1), v.fract())
        };
        let ((x0, x1, fx), (y0, y1, fy)) = (near(x, self.width), near(y, self.height));
        let p = |x: usize, y: usize| split(self.px[y * self.width + x]);
        mix(mix(p(x0, y0), p(x1, y0), fx), mix(p(x0, y1), p(x1, y1), fx), fy)
    }
}

/// The part of a picture of `w` by `h` that fills a window without being stretched: x, y and the
/// size of a window pixel in it.
pub fn cover(w: f32, h: f32, width: f32, height: f32) -> (f32, f32, f32) {
    let step = (w / width).min(h / height);
    ((w - width * step) / 2.0, (h - height * step) / 2.0, step)
}

/// The picture fitted to the window.
pub struct Scene {
    pub width: usize,
    pub height: usize,
    /// All of it, only while the new tab page shows it.
    pub sharp: Option<Vec<u32>>,
    soft: Vec<Rgb>,
    soft_w: usize,
    soft_h: usize,
}

impl Scene {
    /// `dark` dims what shows through the glass, and light washes it out, so that text on top
    /// stays readable whatever the picture.
    pub fn new(small: &Small, width: usize, height: usize, dark: bool) -> Self {
        let (soft_w, soft_h) = (width.div_ceil(STEP).max(1), height.div_ceil(STEP).max(1));
        let mut soft = Vec::with_capacity(soft_w * soft_h);
        let (left, top, step) = cover(small.width as f32, small.height as f32, width as f32, height as f32);
        for y in 0..soft_h {
            for x in 0..soft_w {
                let middle = |v: usize| (v as f32 + 0.5) * STEP as f32 * step;
                let c = small.at(left + middle(x), top + middle(y));
                // Glass looks livelier than what is behind it.
                let c = mix([(c[0] + c[1] + c[2]) / 3.0; 3], c, 1.3);
                let c = c.map(|v| v.clamp(0.0, 255.0));
                // Bright parts are dimmed most, so darker ones keep their colour.
                soft.push(if dark { c.map(|v| v * (1.0 - v / 510.0)) } else { c.map(|v| 255.0 - (255.0 - v) * 0.62) });
            }
        }
        for _ in 0..2 {
            soft = blur(&soft, soft_w, soft_h);
        }
        Scene { width, height, sharp: None, soft, soft_w, soft_h }
    }

    fn through(&self, x: f32, y: f32) -> Rgb {
        let at = |v: f32, n: usize| {
            let v = (v / STEP as f32 - 0.5).clamp(0.0, (n - 1) as f32);
            (v as usize, (v as usize + 1).min(n - 1), v.fract())
        };
        let ((x0, x1, fx), (y0, y1, fy)) = (at(x, self.soft_w), at(y, self.soft_h));
        let (a, b) = (y0 * self.soft_w, y1 * self.soft_w);
        mix(mix(self.soft[a + x0], self.soft[a + x1], fx), mix(self.soft[b + x0], self.soft[b + x1], fx), fy)
    }
}

/// One pass of a small box blur in both directions.
fn blur(src: &[Rgb], w: usize, h: usize) -> Vec<Rgb> {
    const R: isize = 2;
    let pass = |src: &[Rgb], across: bool| {
        let mut out = Vec::with_capacity(src.len());
        for y in 0..h as isize {
            for x in 0..w as isize {
                let mut sum = [0.0; 3];
                for d in -R..=R {
                    let (px, py) = if across { (x + d, y) } else { (x, y + d) };
                    let c = src[py.clamp(0, h as isize - 1) as usize * w + px.clamp(0, w as isize - 1) as usize];
                    (0..3).for_each(|i| sum[i] += c[i]);
                }
                out.push(sum.map(|v| v / (2 * R + 1) as f32));
            }
        }
        out
    };
    pass(&pass(src, true), false)
}

/// Where glass is drawn.
pub struct Canvas<'a> {
    pub px: &'a mut [u32],
    pub width: usize,
    pub height: usize,
}

/// A kind of glass: its colour and how much of it.
#[derive(Clone, Copy)]
pub struct Tint {
    pub color: u32,
    pub amount: f32,
}

impl Canvas<'_> {
    /// Puts the picture itself in the rows from `top` on.
    pub fn picture(&mut self, s: &Scene, top: usize) {
        if let Some(sharp) = s.sharp.as_ref().filter(|_| s.width == self.width) {
            let (from, to) = (top * s.width, sharp.len().min(self.px.len()));
            if from < to {
                self.px[from..to].copy_from_slice(&sharp[from..to]);
            }
        }
    }

    /// A flat sheet of glass over the first rows, with a thin bright lower edge.
    pub fn sheet(&mut self, s: &Scene, rows: usize, tint: Tint) {
        let t = split(tint.color);
        for y in 0..rows.min(self.height) {
            let edge = y + 1 == rows;
            for x in 0..self.width {
                let c = mix(s.through(x as f32, y as f32), t, tint.amount);
                self.px[y * self.width + x] = join(if edge { mix(c, [255.0; 3], 0.16) } else { c });
            }
        }
    }

    /// A rounded piece of glass. `scale` is 1 on a normal screen. With `flat`, the middle has one
    /// even colour, which is returned: a text box can only be drawn on that.
    pub fn pane(&mut self, s: &Scene, r: Rect, radius: i32, tint: Tint, scale: f32, shadow: bool, flat: bool) -> u32 {
        if r.w <= 0 || r.h <= 0 {
            return 0;
        }
        let t = split(tint.color);
        let (hw, hh) = (r.w as f32 / 2.0, r.h as f32 / 2.0);
        let (cx, cy) = (r.x as f32 + hw, r.y as f32 + hh);
        let radius = (radius as f32).min(hw).min(hh);
        let band = (12.0 * scale).min(hw).min(hh).max(1.0);
        let rim = 1.5 * scale;
        let spread = if shadow { 14.0 * scale } else { 0.0 };
        // Distance to the edge, negative inside, and the way out.
        let edge = |x: f32, y: f32| {
            let (dx, dy) = (x - cx, y - cy);
            let (qx, qy) = (dx.abs() - hw + radius, dy.abs() - hh + radius);
            let (ox, oy) = (qx.max(0.0), qy.max(0.0));
            let out = (ox * ox + oy * oy).sqrt();
            let n = match () {
                _ if out > 0.0 => (ox / out * dx.signum(), oy / out * dy.signum()),
                _ if qx > qy => (dx.signum(), 0.0),
                _ => (0.0, dy.signum()),
            };
            (out + qx.max(qy).min(0.0) - radius, n)
        };
        let even = mix(s.through(cx, cy), t, tint.amount);
        let m = spread.ceil() as i32 + 1;
        let (x0, x1) = ((r.x - m).max(0), (r.x + r.w + m).min(self.width as i32));
        let (y0, y1) = ((r.y - m).max(0), (r.y + r.h + m).min(self.height as i32));
        for y in y0..y1 {
            for x in x0..x1 {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let (d, n) = edge(fx, fy);
                let at = y as usize * self.width + x as usize;
                if shadow && d > -1.0 {
                    let far = edge(fx, fy - 3.0 * scale).0.max(0.0) / spread;
                    let k = 0.26 * (1.0 - far).max(0.0).powi(2);
                    self.px[at] = join(split(self.px[at]).map(|v| v * (1.0 - k)));
                }
                let cover = (0.5 - d).clamp(0.0, 1.0);
                if cover == 0.0 {
                    continue;
                }
                let inside = -d;
                let near = (1.0 - inside / band).clamp(0.0, 1.0);
                // The curved border shows what lies further in, like the edge of a lens.
                let bend = near * near * band * 2.2;
                let mut c = mix(s.through(fx - n.0 * bend, fy - n.1 * bend), t, tint.amount * (1.0 - 0.25 * near));
                if flat {
                    c = mix(c, even, (inside / (5.0 * scale)).clamp(0.0, 1.0));
                }
                // Light from the upper left, and its reflection on the other side.
                let facing = -(n.0 * 0.55 + n.1 * 0.83);
                let shine = 0.10 + 0.62 * facing.max(0.0).powf(1.5) + 0.30 * (-facing).max(0.0).powi(2);
                let line = (1.0 - inside / rim).clamp(0.0, 1.0);
                c = mix(c, [255.0; 3], (line * shine + near.powi(3) * 0.07 * (1.0 + facing)).min(0.8));
                self.px[at] = join(mix(split(self.px[at]), c, cover));
            }
        }
        join(even)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(color: u32, dark: bool) -> Scene {
        Scene::new(&Small { px: vec![color; 6], width: 3, height: 2 }, 200, 100, dark)
    }

    #[test]
    fn glass_stays_in_its_place() {
        let s = scene(0x336699, true);
        let mut px = vec![0x010203; 200 * 100];
        let mut c = Canvas { px: &mut px, width: 200, height: 100 };
        let r = Rect { x: 50, y: 30, w: 80, h: 34 };
        let even = c.pane(&s, r, 17, Tint { color: 0x202020, amount: 0.5 }, 1.0, false, true);
        assert_eq!(px[47 * 200 + 90], even, "the middle is even");
        assert_eq!(px[30 * 200 + 50], 0x010203, "the corner is cut off");
        assert_eq!(px[20 * 200 + 90], 0x010203);
        // Partly or fully outside the window.
        let mut c = Canvas { px: &mut px, width: 200, height: 100 };
        for r in [Rect { x: -20, y: -20, w: 60, h: 60 }, Rect { x: 190, y: 95, w: 60, h: 60 }, Rect { x: 500, y: 500, w: 9, h: 9 }, Rect { w: 0, ..r }] {
            c.pane(&s, r, 99, Tint { color: 0, amount: 0.5 }, 2.0, true, false);
        }
    }

    #[test]
    fn text_is_readable_on_any_picture() {
        let light = |c: u32| {
            let f = |v: f32| if v <= 10.0 { v / 3294.6 } else { ((v / 255.0 + 0.055) / 1.055).powf(2.4) };
            let [r, g, b] = split(c);
            0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b)
        };
        let contrast = |a: u32, b: u32| {
            let (a, b) = (light(a), light(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        for dark in [true, false] {
            let look = Look::new(dark);
            for picture in [0x000000, 0xffffff, 0xff8000, 0x0060ff, 0x808080] {
                let s = scene(picture, dark);
                for tint in [look.sheet, look.pill, look.well, look.hover, look.panel] {
                    let back = join(mix(s.through(100.0, 50.0), split(tint.color), tint.amount));
                    assert!(contrast(look.text, back) >= 4.5, "{dark} {picture:06x} text on {back:06x}");
                }
                let back = join(mix(s.through(100.0, 50.0), split(look.well.color), look.well.amount));
                assert!(contrast(look.dim, back) >= 3.0, "{dark} {picture:06x} dim on {back:06x}");
            }
        }
    }

    #[test]
    fn picture_covers_the_window() {
        let mut s = scene(0, true);
        let mut px = vec![1; 200 * 100];
        Canvas { px: &mut px, width: 200, height: 100 }.picture(&s, 10);
        assert_eq!(px[10 * 200], 1, "nothing to show yet");
        s.sharp = Some(vec![0; 200 * 100]);
        Canvas { px: &mut px, width: 200, height: 100 }.picture(&s, 10);
        assert_eq!((px[9 * 200], px[10 * 200], px[99 * 200]), (1, 0, 0));
        let two = Small { px: vec![7, 9], width: 2, height: 1 };
        assert_eq!(two.rough(4, 2), [7, 7, 9, 9, 7, 7, 9, 9]);
        assert_eq!(two.rough(1, 3).len(), 3);
        // A wide window loses the top and bottom, a tall one the sides.
        assert_eq!(cover(300.0, 200.0, 600.0, 200.0), (0.0, 50.0, 0.5));
        assert_eq!(cover(300.0, 200.0, 100.0, 200.0), (100.0, 0.0, 1.0));
        assert!(picture("waves").is_some() && picture("none").is_none());
    }
}

/// Colours and kinds of glass for a theme.
#[derive(Clone, Copy)]
pub struct Look {
    pub text: u32,
    pub dim: u32,
    pub faint: u32,
    /// Behind the tabs and the toolbar.
    pub sheet: Tint,
    /// The active tab and buttons.
    pub pill: Tint,
    /// The address field.
    pub well: Tint,
    pub hover: Tint,
    /// Behind the sites on the new tab page.
    pub panel: Tint,
}

impl Look {
    pub fn new(dark: bool) -> Self {
        let t = |color, amount| Tint { color, amount };
        if dark {
            Look {
                text: 0xf8f8fa, dim: 0xd2d4da, faint: 0xa9acb4,
                sheet: t(0x14151a, 0.46), pill: t(0x565a66, 0.42), well: t(0x0b0c10, 0.56),
                hover: t(0x5a5e6a, 0.50), panel: t(0x15161b, 0.34),
            }
        } else {
            Look {
                text: 0x111418, dim: 0x3a4048, faint: 0x4e555e,
                sheet: t(0xffffff, 0.42), pill: t(0xffffff, 0.72), well: t(0xffffff, 0.62),
                hover: t(0xffffff, 0.82), panel: t(0xffffff, 0.40),
            }
        }
    }
}
