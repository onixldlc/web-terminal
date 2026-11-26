//! web-terminal frontend: a terminal UI compiled to WebAssembly.
//!
//! It holds no SSH or shell logic. Each tab is a WebSocket to a node; the
//! node runs the shell, this side emulates the terminal and draws it.

mod app;
mod dom;
mod history;
mod net;
mod sshcmd;
mod store;
mod term;
mod upload;

use wasm_bindgen::prelude::*;

#[wasm_bindgen(start)]
pub fn main() {
    console_error_panic_hook::set_once();
    app::start();
}
