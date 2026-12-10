//! The preference cookies.
//!
//! The selected suffixes and the two filter positions are stored only after the
//! visitor accepts the banner: a cookie's presence is the consent. The filter
//! positions are kept separately so an empty selection can still remember the
//! sliders.

/// The selection cookie name.
const SELECTION_COOKIE: &str = "domain_service_tlds";
/// The filter cookie name.
const FILTER_COOKIE: &str = "domain_service_filter";
/// One year, in seconds.
const MAX_AGE: i32 = 31_536_000;

use wasm_bindgen::JsCast;

/// The two persisted slider positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilterPositions {
    /// The first-year slider.
    pub first: u16,
    /// The renewal slider.
    pub renew: u16,
}

fn document() -> Option<web_sys::HtmlDocument> {
    web_sys::window()?
        .document()
        .map(|document| document.unchecked_into())
}

fn cookies() -> Option<String> {
    document()?.cookie().ok()
}

/// The stored suffixes, or `None` when nothing has been stored.
pub fn read_selection() -> Option<Vec<String>> {
    let raw = cookies()?;
    let prefix = format!("{SELECTION_COOKIE}=");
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
        format!("{SELECTION_COOKIE}=; Path=/; Max-Age=0; SameSite=Lax")
    } else {
        format!(
            "{SELECTION_COOKIE}={}; Path=/; Max-Age={MAX_AGE}; SameSite=Lax",
            tlds.join(",")
        )
    };
    let _ = document.set_cookie(&cookie);
}

/// The stored slider positions, or `None` when they have not been stored.
pub fn read_filter() -> Option<FilterPositions> {
    let raw = cookies()?;
    let prefix = format!("{FILTER_COOKIE}=");
    for pair in raw.split(';') {
        let pair = pair.trim();
        let Some(value) = pair.strip_prefix(&prefix) else {
            continue;
        };
        let Some((first, renew)) = value.split_once(',') else {
            continue;
        };
        let (Ok(first), Ok(renew)) = (first.parse(), renew.parse()) else {
            continue;
        };
        return Some(FilterPositions { first, renew });
    }
    None
}

/// Stores both slider positions.
pub fn write_filter(first: u16, renew: u16) {
    let Some(document) = document() else {
        return;
    };
    let cookie =
        format!("{FILTER_COOKIE}={first},{renew}; Path=/; Max-Age={MAX_AGE}; SameSite=Lax");
    let _ = document.set_cookie(&cookie);
}
