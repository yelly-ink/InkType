// Typist: grey-text typing suggestions in any Mac app. Tab takes them, Esc puts them away, and ;;
// after a rough sentence rewrites it.

// typist-engine's modules were written as siblings inside typist-core's `core`, so the app reaches the
// same paths the same way.
use typist_core::{core, selection};

mod answer;
mod commands;
#[cfg(target_os = "macos")]
mod ghost_panel;
mod shell;

fn main() {
    shell::run();
}
