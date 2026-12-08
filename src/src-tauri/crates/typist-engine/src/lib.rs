//! typist-engine: grey-text typing suggestions and the ;; rewrite. It reads typist-core
//! and never the shell: what it needs from the app (the card, the grey-text panel, the global keys)
//! comes through `completions::TypistHost`, so it links no Tauri.

// The modules below were written as siblings inside typist-core's `core`, so `super::settings`, `crate::core::…`
// and `crate::selection::…` must keep resolving to typist-core.
use typist_core::core::*;
use typist_core::{core, selection};

pub mod completions;
pub mod ghost;
pub mod rewrite;
pub mod typing_stats;
