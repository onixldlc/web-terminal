//! Streaming dropped files to a node.
//!
//! The file is read slice by slice and sent as binary WebSocket frames.
//! We only read the next slice while the socket's send buffer is small, and
//! the node stops reading the socket while it can't keep up, so a 2 GB file
//! never sits in memory on either side.

use std::cell::Cell;
use std::rc::Rc;

use js_sys::{Function, Promise, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{DataTransfer, File, WebSocket};

use crate::app::{dispatch, Msg};

const CHUNK: f64 = 256.0 * 1024.0;
/// Pause reading while this much is queued in the socket.
const HIGH_WATER: u32 = 4 << 20;

/// Sends `file` over `ws` until done, cancelled or the socket closes.
/// Read errors come back as `Msg::UploadReadFailed(conn_id, ..)`.
pub fn pump(conn_id: u32, ws: WebSocket, file: File, cancel: Rc<Cell<bool>>) {
    wasm_bindgen_futures::spawn_local(async move {
        let size = file.size();
        let mut offset = 0.0;
        while offset < size {
            if cancel.get() || ws.ready_state() != WebSocket::OPEN {
                return;
            }
            if ws.buffered_amount() > HIGH_WATER {
                sleep(15).await;
                continue;
            }
            let end = (offset + CHUNK).min(size);
            let read = match file.slice_with_f64_and_f64(offset, end) {
                Ok(blob) => JsFuture::from(blob.array_buffer()).await,
                Err(e) => Err(e),
            };
            let buf = match read {
                Ok(buf) => buf,
                Err(e) => {
                    let why = crate::dom::js_error_text(&e);
                    dispatch(Msg::UploadReadFailed(conn_id, why));
                    return;
                }
            };
            if cancel.get() || ws.ready_state() != WebSocket::OPEN {
                return;
            }
            if ws.send_with_array_buffer(buf.unchecked_ref()).is_err() {
                return;
            }
            offset = end;
        }
    });
}

async fn sleep(ms: i32) {
    let promise = Promise::new(&mut |resolve, _| {
        let _ = crate::dom::window().set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
    });
    let _ = JsFuture::from(promise).await;
}

/// Does this drag carry files (as opposed to text or a link)?
pub fn has_files(dt: Option<DataTransfer>) -> bool {
    dt.map(|dt| dt.types().iter().any(|t| t.as_string().as_deref() == Some("Files")))
        .unwrap_or(false)
}

/// The dropped files, and how many folders were skipped. Must be called
/// while the drop event is being handled; afterwards the data is gone.
pub fn dropped_files(dt: &DataTransfer) -> (Vec<File>, usize) {
    let mut files = Vec::new();
    let mut folders = 0;
    let items = Reflect::get(dt, &"items".into()).unwrap_or(JsValue::UNDEFINED);
    let len = Reflect::get(&items, &"length".into()).ok().and_then(|v| v.as_f64()).unwrap_or(0.0) as u32;
    let call = |obj: &JsValue, method: &str| -> Option<JsValue> {
        let f = Reflect::get(obj, &method.into()).ok()?.dyn_into::<Function>().ok()?;
        f.call0(obj).ok().filter(|v| !v.is_null() && !v.is_undefined())
    };
    for i in 0..len {
        let Ok(item) = Reflect::get_u32(&items, i) else { continue };
        if Reflect::get(&item, &"kind".into()).ok().and_then(|k| k.as_string()).as_deref() != Some("file") {
            continue;
        }
        let is_dir = call(&item, "webkitGetAsEntry")
            .and_then(|e| Reflect::get(&e, &"isDirectory".into()).ok())
            .and_then(|d| d.as_bool())
            .unwrap_or(false);
        if is_dir {
            folders += 1;
        } else if let Some(file) = call(&item, "getAsFile").and_then(|f| f.dyn_into::<File>().ok()) {
            files.push(file);
        }
    }
    if len == 0 {
        // No DataTransferItemList: fall back to the plain file list.
        if let Some(list) = dt.files() {
            for i in 0..list.length() {
                if let Some(f) = list.get(i) {
                    files.push(f);
                }
            }
        }
    }
    (files, folders)
}

/// Sizes the way GNOME shows them (decimal units).
pub fn human(bytes: f64) -> String {
    const UNITS: [&str; 5] = ["bytes", "kB", "MB", "GB", "TB"];
    if bytes < 1000.0 {
        return format!("{bytes:.0} bytes");
    }
    let mut v = bytes;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.0} {}", UNITS[u])
    }
}

#[cfg(test)]
mod tests {
    use super::human;

    #[test]
    fn sizes() {
        assert_eq!(human(5.0), "5 bytes");
        assert_eq!(human(1500.0), "1.5 kB");
        assert_eq!(human(2_000_000_000.0), "2.0 GB");
        assert_eq!(human(734_003_200.0), "734 MB");
    }
}
