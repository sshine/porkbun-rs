//! The selection cookie.
//!
//! Only the chosen suffixes are stored. The filter sliders are a view over the
//! pool, not a preference, so they are deliberately not persisted. The cookie
//! is written only after the visitor accepts the banner: its presence is the
//! consent.

/// The cookie name.
const COOKIE: &str = "domain_service_tlds";
/// One year, in seconds.
const MAX_AGE: i32 = 31_536_000;

use wasm_bindgen::JsCast;

fn document() -> Option<web_sys::HtmlDocument> {
    web_sys::window()?
        .document()
        .map(|document| document.unchecked_into())
}

/// The stored suffixes, or `None` when nothing has been stored.
pub fn read_selection() -> Option<Vec<String>> {
    let raw = document()?.cookie().ok()?;
    let prefix = format!("{COOKIE}=");
    for pair in raw.split(';') {
        let pair = pair.trim();
        let Some(value) = pair.strip_prefix(&prefix) else {
            continue;
        };
        let tlds: Vec<String> = value
            .split(',')
            .map(str::trim)
            .filter(|tld| !tld.is_empty())
            .map(str::to_owned)
            .collect();
        if !tlds.is_empty() {
            return Some(tlds);
        }
    }
    None
}

/// Stores the selection, or removes the cookie when nothing is selected.
pub fn write_selection(tlds: &[String]) {
    let Some(document) = document() else {
        return;
    };
    let cookie = if tlds.is_empty() {
        format!("{COOKIE}=; Path=/; Max-Age=0; SameSite=Lax")
    } else {
        format!(
            "{COOKIE}={}; Path=/; Max-Age={MAX_AGE}; SameSite=Lax",
            tlds.join(",")
        )
    };
    let _ = document.set_cookie(&cookie);
}
