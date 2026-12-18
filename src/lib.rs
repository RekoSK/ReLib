//! **ReLib** (`reko-lib`) — shared foundation for JAMeWi, JANODI, ReIsland, and ReCircles.
//!
//! # Modules
//!
//! - [`appearance`]: shared `reko.json` appearance settings, built-in and custom theme parsing,
//!   palette resolution, glass [`appearance::Material`] opacity math, and optional live config
//!   watching (`config-watch` feature, enabled by default).
//! - [`motion`]: closed-form critically damped / underdamped [`motion::Spring`] physics and
//!   interpolation helpers.
//! - `wayland_blur` (`wayland-blur` feature, enabled by default): live Wayland background blur
//!   via `ext_background_effect_manager_v1` on GTK's Wayland connection, plus rounded-rectangle
//!   Cairo region builders.
//! - `island_peer` (`island-peer` feature): D-Bus state exchange and shared multi-island
//!   placement math between JAMeWi, JANODI, and ReIsland.
//! - `notification_history` (`notification-history` feature): shared notification-history data
//!   format and `dev.rekosk.Janodi` D-Bus client/watcher for JANODI, ReIsland, and ReCircles.
//! - `snake_progress` (`snake-progress` feature): determinate and indeterminate wavy progress
//!   rendering and animation for JAMeWi, JANODI, ReIsland, and ReCircles.

pub mod appearance;
pub mod error;
pub mod motion;

#[cfg(feature = "wayland-blur")]
pub mod wayland_blur;

#[cfg(feature = "island-peer")]
pub mod island_peer;

#[cfg(feature = "notification-history")]
pub mod notification_history;

#[cfg(feature = "snake-progress")]
pub mod snake_progress;

#[cfg(all(
    test,
    feature = "wayland-blur",
    feature = "island-peer",
    feature = "notification-history",
    feature = "snake-progress"
))]
mod perf_bench;

pub use error::Error;
