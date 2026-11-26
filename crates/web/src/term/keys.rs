//! Keyboard handling: which keys the terminal takes, the app shortcuts
//! Ptyxis uses, and the xterm/VTE byte sequences for everything else.

use web_sys::KeyboardEvent;

#[derive(Clone, Debug)]
pub struct KeyInput {
    pub key: String,
    pub code: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

impl KeyInput {
    pub fn from_event(ev: &KeyboardEvent) -> Self {
        KeyInput {
            key: ev.key(),
            code: ev.code(),
            ctrl: ev.ctrl_key(),
            alt: ev.alt_key(),
            shift: ev.shift_key(),
            meta: ev.meta_key(),
        }
    }

    fn single_char(&self) -> Option<char> {
        let mut it = self.key.chars();
        let c = it.next()?;
        it.next().is_none().then_some(c)
    }
}

/// Whether a keydown is handled by us (and its default prevented) or left
/// to the browser, which then delivers text via `input`/`paste` events.
#[derive(PartialEq, Eq, Debug)]
pub enum Route {
    Browser,
    Terminal,
}

pub fn route(k: &KeyInput, alt_graph: bool) -> Route {
    match k.key.as_str() {
        "Shift" | "Control" | "Alt" | "AltGraph" | "Meta" | "OS" | "CapsLock" | "NumLock"
        | "ScrollLock" | "Dead" | "Process" | "Unidentified" | "Compose" => return Route::Browser,
        _ => {}
    }
    // Pastes arrive as `paste` events.
    if (k.ctrl && k.shift && k.code == "KeyV") || (k.shift && !k.ctrl && k.key == "Insert") {
        return Route::Browser;
    }
    if k.meta {
        return Route::Browser;
    }
    if k.single_char().is_some() {
        // AltGr on Windows shows up as Ctrl+Alt: that's text, not a chord.
        if alt_graph || (!k.ctrl && !k.alt) {
            return Route::Browser;
        }
    }
    Route::Terminal
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Copy,
    NewTab,
    CloseTab,
    PrevTab,
    NextTab,
    GoToTab(usize),
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ScrollPageUp,
    ScrollPageDown,
    ScrollLineUp,
    ScrollLineDown,
    ScrollTop,
    ScrollBottom,
}

/// Ptyxis/VTE keybindings that the app handles instead of the shell.
pub fn shortcut(k: &KeyInput) -> Option<Action> {
    let code = k.code.as_str();
    let key = k.key.as_str();
    if k.ctrl && k.shift && !k.alt {
        match code {
            "KeyC" => return Some(Action::Copy),
            "KeyT" => return Some(Action::NewTab),
            "KeyW" => return Some(Action::CloseTab),
            "ArrowUp" => return Some(Action::ScrollLineUp),
            "ArrowDown" => return Some(Action::ScrollLineDown),
            _ => {}
        }
    }
    if k.ctrl && !k.alt {
        match key {
            "+" | "=" => return Some(Action::ZoomIn),
            "-" | "_" if !k.shift => return Some(Action::ZoomOut),
            "0" if !k.shift => return Some(Action::ZoomReset),
            "PageUp" if !k.shift => return Some(Action::PrevTab),
            "PageDown" if !k.shift => return Some(Action::NextTab),
            _ => {}
        }
        match code {
            "NumpadAdd" => return Some(Action::ZoomIn),
            "NumpadSubtract" => return Some(Action::ZoomOut),
            _ => {}
        }
    }
    if k.alt && !k.ctrl && !k.shift {
        if let Some(d) = code.strip_prefix("Digit").and_then(|d| d.parse::<usize>().ok()) {
            return Some(Action::GoToTab(if d == 0 { 9 } else { d - 1 }));
        }
    }
    if k.shift && !k.ctrl && !k.alt {
        match key {
            "PageUp" => return Some(Action::ScrollPageUp),
            "PageDown" => return Some(Action::ScrollPageDown),
            "Home" => return Some(Action::ScrollTop),
            "End" => return Some(Action::ScrollBottom),
            _ => {}
        }
    }
    None
}

/// Bytes to send to the PTY for a key the terminal handles.
pub fn encode(k: &KeyInput, app_cursor: bool) -> Option<Vec<u8>> {
    let mods = u8::from(k.shift) | (u8::from(k.alt) << 1) | (u8::from(k.ctrl) << 2);
    let param = 1 + mods;
    let cursor = |f: char| -> Vec<u8> {
        if mods == 0 {
            if app_cursor { format!("\x1bO{f}") } else { format!("\x1b[{f}") }
        } else {
            format!("\x1b[1;{param}{f}")
        }
        .into_bytes()
    };
    let tilde = |n: u8| -> Vec<u8> {
        if mods == 0 { format!("\x1b[{n}~") } else { format!("\x1b[{n};{param}~") }.into_bytes()
    };
    let ss3 = |f: char| -> Vec<u8> {
        if mods == 0 { format!("\x1bO{f}") } else { format!("\x1b[1;{param}{f}") }.into_bytes()
    };
    let alt_prefix = |mut b: Vec<u8>| -> Vec<u8> {
        if k.alt {
            b.insert(0, 0x1b);
        }
        b
    };
    let out = match k.key.as_str() {
        "ArrowUp" => cursor('A'),
        "ArrowDown" => cursor('B'),
        "ArrowRight" => cursor('C'),
        "ArrowLeft" => cursor('D'),
        "Home" => cursor('H'),
        "End" => cursor('F'),
        "Insert" => tilde(2),
        "Delete" => tilde(3),
        "PageUp" => tilde(5),
        "PageDown" => tilde(6),
        "F1" => ss3('P'),
        "F2" => ss3('Q'),
        "F3" => ss3('R'),
        "F4" => ss3('S'),
        "F5" => tilde(15),
        "F6" => tilde(17),
        "F7" => tilde(18),
        "F8" => tilde(19),
        "F9" => tilde(20),
        "F10" => tilde(21),
        "F11" => tilde(23),
        "F12" => tilde(24),
        "Enter" => alt_prefix(vec![b'\r']),
        "Backspace" => {
            if k.ctrl {
                alt_prefix(vec![0x08])
            } else {
                alt_prefix(vec![0x7f])
            }
        }
        "Tab" => {
            if k.shift {
                b"\x1b[Z".to_vec()
            } else {
                alt_prefix(vec![b'\t'])
            }
        }
        "Escape" => alt_prefix(vec![0x1b]),
        _ => {
            let c = k.single_char()?;
            if k.ctrl {
                alt_prefix(vec![ctrl_byte(c, &k.code)?])
            } else {
                let mut buf = [0u8; 4];
                alt_prefix(c.encode_utf8(&mut buf).as_bytes().to_vec())
            }
        }
    };
    Some(out)
}

/// Ctrl+<key> -> C0 control byte, like xterm/VTE. Falls back to the
/// physical key for non-Latin layouts so Ctrl+C still means ^C.
fn ctrl_byte(c: char, code: &str) -> Option<u8> {
    let c = if c.is_ascii() {
        c
    } else {
        code.strip_prefix("Key").and_then(|l| l.chars().next())?
    };
    Some(match c.to_ascii_lowercase() {
        l @ 'a'..='z' => l as u8 - b'a' + 1,
        '@' | ' ' | '2' | '`' => 0,
        '[' | '3' | '{' => 0x1b,
        '\\' | '4' | '|' => 0x1c,
        ']' | '5' | '}' => 0x1d,
        '^' | '6' | '~' => 0x1e,
        '_' | '7' | '/' | '-' => 0x1f,
        '8' | '?' => 0x7f,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(key: &str, code: &str, ctrl: bool, alt: bool, shift: bool) -> KeyInput {
        KeyInput { key: key.into(), code: code.into(), ctrl, alt, shift, meta: false }
    }

    #[test]
    fn encodes_like_xterm() {
        assert_eq!(encode(&key("ArrowUp", "ArrowUp", false, false, false), false).unwrap(), b"\x1b[A");
        assert_eq!(encode(&key("ArrowUp", "ArrowUp", false, false, false), true).unwrap(), b"\x1bOA");
        assert_eq!(encode(&key("ArrowLeft", "ArrowLeft", true, false, false), false).unwrap(), b"\x1b[1;5D");
        assert_eq!(encode(&key("c", "KeyC", true, false, false), false).unwrap(), vec![3]);
        assert_eq!(encode(&key("с", "KeyC", true, false, false), false).unwrap(), vec![3]);
        assert_eq!(encode(&key("b", "KeyB", false, true, false), false).unwrap(), b"\x1bb");
        assert_eq!(encode(&key("Backspace", "Backspace", false, false, false), false).unwrap(), vec![0x7f]);
        assert_eq!(encode(&key("F5", "F5", false, false, true), false).unwrap(), b"\x1b[15;2~");
        assert_eq!(encode(&key("Tab", "Tab", false, false, true), false).unwrap(), b"\x1b[Z");
    }

    #[test]
    fn routes_text_to_the_browser() {
        assert_eq!(route(&key("a", "KeyA", false, false, false), false), Route::Browser);
        assert_eq!(route(&key("A", "KeyA", false, false, true), false), Route::Browser);
        assert_eq!(route(&key("a", "KeyA", true, false, false), false), Route::Terminal);
        assert_eq!(route(&key("V", "KeyV", true, false, true), false), Route::Browser);
        assert_eq!(route(&key("Enter", "Enter", false, false, false), false), Route::Terminal);
        assert_eq!(route(&key("@", "KeyQ", true, true, false), true), Route::Browser);
    }

    #[test]
    fn ptyxis_shortcuts() {
        assert_eq!(shortcut(&key("C", "KeyC", true, false, true)), Some(Action::Copy));
        assert_eq!(shortcut(&key("c", "KeyC", true, false, false)), None);
        assert_eq!(shortcut(&key("2", "Digit2", false, true, false)), Some(Action::GoToTab(1)));
        assert_eq!(shortcut(&key("PageUp", "PageUp", false, false, true)), Some(Action::ScrollPageUp));
    }
}
