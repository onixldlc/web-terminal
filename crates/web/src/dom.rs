//! Small helpers over web-sys.

use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{AddEventListenerOptions, Document, Element, Event, EventTarget, HtmlElement, Window};

pub fn window() -> Window {
    web_sys::window().expect("no window")
}

pub fn document() -> Document {
    window().document().expect("no document")
}

pub fn by_id<T: JsCast>(id: &str) -> T {
    document()
        .get_element_by_id(id)
        .unwrap_or_else(|| panic!("index.html is missing #{id}"))
        .dyn_into::<T>()
        .unwrap_or_else(|_| panic!("#{id} has the wrong element type"))
}

pub fn el(tag: &str, class: &str) -> HtmlElement {
    let e: HtmlElement = document()
        .create_element(tag)
        .expect("create_element")
        .unchecked_into();
    if !class.is_empty() {
        e.set_class_name(class);
    }
    e
}

pub fn text(tag: &str, class: &str, content: &str) -> HtmlElement {
    let e = el(tag, class);
    e.set_text_content(Some(content));
    e
}

pub fn set_hidden(e: &Element, hidden: bool) {
    let _ = e.class_list().toggle_with_force("hidden", hidden);
}

pub fn now() -> f64 {
    window().performance().map(|p| p.now()).unwrap_or(0.0)
}

/// Walks up from an event target to the closest element matching `selector`.
pub fn closest(ev: &Event, selector: &str) -> Option<Element> {
    ev.target()?
        .dyn_into::<Element>()
        .ok()?
        .closest(selector)
        .ok()
        .flatten()
}

/// An event listener that is removed again when dropped.
pub struct Listener {
    target: EventTarget,
    name: &'static str,
    cb: Closure<dyn FnMut(Event)>,
}

impl Listener {
    pub fn new<E: JsCast + 'static>(
        target: &EventTarget,
        name: &'static str,
        f: impl FnMut(E) + 'static,
    ) -> Self {
        Self::build(target, name, false, f)
    }

    /// Like `new`, but allowed to call `preventDefault` (for wheel events).
    pub fn active<E: JsCast + 'static>(
        target: &EventTarget,
        name: &'static str,
        f: impl FnMut(E) + 'static,
    ) -> Self {
        Self::build(target, name, true, f)
    }

    fn build<E: JsCast + 'static>(
        target: &EventTarget,
        name: &'static str,
        non_passive: bool,
        mut f: impl FnMut(E) + 'static,
    ) -> Self {
        let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| f(ev.unchecked_into::<E>()));
        if non_passive {
            let opts = AddEventListenerOptions::new();
            opts.set_passive(false);
            let _ = target.add_event_listener_with_callback_and_add_event_listener_options(
                name,
                cb.as_ref().unchecked_ref(),
                &opts,
            );
        } else {
            let _ = target.add_event_listener_with_callback(name, cb.as_ref().unchecked_ref());
        }
        Listener { target: target.clone(), name, cb }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self
            .target
            .remove_event_listener_with_callback(self.name, self.cb.as_ref().unchecked_ref());
    }
}

/// Runs `f` once after `ms` milliseconds.
pub fn set_timeout(ms: i32, f: impl FnOnce() + 'static) {
    let cb = Closure::once_into_js(f);
    let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(cb.unchecked_ref(), ms);
}

/// Runs `f` before the next repaint.
pub fn request_frame(f: impl FnOnce() + 'static) {
    let cb = Closure::once_into_js(f);
    let _ = window().request_animation_frame(cb.unchecked_ref());
}

/// A repeating timer, cancelled on drop.
pub struct Interval {
    id: i32,
    _cb: Closure<dyn FnMut()>,
}

impl Interval {
    pub fn new(ms: i32, f: impl FnMut() + 'static) -> Self {
        let cb = Closure::<dyn FnMut()>::new(f);
        let id = window()
            .set_interval_with_callback_and_timeout_and_arguments_0(cb.as_ref().unchecked_ref(), ms)
            .unwrap_or(0);
        Interval { id, _cb: cb }
    }
}

impl Drop for Interval {
    fn drop(&mut self) {
        window().clear_interval_with_handle(self.id);
    }
}

/// Writes text to the system clipboard. Uses the async Clipboard API when
/// available (secure contexts such as localhost or https), otherwise falls
/// back to a hidden textarea + execCommand("copy").
pub fn copy_to_clipboard(text: &str) {
    let nav = window().navigator();
    let clipboard = js_sys::Reflect::get(&nav, &"clipboard".into()).unwrap_or(JsValue::UNDEFINED);
    if !clipboard.is_undefined() && !clipboard.is_null() {
        if let Ok(write) = js_sys::Reflect::get(&clipboard, &"writeText".into())
            .and_then(|f| f.dyn_into::<js_sys::Function>())
        {
            if let Ok(promise) = write.call1(&clipboard, &JsValue::from_str(text)) {
                // Swallow rejections (e.g. permission denied) quietly.
                if let Ok(catch) = js_sys::Reflect::get(&promise, &"catch".into())
                    .and_then(|f| f.dyn_into::<js_sys::Function>())
                {
                    let noop = Closure::once_into_js(|_: JsValue| {});
                    let _ = catch.call1(&promise, &noop);
                }
                return;
            }
        }
    }
    let doc = document();
    let Ok(ta) = doc.create_element("textarea") else { return };
    let ta: web_sys::HtmlTextAreaElement = ta.unchecked_into();
    ta.set_value(text);
    let _ = ta.style().set_property("position", "fixed");
    let _ = ta.style().set_property("opacity", "0");
    if let Some(body) = doc.body() {
        let _ = body.append_child(&ta);
        ta.select();
        if let Ok(exec) = js_sys::Reflect::get(&doc, &"execCommand".into())
            .and_then(|f| f.dyn_into::<js_sys::Function>())
        {
            let _ = exec.call1(&doc, &"copy".into());
        }
        ta.remove();
    }
}

pub fn js_error_text(err: &JsValue) -> String {
    if let Some(e) = err.dyn_ref::<js_sys::Error>() {
        return String::from(e.message());
    }
    err.as_string().unwrap_or_else(|| "unknown error".into())
}
