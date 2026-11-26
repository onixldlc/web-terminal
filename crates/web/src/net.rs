//! WebSocket connection to a node.

use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{BinaryType, CloseEvent, Event, MessageEvent, WebSocket};

use crate::app::{dispatch, Msg};
use proto::ClientMsg;

pub enum NetEvent {
    Open,
    Text(String),
    Binary(Vec<u8>),
    Closed { code: u16, reason: String },
}

/// One WebSocket. Every event is delivered as `Msg::Net(id, ..)`; dropping
/// the `Conn` detaches the handlers and closes the socket.
pub struct Conn {
    ws: WebSocket,
    _on_open: Closure<dyn FnMut(Event)>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_close: Closure<dyn FnMut(CloseEvent)>,
}

impl Conn {
    pub fn open(id: u32, url: &str) -> Result<Conn, String> {
        let ws = WebSocket::new(url).map_err(|e| crate::dom::js_error_text(&e))?;
        ws.set_binary_type(BinaryType::Arraybuffer);

        let on_open = Closure::<dyn FnMut(Event)>::new(move |_| dispatch(Msg::Net(id, NetEvent::Open)));
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
            let data = e.data();
            if let Some(text) = data.as_string() {
                dispatch(Msg::Net(id, NetEvent::Text(text)));
            } else if let Ok(buf) = data.dyn_into::<js_sys::ArrayBuffer>() {
                let bytes = js_sys::Uint8Array::new(&buf).to_vec();
                dispatch(Msg::Net(id, NetEvent::Binary(bytes)));
            }
        });
        let on_close = Closure::<dyn FnMut(CloseEvent)>::new(move |e: CloseEvent| {
            dispatch(Msg::Net(id, NetEvent::Closed { code: e.code(), reason: e.reason() }));
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));

        Ok(Conn { ws, _on_open: on_open, _on_message: on_message, _on_close: on_close })
    }

    /// The underlying socket, for streaming uploads.
    pub fn socket(&self) -> WebSocket {
        self.ws.clone()
    }

    fn is_open(&self) -> bool {
        self.ws.ready_state() == WebSocket::OPEN
    }

    pub fn send(&self, msg: &ClientMsg) {
        if self.is_open() {
            if let Ok(json) = serde_json::to_string(msg) {
                let _ = self.ws.send_with_str(&json);
            }
        }
    }

    pub fn send_bytes(&self, data: &[u8]) {
        if self.is_open() && !data.is_empty() {
            let _ = self.ws.send_with_u8_array(data);
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.ws.set_onopen(None);
        self.ws.set_onmessage(None);
        self.ws.set_onclose(None);
        let _ = self.ws.close();
    }
}
