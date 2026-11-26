//! vt100 callbacks: window title, bell, and answers to the queries shells
//! and editors send at startup (cursor position, device attributes,
//! colours). vt100 only parses, so without these some programs stall
//! waiting for a reply.

use std::fmt::Write;

#[derive(Default)]
pub struct Events {
    pub title: Option<String>,
    pub bell: bool,
    /// Bytes to send back to the PTY.
    pub replies: Vec<u8>,
    /// Scrollback rows dropped off the top since the last reset.
    pub discarded: usize,
    pub fg: u32,
    pub bg: u32,
    pub cursor: u32,
}

fn reply(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
}

fn rgb_report(c: u32) -> String {
    let (r, g, b) = ((c >> 16) & 0xff, (c >> 8) & 0xff, c & 0xff);
    format!("rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}")
}

impl vt100::Callbacks for Events {
    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.bell = true;
    }

    fn visual_bell(&mut self, _: &mut vt100::Screen) {
        self.bell = true;
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.title = Some(String::from_utf8_lossy(title).into_owned());
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        let p0 = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        let mut s = String::new();
        match (i1, i2, c) {
            // DSR: status / cursor position report
            (None, None, 'n') if p0 == 5 => s.push_str("\x1b[0n"),
            (None, None, 'n') if p0 == 6 => {
                let (row, col) = screen.cursor_position();
                let _ = write!(s, "\x1b[{};{}R", row + 1, col + 1);
            }
            (Some(b'?'), None, 'n') if p0 == 6 => {
                let (row, col) = screen.cursor_position();
                let _ = write!(s, "\x1b[?{};{}R", row + 1, col + 1);
            }
            // DA1: a VT220-class terminal with ANSI colour
            (None, None, 'c') if p0 == 0 => s.push_str("\x1b[?62;22c"),
            // DA2
            (Some(b'>'), None, 'c') if p0 == 0 => s.push_str("\x1b[>1;10;0c"),
            // XTVERSION
            (Some(b'>'), None, 'q') => {
                let _ = write!(s, "\x1bP>|web-terminal {}\x1b\\", include_str!("../../../../VERSION").trim());
            }
            // XTWINOPS 18: text area size in characters
            (None, None, 't') if p0 == 18 => {
                let (rows, cols) = screen.size();
                let _ = write!(s, "\x1b[8;{rows};{cols}t");
            }
            _ => {}
        }
        reply(&mut self.replies, &s);
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        // OSC 10/11/12 ; ? -> report fg / bg / cursor colour, which vim,
        // neovim and fish use to pick a dark or light theme.
        if let [which, b"?"] = params {
            let color = match *which {
                b"10" => self.fg,
                b"11" => self.bg,
                b"12" => self.cursor,
                _ => return,
            };
            let which = String::from_utf8_lossy(which);
            let s = format!("\x1b]{which};{}\x1b\\", rgb_report(color));
            reply(&mut self.replies, &s);
        }
    }

    fn on_scroll(&mut self, _: vt100::capture::RowContents<'_>, alternate_screen: bool) {
        if !alternate_screen {
            self.discarded += 1;
        }
    }
}
