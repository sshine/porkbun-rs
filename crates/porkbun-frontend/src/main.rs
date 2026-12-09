//! The mount point: what runs when the wasm module boots.

mod api;
mod app;
mod cookie;
mod model;

fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(app::App);
}
