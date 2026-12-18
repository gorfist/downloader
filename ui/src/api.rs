//! Calls into the Tauri backend (`invoke`) and backend events (`listen`).

use serde::{Serialize, de::DeserializeOwned};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["window", "__TAURI__", "core"], js_name = invoke, catch)]
    async fn tauri_invoke(cmd: &str, args: JsValue) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(js_namespace = ["window", "__TAURI__", "event"], js_name = listen)]
    async fn tauri_listen(event: &str, handler: &Closure<dyn FnMut(JsValue)>) -> JsValue;
}

fn to_js(v: &impl Serialize) -> Result<JsValue, String> {
    // json_compatible: maps become plain objects, u64 becomes a number.
    v.serialize(&serde_wasm_bindgen::Serializer::json_compatible())
        .map_err(|e| e.to_string())
}

pub async fn call<R: DeserializeOwned>(cmd: &str, args: impl Serialize) -> Result<R, String> {
    let args = to_js(&args)?;
    let result = match tauri_invoke(cmd, args).await {
        Ok(v) => serde_wasm_bindgen::from_value(v).map_err(|e| format!("{cmd}: bad reply: {e}")),
        Err(e) => Err(e.as_string().unwrap_or_else(|| format!("{e:?}"))),
    };
    if let Err(e) = &result {
        log("warn", &format!("{cmd} failed: {e}"));
    } else {
        log("debug", &format!("{cmd} ok"));
    }
    result
}

/// Send a line to the app's log file.
pub fn log(level: &str, message: &str) {
    if let Ok(args) = to_js(&serde_json::json!({ "level": level, "message": message })) {
        wasm_bindgen_futures::spawn_local(async move {
            let _ = tauri_invoke("ui_log", args).await;
        });
    }
}

/// Call a command that takes no arguments.
pub async fn call0<R: DeserializeOwned>(cmd: &str) -> Result<R, String> {
    call(cmd, serde_json::json!({})).await
}

/// Subscribe to a backend event for the life of the page.
pub fn listen<T: DeserializeOwned + 'static>(event: &'static str, f: impl Fn(T) + 'static) {
    let closure = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
        let payload =
            js_sys::Reflect::get(&ev, &JsValue::from_str("payload")).unwrap_or(JsValue::NULL);
        match serde_wasm_bindgen::from_value::<T>(payload) {
            Ok(v) => f(v),
            Err(e) => {
                let msg = format!("bad '{event}' payload: {e}");
                web_sys::console::error_1(&msg.clone().into());
                log("error", &msg);
            }
        }
    });
    wasm_bindgen_futures::spawn_local(async move {
        tauri_listen(event, &closure).await;
        closure.forget();
    });
}
