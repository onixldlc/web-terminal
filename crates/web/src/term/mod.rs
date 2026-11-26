//! One terminal view: vt100 state, a canvas, and the input plumbing for a
//! single tab. It knows nothing about networking; the app feeds it bytes
//! from the node and sends whatever it returns back.

pub mod boxdraw;
pub mod events;
pub mod keys;
pub mod palette;
pub mod render;

use std::num::NonZeroU16;

use vt100::{CursorStyle, MouseProtocolEncoding, MouseProtocolMode};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    CanvasRenderingContext2d, ClipboardEvent, CompositionEvent, DragEvent, FocusEvent, HtmlCanvasElement,
    HtmlElement, HtmlTextAreaElement, InputEvent, KeyboardEvent, MouseEvent, WheelEvent,
};

use crate::app::{dispatch, Msg};
use crate::dom::{self, el, Listener};
use events::Events;
use keys::KeyInput;
use palette::{blend, Palette, GNOME_DARK};
use render::{RCell, Renderer, F_BOLD, F_CURSOR_BAR, F_CURSOR_OUTLINE, F_CURSOR_UNDERLINE, F_ITALIC, F_UNDERLINE};

/// Ptyxis uses the system monospace font (Adwaita Mono on current GNOME).
pub const FONT_FAMILY: &str = "\"Adwaita Mono\", \"Source Code Pro\", \"Cascadia Mono\", \
     \"JetBrains Mono\", \"DejaVu Sans Mono\", \"Liberation Mono\", Menlo, Consolas, monospace";
const SCROLLBACK: usize = 10_000;
const ICON_UPLOAD: &str = r#"<svg viewBox="0 0 16 16" width="48" height="48" aria-hidden="true"><path fill="currentColor" d="M8 1.5a.75.75 0 0 1 .53.22l3.5 3.5a.75.75 0 0 1-1.06 1.06L8.75 4.06v6.69a.75.75 0 0 1-1.5 0V4.06L5.03 6.28a.75.75 0 0 1-1.06-1.06l3.5-3.5A.75.75 0 0 1 8 1.5zM2.75 10a.75.75 0 0 1 .75.75v1.5c0 .41.34.75.75.75h7.5c.41 0 .75-.34.75-.75v-1.5a.75.75 0 0 1 1.5 0v1.5a2.25 2.25 0 0 1-2.25 2.25h-7.5A2.25 2.25 0 0 1 2 12.25v-1.5a.75.75 0 0 1 .75-.75z"/></svg>"#;
/// Like GNOME, stop blinking after this long without activity.
const BLINK_TIMEOUT_MS: f64 = 10_000.0;
/// VTE's default `word-char-exceptions`.
const WORD_CHARS: &str = "-#%&+,./=?@\\_~\u{b7}";

pub enum TermEv {
    Key(KeyInput),
    Text(String),
    Paste(String),
    Focus(bool),
    MouseDown(Pointer),
    MouseMove(Pointer),
    Wheel(Wheel),
    /// Files dropped on the terminal (folders are counted, not included).
    Drop { files: Vec<web_sys::File>, folders: usize },
}

#[derive(Clone, Copy, Debug)]
pub struct Pointer {
    pub x: f64,
    pub y: f64,
    pub button: i16,
    pub detail: i32,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

impl Pointer {
    pub fn from_event(e: &MouseEvent) -> Self {
        Pointer {
            x: f64::from(e.client_x()),
            y: f64::from(e.client_y()),
            button: e.button(),
            detail: e.detail(),
            shift: e.shift_key(),
            ctrl: e.ctrl_key(),
            alt: e.alt_key(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Wheel {
    pub delta: f64,
    pub mode: u32,
    pub ptr: Pointer,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SelMode {
    Char,
    Word,
    Line,
}

/// Positions are (line, column). Line 0 is the top row of the live screen;
/// negative lines are in the scrollback. Ranges are end-exclusive.
#[derive(Clone, Copy, Debug)]
struct Selection {
    anchor: ((i64, u16), (i64, u16)),
    head: ((i64, u16), (i64, u16)),
    mode: SelMode,
}

impl Selection {
    fn range(&self) -> ((i64, u16), (i64, u16)) {
        (self.anchor.0.min(self.head.0), self.anchor.1.max(self.head.1))
    }

    fn is_empty(&self) -> bool {
        let (a, b) = self.range();
        a >= b
    }

    fn shift(&mut self, by: i64) {
        for p in [&mut self.anchor.0, &mut self.anchor.1, &mut self.head.0, &mut self.head.1] {
            p.0 += by;
        }
    }
}

fn sel_span(range: ((i64, u16), (i64, u16)), line: i64, cols: u16) -> Option<(u16, u16)> {
    let ((l0, c0), (l1, c1)) = range;
    if line < l0 || line > l1 {
        return None;
    }
    let a = if line == l0 { c0 } else { 0 };
    let b = if line == l1 { c1 } else { cols };
    (a < b).then_some((a, b))
}

enum Drag {
    None,
    Select,
    /// A mouse button is held and reported to the application.
    Report(u8),
}

/// What feeding output produced, for the app to act on.
pub struct Feed {
    pub replies: Vec<u8>,
    pub title: Option<String>,
    pub bell: bool,
}

pub struct Terminal {
    pub root: HtmlElement,
    canvas: HtmlCanvasElement,
    ctx: CanvasRenderingContext2d,
    input: HtmlTextAreaElement,
    scrollbar: HtmlElement,
    thumb: HtmlElement,
    banner: HtmlElement,
    toast: HtmlElement,
    parser: vt100::Parser<Events>,
    r: Renderer,
    pal: &'static Palette,
    cols: u16,
    rows: u16,
    font_px: f64,
    focused: bool,
    blink_on: bool,
    last_activity: f64,
    sel: Option<Selection>,
    drag: Drag,
    last_report: Option<(u16, u16)>,
    wheel_acc: f64,
    dirty: bool,
    /// Last selected text; middle click pastes it, like X11's PRIMARY.
    primary: String,
    _listeners: Vec<Listener>,
}

fn nz(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v.max(1)).expect("non-zero")
}

impl Terminal {
    pub fn new(tab: u32, font_px: f64) -> Terminal {
        let root = el("div", "term-view hidden");
        let canvas: HtmlCanvasElement = el("canvas", "term-canvas").unchecked_into();
        let input: HtmlTextAreaElement = el("textarea", "term-input").unchecked_into();
        for (k, v) in [
            ("autocapitalize", "off"),
            ("autocomplete", "off"),
            ("autocorrect", "off"),
            ("spellcheck", "false"),
            ("aria-label", "Terminal input"),
        ] {
            let _ = input.set_attribute(k, v);
        }
        let scrollbar = el("div", "term-scrollbar");
        let thumb = el("div", "thumb");
        let _ = scrollbar.append_child(&thumb);
        let banner = el("div", "term-banner hidden");
        let drop_zone = el("div", "term-drop hidden");
        let drop_box = el("div", "drop-box");
        drop_box.set_inner_html(ICON_UPLOAD);
        let _ = drop_box.append_child(&dom::text("div", "drop-title", "Drop to Upload"));
        let _ = drop_box.append_child(&dom::text(
            "div",
            "drop-sub",
            "Into the current directory of this terminal — or, if it is running ssh, of the remote shell",
        ));
        let _ = drop_zone.append_child(&drop_box);
        let toast = el("div", "term-toast hidden");
        let _ = root.append_child(&canvas);
        let _ = root.append_child(&input);
        let _ = root.append_child(&scrollbar);
        let _ = root.append_child(&banner);
        let _ = root.append_child(&toast);
        let _ = root.append_child(&drop_zone);

        // An opaque canvas lets the browser use its best text antialiasing.
        let opts = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&opts, &"alpha".into(), &JsValue::FALSE);
        let ctx: CanvasRenderingContext2d = canvas
            .get_context_with_context_options("2d", &opts)
            .ok()
            .flatten()
            .expect("2d canvas")
            .unchecked_into();

        let pal = &GNOME_DARK;
        let events = Events { fg: pal.fg, bg: pal.bg, cursor: pal.cursor, ..Default::default() };
        let parser = vt100::Parser::new_with_callbacks(nz(24), nz(80), SCROLLBACK, events);
        let mut r = Renderer::new(FONT_FAMILY);
        r.resize(80, 24, pal.bg);

        let listeners = Self::listen(tab, &root, &canvas, &input, &banner, &drop_zone, &toast);
        Terminal {
            root,
            canvas,
            ctx,
            input,
            scrollbar,
            thumb,
            banner,
            toast,
            parser,
            r,
            pal,
            cols: 80,
            rows: 24,
            font_px,
            focused: false,
            blink_on: true,
            last_activity: dom::now(),
            sel: None,
            drag: Drag::None,
            last_report: None,
            wheel_acc: 0.0,
            dirty: true,
            primary: String::new(),
            _listeners: listeners,
        }
    }

    fn listen(
        tab: u32,
        root: &HtmlElement,
        canvas: &HtmlCanvasElement,
        input: &HtmlTextAreaElement,
        banner: &HtmlElement,
        drop_zone: &HtmlElement,
        toast: &HtmlElement,
    ) -> Vec<Listener> {
        let send = move |ev: TermEv| dispatch(Msg::Term(tab, ev));
        let mut v = Vec::new();

        v.push(Listener::new::<KeyboardEvent>(input, "keydown", move |ev| {
            if ev.is_composing() || ev.key_code() == 229 {
                return; // IME is busy
            }
            let k = KeyInput::from_event(&ev);
            if keys::route(&k, ev.get_modifier_state("AltGraph")) == keys::Route::Terminal {
                ev.prevent_default();
                ev.stop_propagation();
                send(TermEv::Key(k));
            }
        }));
        // Plain text (including dead keys) arrives through the textarea.
        let inp = input.clone();
        v.push(Listener::new::<InputEvent>(input, "input", move |ev| {
            if ev.is_composing() {
                return;
            }
            let text = inp.value();
            if !text.is_empty() {
                inp.set_value("");
                send(TermEv::Text(text));
            }
        }));
        let inp = input.clone();
        v.push(Listener::new::<CompositionEvent>(input, "compositionend", move |_| {
            let text = inp.value();
            if !text.is_empty() {
                inp.set_value("");
                send(TermEv::Text(text));
            }
        }));
        v.push(Listener::new::<ClipboardEvent>(input, "paste", move |ev| {
            ev.prevent_default();
            if let Some(text) = ev.clipboard_data().and_then(|d| d.get_data("text/plain").ok()) {
                if !text.is_empty() {
                    send(TermEv::Paste(text));
                }
            }
        }));
        v.push(Listener::new::<FocusEvent>(input, "focus", move |_| send(TermEv::Focus(true))));
        v.push(Listener::new::<FocusEvent>(input, "blur", move |_| send(TermEv::Focus(false))));

        v.push(Listener::new::<MouseEvent>(root, "mousedown", move |ev| {
            if dom::closest(&ev, ".term-banner, .term-toast").is_some() {
                return;
            }
            ev.prevent_default(); // keep focus in the textarea
            send(TermEv::MouseDown(Pointer::from_event(&ev)));
        }));
        // Hover motion (drags are tracked on the window by the app).
        v.push(Listener::new::<MouseEvent>(canvas, "mousemove", move |ev| {
            if ev.buttons() == 0 {
                send(TermEv::MouseMove(Pointer::from_event(&ev)));
            }
        }));
        v.push(Listener::active::<WheelEvent>(canvas, "wheel", move |ev| {
            ev.prevent_default();
            send(TermEv::Wheel(Wheel {
                delta: ev.delta_y(),
                mode: ev.delta_mode(),
                ptr: Pointer::from_event(&ev),
            }));
        }));
        v.push(Listener::new::<MouseEvent>(canvas, "contextmenu", |ev| ev.prevent_default()));
        v.push(Listener::new::<MouseEvent>(banner, "click", move |ev| {
            match dom::closest(&ev, "[data-action]").and_then(|b| b.get_attribute("data-action")).as_deref() {
                Some("reconnect") => dispatch(Msg::Reconnect(tab)),
                Some("stop-retry") => dispatch(Msg::StopRetry(tab)),
                Some("trust") => dispatch(Msg::TrustTab(tab)),
                Some("close") => dispatch(Msg::CloseTab(tab)),
                _ => {}
            }
        }));

        // Drag and drop uploads. The drop zone covers the terminal while a
        // file is dragged over it.
        for kind in ["dragenter", "dragover"] {
            let zone = drop_zone.clone();
            v.push(Listener::new::<DragEvent>(root, kind, move |ev| {
                if !crate::upload::has_files(ev.data_transfer()) {
                    return;
                }
                ev.prevent_default();
                if let Some(dt) = ev.data_transfer() {
                    dt.set_drop_effect("copy");
                }
                dom::set_hidden(&zone, false);
            }));
        }
        let zone = drop_zone.clone();
        v.push(Listener::new::<DragEvent>(drop_zone, "dragleave", move |ev| {
            let inside = ev
                .related_target()
                .and_then(|t| t.dyn_into::<web_sys::Node>().ok())
                .is_some_and(|n| zone.contains(Some(&n)));
            if !inside {
                dom::set_hidden(&zone, true);
            }
        }));
        let zone = drop_zone.clone();
        v.push(Listener::new::<DragEvent>(drop_zone, "drop", move |ev| {
            ev.prevent_default();
            dom::set_hidden(&zone, true);
            if let Some(dt) = ev.data_transfer() {
                let (files, folders) = crate::upload::dropped_files(&dt);
                if !files.is_empty() || folders > 0 {
                    send(TermEv::Drop { files, folders });
                }
            }
        }));
        v.push(Listener::new::<MouseEvent>(toast, "click", move |ev| {
            match dom::closest(&ev, "[data-action]").and_then(|b| b.get_attribute("data-action")).as_deref() {
                Some("upload-cancel") => dispatch(Msg::UploadCancel(tab)),
                Some("toast-dismiss") => dispatch(Msg::ToastDismiss(tab)),
                _ => {}
            }
        }));
        v
    }

    // ---- layout -------------------------------------------------------

    pub fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    pub fn set_visible(&self, visible: bool) {
        dom::set_hidden(&self.root, !visible);
    }

    pub fn set_font_px(&mut self, px: f64) {
        self.font_px = px;
    }

    /// Sizes the grid to the canvas. Returns the new (cols, rows) when the
    /// PTY needs to be told about a change.
    pub fn fit(&mut self) -> Option<(u16, u16)> {
        let rect = self.canvas.get_bounding_client_rect();
        let (w, h) = (rect.width(), rect.height());
        if w < 4.0 || h < 4.0 {
            return None; // hidden
        }
        let dpr = dom::window().device_pixel_ratio();
        let dpr = if dpr > 0.0 { dpr } else { 1.0 };
        let (pw, ph) = ((w * dpr).round(), (h * dpr).round());
        if f64::from(self.canvas.width()) != pw || f64::from(self.canvas.height()) != ph {
            self.canvas.set_width(pw as u32);
            self.canvas.set_height(ph as u32);
            self.r.canvas_resized(pw, ph);
            self.dirty = true;
        }
        if self.r.m.dpr != dpr || self.r.m.font_px != self.font_px {
            self.r.measure(&self.ctx, self.font_px, dpr);
            self.dirty = true;
        }
        let cols = ((pw / self.r.m.cw).floor() as u16).max(2);
        let rows = ((ph / self.r.m.ch).floor() as u16).max(1);
        if (cols, rows) == (self.cols, self.rows) && self.r.cols == usize::from(cols) {
            return None;
        }
        self.cols = cols;
        self.rows = rows;
        self.parser.set_size(nz(rows), nz(cols));
        self.r.resize(usize::from(cols), usize::from(rows), self.pal.bg);
        self.sel = None;
        self.dirty = true;
        Some((cols, rows))
    }

    pub fn invalidate(&mut self) {
        self.r.invalidate();
        self.dirty = true;
    }

    pub fn needs_render(&self) -> bool {
        self.dirty
    }

    // ---- output -------------------------------------------------------

    pub fn feed(&mut self, data: &[u8]) -> Feed {
        let alt_before = self.parser.screen().alternate_screen();
        let len_before = self.parser.screen().scrollback_len();
        self.parser.callbacks_mut().discarded = 0;
        self.parser.process(data);

        let alt_after = self.parser.screen().alternate_screen();
        if alt_before != alt_after {
            self.sel = None;
            if matches!(self.drag, Drag::Select) {
                self.drag = Drag::None;
            }
        } else if !alt_after {
            // Rows that moved into (or through) the scrollback. Keep the
            // selection on its text, and keep a scrolled-back view still,
            // like VTE does.
            let len_after = self.parser.screen().scrollback_len();
            let shift = len_after as i64 - len_before as i64 + self.parser.callbacks().discarded as i64;
            if shift < 0 {
                self.sel = None; // scrollback was cleared
            } else if shift > 0 {
                if let Some(sel) = &mut self.sel {
                    sel.shift(-shift);
                    if sel.range().0 .0 < -(len_after as i64) {
                        self.sel = None;
                    }
                }
                let off = self.parser.screen().scrollback();
                if off > 0 {
                    self.parser.screen_mut().set_scrollback(off + shift as usize);
                }
            }
        }
        self.dirty = true;
        let ev = self.parser.callbacks_mut();
        Feed {
            replies: std::mem::take(&mut ev.replies),
            title: ev.title.take(),
            bell: std::mem::take(&mut ev.bell),
        }
    }

    /// Prepares the screen for a new shell (first connect, restart or
    /// reconnect): switches off whatever the previous program left on
    /// (alternate screen, mouse reporting, odd cursor modes) and starts the
    /// new prompt on a line of its own. Scrollback is kept.
    pub fn begin_session(&mut self) {
        // Resetting the scroll region homes the cursor, so save/restore it.
        const RESET: &[u8] = b"\x1b7\x1b[r\x1b8\x1b[0m\x1b[4l\x1b[?25h\x1b[?1l\x1b>\
            \x1b[?2004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[0 q";
        self.sel = None;
        self.drag = Drag::None;
        if self.parser.screen().alternate_screen() {
            // Back to the main screen and the cursor saved on entering.
            self.feed(b"\x1b[?1049l");
        }
        self.feed(RESET);
        if self.parser.screen().cursor_position().1 != 0 {
            self.feed(b"\r\n");
        }
        self.scroll_to_bottom();
        self.dirty = true;
    }

    // ---- rendering ----------------------------------------------------

    pub fn render(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        self.build_frame();
        self.r.draw(&self.ctx, self.pal);
        self.update_scrollbar();
        self.place_input();
    }

    fn build_frame(&mut self) {
        let pal = self.pal;
        let screen = self.parser.screen();
        let (rows, cols) = (usize::from(self.rows), usize::from(self.cols));
        let off = screen.scrollback() as i64;
        let (crow, ccol) = screen.cursor_position();
        let cur_row = i64::from(crow) + off;
        let style = screen.cursor_style();
        let blinks = matches!(
            style,
            CursorStyle::Default | CursorStyle::BlinkBlock | CursorStyle::BlinkUnderline | CursorStyle::BlinkVerticalBar
        );
        let show_cursor = !screen.hide_cursor()
            && (0..rows as i64).contains(&cur_row)
            && (!self.focused || !blinks || self.blink_on);
        let focused = self.focused;
        let sel = self.sel.filter(|s| !s.is_empty()).map(|s| s.range());
        let frame = &mut self.r.cur;
        if frame.len() != rows * cols {
            return;
        }

        for r in 0..rows {
            let line = r as i64 - off;
            let span = sel.and_then(|range| sel_span(range, line, cols as u16));
            let mut prev_bg = pal.bg;
            for c in 0..cols {
                let (mut fg, mut bg, mut flags, mut chr, mut extra) = (pal.fg, pal.bg, 0u8, ' ', None);
                if let Some(cell) = screen.cell(r as u16, c as u16) {
                    if cell.is_wide_continuation() {
                        // Covered by the wide glyph in the previous cell.
                        bg = prev_bg;
                    } else {
                        let text = cell.contents();
                        let mut it = text.chars();
                        if let Some(first) = it.next() {
                            chr = first;
                            if !it.as_str().is_empty() {
                                extra = Some(Box::<str>::from(text));
                            }
                        }
                        fg = pal.resolve(cell.fgcolor(), pal.fg);
                        bg = pal.resolve(cell.bgcolor(), pal.bg);
                        if cell.inverse() {
                            std::mem::swap(&mut fg, &mut bg);
                        }
                        if cell.dim() {
                            fg = blend(fg, bg, 0.5);
                        }
                        if cell.bold() {
                            flags |= F_BOLD;
                        }
                        if cell.italic() {
                            flags |= F_ITALIC;
                        }
                        if cell.underline() {
                            flags |= F_UNDERLINE;
                        }
                    }
                }
                if let Some((a, b)) = span {
                    if (a..b).contains(&(c as u16)) {
                        fg = pal.selection_fg;
                        bg = pal.selection_bg;
                    }
                }
                if show_cursor && r as i64 == cur_row && c as u16 == ccol {
                    if !focused {
                        flags |= F_CURSOR_OUTLINE;
                    } else {
                        match style {
                            CursorStyle::BlinkUnderline | CursorStyle::SteadyUnderline => flags |= F_CURSOR_UNDERLINE,
                            CursorStyle::BlinkVerticalBar | CursorStyle::SteadyVerticalBar => flags |= F_CURSOR_BAR,
                            _ => {
                                fg = pal.cursor_text;
                                bg = pal.cursor;
                            }
                        }
                    }
                }
                prev_bg = bg;
                frame[r * cols + c] = RCell { ch: chr, extra, fg, bg, flags };
            }
        }
    }

    fn update_scrollbar(&self) {
        let s = self.parser.screen();
        let off = s.scrollback();
        let show = off > 0 && !s.alternate_screen();
        let _ = self.scrollbar.class_list().toggle_with_force("visible", show);
        if show {
            let len = s.scrollback_len();
            let total = (len + usize::from(self.rows)) as f64;
            let top = (len.saturating_sub(off)) as f64 / total * 100.0;
            let height = (f64::from(self.rows) / total * 100.0).max(4.0);
            let style = self.thumb.style();
            let _ = style.set_property("top", &format!("{top:.3}%"));
            let _ = style.set_property("height", &format!("{height:.3}%"));
        }
    }

    /// Keeps the hidden textarea under the cursor so IME popups appear in
    /// the right place.
    fn place_input(&self) {
        let (row, col) = self.parser.screen().cursor_position();
        let m = self.r.m;
        let x = f64::from(self.canvas.offset_left()) + f64::from(col) * m.cw / m.dpr;
        let y = f64::from(self.canvas.offset_top()) + f64::from(row) * m.ch / m.dpr;
        let style = self.input.style();
        let _ = style.set_property("left", &format!("{x:.1}px"));
        let _ = style.set_property("top", &format!("{y:.1}px"));
        let _ = style.set_property("height", &format!("{:.1}px", m.ch / m.dpr));
        let _ = style.set_property("font-size", &format!("{}px", m.font_px));
    }

    // ---- focus & cursor blink ---------------------------------------

    pub fn focus(&self) {
        let _ = self.input.focus();
    }

    pub fn set_focused(&mut self, focused: bool) {
        if self.focused != focused {
            self.focused = focused;
            self.activity();
        }
    }

    fn activity(&mut self) {
        self.last_activity = dom::now();
        self.blink_on = true;
        self.dirty = true;
    }

    pub fn blink_tick(&mut self, now: f64) {
        if !self.focused {
            return;
        }
        let next = if now - self.last_activity > BLINK_TIMEOUT_MS { true } else { !self.blink_on };
        if next != self.blink_on {
            self.blink_on = next;
            self.dirty = true;
        }
    }

    // ---- input ---------------------------------------------------------

    fn user_input(&mut self) {
        if self.parser.screen().scrollback() > 0 {
            self.parser.screen_mut().set_scrollback(0);
        }
        self.activity();
    }

    pub fn key_bytes(&mut self, k: &KeyInput) -> Option<Vec<u8>> {
        let bytes = keys::encode(k, self.parser.screen().application_cursor())?;
        self.user_input();
        Some(bytes)
    }

    pub fn text_bytes(&mut self, text: &str) -> Vec<u8> {
        self.user_input();
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }

    pub fn paste_bytes(&mut self, text: &str) -> Vec<u8> {
        self.user_input();
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.parser.screen().bracketed_paste() {
            format!("\x1b[200~{}\x1b[201~", text.replace("\x1b[201~", "")).into_bytes()
        } else {
            text.into_bytes()
        }
    }

    // ---- scrollback ----------------------------------------------------

    pub fn scroll_lines(&mut self, n: i64) {
        let s = self.parser.screen_mut();
        let off = s.scrollback() as i64;
        s.set_scrollback((off + n).max(0) as usize);
        self.dirty = true;
    }

    pub fn scroll_pages(&mut self, n: i64) {
        self.scroll_lines(n * (i64::from(self.rows) - 1).max(1));
    }

    pub fn scroll_to_top(&mut self) {
        self.parser.screen_mut().set_scrollback(usize::MAX);
        self.dirty = true;
    }

    pub fn scroll_to_bottom(&mut self) {
        self.parser.screen_mut().set_scrollback(0);
        self.dirty = true;
    }

    // ---- mouse ---------------------------------------------------------

    /// (row, col) under the pointer. With `boundary`, the column is the
    /// nearest gap between cells (for character selection).
    fn grid_pos(&self, p: &Pointer, boundary: bool) -> (u16, u16) {
        let rect = self.canvas.get_bounding_client_rect();
        let m = self.r.m;
        let x = (p.x - rect.left()) * m.dpr / m.cw;
        let y = (p.y - rect.top()) * m.dpr / m.ch;
        let cols = f64::from(self.cols);
        let col = if boundary { x.round().clamp(0.0, cols) } else { x.floor().clamp(0.0, cols - 1.0) };
        let row = y.floor().clamp(0.0, f64::from(self.rows) - 1.0);
        (row as u16, col as u16)
    }

    fn line_of(&self, row: u16) -> i64 {
        i64::from(row) - self.parser.screen().scrollback() as i64
    }

    pub fn dragging(&self) -> bool {
        !matches!(self.drag, Drag::None)
    }

    pub fn mouse_down(&mut self, p: Pointer) -> Option<Vec<u8>> {
        self.focus();
        let mode = self.parser.screen().mouse_protocol_mode();
        if mode != MouseProtocolMode::None && !p.shift {
            let button = match p.button {
                0 => 0,
                1 => 1,
                2 => 2,
                _ => return None,
            };
            let (row, col) = self.grid_pos(&p, false);
            self.drag = Drag::Report(button);
            self.last_report = Some((row, col));
            return self.mouse_report(button, row, col, false, &p);
        }
        match p.button {
            0 => {
                let (row, col_b) = self.grid_pos(&p, true);
                let (_, col_c) = self.grid_pos(&p, false);
                let line = self.line_of(row);
                let mode = match p.detail {
                    2 => SelMode::Word,
                    d if d >= 3 => SelMode::Line,
                    _ => SelMode::Char,
                };
                let bounds = self.sel_bounds(mode, line, col_b, col_c);
                let extend = p.shift && mode == SelMode::Char;
                match self.sel.as_mut().filter(|_| extend) {
                    // Shift+click extends the current selection.
                    Some(sel) => sel.head = bounds,
                    None => self.sel = Some(Selection { anchor: bounds, head: bounds, mode }),
                }
                self.drag = Drag::Select;
                self.dirty = true;
                None
            }
            1 => {
                let text = self.primary.clone();
                (!text.is_empty()).then(|| self.paste_bytes(&text))
            }
            _ => None,
        }
    }

    pub fn mouse_move(&mut self, p: Pointer) -> Option<Vec<u8>> {
        let mode = self.parser.screen().mouse_protocol_mode();
        match self.drag {
            Drag::Select => {
                let sel_mode = self.sel?.mode;
                let rect = self.canvas.get_bounding_client_rect();
                if p.y < rect.top() {
                    self.scroll_lines(1);
                } else if p.y > rect.bottom() {
                    self.scroll_lines(-1);
                }
                let (row, col_b) = self.grid_pos(&p, true);
                let (_, col_c) = self.grid_pos(&p, false);
                let line = self.line_of(row);
                let bounds = self.sel_bounds(sel_mode, line, col_b, col_c);
                if let Some(sel) = &mut self.sel {
                    sel.head = bounds;
                }
                self.dirty = true;
                None
            }
            Drag::Report(button) => {
                if !matches!(mode, MouseProtocolMode::ButtonMotion | MouseProtocolMode::AnyMotion) {
                    return None;
                }
                let (row, col) = self.grid_pos(&p, false);
                if self.last_report == Some((row, col)) {
                    return None;
                }
                self.last_report = Some((row, col));
                self.mouse_report(button + 32, row, col, false, &p)
            }
            Drag::None => {
                if mode != MouseProtocolMode::AnyMotion {
                    return None;
                }
                let (row, col) = self.grid_pos(&p, false);
                if self.last_report == Some((row, col)) {
                    return None;
                }
                self.last_report = Some((row, col));
                self.mouse_report(3 + 32, row, col, false, &p)
            }
        }
    }

    pub fn mouse_up(&mut self, p: Pointer) -> Option<Vec<u8>> {
        match std::mem::replace(&mut self.drag, Drag::None) {
            Drag::Select => {
                match self.sel {
                    Some(sel) if sel.is_empty() => {
                        self.sel = None;
                        self.dirty = true;
                    }
                    Some(_) => {
                        if let Some(text) = self.selection_text() {
                            self.primary = text;
                        }
                    }
                    None => {}
                }
                None
            }
            Drag::Report(button) => {
                if self.parser.screen().mouse_protocol_mode() == MouseProtocolMode::Press {
                    return None;
                }
                let (row, col) = self.grid_pos(&p, false);
                self.mouse_report(button, row, col, true, &p)
            }
            Drag::None => None,
        }
    }

    pub fn wheel(&mut self, w: Wheel) -> Option<Vec<u8>> {
        let lines = match w.mode {
            1 => w.delta,                         // DOM_DELTA_LINE
            2 => w.delta * f64::from(self.rows), // DOM_DELTA_PAGE
            _ => w.delta / 33.0,                  // pixels: ~3 lines per notch
        };
        self.wheel_acc += lines;
        let n = self.wheel_acc.trunc() as i64;
        if n == 0 {
            return None;
        }
        self.wheel_acc -= n as f64;
        let count = n.unsigned_abs().min(20) as usize;
        let screen = self.parser.screen();
        if screen.mouse_protocol_mode() != MouseProtocolMode::None && !w.ptr.shift {
            let (row, col) = self.grid_pos(&w.ptr, false);
            let button = if n < 0 { 64 } else { 65 };
            let one = self.mouse_report(button, row, col, false, &w.ptr)?;
            return Some(one.repeat(count));
        }
        if screen.alternate_screen() {
            // Like VTE: in full-screen programs without mouse support the
            // wheel sends arrow keys.
            let seq = match (n < 0, screen.application_cursor()) {
                (true, false) => "\x1b[A",
                (true, true) => "\x1bOA",
                (false, false) => "\x1b[B",
                (false, true) => "\x1bOB",
            };
            return Some(seq.repeat(count).into_bytes());
        }
        self.scroll_lines(-n);
        None
    }

    fn mouse_report(&self, button: u8, row: u16, col: u16, release: bool, p: &Pointer) -> Option<Vec<u8>> {
        let screen = self.parser.screen();
        let mut code = button;
        if screen.mouse_protocol_mode() != MouseProtocolMode::Press {
            if p.shift {
                code |= 4;
            }
            if p.alt {
                code |= 8;
            }
            if p.ctrl {
                code |= 16;
            }
        }
        let (x, y) = (u32::from(col) + 1, u32::from(row) + 1);
        let encoding = screen.mouse_protocol_encoding();
        if encoding == MouseProtocolEncoding::Sgr {
            let fin = if release { 'm' } else { 'M' };
            return Some(format!("\x1b[<{code};{x};{y}{fin}").into_bytes());
        }
        let b = if release { (code & (4 | 8 | 16)) | 3 } else { code };
        let mut out = b"\x1b[M".to_vec();
        out.push(32 + b);
        for v in [x + 32, y + 32] {
            if encoding == MouseProtocolEncoding::Utf8 {
                let c = char::from_u32(v).filter(|_| v < 2048)?;
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            } else {
                out.push(u8::try_from(v).ok()?);
            }
        }
        Some(out)
    }

    // ---- selection -----------------------------------------------------

    fn sel_bounds(&mut self, mode: SelMode, line: i64, col_b: u16, col_c: u16) -> ((i64, u16), (i64, u16)) {
        match mode {
            SelMode::Char => ((line, col_b), (line, col_b)),
            SelMode::Line => ((line, 0), (line, self.cols)),
            SelMode::Word => {
                let cols = self.cols;
                let chars: Vec<char> = self
                    .with_line(line, |s, row| {
                        let mut out = Vec::with_capacity(usize::from(cols));
                        for c in 0..cols {
                            let ch = match s.cell(row, c) {
                                Some(cell) if cell.is_wide_continuation() => *out.last().unwrap_or(&' '),
                                Some(cell) => cell.contents().chars().next().unwrap_or(' '),
                                None => ' ',
                            };
                            out.push(ch);
                        }
                        out
                    })
                    .unwrap_or_default();
                let col = usize::from(col_c);
                if col >= chars.len() {
                    return ((line, col_c), (line, col_c + 1));
                }
                let class = |c: char| -> u8 {
                    if c.is_whitespace() {
                        0
                    } else if c.is_alphanumeric() || WORD_CHARS.contains(c) {
                        1
                    } else {
                        2
                    }
                };
                let k = class(chars[col]);
                let (mut a, mut b) = (col, col + 1);
                if k != 2 {
                    while a > 0 && class(chars[a - 1]) == k {
                        a -= 1;
                    }
                    while b < chars.len() && class(chars[b]) == k {
                        b += 1;
                    }
                }
                ((line, a as u16), (line, b as u16))
            }
        }
    }

    /// Runs `f` with the screen scrolled so that `line` is visible, then
    /// restores the view.
    fn with_line<R>(&mut self, line: i64, f: impl FnOnce(&vt100::Screen, u16) -> R) -> Option<R> {
        let rows = i64::from(self.rows);
        let screen = self.parser.screen_mut();
        let saved = screen.scrollback();
        let mut row = line + saved as i64;
        let moved = !(0..rows).contains(&row);
        if moved {
            screen.set_scrollback(if line < 0 { line.unsigned_abs() as usize } else { 0 });
            row = line + screen.scrollback() as i64;
        }
        let out = (0..rows).contains(&row).then(|| f(&*screen, row as u16));
        if moved {
            screen.set_scrollback(saved);
        }
        out
    }

    pub fn selection_text(&mut self) -> Option<String> {
        let sel = self.sel.filter(|s| !s.is_empty())?;
        let ((l0, c0), (l1, c1)) = sel.range();
        let cols = self.cols;
        let mut out = String::new();
        for line in l0..=l1 {
            let a = if line == l0 { c0 } else { 0 };
            let b = if line == l1 { c1 } else { cols };
            let (text, wrapped) = self
                .with_line(line, |s, row| {
                    let mut t = String::new();
                    for c in a..b.min(cols) {
                        if let Some(cell) = s.cell(row, c) {
                            if cell.is_wide_continuation() {
                                continue;
                            }
                            let txt = cell.contents();
                            t.push_str(if txt.is_empty() { " " } else { txt });
                        }
                    }
                    (t, s.row_wrapped(row))
                })
                .unwrap_or_default();
            let joined = wrapped && line != l1 && b == cols;
            out.push_str(if joined { text.as_str() } else { text.trim_end() });
            if line != l1 && !joined {
                out.push('\n');
            }
        }
        (!out.is_empty()).then_some(out)
    }

    // ---- banner ----------------------------------------------------------

    /// Shows a message over the terminal. `kind` is a CSS modifier
    /// (`busy`, `error`, `info`); `actions` are (data-action, label).
    pub fn show_banner(&self, kind: &str, message: &str, actions: &[(&str, &str)]) {
        self.banner.set_inner_html("");
        self.banner.set_class_name(&format!("term-banner {kind}"));
        if kind == "busy" {
            let _ = self.banner.append_child(&el("span", "spinner"));
        }
        let _ = self.banner.append_child(&dom::text("span", "msg", message));
        for (i, (action, label)) in actions.iter().enumerate() {
            let class = if i == 0 { "pill suggested" } else { "pill" };
            let b = dom::text("button", class, label);
            let _ = b.set_attribute("data-action", action);
            let _ = self.banner.append_child(&b);
        }
    }

    pub fn hide_banner(&self) {
        self.banner.set_class_name("term-banner hidden");
    }

    /// A small message at the bottom of the terminal, like AdwToast, with an
    /// optional progress bar (0..=1) and one button (data-action, label).
    pub fn show_toast(&self, kind: &str, message: &str, progress: Option<f64>, action: Option<(&str, &str)>) {
        let t = &self.toast;
        t.set_inner_html("");
        t.set_class_name(&format!("term-toast {kind}"));
        let _ = t.append_child(&dom::text("div", "msg", message));
        let _ = t.set_attribute("title", message);
        if let Some((act, label)) = action {
            let b = dom::text("button", "toast-btn", label);
            let _ = b.set_attribute("data-action", act);
            let _ = t.append_child(&b);
        }
        if let Some(p) = progress {
            let bar = el("div", "bar");
            let _ = bar.style().set_property("width", &format!("{:.2}%", (p.clamp(0.0, 1.0) * 100.0)));
            let _ = t.append_child(&bar);
        }
    }

    pub fn hide_toast(&self) {
        dom::set_hidden(&self.toast, true);
    }
}
