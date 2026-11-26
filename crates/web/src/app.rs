//! Application state: saved servers, tabs, node connections.
//!
//! Every DOM/WebSocket callback turns into a `Msg` and goes through
//! `dispatch`, which runs them one at a time against the single `App`.
//! Events fired while a message is being handled (focus changes, for
//! instance) are queued rather than re-entering the state.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::collections::{HashMap, VecDeque};

use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{Event, HtmlElement, HtmlInputElement, KeyboardEvent, MouseEvent, ResizeObserver};

use crate::dom::{self, by_id, el, Interval, Listener};
use crate::history::{self, History};
use crate::net::{Conn, NetEvent};
use crate::store::{self, Server};
use crate::term::keys::{self, Action, KeyInput};
use crate::term::{Pointer, TermEv, Terminal};
use proto::{ClientMsg, NodeMsg};

/// Zoom levels, as GNOME Terminal/Ptyxis step through them.
const ZOOM: [f64; 11] = [0.5787, 0.6944, 0.8333, 0.9091, 1.0, 1.0909, 1.2, 1.44, 1.728, 2.0736, 2.48832];
const ZOOM_DEFAULT: usize = 4;
/// 11pt, the GNOME default monospace size.
const BASE_FONT_PX: f64 = 11.0 * 96.0 / 72.0;
const PROBE_TIMEOUT_MS: i32 = 6000;

pub enum Msg {
    Init,
    ShowHome,
    NewTab,
    ActivateTab(u32),
    CloseTab(u32),
    Connect(String),
    RemoveServer(String),
    AddServer,
    Reconnect(u32),
    ProbeAll,
    ProbeTimeout(u32),
    Net(u32, NetEvent),
    Term(u32, TermEv),
    WindowMouseMove(Pointer),
    WindowMouseUp(Pointer),
    GlobalKey(KeyInput),
    Frame,
    Blink,
    Resized,
    /// The SSH field and its history list.
    SshInput,
    SshFocus,
    SshBlur,
    SshKey(KeyboardEvent),
    HistPick(usize),
    HistForget(usize),
    /// Another window changed the shell history.
    ShellHistoryChanged,
    DownloadShellHistory,
    ClearShellHistory,
    TlsToggled,
    /// Open the node's https page so the browser can accept its certificate.
    TrustCert(String),
    TrustTab(u32),
    EditServer(String),
    CancelEdit,
    RetryTick(u32, u32),
    StopRetry(u32),
    UploadCancel(u32),
    UploadReadFailed(u32, String),
    ToastDismiss(u32),
    ToastExpire(u32, u32),
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static QUEUE: RefCell<VecDeque<Msg>> = const { RefCell::new(VecDeque::new()) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

pub fn dispatch(msg: Msg) {
    QUEUE.with(|q| q.borrow_mut().push_back(msg));
    if BUSY.with(|b| b.replace(true)) {
        return; // the outer dispatch will get to it
    }
    while let Some(next) = QUEUE.with(|q| q.borrow_mut().pop_front()) {
        APP.with(|a| {
            if let Some(app) = a.borrow_mut().as_mut() {
                app.update(next);
            }
        });
    }
    BUSY.with(|b| b.set(false));
}

pub fn start() {
    let app = App::new();
    APP.with(|a| *a.borrow_mut() = Some(app));
    dispatch(Msg::Init);
}

#[derive(Clone, Debug)]
enum Status {
    Unknown,
    Checking,
    Online { node: String, user: String, sessions: usize, clients: usize },
    AuthFailed(String),
    Offline(String),
}

struct Probe {
    server_id: String,
    token: String,
    conn: Conn,
}

#[derive(Clone, Debug, PartialEq)]
enum TabState {
    Connecting,
    Running,
    Exited,
    Failed,
}

struct Tab {
    id: u32,
    server: Server,
    term: Terminal,
    conn: Option<Conn>,
    conn_id: u32,
    state: TabState,
    /// Window title set by the shell (OSC 0/2), like Ptyxis shows.
    title: String,
    node_label: String,
    bell: bool,
    /// The node's id for the running session (uploads name it).
    session: Option<u64>,
    upload: Option<Upload>,
    /// Files waiting for the current upload to finish.
    queue: VecDeque<web_sys::File>,
    /// Position in the current batch of dropped files, for "2 of 5".
    batch: (usize, usize),
    /// Bumped on every toast so a stale auto-hide timer does nothing.
    toast_seq: u32,
    retry: Retry,
    /// The shell history went with `Open`: the node may send commands this
    /// tab ran, and takes the other tabs' ones.
    history: bool,
}

/// Automatic reconnects (for servers with "reconnect automatically").
#[derive(Default)]
struct Retry {
    /// Failed attempts in a row; sets the delay.
    attempt: u32,
    /// Seconds left before the next attempt, while counting down.
    countdown: Option<u32>,
    /// Bumped to invalidate pending timer ticks.
    seq: u32,
    /// When the last session became ready (ms).
    ready_at: f64,
    /// The person said stop.
    stopped: bool,
    /// What went wrong, for the banner.
    why: String,
}

/// Seconds to wait before reconnect attempt `n` (0-based).
fn backoff(n: u32) -> u32 {
    [2, 4, 8, 15, 30][(n as usize).min(4)]
}

/// One file on its way to the node, over a connection of its own.
struct Upload {
    conn_id: u32,
    conn: Conn,
    file: web_sys::File,
    name: String,
    size: f64,
    /// Where the node said it goes, once it did.
    dest: Option<String>,
    remote: bool,
    bytes: f64,
    started: f64,
    cancel: Rc<Cell<bool>>,
}

impl Tab {
    /// What this tab connects to: the ssh target, or the server's name.
    fn label_target(&self) -> String {
        self.server.ssh_cmd().map(|c| c.target()).unwrap_or_else(|| self.server.name.clone())
    }

    fn label(&self) -> String {
        if self.title.trim().is_empty() {
            self.label_target()
        } else {
            self.title.clone()
        }
    }

    fn send_bytes(&self, data: &[u8]) {
        if let (Some(conn), TabState::Running) = (&self.conn, &self.state) {
            conn.send_bytes(data);
        }
    }
}

/// The history list under the SSH field.
struct HistView {
    /// What it shows, newest first.
    shown: Vec<String>,
    /// The highlighted row (arrow keys).
    sel: Option<usize>,
}

/// Rows the history list shows at most; typing narrows it down.
const HIST_SHOWN: usize = 200;

struct Ui {
    home: HtmlElement,
    terms: HtmlElement,
    tabs: HtmlElement,
    home_btn: HtmlElement,
    new_tab_btn: HtmlElement,
    server_list: HtmlElement,
    f_name: HtmlInputElement,
    f_url: HtmlInputElement,
    f_token: HtmlInputElement,
    f_ssh: HtmlInputElement,
    f_ssh_preview: HtmlElement,
    f_ssh_history: HtmlElement,
    f_retry: HtmlInputElement,
    f_tls: HtmlInputElement,
    f_tls_warn: HtmlElement,
    f_submit: HtmlElement,
    f_cancel: HtmlElement,
    form_title: HtmlElement,
    f_error: HtmlElement,
    sh_count: HtmlElement,
    sh_actions: HtmlElement,
    sh_download: HtmlElement,
    sh_clear: HtmlElement,
}

pub struct App {
    ui: Ui,
    servers: Vec<Server>,
    status: HashMap<String, Status>,
    probes: HashMap<u32, Probe>,
    /// Upload connection id -> tab id.
    uploads: HashMap<u32, u32>,
    /// The server being edited in the form, if any.
    editing: Option<String>,
    /// Every ssh line saved in a server entry, newest first.
    ssh_history: History,
    /// The history list under the SSH field, while it's open.
    hist: Option<HistView>,
    /// Commands shell tabs ran, oldest first: the history every shell tab gets.
    shell_history: Vec<String>,
    /// Whether the browser was asked to keep this site's storage.
    asked_to_keep: bool,
    tabs: Vec<Tab>,
    active: Option<u32>,
    next_id: u32,
    zoom: usize,
    frame_pending: bool,
    /// Things whose JS callbacks may still be on the stack; dropped on the
    /// next frame.
    trash: Vec<Box<dyn std::any::Any>>,
    _listeners: Vec<Listener>,
    _timers: Vec<Interval>,
    _resize: (ResizeObserver, Closure<dyn FnMut(JsValue)>),
}

impl App {
    fn new() -> App {
        let ui = Ui {
            home: by_id("home"),
            terms: by_id("terms"),
            tabs: by_id("tabs"),
            home_btn: by_id("home-btn"),
            new_tab_btn: by_id("new-tab-btn"),
            server_list: by_id("server-list"),
            f_name: by_id("f-name"),
            f_url: by_id("f-url"),
            f_token: by_id("f-token"),
            f_ssh: by_id("f-ssh"),
            f_ssh_preview: by_id("f-ssh-preview"),
            f_ssh_history: by_id("f-ssh-history"),
            f_retry: by_id("f-retry"),
            f_tls: by_id("f-tls"),
            f_tls_warn: by_id("f-tls-warn"),
            f_submit: by_id("f-submit"),
            f_cancel: by_id("f-cancel"),
            form_title: by_id("form-title"),
            f_error: by_id("f-error"),
            sh_count: by_id("sh-count"),
            sh_actions: by_id("sh-actions"),
            sh_download: by_id("sh-download"),
            sh_clear: by_id("sh-clear"),
        };
        let win = dom::window();
        let mut ls = Vec::new();

        ls.push(Listener::new::<MouseEvent>(&ui.home_btn, "click", |_| dispatch(Msg::ShowHome)));
        ls.push(Listener::new::<MouseEvent>(&ui.new_tab_btn, "click", |_| dispatch(Msg::NewTab)));
        ls.push(Listener::new::<Event>(&by_id::<HtmlElement>("add-form"), "submit", |ev| {
            ev.prevent_default();
            dispatch(Msg::AddServer);
        }));
        ls.push(Listener::new::<MouseEvent>(&ui.server_list, "click", |ev| {
            let Some(row) = dom::closest(&ev, "[data-id]") else { return };
            let Some(id) = row.get_attribute("data-id") else { return };
            let action = dom::closest(&ev, "[data-action]").and_then(|b| b.get_attribute("data-action"));
            match action.as_deref() {
                Some("remove") => dispatch(Msg::RemoveServer(id)),
                Some("edit") => dispatch(Msg::EditServer(id)),
                Some("trust") => dispatch(Msg::TrustCert(id)),
                _ => dispatch(Msg::Connect(id)),
            }
        }));
        ls.push(Listener::new::<Event>(&ui.f_ssh, "input", |_| dispatch(Msg::SshInput)));
        ls.push(Listener::new::<Event>(&ui.f_ssh, "focus", |_| dispatch(Msg::SshFocus)));
        ls.push(Listener::new::<Event>(&ui.f_ssh, "blur", |_| dispatch(Msg::SshBlur)));
        ls.push(Listener::new::<KeyboardEvent>(&ui.f_ssh, "keydown", |ev| dispatch(Msg::SshKey(ev))));
        // Clicking the list leaves the focus in the field.
        ls.push(Listener::new::<MouseEvent>(&ui.f_ssh_history, "mousedown", |ev| ev.prevent_default()));
        ls.push(Listener::new::<MouseEvent>(&ui.f_ssh_history, "click", |ev| {
            let Some(i) = dom::closest(&ev, "[data-hist]")
                .and_then(|r| r.get_attribute("data-hist"))
                .and_then(|s| s.parse::<usize>().ok())
            else {
                return;
            };
            if dom::closest(&ev, "[data-action=forget]").is_some() {
                dispatch(Msg::HistForget(i));
            } else {
                dispatch(Msg::HistPick(i));
            }
        }));
        ls.push(Listener::new::<Event>(&ui.f_tls, "change", |_| dispatch(Msg::TlsToggled)));
        ls.push(Listener::new::<MouseEvent>(&ui.sh_download, "click", |_| dispatch(Msg::DownloadShellHistory)));
        ls.push(Listener::new::<MouseEvent>(&ui.sh_clear, "click", |_| dispatch(Msg::ClearShellHistory)));
        ls.push(Listener::new::<web_sys::StorageEvent>(&win, "storage", |ev| {
            // Only other windows' changes come here; a cleared storage has no key.
            if ev.key().is_none_or(|k| store::is_shell_history_key(&k)) {
                dispatch(Msg::ShellHistoryChanged);
            }
        }));
        ls.push(Listener::new::<MouseEvent>(&ui.f_cancel, "click", |_| dispatch(Msg::CancelEdit)));
        ls.push(Listener::new::<MouseEvent>(&ui.tabs, "click", |ev| {
            let Some(id) = dom::closest(&ev, "[data-tab]")
                .and_then(|t| t.get_attribute("data-tab"))
                .and_then(|s| s.parse::<u32>().ok())
            else {
                return;
            };
            if dom::closest(&ev, "[data-action=close]").is_some() {
                dispatch(Msg::CloseTab(id));
            } else {
                dispatch(Msg::ActivateTab(id));
            }
        }));
        // Middle-click closes a tab, as in GTK tab bars.
        ls.push(Listener::new::<MouseEvent>(&ui.tabs, "auxclick", |ev| {
            if ev.button() != 1 {
                return;
            }
            if let Some(id) = dom::closest(&ev, "[data-tab]")
                .and_then(|t| t.get_attribute("data-tab"))
                .and_then(|s| s.parse::<u32>().ok())
            {
                ev.prevent_default();
                dispatch(Msg::CloseTab(id));
            }
        }));
        ls.push(Listener::new::<MouseEvent>(&ui.tabs, "mousedown", |ev| {
            if ev.button() == 1 {
                ev.prevent_default(); // no autoscroll
            }
        }));
        ls.push(Listener::new::<MouseEvent>(&win, "mousemove", |ev| {
            if ev.buttons() != 0 {
                dispatch(Msg::WindowMouseMove(Pointer::from_event(&ev)));
            }
        }));
        ls.push(Listener::new::<MouseEvent>(&win, "mouseup", |ev| {
            dispatch(Msg::WindowMouseUp(Pointer::from_event(&ev)));
        }));
        // Shortcuts while focus is outside a terminal (e.g. on the server list).
        ls.push(Listener::new::<KeyboardEvent>(&win, "keydown", |ev| {
            let in_field = dom::closest(&ev, "input, textarea, select").is_some();
            if in_field {
                return;
            }
            let k = KeyInput::from_event(&ev);
            if keys::shortcut(&k).is_some() {
                ev.prevent_default();
                dispatch(Msg::GlobalKey(k));
            }
        }));
        // Warn before closing the page while shells are running, as Ptyxis
        // asks before closing a window with running processes.
        // A file dropped outside a terminal must not replace the page.
        for kind in ["dragover", "drop"] {
            ls.push(Listener::new::<web_sys::DragEvent>(&win, kind, |ev| {
                if crate::upload::has_files(ev.data_transfer()) {
                    ev.prevent_default();
                    if let Some(dt) = ev.data_transfer() {
                        if ev.type_() == "dragover" && dom::closest(&ev, ".term-view").is_none() {
                            dt.set_drop_effect("none");
                        }
                    }
                }
            }));
        }
        ls.push(Listener::new::<Event>(&win, "beforeunload", |ev| {
            let running = APP.with(|a| {
                a.try_borrow()
                    .ok()
                    .and_then(|a| a.as_ref().map(|a| a.tabs.iter().any(|t| t.state == TabState::Running)))
                    .unwrap_or(false)
            });
            if running {
                ev.prevent_default();
                let _ = js_sys::Reflect::set(&ev, &"returnValue".into(), &"".into());
            }
        }));

        let resize_cb = Closure::<dyn FnMut(JsValue)>::new(|_| dispatch(Msg::Resized));
        let observer = ResizeObserver::new(resize_cb.as_ref().unchecked_ref()).expect("ResizeObserver");
        observer.observe(&ui.terms);

        let timers = vec![
            // GNOME's cursor blink: 1.2 s cycle.
            Interval::new(600, || dispatch(Msg::Blink)),
            Interval::new(15_000, || dispatch(Msg::ProbeAll)),
        ];

        store::migrate();
        let servers = store::load_servers();
        let ssh_history = match store::load_ssh_history() {
            Some(saved) => History::new(saved),
            // The first start with a history: it begins with the saved servers' lines.
            None => {
                let mut h = History::default();
                for s in &servers {
                    h.remember(&s.ssh);
                }
                store::save_ssh_history(h.entries());
                h
            }
        };
        App {
            ui,
            servers,
            status: HashMap::new(),
            probes: HashMap::new(),
            uploads: HashMap::new(),
            editing: None,
            ssh_history,
            hist: None,
            shell_history: store::load_shell_history(),
            asked_to_keep: false,
            tabs: Vec::new(),
            active: None,
            next_id: 1,
            zoom: store::load_font_scale().filter(|z| *z < ZOOM.len()).unwrap_or(ZOOM_DEFAULT),
            frame_pending: false,
            trash: Vec::new(),
            _listeners: ls,
            _timers: timers,
            _resize: (observer, resize_cb),
        }
    }

    fn next_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn font_px(&self) -> f64 {
        BASE_FONT_PX * ZOOM[self.zoom]
    }

    fn request_frame(&mut self) {
        if !self.frame_pending {
            self.frame_pending = true;
            dom::request_frame(|| dispatch(Msg::Frame));
        }
    }

    fn tab_index(&self, id: u32) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn active_index(&self) -> Option<usize> {
        self.active.and_then(|id| self.tab_index(id))
    }

    fn update(&mut self, msg: Msg) {
        match msg {
            Msg::Init => {
                self.render_shell_history();
                self.render_servers();
                self.show_home();
            }
            Msg::ShowHome => self.show_home(),
            Msg::NewTab => match self.active_index() {
                Some(i) => {
                    let sid = self.tabs[i].server.id.clone();
                    self.open_tab(&sid);
                }
                None => self.show_home(),
            },
            Msg::ActivateTab(id) => self.activate(id),
            Msg::CloseTab(id) => self.close_tab(id),
            Msg::Connect(sid) => self.open_tab(&sid),
            Msg::RemoveServer(sid) => self.remove_server(&sid),
            Msg::AddServer => self.add_server(),
            Msg::Reconnect(id) => {
                if let Some(i) = self.tab_index(id) {
                    let r = &mut self.tabs[i].retry;
                    r.countdown = None;
                    r.seq += 1;
                    r.stopped = false;
                }
                self.connect(id)
            }
            Msg::SshInput => {
                self.ssh_preview();
                self.hist_show();
            }
            Msg::SshFocus => {
                if self.hist.is_none() {
                    self.hist_show();
                }
            }
            Msg::SshBlur => self.hist_close(),
            Msg::SshKey(ev) => self.ssh_key(&ev),
            Msg::HistPick(i) => self.hist_pick(i),
            Msg::HistForget(i) => self.hist_forget(i),
            Msg::ShellHistoryChanged => {
                self.shell_history = store::load_shell_history();
                self.render_shell_history();
            }
            Msg::DownloadShellHistory => self.download_shell_history(),
            Msg::ClearShellHistory => self.clear_shell_history(),
            Msg::TlsToggled => {
                dom::set_hidden(&self.ui.f_tls_warn, self.ui.f_tls.checked());
            }
            Msg::TrustTab(id) => {
                if let Some(url) = self.tab_index(id).and_then(|i| store::trust_url(&self.tabs[i].server.url)) {
                    let _ = dom::window().open_with_url_and_target(&url, "_blank");
                }
            }
            Msg::TrustCert(sid) => {
                let url = self.servers.iter().find(|s| s.id == sid).and_then(|s| store::trust_url(&s.url));
                if let Some(url) = url {
                    let _ = dom::window().open_with_url_and_target(&url, "_blank");
                }
            }
            Msg::EditServer(sid) => self.edit_server(&sid),
            Msg::CancelEdit => self.reset_form(),
            Msg::RetryTick(id, seq) => self.retry_tick(id, seq),
            Msg::StopRetry(id) => {
                if let Some(i) = self.tab_index(id) {
                    let tab = &mut self.tabs[i];
                    tab.retry.stopped = true;
                    tab.retry.countdown = None;
                    tab.retry.seq += 1;
                    let msg = format!("Stopped reconnecting to {}.", tab.server.name);
                    tab.term.show_banner("error", &msg, &[("reconnect", "Reconnect"), ("close", "Close Tab")]);
                }
            }
            Msg::ProbeAll => {
                if self.active.is_none() {
                    self.probe_all();
                }
            }
            Msg::ProbeTimeout(cid) => {
                if let Some(p) = self.probes.remove(&cid) {
                    self.status.insert(p.server_id.clone(), Status::Offline("no answer".into()));
                    self.trash.push(Box::new(p));
                    self.render_servers();
                    self.request_frame();
                }
            }
            Msg::Net(cid, ev) => self.on_net(cid, ev),
            Msg::Term(id, ev) => self.on_term(id, ev),
            Msg::WindowMouseMove(p) => {
                if let Some(i) = self.active_index() {
                    let tab = &mut self.tabs[i];
                    if tab.term.dragging() {
                        if let Some(bytes) = tab.term.mouse_move(p) {
                            tab.send_bytes(&bytes);
                        }
                        self.request_frame();
                    }
                }
            }
            Msg::WindowMouseUp(p) => {
                if let Some(i) = self.active_index() {
                    let tab = &mut self.tabs[i];
                    if tab.term.dragging() {
                        if let Some(bytes) = tab.term.mouse_up(p) {
                            tab.send_bytes(&bytes);
                        }
                        self.request_frame();
                    }
                }
            }
            Msg::GlobalKey(k) => {
                if let Some(action) = keys::shortcut(&k) {
                    self.run_action(action);
                }
            }
            Msg::Frame => {
                self.frame_pending = false;
                self.trash.clear();
                if let Some(i) = self.active_index() {
                    self.tabs[i].term.render();
                }
            }
            Msg::Blink => {
                if let Some(i) = self.active_index() {
                    self.tabs[i].term.blink_tick(dom::now());
                    if self.tabs[i].term.needs_render() {
                        self.request_frame();
                    }
                }
            }
            Msg::Resized => self.fit_active(),
            Msg::UploadCancel(tab) => self.cancel_uploads(tab, "Upload cancelled"),
            Msg::UploadReadFailed(cid, why) => {
                if let Some(&tab) = self.uploads.get(&cid) {
                    self.upload_failed(tab, &format!("Can't read the file: {why}"));
                }
            }
            Msg::ToastDismiss(tab) => {
                if let Some(i) = self.tab_index(tab) {
                    self.tabs[i].term.hide_toast();
                    self.tabs[i].term.focus();
                }
            }
            Msg::ToastExpire(tab, seq) => {
                if let Some(i) = self.tab_index(tab) {
                    let t = &self.tabs[i];
                    if t.toast_seq == seq && t.upload.is_none() {
                        t.term.hide_toast();
                    }
                }
            }
        }
    }

    // ---- views -------------------------------------------------------------

    fn show_home(&mut self) {
        self.active = None;
        dom::set_hidden(&self.ui.home, false);
        for t in &self.tabs {
            t.term.set_visible(false);
        }
        self.render_tabs();
        self.probe_all();
        dom::document().set_title("web-terminal");
        if let Some(first) = dom::document().query_selector("#server-list button").ok().flatten() {
            let _ = first.unchecked_into::<HtmlElement>().focus();
        }
    }

    fn activate(&mut self, id: u32) {
        let Some(i) = self.tab_index(id) else { return };
        self.active = Some(id);
        dom::set_hidden(&self.ui.home, true);
        for t in &self.tabs {
            t.term.set_visible(t.id == id);
        }
        let tab = &mut self.tabs[i];
        tab.bell = false;
        if let Some((cols, rows)) = tab.term.fit() {
            if let Some(conn) = &tab.conn {
                conn.send(&ClientMsg::Resize { cols, rows });
            }
        }
        tab.term.invalidate();
        tab.term.focus();
        let title = format!("{} — web-terminal", tab.label());
        dom::document().set_title(&title);
        self.render_tabs();
        self.request_frame();
    }

    fn fit_active(&mut self) {
        if let Some(i) = self.active_index() {
            let tab = &mut self.tabs[i];
            if let Some((cols, rows)) = tab.term.fit() {
                if let Some(conn) = &tab.conn {
                    conn.send(&ClientMsg::Resize { cols, rows });
                }
            }
            if tab.term.needs_render() {
                self.request_frame();
            }
        }
    }

    fn render_tabs(&self) {
        let tabs = &self.ui.tabs;
        tabs.set_inner_html("");
        for t in &self.tabs {
            let active = self.active == Some(t.id);
            let mut class = String::from("tab");
            if active {
                class.push_str(" active");
            }
            if t.bell {
                class.push_str(" bell");
            }
            match t.state {
                TabState::Exited | TabState::Failed => class.push_str(" dead"),
                TabState::Connecting => class.push_str(" connecting"),
                TabState::Running => {}
            }
            let tab = el("div", &class);
            let _ = tab.set_attribute("data-tab", &t.id.to_string());
            let _ = tab.set_attribute("role", "tab");
            let _ = tab.set_attribute("aria-selected", if active { "true" } else { "false" });
            let label = t.label();
            let _ = tab.set_attribute("title", &format!("{label}\n{}", t.node_label));
            let _ = tab.append_child(&el("span", "tab-indicator"));
            let _ = tab.append_child(&dom::text("span", "tab-title", &label));
            let close = el("button", "tab-close");
            let _ = close.set_attribute("data-action", "close");
            let _ = close.set_attribute("title", "Close Tab (Ctrl+Shift+W)");
            let _ = close.set_attribute("aria-label", "Close tab");
            close.set_inner_html(ICON_CLOSE);
            let _ = tab.append_child(&close);
            let _ = tabs.append_child(&tab);
        }
        let _ = self.ui.home_btn.class_list().toggle_with_force("active", self.active.is_none());
        let new_tab_title = match self.active_index() {
            Some(i) => format!("New Tab on {} (Ctrl+Shift+T)", self.tabs[i].server.name),
            None => "New Tab".to_string(),
        };
        let _ = self.ui.new_tab_btn.set_attribute("title", &new_tab_title);
    }

    fn render_servers(&self) {
        let list = &self.ui.server_list;
        list.set_inner_html("");
        if self.servers.is_empty() {
            let row = el("div", "row empty");
            let _ = row.append_child(&dom::text("div", "title", "No servers yet"));
            let _ = row.append_child(&dom::text(
                "div",
                "subtitle",
                "Start node-terminal on a machine, then add its address and token below.",
            ));
            let _ = list.append_child(&row);
            return;
        }
        for s in &self.servers {
            let status = self.status.get(&s.id).cloned().unwrap_or(Status::Unknown);
            let (dot, detail) = match &status {
                Status::Unknown => ("unknown", String::new()),
                Status::Checking => ("checking", "checking…".to_string()),
                Status::Online { node, user, sessions, clients } => {
                    let sess = match sessions {
                        0 => "no sessions".to_string(),
                        1 => "1 session".to_string(),
                        n => format!("{n} sessions"),
                    };
                    let others = clients.saturating_sub(1);
                    let fronts = match others {
                        0 => String::new(),
                        1 => " · 1 other frontend".to_string(),
                        n => format!(" · {n} other frontends"),
                    };
                    let who = if node == &s.name { user.clone() } else { format!("{user}@{node}") };
                    ("online", format!("{who} · {sess}{fronts}"))
                }
                Status::AuthFailed(m) => ("auth", m.clone()),
                Status::Offline(m) if store::is_tls(&s.url) => {
                    ("offline", format!("{m} (or its certificate isn't trusted yet)"))
                }
                Status::Offline(m) => ("offline", m.clone()),
            };
            let row = el("div", "row server");
            let _ = row.set_attribute("data-id", &s.id);
            let _ = row.append_child(&el("span", &format!("status-dot {dot}")));
            let text = el("div", "row-text");
            let _ = text.append_child(&dom::text("div", "title", &s.name));
            let mut sub = store::host_of(&s.url);
            if !store::is_tls(&s.url) {
                sub.push_str(" · ⚠ no TLS");
            }
            if !s.ssh.trim().is_empty() {
                match crate::sshcmd::parse(&s.ssh) {
                    Ok(c) => sub = format!("{sub} → {}", c.summary()),
                    Err(_) => sub = format!("{sub} → ssh (can't parse: edit it)"),
                }
            }
            if s.retry {
                sub.push_str(" · auto-reconnect");
            }
            if !detail.is_empty() {
                sub = format!("{sub} · {detail}");
            }
            let subtitle = dom::text("div", "subtitle", &sub);
            let _ = subtitle.set_attribute("title", &s.url);
            let _ = text.append_child(&subtitle);
            let _ = row.append_child(&text);
            let connect = dom::text("button", "pill suggested", "Connect");
            let _ = connect.set_attribute("data-action", "connect");
            let _ = row.append_child(&connect);
            if matches!(status, Status::Offline(_)) && store::is_tls(&s.url) {
                let trust = dom::text("button", "pill trust", "Trust Certificate");
                let _ = trust.set_attribute("data-action", "trust");
                let _ = trust.set_attribute(
                    "title",
                    "Opens the node's https page: accept its certificate there, then come back",
                );
                let _ = row.append_child(&trust);
            }
            let edit = el("button", "icon-btn flat edit");
            let _ = edit.set_attribute("data-action", "edit");
            let _ = edit.set_attribute("title", "Edit server");
            let _ = edit.set_attribute("aria-label", &format!("Edit {}", s.name));
            edit.set_inner_html(ICON_EDIT);
            let _ = row.append_child(&edit);
            let remove = el("button", "icon-btn flat");
            let _ = remove.set_attribute("data-action", "remove");
            let _ = remove.set_attribute("title", "Remove server");
            let _ = remove.set_attribute("aria-label", &format!("Remove {}", s.name));
            remove.set_inner_html(ICON_TRASH);
            let _ = row.append_child(&remove);
            let _ = list.append_child(&row);
        }
    }

    // ---- servers ---------------------------------------------------------

    fn add_server(&mut self) {
        let url = match store::normalize_url(&self.ui.f_url.value(), self.ui.f_tls.checked()) {
            Ok(u) => u,
            Err(e) => {
                self.ui.f_error.set_text_content(Some(&e));
                let _ = self.ui.f_url.focus();
                return;
            }
        };
        let token = self.ui.f_token.value().trim().to_string();
        if token.is_empty() {
            self.ui.f_error.set_text_content(Some(
                "Paste the node's token (it prints it on first start; it lives in ~/.config/node-terminal/node-token)",
            ));
            let _ = self.ui.f_token.focus();
            return;
        }
        let ssh = self.ui.f_ssh.value().trim().to_string();
        let cmd = if ssh.is_empty() {
            None
        } else {
            match crate::sshcmd::parse(&ssh) {
                Ok(c) => Some(c),
                Err(e) => {
                    self.ui.f_error.set_text_content(Some(&format!("SSH: {e}")));
                    let _ = self.ui.f_ssh.focus();
                    return;
                }
            }
        };
        let name = match self.ui.f_name.value().trim() {
            "" => cmd.as_ref().map(|c| c.target()).unwrap_or_else(|| store::host_of(&url)),
            n => n.to_string(),
        };
        let retry = self.ui.f_retry.checked();
        if self.ssh_history.remember(&ssh) {
            self.save_history();
        }
        match self.editing.take().and_then(|id| self.servers.iter_mut().find(|s| s.id == id)) {
            Some(server) => {
                server.name = name;
                server.url = url;
                server.token = token;
                server.ssh = ssh;
                server.retry = retry;
                let updated = server.clone();
                // Open tabs pick the change up on their next (re)connect.
                for t in self.tabs.iter_mut().filter(|t| t.server.id == updated.id) {
                    t.server = updated.clone();
                }
                self.status.remove(&updated.id);
            }
            None => self.servers.push(Server { id: store::new_id(), name, url, token, ssh, retry }),
        }
        store::save_servers(&self.servers);
        self.reset_form();
        self.render_servers();
        self.render_tabs();
        self.probe_all();
    }

    fn edit_server(&mut self, sid: &str) {
        let Some(server) = self.servers.iter().find(|s| s.id == sid).cloned() else { return };
        self.editing = Some(server.id.clone());
        self.ui.f_name.set_value(&server.name);
        // Show the address the way people type it.
        let addr = server.url.split("://").nth(1).unwrap_or(&server.url).trim_end_matches(proto::WS_PATH);
        self.ui.f_url.set_value(addr);
        self.ui.f_token.set_value(&server.token);
        self.ui.f_ssh.set_value(&server.ssh);
        self.ui.f_retry.set_checked(server.retry);
        self.ui.f_tls.set_checked(store::is_tls(&server.url));
        dom::set_hidden(&self.ui.f_tls_warn, store::is_tls(&server.url));
        self.ui.form_title.set_text_content(Some(&format!("Edit {}", server.name)));
        self.ui.f_submit.set_text_content(Some("Save"));
        dom::set_hidden(&self.ui.f_cancel, false);
        self.ui.f_error.set_text_content(None);
        self.ssh_preview();
        self.ui.form_title.scroll_into_view();
        let _ = self.ui.f_name.focus();
    }

    fn reset_form(&mut self) {
        self.editing = None;
        for f in [&self.ui.f_name, &self.ui.f_url, &self.ui.f_token, &self.ui.f_ssh] {
            f.set_value("");
        }
        self.ui.f_retry.set_checked(false);
        self.ui.f_tls.set_checked(true);
        dom::set_hidden(&self.ui.f_tls_warn, true);
        self.ui.f_error.set_text_content(None);
        self.ui.form_title.set_text_content(Some("Add Server"));
        self.ui.f_submit.set_text_content(Some("Add Server"));
        dom::set_hidden(&self.ui.f_cancel, true);
        self.ssh_preview();
        self.hist_close();
    }

    /// Explains the SSH field as it is typed.
    fn ssh_preview(&mut self) {
        let p = &self.ui.f_ssh_preview;
        p.set_inner_html("");
        let line = self.ui.f_ssh.value();
        if line.trim().is_empty() {
            dom::set_hidden(p, true);
            return;
        }
        dom::set_hidden(p, false);
        match crate::sshcmd::parse(&line) {
            Ok(cmd) => {
                for l in cmd.explain() {
                    let class = if l.starts_with('⚠') { "warn" } else { "" };
                    let _ = p.append_child(&dom::text("div", class, &l));
                }
            }
            Err(e) => {
                let _ = p.append_child(&dom::text("div", "bad", &format!("Can't use this yet: {e}")));
            }
        }
    }

    // ---- the SSH field's history ---------------------------------------------

    /// Lists the history entries that match what's in the SSH field (all of
    /// them while it's empty), or closes the list if none do.
    fn hist_show(&mut self) {
        let query = self.ui.f_ssh.value();
        let (shown, total) = self.ssh_history.search(&query, HIST_SHOWN);
        let list = &self.ui.f_ssh_history;
        list.set_inner_html("");
        if shown.is_empty() {
            self.hist_close();
            return;
        }
        let head = el("div", "hist-head");
        let count = match (query.trim().is_empty(), self.ssh_history.len()) {
            (true, 1) => "History · 1 line".to_string(),
            (true, n) => format!("History · {n} lines"),
            (false, n) => format!("History · {total} of {n}"),
        };
        let _ = head.append_child(&dom::text("span", "", &count));
        let _ = head.append_child(&dom::text("span", "hist-keys", "↑ ↓ Enter to use · Shift+Del to remove"));
        let _ = list.append_child(&head);
        for (i, line) in shown.iter().enumerate() {
            let row = el("div", "hist-row");
            let _ = row.set_attribute("data-hist", &i.to_string());
            let _ = row.set_attribute("id", &format!("hist-{i}"));
            let _ = row.set_attribute("role", "option");
            row.set_title(line);
            let text = el("span", "hist-line");
            let mut at = 0;
            for r in history::highlights(line, &query) {
                let _ = text.append_with_str_1(&line[at..r.start]);
                let _ = text.append_child(&dom::text("mark", "", &line[r.clone()]));
                at = r.end;
            }
            let _ = text.append_with_str_1(&line[at..]);
            let _ = row.append_child(&text);
            let forget = el("button", "hist-forget");
            let _ = forget.set_attribute("type", "button");
            let _ = forget.set_attribute("tabindex", "-1");
            let _ = forget.set_attribute("data-action", "forget");
            let _ = forget.set_attribute("title", "Remove from history");
            let _ = forget.set_attribute("aria-label", "Remove from history");
            forget.set_inner_html(ICON_CLOSE);
            let _ = row.append_child(&forget);
            let _ = list.append_child(&row);
        }
        if total > shown.len() {
            let more = format!("{} more; type to narrow it down", total - shown.len());
            let _ = list.append_child(&dom::text("div", "hist-more", &more));
        }
        dom::set_hidden(list, false);
        let _ = self.ui.f_ssh.set_attribute("aria-expanded", "true");
        let _ = self.ui.f_ssh.remove_attribute("aria-activedescendant");
        self.hist = Some(HistView { shown: shown.into_iter().map(String::from).collect(), sel: None });
    }

    fn hist_close(&mut self) {
        self.hist = None;
        self.ui.f_ssh_history.set_inner_html("");
        dom::set_hidden(&self.ui.f_ssh_history, true);
        let _ = self.ui.f_ssh.set_attribute("aria-expanded", "false");
        let _ = self.ui.f_ssh.remove_attribute("aria-activedescendant");
    }

    /// Highlights row `sel` and scrolls it into view.
    fn hist_select(&mut self, sel: Option<usize>) {
        let Some(view) = self.hist.as_mut() else { return };
        view.sel = sel;
        let list = &self.ui.f_ssh_history;
        if let Ok(Some(old)) = list.query_selector(".hist-row.selected") {
            let _ = old.class_list().remove_1("selected");
        }
        let Some(i) = sel else {
            let _ = self.ui.f_ssh.remove_attribute("aria-activedescendant");
            return;
        };
        let Some(row) = dom::document()
            .get_element_by_id(&format!("hist-{i}"))
            .and_then(|r| r.dyn_into::<HtmlElement>().ok())
        else {
            return;
        };
        let _ = row.class_list().add_1("selected");
        let _ = self.ui.f_ssh.set_attribute("aria-activedescendant", &row.id());
        // The header stays at the top of the list, over the rows.
        let head = list.first_element_child().and_then(|h| h.dyn_into::<HtmlElement>().ok());
        let head_h = head.map(|h| h.offset_height()).unwrap_or(0);
        let (top, bottom) = (row.offset_top(), row.offset_top() + row.offset_height());
        if top - head_h < list.scroll_top() {
            list.set_scroll_top(top - head_h);
        } else if bottom > list.scroll_top() + list.client_height() {
            list.set_scroll_top(bottom - list.client_height());
        }
    }

    fn ssh_key(&mut self, ev: &KeyboardEvent) {
        let key = ev.key();
        match key.as_str() {
            "ArrowDown" | "ArrowUp" => {
                ev.prevent_default();
                let down = key == "ArrowDown";
                let Some(view) = &self.hist else {
                    self.hist_show();
                    if down && self.hist.is_some() {
                        self.hist_select(Some(0));
                    }
                    return;
                };
                let last = view.shown.len() - 1;
                let sel = match (view.sel, down) {
                    (None, true) => Some(0),
                    (None, false) => Some(last),
                    (Some(i), true) => Some((i + 1).min(last)),
                    (Some(0), false) => None,
                    (Some(i), false) => Some(i - 1),
                };
                self.hist_select(sel);
            }
            "Enter" => {
                // Without a highlighted row, Enter submits the form as usual.
                if let Some(i) = self.hist.as_ref().and_then(|v| v.sel) {
                    ev.prevent_default();
                    self.hist_pick(i);
                }
            }
            "Escape" if self.hist.is_some() => {
                ev.prevent_default();
                self.hist_close();
            }
            "Delete" if ev.shift_key() => {
                if let Some(i) = self.hist.as_ref().and_then(|v| v.sel) {
                    ev.prevent_default();
                    self.hist_forget(i);
                }
            }
            _ => {}
        }
    }

    /// Puts history row `i` in the SSH field.
    fn hist_pick(&mut self, i: usize) {
        let Some(line) = self.hist.as_ref().and_then(|v| v.shown.get(i)).cloned() else { return };
        self.ui.f_ssh.set_value(&line);
        self.hist_close();
        self.ssh_preview();
        let end = line.encode_utf16().count() as u32;
        let _ = self.ui.f_ssh.set_selection_range(end, end);
        let _ = self.ui.f_ssh.focus();
    }

    fn hist_forget(&mut self, i: usize) {
        let Some(view) = &self.hist else { return };
        let Some(line) = view.shown.get(i).cloned() else { return };
        let sel = view.sel;
        if self.ssh_history.forget(&line) {
            self.save_history();
        }
        let scroll = self.ui.f_ssh_history.scroll_top();
        self.hist_show();
        self.ui.f_ssh_history.set_scroll_top(scroll);
        if let (Some(s), Some(view)) = (sel, &self.hist) {
            let s = s.min(view.shown.len() - 1);
            self.hist_select(Some(s));
        }
    }

    fn save_history(&mut self) {
        let kept = store::save_ssh_history(self.ssh_history.entries());
        self.ssh_history.truncate(kept);
    }

    // ---- automatic reconnects ----------------------------------------------

    fn should_retry(tab: &Tab) -> bool {
        tab.server.retry && !tab.retry.stopped
    }

    fn schedule_retry(&mut self, id: u32, why: &str) {
        let Some(i) = self.tab_index(id) else { return };
        let tab = &mut self.tabs[i];
        // A session that ran for a while resets the backoff.
        if tab.retry.ready_at > 0.0 && dom::now() - tab.retry.ready_at > 30_000.0 {
            tab.retry.attempt = 0;
        }
        tab.retry.ready_at = 0.0;
        let secs = backoff(tab.retry.attempt);
        tab.retry.attempt += 1;
        tab.retry.countdown = Some(secs);
        tab.retry.seq += 1;
        tab.state = TabState::Failed;
        tab.retry.why = why.trim_end_matches('.').to_string();
        Self::retry_banner(tab);
        let seq = tab.retry.seq;
        dom::set_timeout(1000, move || dispatch(Msg::RetryTick(id, seq)));
        self.render_tabs();
        self.request_frame();
    }

    fn retry_banner(tab: &Tab) {
        let Some(secs) = tab.retry.countdown else { return };
        let msg = format!("{}. Reconnecting in {secs} s… (attempt {})", tab.retry.why, tab.retry.attempt);
        tab.term.show_banner("error retry", &msg, &[("reconnect", "Reconnect Now"), ("stop-retry", "Stop")]);
    }

    fn retry_tick(&mut self, id: u32, seq: u32) {
        let Some(i) = self.tab_index(id) else { return };
        let tab = &mut self.tabs[i];
        if tab.retry.seq != seq || tab.retry.stopped {
            return;
        }
        match tab.retry.countdown {
            Some(n) if n > 1 => {
                tab.retry.countdown = Some(n - 1);
                Self::retry_banner(tab);
                dom::set_timeout(1000, move || dispatch(Msg::RetryTick(id, seq)));
            }
            Some(_) => {
                tab.retry.countdown = None;
                self.connect(id);
            }
            None => {}
        }
    }

    fn remove_server(&mut self, sid: &str) {
        let Some(i) = self.servers.iter().position(|s| s.id == sid) else { return };
        let msg = format!("Remove {}? Open tabs on it stay open.", self.servers[i].name);
        if !dom::window().confirm_with_message(&msg).unwrap_or(false) {
            return;
        }
        self.servers.remove(i);
        self.status.remove(sid);
        store::save_servers(&self.servers);
        self.render_servers();
    }

    fn probe_all(&mut self) {
        let todo: Vec<Server> = self
            .servers
            .iter()
            .filter(|s| !self.probes.values().any(|p| p.server_id == s.id))
            .cloned()
            .collect();
        for s in todo {
            let cid = self.next_id();
            match Conn::open(cid, &s.url) {
                Ok(conn) => {
                    self.probes.insert(cid, Probe { server_id: s.id.clone(), token: s.token.clone(), conn });
                    let st = self.status.entry(s.id.clone()).or_insert(Status::Unknown);
                    if matches!(st, Status::Unknown) {
                        *st = Status::Checking;
                    }
                    dom::set_timeout(PROBE_TIMEOUT_MS, move || dispatch(Msg::ProbeTimeout(cid)));
                }
                Err(e) => {
                    self.status.insert(s.id.clone(), Status::Offline(e));
                }
            }
        }
        self.render_servers();
    }

    fn on_probe(&mut self, cid: u32, ev: NetEvent) {
        let done = match ev {
            NetEvent::Open => {
                if let Some(p) = self.probes.get(&cid) {
                    p.conn.send(&ClientMsg::Auth { token: p.token.clone() });
                }
                None
            }
            NetEvent::Text(text) => match serde_json::from_str::<NodeMsg>(&text) {
                Ok(NodeMsg::Hello { node, user, sessions, clients, .. }) => {
                    Some(Status::Online { node, user, sessions, clients })
                }
                Ok(NodeMsg::Error { message }) => Some(Status::AuthFailed(message)),
                _ => None,
            },
            NetEvent::Binary(_) => None,
            NetEvent::Closed { code, .. } => Some(match code {
                4001 => Status::AuthFailed("wrong token".into()),
                _ => Status::Offline("offline".into()),
            }),
        };
        if let Some(status) = done {
            if let Some(p) = self.probes.remove(&cid) {
                self.status.insert(p.server_id.clone(), status);
                self.trash.push(Box::new(p));
                self.request_frame();
            }
            self.render_servers();
        }
    }

    // ---- tabs --------------------------------------------------------------

    fn open_tab(&mut self, sid: &str) {
        let Some(server) = self.servers.iter().find(|s| s.id == sid).cloned() else { return };
        let id = self.next_id();
        let term = Terminal::new(id, self.font_px());
        let _ = self.ui.terms.append_child(&term.root);
        self.tabs.push(Tab {
            id,
            node_label: store::host_of(&server.url),
            server,
            term,
            conn: None,
            conn_id: 0,
            state: TabState::Connecting,
            title: String::new(),
            bell: false,
            session: None,
            retry: Retry::default(),
            upload: None,
            queue: VecDeque::new(),
            batch: (0, 0),
            toast_seq: 0,
            history: false,
        });
        self.activate(id); // sizes the grid before we ask for a PTY
        self.connect(id);
    }

    fn connect(&mut self, id: u32) {
        let Some(i) = self.tab_index(id) else { return };
        let cid = self.next_id();
        let tab = &mut self.tabs[i];
        if let Some(old) = tab.conn.take() {
            self.trash.push(Box::new(old));
        }
        tab.state = TabState::Connecting;
        match Conn::open(cid, &tab.server.url) {
            Ok(conn) => {
                tab.conn = Some(conn);
                tab.conn_id = cid;
                tab.term.show_banner("busy", &format!("Connecting to {}…", tab.server.name), &[]);
            }
            Err(e) => {
                tab.state = TabState::Failed;
                tab.term.show_banner(
                    "error",
                    &format!("Can't connect to {}: {e}", tab.server.url),
                    &[("reconnect", "Retry"), ("close", "Close Tab")],
                );
            }
        }
        self.render_tabs();
        self.request_frame();
    }

    fn close_tab(&mut self, id: u32) {
        let Some(i) = self.tab_index(id) else { return };
        if let Some(up) = &self.tabs[i].upload {
            up.cancel.set(true);
            self.uploads.remove(&up.conn_id);
        }
        let tab = self.tabs.remove(i);
        tab.term.root.remove();
        // Dropping the connection closes the socket; the node hangs up the shell.
        self.trash.push(Box::new(tab));
        if self.active == Some(id) {
            let next = self.tabs.get(i).or_else(|| self.tabs.get(i.wrapping_sub(1))).map(|t| t.id);
            match next {
                Some(n) => self.activate(n),
                None => self.show_home(),
            }
        } else {
            self.render_tabs();
        }
        self.request_frame();
    }

    // ---- uploads ---------------------------------------------------------

    fn queue_uploads(&mut self, id: u32, files: Vec<web_sys::File>, folders: usize) {
        let Some(i) = self.tab_index(id) else { return };
        let tab = &mut self.tabs[i];
        if tab.state != TabState::Running || tab.session.is_none() {
            let seq = Self::toast(tab, "error", "Connect to the node before uploading.", None, Some(("toast-dismiss", "Dismiss")));
            dom::set_timeout(5000, move || dispatch(Msg::ToastExpire(id, seq)));
            return;
        }
        if files.is_empty() {
            let msg = if folders == 1 { "Folders can't be uploaded, only files.".to_string() } else { format!("{folders} folders skipped: only files can be uploaded.") };
            let seq = Self::toast(tab, "error", &msg, None, Some(("toast-dismiss", "Dismiss")));
            dom::set_timeout(6000, move || dispatch(Msg::ToastExpire(id, seq)));
            return;
        }
        if tab.upload.is_none() && tab.queue.is_empty() {
            tab.batch = (0, 0);
        }
        tab.batch.1 += files.len();
        tab.queue.extend(files);
        if tab.upload.is_none() {
            self.start_next_upload(id);
        }
    }

    fn start_next_upload(&mut self, id: u32) {
        let Some(i) = self.tab_index(id) else { return };
        let cid = self.next_id();
        let tab = &mut self.tabs[i];
        let Some(file) = tab.queue.pop_front() else { return };
        tab.batch.0 += 1;
        let name = file.name();
        match Conn::open(cid, &tab.server.url) {
            Ok(conn) => {
                tab.upload = Some(Upload {
                    conn_id: cid,
                    conn,
                    size: file.size(),
                    file,
                    name: name.clone(),
                    dest: None,
                    remote: false,
                    bytes: 0.0,
                    started: dom::now(),
                    cancel: Rc::new(Cell::new(false)),
                });
                self.uploads.insert(cid, id);
                let msg = format!("Preparing {}…", Self::upload_label(tab, &name));
                Self::toast(tab, "", &msg, Some(0.0), Some(("upload-cancel", "Cancel")));
            }
            Err(e) => {
                tab.queue.clear();
                Self::toast(tab, "error", &format!("Upload failed: {e}"), None, Some(("toast-dismiss", "Dismiss")));
            }
        }
    }

    fn upload_label(tab: &Tab, name: &str) -> String {
        if tab.batch.1 > 1 {
            format!("{name} ({} of {})", tab.batch.0, tab.batch.1)
        } else {
            name.to_string()
        }
    }

    /// Shows a toast on the tab and returns its sequence number.
    fn toast(tab: &mut Tab, kind: &str, msg: &str, progress: Option<f64>, action: Option<(&str, &str)>) -> u32 {
        tab.toast_seq = tab.toast_seq.wrapping_add(1);
        tab.term.show_toast(kind, msg, progress, action);
        tab.toast_seq
    }

    fn on_upload_net(&mut self, id: u32, cid: u32, ev: NetEvent) {
        let Some(i) = self.tab_index(id) else { return };
        let tab = &mut self.tabs[i];
        let Some(up) = tab.upload.as_mut().filter(|u| u.conn_id == cid) else { return };
        match ev {
            NetEvent::Open => up.conn.send(&ClientMsg::Auth { token: tab.server.token.clone() }),
            NetEvent::Binary(_) => {}
            NetEvent::Text(text) => match serde_json::from_str::<NodeMsg>(&text) {
                Ok(NodeMsg::Hello { .. }) => {
                    let Some(session) = tab.session else {
                        return self.upload_failed(id, "The terminal session ended.");
                    };
                    let size = up.size as u64;
                    up.conn.send(&ClientMsg::Upload { session, name: up.name.clone(), size });
                }
                Ok(NodeMsg::UploadReady { dest, remote }) => {
                    up.dest = Some(dest);
                    up.remote = remote;
                    up.started = dom::now();
                    crate::upload::pump(cid, up.conn.socket(), up.file.clone(), up.cancel.clone());
                    self.show_upload_progress(id);
                }
                Ok(NodeMsg::UploadProgress { bytes }) => {
                    up.bytes = bytes as f64;
                    self.show_upload_progress(id);
                }
                Ok(NodeMsg::UploadDone { dest }) => {
                    let up = tab.upload.take().expect("checked above");
                    // Remote uploads land in the remote shell's directory; the
                    // node only knows the ssh command line, which is long.
                    let dest = if up.remote { format!("{} to the remote shell's directory", up.name) } else { dest };
                    self.uploads.remove(&up.conn_id);
                    self.trash.push(Box::new(up));
                    if tab.queue.is_empty() {
                        let msg = if tab.batch.1 > 1 { format!("Uploaded {} files, the last: {dest}", tab.batch.1) } else { format!("Uploaded {dest}") };
                        let seq = Self::toast(tab, "done", &msg, None, Some(("toast-dismiss", "Dismiss")));
                        dom::set_timeout(6000, move || dispatch(Msg::ToastExpire(id, seq)));
                    } else {
                        self.start_next_upload(id);
                    }
                }
                Ok(NodeMsg::Error { message }) => self.upload_failed(id, &message),
                _ => {}
            },
            NetEvent::Closed { reason, .. } => {
                let why = if reason.is_empty() { "the connection to the node closed".to_string() } else { reason };
                self.upload_failed(id, &format!("Upload stopped: {why}"));
            }
        }
    }

    fn show_upload_progress(&mut self, id: u32) {
        let Some(i) = self.tab_index(id) else { return };
        let tab = &mut self.tabs[i];
        let Some(up) = &tab.upload else { return };
        let label = Self::upload_label(tab, &up.name);
        let frac = if up.size > 0.0 { up.bytes / up.size } else { 1.0 };
        let secs = (dom::now() - up.started) / 1000.0;
        let speed = if secs > 0.5 && up.bytes > 0.0 { format!(" · {}/s", crate::upload::human(up.bytes / secs)) } else { String::new() };
        let place = match (&up.dest, up.remote) {
            (Some(d), false) => format!(" to {d}"),
            (Some(_), true) => " through ssh".to_string(),
            (None, _) => String::new(),
        };
        let msg = format!(
            "Uploading {label}{place} — {:.0}% of {}{speed}",
            frac * 100.0,
            crate::upload::human(up.size)
        );
        Self::toast(tab, "", &msg, Some(frac), Some(("upload-cancel", "Cancel")));
    }

    /// Stops the current upload and drops the queue.
    fn cancel_uploads(&mut self, id: u32, msg: &str) {
        let Some(i) = self.tab_index(id) else { return };
        let tab = &mut self.tabs[i];
        tab.queue.clear();
        if let Some(up) = tab.upload.take() {
            up.cancel.set(true);
            if up.remote {
                // The upload socket may have megabytes queued; this way the
                // node hears about it right away.
                if let Some(conn) = &tab.conn {
                    conn.send(&ClientMsg::CancelUpload);
                }
            }
            self.uploads.remove(&up.conn_id);
            self.trash.push(Box::new(up)); // closes the socket; the node cleans up
        }
        let seq = Self::toast(tab, "", msg, None, Some(("toast-dismiss", "Dismiss")));
        dom::set_timeout(4000, move || dispatch(Msg::ToastExpire(id, seq)));
        tab.term.focus();
    }

    fn upload_failed(&mut self, id: u32, msg: &str) {
        let Some(i) = self.tab_index(id) else { return };
        let tab = &mut self.tabs[i];
        tab.queue.clear();
        if let Some(up) = tab.upload.take() {
            up.cancel.set(true);
            self.uploads.remove(&up.conn_id);
            self.trash.push(Box::new(up));
        }
        Self::toast(tab, "error", msg, None, Some(("toast-dismiss", "Dismiss")));
    }

    fn on_net(&mut self, cid: u32, ev: NetEvent) {
        if self.probes.contains_key(&cid) {
            return self.on_probe(cid, ev);
        }
        if let Some(&tab) = self.uploads.get(&cid) {
            return self.on_upload_net(tab, cid, ev);
        }
        let Some(i) = self.tabs.iter().position(|t| t.conn_id == cid && t.conn.is_some()) else { return };
        let tab_id = self.tabs[i].id;
        let is_active = self.active == Some(tab_id);
        let mut retab = false;
        let mut new_commands = Vec::new();
        let tab = &mut self.tabs[i];
        match ev {
            NetEvent::Open => {
                if let Some(conn) = &tab.conn {
                    conn.send(&ClientMsg::Auth { token: tab.server.token.clone() });
                }
            }
            NetEvent::Text(text) => match serde_json::from_str::<NodeMsg>(&text) {
                Ok(NodeMsg::Hello { node, user, .. }) => {
                    tab.node_label = format!("{user}@{node}");
                    let (cols, rows) = tab.term.size();
                    if let Some(conn) = &tab.conn {
                        let ssh = tab.server.ssh_cmd().map(|c| c.args);
                        // A shell tab gets the shell history (an ssh one has the
                        // remote's own), in pieces a node takes.
                        tab.history = ssh.is_none();
                        let mut last_piece = None;
                        if tab.history {
                            let mut pieces = history::pieces(&self.shell_history, proto::MAX_MESSAGE / 2);
                            let last = pieces.pop().unwrap_or_default();
                            for piece in pieces {
                                conn.send(&ClientMsg::History { lines: piece.to_vec() });
                            }
                            last_piece = Some(last.to_vec());
                        }
                        conn.send(&ClientMsg::Open { cols, rows, ssh, history: last_piece });
                    }
                }
                Ok(NodeMsg::History { lines }) => new_commands = lines,
                Ok(NodeMsg::Ready { session, .. }) => {
                    tab.session = Some(session);
                    tab.retry.ready_at = dom::now();
                    tab.state = TabState::Running;
                    tab.term.begin_session();
                    tab.term.hide_banner();
                    if is_active {
                        tab.term.focus();
                    }
                    retab = true;
                }
                Ok(NodeMsg::Exit { code, signal }) => {
                    tab.state = TabState::Exited;
                    let is_ssh = tab.server.ssh_cmd().is_some();
                    let what = if is_ssh { "ssh" } else { "The shell" };
                    let why = match &signal {
                        Some(sig) => format!("{what} was terminated ({sig})"),
                        // ssh's own failures (can't connect, connection lost).
                        None if is_ssh && code == 255 => format!("ssh lost the connection to {}", tab.label_target()),
                        None => format!("{what} exited with code {code}"),
                    };
                    retab = true;
                    if is_ssh && code == 255 && signal.is_none() && Self::should_retry(tab) {
                        return self.schedule_retry(tab_id, &why);
                    }
                    tab.term.show_banner("info", &why, &[("reconnect", "Restart"), ("close", "Close Tab")]);
                }
                Ok(NodeMsg::Error { message }) => {
                    tab.state = TabState::Failed;
                    tab.term.show_banner("error", &message, &[("reconnect", "Retry"), ("close", "Close Tab")]);
                    retab = true;
                }
                // Upload messages never arrive on a terminal connection.
                Ok(_) | Err(_) => {}
            },
            NetEvent::Binary(data) => {
                let feed = tab.term.feed(&data);
                tab.send_bytes(&feed.replies);
                if let Some(title) = feed.title {
                    if title != tab.title {
                        tab.title = title;
                        retab = true;
                        if is_active {
                            dom::document().set_title(&format!("{} — web-terminal", tab.label()));
                        }
                    }
                }
                if feed.bell && !is_active && !tab.bell {
                    tab.bell = true;
                    retab = true;
                }
            }
            NetEvent::Closed { code, reason } => {
                if let Some(conn) = tab.conn.take() {
                    self.trash.push(Box::new(conn));
                }
                if matches!(tab.state, TabState::Connecting | TabState::Running) {
                    let was_running = tab.state == TabState::Running;
                    tab.state = TabState::Failed;
                    let message = match code {
                        4001 => "The node rejected the token. Edit this server and paste the right one.".to_string(),
                        _ if was_running => format!("Lost the connection to {}.", tab.server.name),
                        _ if !reason.is_empty() => format!("Couldn't open a session: {reason}"),
                        _ if store::is_tls(&tab.server.url) => format!(
                            "Can't reach {}. If it's up, your browser may not trust its certificate yet: open it once and accept it.",
                            tab.server.name
                        ),
                        _ => format!("Can't reach {} ({}).", tab.server.name, tab.server.url),
                    };
                    let never_opened = !was_running && code == 1006;
                    retab = true;
                    if code != 4001 && Self::should_retry(tab) {
                        return self.schedule_retry(tab_id, &message);
                    }
                    if never_opened && store::is_tls(&tab.server.url) {
                        tab.term.show_banner(
                            "error",
                            &message,
                            &[("reconnect", "Retry"), ("trust", "Open Node Page"), ("close", "Close Tab")],
                        );
                    } else {
                        tab.term.show_banner("error", &message, &[("reconnect", "Reconnect"), ("close", "Close Tab")]);
                    }
                }
            }
        }
        if !new_commands.is_empty() {
            self.add_shell_history(tab_id, new_commands);
        }
        if retab {
            self.render_tabs();
        }
        if is_active {
            self.request_frame();
        }
    }

    // ---- the shell history ---------------------------------------------------

    /// Keeps commands a tab ran and hands them to the other shell tabs.
    fn add_shell_history(&mut self, from: u32, lines: Vec<String>) {
        // (Other windows' additions came in through the storage event.)
        history::add_commands(&mut self.shell_history, &lines);
        store::save_shell_history(&mut self.shell_history);
        if !self.asked_to_keep {
            self.asked_to_keep = true;
            store::ask_to_keep_storage();
        }
        let msg = ClientMsg::History { lines };
        for t in self.tabs.iter().filter(|t| t.id != from && t.history && t.state == TabState::Running) {
            if let Some(conn) = &t.conn {
                conn.send(&msg);
            }
        }
        self.render_shell_history();
    }

    fn render_shell_history(&self) {
        let n = self.shell_history.len();
        let count = match n {
            0 => "no commands yet".to_string(),
            1 => "1 command".to_string(),
            n => format!("{} commands", thousands(n)),
        };
        self.ui.sh_count.set_text_content(Some(&count));
        dom::set_hidden(&self.ui.sh_actions, n == 0);
    }

    /// Saves the shell history as a text file, one command per line.
    fn download_shell_history(&self) {
        let mut text = self.shell_history.join("\n");
        text.push('\n');
        let parts = js_sys::Array::of1(&JsValue::from_str(&text));
        let opts = web_sys::BlobPropertyBag::new();
        opts.set_type("text/plain;charset=utf-8");
        let Ok(blob) = web_sys::Blob::new_with_str_sequence_and_options(&parts, &opts) else { return };
        let Ok(url) = web_sys::Url::create_object_url_with_blob(&blob) else { return };
        let a: web_sys::HtmlAnchorElement = el("a", "").unchecked_into();
        a.set_href(&url);
        a.set_download("web-terminal-history.txt");
        a.click();
        dom::set_timeout(1000, move || {
            let _ = web_sys::Url::revoke_object_url(&url);
        });
    }

    fn clear_shell_history(&mut self) {
        let msg = format!(
            "Forget all {} commands of the shell history in this browser? Open tabs keep theirs until they close.",
            thousands(self.shell_history.len())
        );
        if !dom::window().confirm_with_message(&msg).unwrap_or(false) {
            return;
        }
        store::clear_shell_history();
        self.shell_history.clear();
        self.render_shell_history();
    }

    fn on_term(&mut self, id: u32, ev: TermEv) {
        let Some(i) = self.tab_index(id) else { return };
        let ev = match ev {
            TermEv::Drop { files, folders } => return self.queue_uploads(id, files, folders),
            ev => ev,
        };
        if let TermEv::Key(k) = &ev {
            if let Some(action) = keys::shortcut(k) {
                return self.run_action(action);
            }
        }
        let tab = &mut self.tabs[i];
        let out = match ev {
            TermEv::Key(k) => tab.term.key_bytes(&k),
            TermEv::Text(t) => Some(tab.term.text_bytes(&t)),
            TermEv::Paste(t) => Some(tab.term.paste_bytes(&t)),
            TermEv::Focus(f) => {
                tab.term.set_focused(f);
                None
            }
            TermEv::MouseDown(p) => tab.term.mouse_down(p),
            TermEv::MouseMove(p) => tab.term.mouse_move(p),
            TermEv::Wheel(w) => {
                if w.ptr.ctrl {
                    return self.run_action(if w.delta < 0.0 { Action::ZoomIn } else { Action::ZoomOut });
                }
                tab.term.wheel(w)
            }
            TermEv::Drop { .. } => None,
        };
        if let Some(bytes) = out {
            tab.send_bytes(&bytes);
        }
        if tab.term.needs_render() {
            self.request_frame();
        }
    }

    fn run_action(&mut self, action: Action) {
        let ai = self.active_index();
        match action {
            Action::Copy => {
                if let Some(i) = ai {
                    if let Some(text) = self.tabs[i].term.selection_text() {
                        dom::copy_to_clipboard(&text);
                        self.tabs[i].term.focus();
                    }
                }
            }
            Action::NewTab => self.update(Msg::NewTab),
            Action::CloseTab => {
                if let Some(id) = self.active {
                    self.close_tab(id);
                }
            }
            Action::PrevTab | Action::NextTab => {
                if self.tabs.is_empty() {
                    return;
                }
                let n = self.tabs.len();
                let next = match (ai, action) {
                    (Some(i), Action::PrevTab) => (i + n - 1) % n,
                    (Some(i), _) => (i + 1) % n,
                    (None, Action::PrevTab) => n - 1,
                    (None, _) => 0,
                };
                let id = self.tabs[next].id;
                self.activate(id);
            }
            Action::GoToTab(n) => {
                if let Some(t) = self.tabs.get(n) {
                    let id = t.id;
                    self.activate(id);
                }
            }
            Action::ZoomIn | Action::ZoomOut | Action::ZoomReset => {
                self.zoom = match action {
                    Action::ZoomIn => (self.zoom + 1).min(ZOOM.len() - 1),
                    Action::ZoomOut => self.zoom.saturating_sub(1),
                    _ => ZOOM_DEFAULT,
                };
                store::save_font_scale(self.zoom);
                let px = self.font_px();
                for t in &mut self.tabs {
                    t.term.set_font_px(px);
                }
                self.fit_active();
                if let Some(i) = self.active_index() {
                    self.tabs[i].term.invalidate();
                }
                self.request_frame();
            }
            Action::ScrollPageUp
            | Action::ScrollPageDown
            | Action::ScrollLineUp
            | Action::ScrollLineDown
            | Action::ScrollTop
            | Action::ScrollBottom => {
                let Some(i) = ai else { return };
                let term = &mut self.tabs[i].term;
                match action {
                    Action::ScrollPageUp => term.scroll_pages(1),
                    Action::ScrollPageDown => term.scroll_pages(-1),
                    Action::ScrollLineUp => term.scroll_lines(1),
                    Action::ScrollLineDown => term.scroll_lines(-1),
                    Action::ScrollTop => term.scroll_to_top(),
                    _ => term.scroll_to_bottom(),
                }
                self.request_frame();
            }
        }
    }
}

/// 12345 -> "12,345"
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

const ICON_EDIT: &str = r#"<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path fill="currentColor" d="M11.3 1.3a2.2 2.2 0 0 1 3.1 3.1l-8.6 8.6a1 1 0 0 1-.46.26l-3.5 1a.75.75 0 0 1-.93-.93l1-3.5a1 1 0 0 1 .26-.46zm2 1.06a.7.7 0 0 0-1 0L11 3.7 12.3 5l1.36-1.36a.7.7 0 0 0 0-1zM11.2 6.1 9.9 4.8 3.95 10.75l-.6 2.1 2.1-.6z"/></svg>"#;
const ICON_CLOSE: &str = r#"<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path d="M4.3 4.3a1 1 0 0 1 1.4 0L8 6.6l2.3-2.3a1 1 0 1 1 1.4 1.4L9.4 8l2.3 2.3a1 1 0 0 1-1.4 1.4L8 9.4l-2.3 2.3a1 1 0 0 1-1.4-1.4L6.6 8 4.3 5.7a1 1 0 0 1 0-1.4z" fill="currentColor"/></svg>"#;
const ICON_TRASH: &str = r#"<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path d="M6 1h4a1 1 0 0 1 1 1v1h3a.75.75 0 0 1 0 1.5h-.6l-.7 9.1A1.5 1.5 0 0 1 11.2 15H4.8a1.5 1.5 0 0 1-1.5-1.4L2.6 4.5H2A.75.75 0 0 1 2 3h3V2a1 1 0 0 1 1-1zm.5 2h3v-.5h-3zM4.1 4.5l.7 9h6.4l.7-9zM6.5 6a.75.75 0 0 1 .75.75v4.5a.75.75 0 0 1-1.5 0v-4.5A.75.75 0 0 1 6.5 6zm3 0a.75.75 0 0 1 .75.75v4.5a.75.75 0 0 1-1.5 0v-4.5A.75.75 0 0 1 9.5 6z" fill="currentColor"/></svg>"#;
