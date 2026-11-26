//! Colours. The default is the dark GNOME palette that Ptyxis and GNOME
//! Console ship with.

pub struct Palette {
    pub fg: u32,
    pub bg: u32,
    pub cursor: u32,
    pub cursor_text: u32,
    pub selection_bg: u32,
    pub selection_fg: u32,
    pub ansi: [u32; 16],
}

pub const GNOME_DARK: Palette = Palette {
    fg: 0xffffff,
    bg: 0x1e1e1e,
    cursor: 0xffffff,
    cursor_text: 0x1e1e1e,
    selection_bg: 0x3d5c80,
    selection_fg: 0xffffff,
    ansi: [
        0x241f31, 0xc01c28, 0x2ec27e, 0xf5c211, 0x1e78e4, 0x9841bb, 0x0ab9dc, 0xc0bfbc,
        0x5e5c64, 0xed333b, 0x57e389, 0xf8e45c, 0x51a1ff, 0xc061cb, 0x4fd2fd, 0xf6f5f4,
    ],
};

impl Palette {
    /// xterm 256-colour index -> 0xRRGGBB.
    pub fn indexed(&self, i: u8) -> u32 {
        match i {
            0..=15 => self.ansi[usize::from(i)],
            16..=231 => {
                let i = u32::from(i - 16);
                let level = |v: u32| if v == 0 { 0 } else { 55 + v * 40 };
                (level(i / 36) << 16) | (level((i / 6) % 6) << 8) | level(i % 6)
            }
            232..=255 => {
                let v = 8 + u32::from(i - 232) * 10;
                (v << 16) | (v << 8) | v
            }
        }
    }

    pub fn resolve(&self, c: vt100::Color, default: u32) -> u32 {
        match c {
            vt100::Color::Default => default,
            vt100::Color::Idx(i) => self.indexed(i),
            vt100::Color::Rgb(r, g, b) => (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b),
        }
    }
}

/// Mixes `a` toward `b` by `t` (0..=1).
pub fn blend(a: u32, b: u32, t: f64) -> u32 {
    let ch = |c: u32, s: u32| -> u32 {
        let (x, y) = (((c >> s) & 0xff) as f64, ((b >> s) & 0xff) as f64);
        ((x + (y - x) * t).round() as u32) << s
    };
    ch(a, 16) | ch(a, 8) | ch(a, 0)
}

pub fn css(c: u32) -> String {
    format!("#{c:06x}")
}
