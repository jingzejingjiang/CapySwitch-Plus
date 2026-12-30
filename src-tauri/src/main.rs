#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod adapter;
mod ai_control;
mod auth;
mod crypto;
mod data;
mod desktop;
mod engine;
mod error;
mod isolation;
mod login;
mod notices;
mod online;
mod portable;
mod preferences;
mod processes;
mod projects;
mod quota;
mod recovery;
mod schedule;
mod services;
mod state;
mod store;
mod switching;
mod tray;
mod updater_atomic;
mod updates;
mod wake;
mod windows;
use error::{Fail, Result};
fn main() {
    desktop::launch()
}
#[cfg(any(windows, test))]
mod cache;
#[cfg(target_os = "macos")]
mod history;
mod jobs;
mod reset;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod win_client;
#[cfg(any(test, windows))]
mod win_process;
#[cfg(windows)]
mod win_startup;
#[cfg(windows)]
mod windows_bridge;
