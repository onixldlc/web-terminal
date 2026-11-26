//! Saved servers (nodes) and preferences, kept in localStorage.

use serde::{Deserialize, Serialize};

use wasm_bindgen::JsCast;

use crate::dom::window;
use proto::{DEFAULT_PORT, WS_PATH};

const SERVERS_KEY: &str = "web-terminal.servers.v1";
const FONT_KEY: &str = "web-terminal.font-scale.v1";
const SSH_HISTORY_KEY: &str = "web-terminal.ssh-history.v1";
const SHELL_HISTORY_KEY: &str = "web-terminal.shell-history.v1";
/// Keys from when this was called web-ssh, moved over on first load.
const OLD_KEYS: [(&str, &str); 2] = [
    ("web-ssh.servers.v1", SERVERS_KEY),
    ("web-ssh.font-scale.v1", FONT_KEY),
];

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Server {
    pub id: String,
    pub name: String,
    /// Normalised WebSocket URL, e.g. `ws://office.lan:7022/ws`.
    pub url: String,
    pub token: String,
    /// Arguments for `ssh` (as typed); empty means a plain shell on the node.
    #[serde(default)]
    pub ssh: String,
    /// Reconnect by itself when the connection or ssh drops.
    #[serde(default)]
    pub retry: bool,
}

impl Server {
    /// The parsed ssh command, if this entry has one.
    pub fn ssh_cmd(&self) -> Option<crate::sshcmd::SshCmd> {
        if self.ssh.trim().is_empty() {
            None
        } else {
            crate::sshcmd::parse(&self.ssh).ok()
        }
    }
}

fn storage() -> Option<web_sys::Storage> {
    window().local_storage().ok().flatten()
}

/// Copies settings saved under the old web-ssh keys to the new ones.
pub fn migrate() {
    let Some(s) = storage() else { return };
    for (old, new) in OLD_KEYS {
        if let (Ok(Some(value)), Ok(None)) = (s.get_item(old), s.get_item(new)) {
            if s.set_item(new, &value).is_ok() {
                let _ = s.remove_item(old);
            }
        }
    }
}

pub fn load_servers() -> Vec<Server> {
    storage()
        .and_then(|s| s.get_item(SERVERS_KEY).ok().flatten())
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

pub fn save_servers(servers: &[Server]) {
    if let (Some(s), Ok(json)) = (storage(), serde_json::to_string(servers)) {
        let _ = s.set_item(SERVERS_KEY, &json);
    }
}

/// The SSH field's history, newest first; None if there's none saved yet.
pub fn load_ssh_history() -> Option<Vec<String>> {
    let json = storage()?.get_item(SSH_HISTORY_KEY).ok().flatten()?;
    serde_json::from_str(&json).ok()
}

/// Saves the newest entries that fit (all of them, unless the site's storage
/// is full) and returns how many that was.
pub fn save_ssh_history(entries: &[String]) -> usize {
    let Some(s) = storage() else { return entries.len() };
    let mut n = entries.len();
    loop {
        match serde_json::to_string(&entries[..n]) {
            Ok(json) if s.set_item(SSH_HISTORY_KEY, &json).is_ok() => return n,
            _ if n == 0 => return 0,
            _ => n /= 2,
        }
    }
}

/// The commands shell tabs ran, oldest first.
pub fn load_shell_history() -> Vec<String> {
    storage()
        .and_then(|s| s.get_item(SHELL_HISTORY_KEY).ok().flatten())
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

/// Saves the shell history. It has no limit of its own: when the site's
/// storage (about 5 MB) is full, the oldest tenth goes, until it fits.
pub fn save_shell_history(list: &mut Vec<String>) {
    let Some(s) = storage() else { return };
    loop {
        match serde_json::to_string(&list) {
            Ok(json) if s.set_item(SHELL_HISTORY_KEY, &json).is_ok() => return,
            _ if list.is_empty() => return,
            _ => {
                let n = list.len().div_ceil(10);
                list.drain(..n);
            }
        }
    }
}

/// Whether a `storage` event is about the shell history.
pub fn is_shell_history_key(key: &str) -> bool {
    key == SHELL_HISTORY_KEY
}

/// Asks the browser not to clear this site's storage when the disk runs low
/// (which it may do for sites that didn't ask). Browsers may grant it quietly,
/// ask, or decline.
pub fn ask_to_keep_storage() {
    if let Ok(storage) = js_sys::Reflect::get(&window().navigator(), &"storage".into()) {
        if let Ok(persist) = js_sys::Reflect::get(&storage, &"persist".into()) {
            if let Ok(f) = persist.dyn_into::<js_sys::Function>() {
                let _ = f.call0(&storage);
            }
        }
    }
}

pub fn clear_shell_history() {
    if let Some(s) = storage() {
        let _ = s.remove_item(SHELL_HISTORY_KEY);
    }
}

pub fn load_font_scale() -> Option<usize> {
    storage()?.get_item(FONT_KEY).ok().flatten()?.parse().ok()
}

pub fn save_font_scale(level: usize) {
    if let Some(s) = storage() {
        let _ = s.set_item(FONT_KEY, &level.to_string());
    }
}

pub fn new_id() -> String {
    let rand = (js_sys::Math::random() * 1e9) as u64;
    format!("{:x}{:x}", js_sys::Date::now() as u64, rand)
}

/// Turns what a person types ("office", "10.0.0.5:7022", "https://host")
/// into a WebSocket URL for the node. `tls` picks wss:// unless the address
/// names a scheme itself; an unencrypted scheme with `tls` on is refused, so
/// plain ws:// only ever happens on purpose.
pub fn normalize_url(input: &str, tls: bool) -> Result<String, String> {
    let s = input.trim();
    if s.is_empty() {
        return Err("Enter the node's address, e.g. office.lan:7022".into());
    }
    let secure_page = window().location().protocol().map(|p| p == "https:").unwrap_or(false);
    let plain = s.starts_with("ws://") || s.starts_with("http://");
    if plain && tls {
        return Err("That address is unencrypted (ws:// or http://). Remove the scheme, or turn off Use TLS if you really mean it.".into());
    }
    let (scheme, rest) = if let Some(r) = s.strip_prefix("ws://") {
        ("ws", r)
    } else if let Some(r) = s.strip_prefix("wss://") {
        ("wss", r)
    } else if let Some(r) = s.strip_prefix("http://") {
        ("ws", r)
    } else if let Some(r) = s.strip_prefix("https://") {
        ("wss", r)
    } else if s.contains("://") {
        return Err("Use ws://, wss://, http:// or https:// (or no scheme at all)".into());
    } else {
        (if tls || secure_page { "wss" } else { "ws" }, s)
    };
    let (host_port, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if host_port.is_empty() || host_port.contains(char::is_whitespace) {
        return Err("That address doesn't look right".into());
    }
    let host_port = if host_port.starts_with('[') {
        // [v6]:port or [v6]
        if host_port.contains("]:") {
            host_port.to_string()
        } else {
            format!("{host_port}:{DEFAULT_PORT}")
        }
    } else if host_port.matches(':').count() > 1 {
        // bare IPv6 without brackets
        format!("[{host_port}]:{DEFAULT_PORT}")
    } else if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:{DEFAULT_PORT}")
    };
    let path = if path.is_empty() || path == "/" { WS_PATH } else { path };
    if scheme == "ws" && secure_page {
        return Err("This page is served over https, so the browser only allows encrypted (wss://) connections. Turn Use TLS back on.".into());
    }
    Ok(format!("{scheme}://{host_port}{path}"))
}

/// "wss://office.lan:7022/ws" -> "https://office.lan:7022/": where to go to
/// accept a node's self-signed certificate.
pub fn trust_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("wss://")?;
    let host_port = rest.split('/').next().unwrap_or(rest);
    Some(format!("https://{host_port}/"))
}

pub fn is_tls(url: &str) -> bool {
    url.starts_with("wss://")
}

/// "ws://office.lan:7022/ws" -> "office.lan"
pub fn host_of(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let host_port = rest.split('/').next().unwrap_or(rest);
    if let Some(v6) = host_port.strip_prefix('[') {
        return v6.split(']').next().unwrap_or(v6).to_string();
    }
    host_port.split(':').next().unwrap_or(host_port).to_string()
}
