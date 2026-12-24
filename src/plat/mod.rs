//! Everything that differs between Windows and Linux. Both sides offer the same functions.

#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(not(windows), path = "linux.rs")]
mod imp;
pub use imp::*;

pub struct Card {
    pub name: String,
    pub usage: f32,
    pub mem_used: Option<u64>,
    pub mem_total: Option<u64>,
    pub temp: Option<f32>,
}

#[derive(Clone)]
pub struct Startup {
    pub name: String,
    pub command: String,
    pub source: String,
    pub enabled: bool,
    /// a part of the system rather than an app
    pub system: bool,
    pub id: String,
}

#[derive(Clone)]
pub struct Service {
    pub name: String,
    pub description: String,
    pub state: String,
    pub running: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Priority {
    Low,
    Normal,
    High,
}
