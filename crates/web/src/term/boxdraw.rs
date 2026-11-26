//! Box drawing, block elements, braille and powerline separators drawn as
//! geometry instead of font glyphs, the way VTE does it. Lines meet exactly
//! at cell edges whatever font is in use, so TUI borders join up cleanly.

use web_sys::CanvasRenderingContext2d as Ctx;

/// Arms of a line-drawing character: (up, right, down, left).
/// 0 = none, 1 = light, 2 = heavy, 3 = double.
type Arms = (u8, u8, u8, u8);

/// U+2500..=U+254B followed by U+2550..=U+256C, as "urdl" digits.
/// Dashed variants are listed as solid and handled separately.
const LINES_2500: [&str; 0x4c] = [
    "0101", "0202", "1010", "2020", "0101", "0202", "1010", "2020", // 2500-2507
    "0101", "0202", "1010", "2020", "0110", "0210", "0120", "0220", // 2508-250F
    "0011", "0012", "0021", "0022", "1100", "1200", "2100", "2200", // 2510-2517
    "1001", "1002", "2001", "2002", "1110", "1210", "2110", "1120", // 2518-251F
    "2120", "2210", "1220", "2220", "1011", "1012", "2011", "1021", // 2520-2527
    "2021", "2012", "1022", "2022", "0111", "0112", "0211", "0212", // 2528-252F
    "0121", "0122", "0221", "0222", "1101", "1102", "1201", "1202", // 2530-2537
    "2101", "2102", "2201", "2202", "1111", "1112", "1211", "1212", // 2538-253F
    "2111", "1121", "2121", "2112", "2211", "1122", "1221", "2212", // 2540-2547
    "1222", "2122", "2221", "2222", // 2548-254B
];

const LINES_2550: [&str; 0x1d] = [
    "0303", "3030", "0310", "0130", "0330", "0013", "0031", "0033", // 2550-2557
    "1300", "3100", "3300", "1003", "3001", "3003", "1310", "3130", // 2558-255F
    "3330", "1013", "3031", "3033", "0313", "0131", "0333", "1303", // 2560-2567
    "3101", "3303", "1313", "3131", "3333", // 2568-256C
];

/// Half lines U+2574..=U+257F.
const LINES_2574: [&str; 12] = [
    "0001", "1000", "0100", "0010", "0002", "2000", "0200", "0020", "0201", "1020", "0102", "2010",
];

fn parse(s: &str) -> Arms {
    let b = s.as_bytes();
    (b[0] - b'0', b[1] - b'0', b[2] - b'0', b[3] - b'0')
}

/// Dash count for the dashed line characters (horizontal, count, weight).
fn dashes(c: u32) -> Option<(bool, u32, u8)> {
    Some(match c {
        0x2504 => (true, 3, 1),
        0x2505 => (true, 3, 2),
        0x2506 => (false, 3, 1),
        0x2507 => (false, 3, 2),
        0x2508 => (true, 4, 1),
        0x2509 => (true, 4, 2),
        0x250a => (false, 4, 1),
        0x250b => (false, 4, 2),
        0x254c => (true, 2, 1),
        0x254d => (true, 2, 2),
        0x254e => (false, 2, 1),
        0x254f => (false, 2, 2),
        _ => return None,
    })
}

pub fn is_custom(ch: char) -> bool {
    matches!(u32::from(ch), 0x2500..=0x259f | 0x2800..=0x28ff | 0xe0b0..=0xe0b3)
}

/// Draws `ch` into the cell at (x, y) of size (w, h) device pixels with the
/// current fill colour. Returns false if `ch` isn't one we draw ourselves.
pub fn draw(ctx: &Ctx, ch: char, x: f64, y: f64, w: f64, h: f64, color: &str) -> bool {
    let c = u32::from(ch);
    let light = (w / 8.0).round().max(1.0);
    let heavy = (light * 2.0).max(2.0);
    match c {
        0x2500..=0x254b if dashes(c).is_none() => {
            lines(ctx, parse(LINES_2500[(c - 0x2500) as usize]), x, y, w, h, light, heavy);
        }
        0x2550..=0x256c => {
            lines(ctx, parse(LINES_2550[(c - 0x2550) as usize]), x, y, w, h, light, heavy);
        }
        0x2574..=0x257f => {
            lines(ctx, parse(LINES_2574[(c - 0x2574) as usize]), x, y, w, h, light, heavy);
        }
        0x2504..=0x250b | 0x254c..=0x254f => {
            let (horizontal, n, weight) = dashes(c).unwrap_or((true, 2, 1));
            let t = if weight == 2 { heavy } else { light };
            let cx = (x + (w / 2.0).floor() - (t / 2.0).floor()).floor();
            let cy = (y + (h / 2.0).floor() - (t / 2.0).floor()).floor();
            let n = f64::from(n);
            if horizontal {
                let seg = w / n;
                for i in 0..n as u32 {
                    let x0 = (x + seg * f64::from(i)).round();
                    let x1 = (x + seg * (f64::from(i) + 0.6)).round();
                    ctx.fill_rect(x0, cy, (x1 - x0).max(1.0), t);
                }
            } else {
                let seg = h / n;
                for i in 0..n as u32 {
                    let y0 = (y + seg * f64::from(i)).round();
                    let y1 = (y + seg * (f64::from(i) + 0.6)).round();
                    ctx.fill_rect(cx, y0, t, (y1 - y0).max(1.0));
                }
            }
        }
        0x256d..=0x2570 => arc(ctx, c, x, y, w, h, light, color),
        0x2571..=0x2573 => {
            ctx.save();
            ctx.set_stroke_style_str(color);
            ctx.set_line_width(light);
            ctx.begin_path();
            if c != 0x2572 {
                ctx.move_to(x + w, y);
                ctx.line_to(x, y + h);
            }
            if c != 0x2571 {
                ctx.move_to(x, y);
                ctx.line_to(x + w, y + h);
            }
            ctx.stroke();
            ctx.restore();
        }
        0x2580..=0x259f => block(ctx, c, x, y, w, h),
        0x2800..=0x28ff => braille(ctx, c - 0x2800, x, y, w, h),
        0xe0b0..=0xe0b3 => powerline(ctx, c, x, y, w, h, light, color),
        _ => return false,
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn lines(ctx: &Ctx, arms: Arms, x: f64, y: f64, w: f64, h: f64, light: f64, heavy: f64) {
    let (up, right, down, left) = arms;
    let thick = |a: u8| match a {
        1 | 3 => light,
        2 => heavy,
        _ => 0.0,
    };
    // A stroke of thickness t centred on c covers [c - floor(t/2), +t).
    let span = |c: f64, t: f64| -> (f64, f64) {
        let a = c - (t / 2.0).floor();
        (a, a + t)
    };
    // Offset of each stroke of a double line from the centre.
    let d = light.max(1.0);
    let cx = x + (w / 2.0).floor();
    let cy = y + (h / 2.0).floor();

    // Where strokes stop around the junction, relative to the centre, for a
    // stroke on side `sign` (-1, 0, +1) between perpendicular arms `neg` and
    // `pos`. Returns (lo, hi): an arm heading in the positive direction
    // (down/right) starts at lo; one from the negative side ends at hi.
    let edges = |sign: f64, own: f64, neg: u8, pos: u8| -> (f64, f64) {
        if sign == 0.0 {
            if neg == 3 || pos == 3 {
                (span(-d, light).0, span(d, light).1)
            } else if neg > 0 || pos > 0 {
                span(0.0, thick(neg).max(thick(pos)))
            } else {
                span(0.0, own)
            }
        } else {
            let (same, other) = if sign < 0.0 { (neg, pos) } else { (pos, neg) };
            match same {
                // inner stroke of a double corner/tee
                3 => (span(d, light).0, span(-d, light).1),
                1 | 2 => span(0.0, thick(same)),
                _ => match other {
                    // outer stroke
                    3 => (span(-d, light).0, span(d, light).1),
                    1 | 2 => span(0.0, thick(other)),
                    _ => span(0.0, light),
                },
            }
        }
    };
    let signs = |a: u8| -> &'static [f64] {
        if a == 3 {
            &[-1.0, 1.0]
        } else {
            &[0.0]
        }
    };

    // Vertical arms; their neighbours are left (negative) and right.
    for (arm, is_up) in [(up, true), (down, false)] {
        if arm == 0 {
            continue;
        }
        let t = thick(arm);
        for &sign in signs(arm) {
            let (sx, _) = span(cx + sign * d, t);
            let (lo, hi) = edges(sign, t, left, right);
            if is_up {
                ctx.fill_rect(sx, y, t, cy + hi - y);
            } else {
                ctx.fill_rect(sx, cy + lo, t, y + h - (cy + lo));
            }
        }
    }
    // Horizontal arms; their neighbours are up (negative) and down.
    for (arm, is_left) in [(left, true), (right, false)] {
        if arm == 0 {
            continue;
        }
        let t = thick(arm);
        for &sign in signs(arm) {
            let (sy, _) = span(cy + sign * d, t);
            let (lo, hi) = edges(sign, t, up, down);
            if is_left {
                ctx.fill_rect(x, sy, cx + hi - x, t);
            } else {
                ctx.fill_rect(cx + lo, sy, x + w - (cx + lo), t);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn arc(ctx: &Ctx, c: u32, x: f64, y: f64, w: f64, h: f64, t: f64, color: &str) {
    let half = if (t as i64) % 2 == 1 { 0.5 } else { 0.0 };
    let cx = x + (w / 2.0).floor() + half;
    let cy = y + (h / 2.0).floor() + half;
    let r = (w / 2.0).min(h / 2.0);
    ctx.save();
    ctx.set_stroke_style_str(color);
    ctx.set_line_width(t);
    ctx.begin_path();
    // (start on vertical edge, corner direction, end on horizontal edge)
    let (vy, hx) = match c {
        0x256d => (y + h, x + w), // ╭ down + right
        0x256e => (y + h, x),     // ╮ down + left
        0x256f => (y, x),         // ╯ up + left
        _ => (y, x + w),          // ╰ up + right
    };
    let sy = if vy > cy { 1.0 } else { -1.0 };
    let sx = if hx > cx { 1.0 } else { -1.0 };
    ctx.move_to(cx, vy);
    ctx.line_to(cx, cy + sy * r);
    let _ = ctx.arc_to(cx, cy, cx + sx * r, cy, r);
    ctx.line_to(hx, cy);
    ctx.stroke();
    ctx.restore();
}

fn block(ctx: &Ctx, c: u32, x: f64, y: f64, w: f64, h: f64) {
    let vy = |frac: f64| (y + h * frac).round();
    let hx = |frac: f64| (x + w * frac).round();
    match c {
        0x2580 => ctx.fill_rect(x, y, w, vy(0.5) - y),
        0x2581..=0x2588 => {
            let k = f64::from(c - 0x2580) / 8.0;
            let top = vy(1.0 - k);
            ctx.fill_rect(x, top, w, y + h - top);
        }
        0x2589..=0x258f => {
            let k = f64::from(8 - (c - 0x2588)) / 8.0;
            ctx.fill_rect(x, y, hx(k) - x, h);
        }
        0x2590 => {
            let mid = hx(0.5);
            ctx.fill_rect(mid, y, x + w - mid, h);
        }
        0x2591..=0x2593 => {
            ctx.save();
            ctx.set_global_alpha(f64::from(c - 0x2590) * 0.25);
            ctx.fill_rect(x, y, w, h);
            ctx.restore();
        }
        0x2594 => ctx.fill_rect(x, y, w, vy(0.125) - y),
        0x2595 => {
            let left = hx(0.875);
            ctx.fill_rect(left, y, x + w - left, h);
        }
        _ => {
            // Quadrants. Bits: 1 upper-left, 2 upper-right, 4 lower-left, 8 lower-right.
            let bits = match c {
                0x2596 => 4,
                0x2597 => 8,
                0x2598 => 1,
                0x2599 => 1 | 4 | 8,
                0x259a => 1 | 8,
                0x259b => 1 | 2 | 4,
                0x259c => 1 | 2 | 8,
                0x259d => 2,
                0x259e => 2 | 4,
                _ => 2 | 4 | 8,
            };
            let (mx, my) = (hx(0.5), vy(0.5));
            if bits & 1 != 0 {
                ctx.fill_rect(x, y, mx - x, my - y);
            }
            if bits & 2 != 0 {
                ctx.fill_rect(mx, y, x + w - mx, my - y);
            }
            if bits & 4 != 0 {
                ctx.fill_rect(x, my, mx - x, y + h - my);
            }
            if bits & 8 != 0 {
                ctx.fill_rect(mx, my, x + w - mx, y + h - my);
            }
        }
    }
}

fn braille(ctx: &Ctx, bits: u32, x: f64, y: f64, w: f64, h: f64) {
    // Dot n (1..=8) -> (column, row) in a 2x4 grid.
    const DOTS: [(f64, f64); 8] =
        [(0.0, 0.0), (0.0, 1.0), (0.0, 2.0), (1.0, 0.0), (1.0, 1.0), (1.0, 2.0), (0.0, 3.0), (1.0, 3.0)];
    let size = (w / 4.0).min(h / 8.0).round().max(1.0);
    let gx = w / 2.0;
    let gy = h / 4.0;
    for (i, (col, row)) in DOTS.iter().enumerate() {
        if bits & (1 << i) != 0 {
            let px = (x + gx * col + (gx - size) / 2.0).round();
            let py = (y + gy * row + (gy - size) / 2.0).round();
            ctx.fill_rect(px, py, size, size);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn powerline(ctx: &Ctx, c: u32, x: f64, y: f64, w: f64, h: f64, t: f64, color: &str) {
    ctx.begin_path();
    match c {
        0xe0b0 | 0xe0b1 => {
            ctx.move_to(x, y);
            ctx.line_to(x + w, y + h / 2.0);
            ctx.line_to(x, y + h);
        }
        _ => {
            ctx.move_to(x + w, y);
            ctx.line_to(x, y + h / 2.0);
            ctx.line_to(x + w, y + h);
        }
    }
    if c == 0xe0b0 || c == 0xe0b2 {
        ctx.close_path();
        ctx.fill();
    } else {
        ctx.save();
        ctx.set_stroke_style_str(color);
        ctx.set_line_width(t);
        ctx.stroke();
        ctx.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_cover_their_ranges() {
        assert_eq!(parse(LINES_2500[0x0c]), (0, 1, 1, 0)); // ┌
        assert_eq!(parse(LINES_2500[0x3c]), (1, 1, 1, 1)); // ┼
        assert_eq!(parse(LINES_2500[0x4b]), (2, 2, 2, 2)); // ╋
        assert_eq!(parse(LINES_2550[0x04]), (0, 3, 3, 0)); // ╔
        assert_eq!(parse(LINES_2550[0x1c]), (3, 3, 3, 3)); // ╬
        assert_eq!(parse(LINES_2574[0x0b]), (2, 0, 1, 0)); // ╿
    }
}
