//! Canvas renderer. Like VTE it works on a fixed cell grid in device pixels;
//! each frame is diffed row by row against the previous one, so only rows
//! that actually changed are repainted.

use web_sys::CanvasRenderingContext2d as Ctx;

use super::boxdraw;
use super::palette::{css, Palette};

pub const F_BOLD: u8 = 1;
pub const F_ITALIC: u8 = 2;
pub const F_UNDERLINE: u8 = 4;
pub const F_CURSOR_OUTLINE: u8 = 8;
pub const F_CURSOR_BAR: u8 = 16;
pub const F_CURSOR_UNDERLINE: u8 = 32;

#[derive(Clone, PartialEq, Debug)]
pub struct RCell {
    pub ch: char,
    /// Full cell text when it has combining characters.
    pub extra: Option<Box<str>>,
    pub fg: u32,
    pub bg: u32,
    pub flags: u8,
}

impl RCell {
    pub fn blank(fg: u32, bg: u32) -> Self {
        RCell { ch: ' ', extra: None, fg, bg, flags: 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub dpr: f64,
    pub font_px: f64,
    /// Cell size and text baseline, in whole device pixels.
    pub cw: f64,
    pub ch: f64,
    pub baseline: f64,
}

pub struct Renderer {
    pub m: Metrics,
    family: &'static str,
    fonts: [String; 4],
    pub cols: usize,
    pub rows: usize,
    /// The frame being built (filled by the terminal before `draw`).
    pub cur: Vec<RCell>,
    prev: Vec<RCell>,
    full: bool,
    canvas_w: f64,
    canvas_h: f64,
    fill: Option<u32>,
    font: Option<usize>,
}

impl Renderer {
    pub fn new(family: &'static str) -> Self {
        Renderer {
            m: Metrics { dpr: 1.0, font_px: 0.0, cw: 8.0, ch: 16.0, baseline: 12.0 },
            family,
            fonts: Default::default(),
            cols: 0,
            rows: 0,
            cur: Vec::new(),
            prev: Vec::new(),
            full: true,
            canvas_w: 0.0,
            canvas_h: 0.0,
            fill: None,
            font: None,
        }
    }

    /// Measures the font at `font_px` CSS pixels for a `dpr` display.
    pub fn measure(&mut self, ctx: &Ctx, font_px: f64, dpr: f64) {
        let size = font_px * dpr;
        let family = self.family;
        self.fonts = [
            format!("{size}px {family}"),
            format!("bold {size}px {family}"),
            format!("italic {size}px {family}"),
            format!("italic bold {size}px {family}"),
        ];
        ctx.set_font(&self.fonts[0]);
        let mut cw = size * 0.6;
        let mut ascent = size * 0.8;
        let mut descent = size * 0.2;
        if let Ok(tm) = ctx.measure_text("MMMMMMMMMM") {
            cw = tm.width() / 10.0;
            let (a, d) = (tm.font_bounding_box_ascent(), tm.font_bounding_box_descent());
            if a.is_finite() && d.is_finite() && a > 0.0 {
                ascent = a;
                descent = d.max(0.0);
            }
        }
        // Some fonts (DejaVu Sans Mono among them) put `_` below their own
        // descent; rows are clipped, so make room or underscores vanish.
        if let Ok(tm) = ctx.measure_text("_gjpqy|") {
            let d = tm.actual_bounding_box_descent();
            if d.is_finite() {
                descent = descent.max(d);
            }
        }
        let (ascent, descent) = (ascent.ceil(), descent.ceil());
        self.m = Metrics {
            dpr,
            font_px,
            cw: cw.round().max(1.0),
            ch: (ascent + descent).max(1.0),
            baseline: ascent,
        };
        self.font = None;
        self.full = true;
    }

    pub fn resize(&mut self, cols: usize, rows: usize, bg: u32) {
        self.cols = cols;
        self.rows = rows;
        self.cur = vec![RCell::blank(0, bg); cols * rows];
        self.prev = self.cur.clone();
        self.full = true;
    }

    /// Call after the canvas element's pixel size changed (which also
    /// resets the 2D context state).
    pub fn canvas_resized(&mut self, w: f64, h: f64) {
        self.canvas_w = w;
        self.canvas_h = h;
        self.fill = None;
        self.font = None;
        self.full = true;
    }

    pub fn invalidate(&mut self) {
        self.full = true;
    }

    fn set_fill(&mut self, ctx: &Ctx, c: u32) {
        if self.fill != Some(c) {
            ctx.set_fill_style_str(&css(c));
            self.fill = Some(c);
        }
    }

    fn set_font(&mut self, ctx: &Ctx, idx: usize) {
        if self.font != Some(idx) {
            ctx.set_font(&self.fonts[idx]);
            self.font = Some(idx);
        }
    }

    pub fn draw(&mut self, ctx: &Ctx, pal: &Palette) {
        let (cols, rows) = (self.cols, self.rows);
        if self.full {
            // Margins right/below the grid.
            self.set_fill(ctx, pal.bg);
            ctx.fill_rect(0.0, 0.0, self.canvas_w, self.canvas_h);
        }
        for r in 0..rows {
            let range = r * cols..(r + 1) * cols;
            if !self.full && self.cur[range.clone()] == self.prev[range.clone()] {
                continue;
            }
            self.draw_row(ctx, pal, r);
            let (cur, prev) = (&self.cur, &mut self.prev);
            prev[range.clone()].clone_from_slice(&cur[range]);
        }
        self.full = false;
    }

    fn draw_row(&mut self, ctx: &Ctx, pal: &Palette, r: usize) {
        let Metrics { cw, ch, baseline, dpr, .. } = self.m;
        let cols = self.cols;
        let y = r as f64 * ch;
        let row_w = cols as f64 * cw;
        let start = r * cols;

        ctx.save();
        ctx.begin_path();
        ctx.rect(0.0, y, row_w, ch);
        ctx.clip();
        // The clip region is part of the saved state; colour/font caches
        // stay valid because we restore to the same values below.

        // Backgrounds, merged into runs.
        self.set_fill(ctx, pal.bg);
        ctx.fill_rect(0.0, y, row_w, ch);
        let mut c = 0;
        while c < cols {
            let bg = self.cur[start + c].bg;
            let run = c;
            while c < cols && self.cur[start + c].bg == bg {
                c += 1;
            }
            if bg != pal.bg {
                self.set_fill(ctx, bg);
                ctx.fill_rect(run as f64 * cw, y, (c - run) as f64 * cw, ch);
            }
        }

        // Glyphs.
        for c in 0..cols {
            let cell = &self.cur[start + c];
            let has_text = cell.ch != ' ' || cell.extra.is_some();
            if !has_text && cell.flags & F_UNDERLINE == 0 {
                continue;
            }
            let (chr, fg, flags, extra) = (cell.ch, cell.fg, cell.flags, cell.extra.clone());
            let x = c as f64 * cw;
            self.set_fill(ctx, fg);
            if extra.is_none() && boxdraw::is_custom(chr) {
                boxdraw::draw(ctx, chr, x, y, cw, ch, &css(fg));
            } else if has_text {
                let font = usize::from(flags & F_BOLD != 0) | (usize::from(flags & F_ITALIC != 0) << 1);
                self.set_font(ctx, font);
                let s = match extra {
                    Some(s) => s.into_string(),
                    None => chr.to_string(),
                };
                let _ = ctx.fill_text(&s, x, y + baseline);
            }
            if flags & F_UNDERLINE != 0 {
                let t = dpr.round().max(1.0);
                ctx.fill_rect(x, (y + baseline + t).min(y + ch - t), cw, t);
            }
        }

        // Cursor shapes that sit on top of the glyph.
        for c in 0..cols {
            let cell = &self.cur[start + c];
            let flags = cell.flags;
            if flags & (F_CURSOR_OUTLINE | F_CURSOR_BAR | F_CURSOR_UNDERLINE) == 0 {
                continue;
            }
            let x = c as f64 * cw;
            let t = dpr.round().max(1.0);
            self.set_fill(ctx, pal.cursor);
            if flags & F_CURSOR_OUTLINE != 0 {
                ctx.fill_rect(x, y, cw, t);
                ctx.fill_rect(x, y + ch - t, cw, t);
                ctx.fill_rect(x, y, t, ch);
                ctx.fill_rect(x + cw - t, y, t, ch);
            } else if flags & F_CURSOR_BAR != 0 {
                ctx.fill_rect(x, y, (t * 2.0).min(cw), ch);
            } else {
                ctx.fill_rect(x, y + ch - t * 2.0, cw, t * 2.0);
            }
        }

        ctx.restore();
        // restore() reverts fillStyle/font to what they were at save(),
        // which may differ from our cache.
        self.fill = None;
        self.font = None;
    }
}
