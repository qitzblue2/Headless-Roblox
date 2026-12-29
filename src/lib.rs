//! RCC: a headless console client for Roblox experiences you control.
//!
//! See `docs/FEASIBILITY.md` for what is and is not possible, and why.

pub mod app;
pub mod auth;
pub mod commands;
pub mod config;
pub mod diagnostics;
pub mod discovery;
pub mod http;
pub mod opencloud;
pub mod session;
pub mod ui;

/// Removes control characters from text that came from the network, so that a
/// player or experience name cannot send escape sequences to the terminal.
pub fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}
