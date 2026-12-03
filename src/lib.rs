//! **ReLib** (`reko-lib`) — shared foundation for JAMeWi, JANODI, and ReCircles.
//!
//! # Modules
//!
//! - [`appearance`]: shared `reko.json` appearance settings, built-in and custom theme parsing,
//!   palette resolution, glass [`appearance::Material`] opacity math, and optional live config
//!   watching (`config-watch` feature, enabled by default).
//! - [`motion`]: closed-form critically damped / underdamped [`motion::Spring`] physics and
//!   interpolation helpers.
//! - [`wayland_blur`] (`wayland-blur` feature, enabled by default): live Wayland background blur
//!   via `ext_background_effect_manager_v1` on GTK's Wayland connection, plus rounded-rectangle
//!   Cairo region builders.
//! - [`island_peer`] (`island-peer` feature): D-Bus state exchange and shared placement math
//!   between JAMeWi and JANODI.
//! - [`notification_history`] (`notification-history` feature): shared notification-history data
//!   format and `dev.rekosk.Janodi` D-Bus client/watcher for JANODI and ReCircles.
//! - [`snake_progress`] (`snake-progress` feature): wavy progress rendering and animation for
//!   JAMeWi and JANODI.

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

pub use error::Error;
