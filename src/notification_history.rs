//! Shared notification-history data format and `dev.rekosk.Janodi` session D-Bus client
//! and live watcher for JANODI, ReIsland, and ReCircles.

use std::rc::Rc;

use gtk::gdk_pixbuf::{InterpType, Pixbuf};
use gtk::gio::{self, DBusConnection, SignalSubscriptionId};
use gtk::glib::Variant;
use gtk::prelude::*;
use serde::{Deserialize, Serialize};

use crate::Error;

pub const BUS_NAME: &str = "dev.rekosk.Janodi";
pub const OBJECT_PATH: &str = "/dev/rekosk/Janodi";
pub const INTERFACE: &str = "dev.rekosk.Janodi";

pub const METHOD_GET_HISTORY_JSON: &str = "GetHistoryJson";
pub const METHOD_GET_COUNT: &str = "GetCount";
pub const METHOD_CLEAR_HISTORY: &str = "ClearHistory";
pub const METHOD_REMOVE: &str = "Remove";
pub const METHOD_HIDE_ACTIVE: &str = "HideActive";
pub const SIGNAL_HISTORY_CHANGED: &str = "HistoryChanged";

const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const DBUS_INTERFACE: &str = "org.freedesktop.DBus";

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum NotificationUrgency {
    Low,
    #[default]
    Normal,
    Critical,
}

/// Serializable notification snapshot exchanged between `janodi`, `reisland`, and `recircles`
/// over `dev.rekosk.Janodi.GetHistoryJson` and `janodi history --json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: u32,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub urgency: NotificationUrgency,
    #[serde(default)]
    pub critical: bool,
    #[serde(default)]
    pub timestamp_ms: u64,
    #[serde(default)]
    pub age_secs: u64,
    #[serde(default)]
    pub active: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app_icon: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
}

impl HistoryEntry {
    pub fn display_app(&self) -> &str {
        let trimmed = self.app.trim();
        if trimmed.is_empty() {
            "Notification"
        } else {
            trimmed
        }
    }

    pub fn display_label(&self) -> String {
        let primary = collapse_and_truncate(&self.summary, 54);
        if !primary.is_empty() {
            return primary;
        }
        let body = collapse_and_truncate(&self.body, 54);
        if !body.is_empty() {
            return body;
        }
        collapse_and_truncate(self.display_app(), 54)
    }

    pub fn detail(&self) -> String {
        let age = format_relative_age(self.age_secs);
        let prefix = if self.critical { "Critical · " } else { "" };
        let snippet = collapse_and_truncate(&self.body, 72);
        if snippet.is_empty() {
            format!("{prefix}{} · {age}", self.display_app())
        } else {
            format!("{prefix}{} · {age} · {snippet}", self.display_app())
        }
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return true;
        }
        let urgency_tag = if self.critical { "critical urgent" } else { "" };
        trimmed.split_whitespace().all(|term| {
            contains_ascii_ignore_case(&self.app, term)
                || contains_ascii_ignore_case(&self.summary, term)
                || contains_ascii_ignore_case(&self.body, term)
                || contains_ascii_ignore_case(urgency_tag, term)
        })
    }
}

#[inline]
fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    let h = haystack.as_bytes();
    if n.len() > h.len() {
        return false;
    }
    let first = n[0].to_ascii_lowercase();
    let limit = h.len() - n.len();
    let tail = &n[1..];
    for i in 0..=limit {
        if h[i].to_ascii_lowercase() == first && h[i + 1..i + n.len()].eq_ignore_ascii_case(tail) {
            return true;
        }
    }
    false
}

fn collapse_and_truncate(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max_chars.saturating_mul(4)));
    let mut char_count = 0usize;
    let mut truncated = false;
    for word in text.split_whitespace() {
        if !out.is_empty() {
            if char_count < max_chars {
                out.push(' ');
                char_count += 1;
            } else {
                truncated = true;
                break;
            }
        }
        for ch in word.chars() {
            if char_count < max_chars {
                out.push(ch);
                char_count += 1;
            } else {
                truncated = true;
                break;
            }
        }
        if truncated {
            break;
        }
    }
    if truncated {
        out.push('…');
    }
    out
}

pub fn format_relative_age(age_secs: u64) -> String {
    if age_secs < 5 {
        "just now".into()
    } else if age_secs < 60 {
        format!("{age_secs}s ago")
    } else if age_secs < 3600 {
        format!("{}m ago", age_secs / 60)
    } else if age_secs < 86_400 {
        format!("{}h ago", age_secs / 3600)
    } else {
        format!("{}d ago", age_secs / 86_400)
    }
}

pub fn parse_history_json(json: &str) -> Result<Vec<HistoryEntry>, Error> {
    serde_json::from_str(json)
        .map_err(|err| Error::new(format!("Invalid JANODI history JSON: {err}")))
}

pub fn serialize_history_json(entries: &[HistoryEntry]) -> Result<String, Error> {
    serde_json::to_string(entries)
        .map_err(|err| Error::new(format!("Could not serialize JANODI history JSON: {err}")))
}

fn session_bus() -> Result<DBusConnection, Error> {
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .map_err(|err| Error::new(format!("Could not connect to session D-Bus: {err}")))
}

fn is_janodi_unavailable_error(err: &str) -> bool {
    err.contains("ServiceUnknown")
        || err.contains("NameHasNoOwner")
        || err.contains("The name dev.rekosk.Janodi was not provided")
}

fn map_dbus_error(action: &str, err: impl std::fmt::Display) -> Error {
    let msg = err.to_string();
    if is_janodi_unavailable_error(&msg) {
        Error::new("JANODI is not running")
    } else {
        Error::new(format!("JANODI {action} failed: {msg}"))
    }
}

fn call_control(method: &str, params: Option<&Variant>) -> Result<Variant, Error> {
    let conn = session_bus()?;
    conn.call_sync(
        Some(BUS_NAME),
        OBJECT_PATH,
        INTERFACE,
        method,
        params,
        None,
        gio::DBusCallFlags::NONE,
        3_000,
        gio::Cancellable::NONE,
    )
    .map_err(|err| map_dbus_error(method, err))
}

/// Returns `true` when `dev.rekosk.Janodi` currently has an active owner on the session bus.
pub fn is_running() -> bool {
    let Ok(conn) = session_bus() else {
        return false;
    };
    let Ok(reply) = conn.call_sync(
        Some(DBUS_NAME),
        DBUS_PATH,
        DBUS_INTERFACE,
        "NameHasOwner",
        Some(&(BUS_NAME,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        300,
        gio::Cancellable::NONE,
    ) else {
        return false;
    };
    reply.get::<(bool,)>().is_some_and(|(owned,)| owned)
}

/// Non-blocking check for whether `dev.rekosk.Janodi` currently owns its session D-Bus name.
///
/// Must be called on a thread with an active `glib::MainContext` (such as the GTK main thread);
/// `on_result` runs on that main context when the reply arrives.
pub fn is_running_async(on_result: impl FnOnce(bool) + 'static) {
    gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |res| {
        let Ok(conn) = res else {
            on_result(false);
            return;
        };
        is_running_on_async(&conn, on_result);
    });
}

/// Non-blocking `NameHasOwner` check on an existing session [`DBusConnection`].
///
/// Must be called on a thread with an active `glib::MainContext`.
pub fn is_running_on_async(conn: &DBusConnection, on_result: impl FnOnce(bool) + 'static) {
    conn.call(
        Some(DBUS_NAME),
        DBUS_PATH,
        DBUS_INTERFACE,
        "NameHasOwner",
        Some(&(BUS_NAME,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        300,
        gio::Cancellable::NONE,
        move |res| {
            let running = res
                .ok()
                .and_then(|reply| reply.get::<(bool,)>())
                .is_some_and(|(owned,)| owned);
            on_result(running);
        },
    );
}

/// Fetch raw JSON from `dev.rekosk.Janodi.GetHistoryJson(older_only)`.
pub fn get_history_json(older_only: bool) -> Result<String, Error> {
    let reply = call_control(METHOD_GET_HISTORY_JSON, Some(&(older_only,).to_variant()))?;
    reply
        .get::<(String,)>()
        .map(|(json,)| json)
        .ok_or_else(|| Error::new("Unexpected reply from JANODI GetHistoryJson"))
}

/// Fetch and deserialize stored notifications from `dev.rekosk.Janodi`.
pub fn list(older_only: bool) -> Result<Vec<HistoryEntry>, Error> {
    let json = get_history_json(older_only)?;
    parse_history_json(&json)
}

/// Non-blocking fetch and deserialization of stored notifications from `dev.rekosk.Janodi` on an existing [`DBusConnection`].
///
/// Must be called on a thread with an active `glib::MainContext`.
pub fn list_on_async(
    conn: &DBusConnection,
    older_only: bool,
    on_result: impl FnOnce(Result<Vec<HistoryEntry>, Error>) + 'static,
) {
    conn.call(
        Some(BUS_NAME),
        OBJECT_PATH,
        INTERFACE,
        METHOD_GET_HISTORY_JSON,
        Some(&(older_only,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        3_000,
        gio::Cancellable::NONE,
        move |reply| {
            let out = reply
                .map_err(|err| map_dbus_error(METHOD_GET_HISTORY_JSON, err))
                .and_then(|v| {
                    v.get::<(String,)>()
                        .map(|(json,)| json)
                        .ok_or_else(|| Error::new("Unexpected reply from JANODI GetHistoryJson"))
                })
                .and_then(|json| parse_history_json(&json));
            on_result(out);
        },
    );
}

/// Non-blocking fetch and deserialization of stored notifications from `dev.rekosk.Janodi`.
///
/// Must be called on a thread with an active `glib::MainContext`.
pub fn list_async(
    older_only: bool,
    on_result: impl FnOnce(Result<Vec<HistoryEntry>, Error>) + 'static,
) {
    gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |res| {
        let conn = match res {
            Ok(conn) => conn,
            Err(err) => {
                on_result(Err(Error::new(format!(
                    "Could not connect to session D-Bus: {err}"
                ))));
                return;
            }
        };
        list_on_async(&conn, older_only, on_result);
    });
}

/// Query the number of stored notifications (`older_only = true` excludes an active alert).
pub fn get_count(older_only: bool) -> Result<u32, Error> {
    let reply = call_control(METHOD_GET_COUNT, Some(&(older_only,).to_variant()))?;
    reply
        .get::<(u32,)>()
        .map(|(count,)| count)
        .ok_or_else(|| Error::new("Unexpected reply from JANODI GetCount"))
}

/// Remove a single notification by ID (or dismiss it if currently active).
pub fn remove(id: u32) -> Result<bool, Error> {
    let reply = call_control(METHOD_REMOVE, Some(&(id,).to_variant()))?;
    reply
        .get::<(bool,)>()
        .map(|(removed,)| removed)
        .ok_or_else(|| Error::new("Unexpected reply from JANODI Remove"))
}

/// Remove multiple notification IDs over a single session bus connection.
/// Returns `(removed_count, first_error)`.
pub fn remove_many(ids: &[u32]) -> (usize, Option<Error>) {
    if ids.is_empty() {
        return (0, None);
    }
    let conn = match session_bus() {
        Ok(c) => c,
        Err(err) => return (0, Some(err)),
    };
    let mut removed_count = 0usize;
    let mut first_error: Option<Error> = None;
    for &id in ids {
        match conn.call_sync(
            Some(BUS_NAME),
            OBJECT_PATH,
            INTERFACE,
            METHOD_REMOVE,
            Some(&(id,).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            3_000,
            gio::Cancellable::NONE,
        ) {
            Ok(reply) => {
                if reply.get::<(bool,)>().is_some_and(|(ok,)| ok) {
                    removed_count += 1;
                }
            }
            Err(err) => {
                let mapped = map_dbus_error(METHOD_REMOVE, err);
                if first_error.is_none() {
                    first_error = Some(mapped);
                }
            }
        }
    }
    (removed_count, first_error)
}

/// Clear all archived notifications in JANODI's history and return how many were cleared.
pub fn clear_history() -> Result<u32, Error> {
    let reply = call_control(METHOD_CLEAR_HISTORY, None)?;
    reply
        .get::<(u32,)>()
        .map(|(cleared,)| cleared)
        .ok_or_else(|| Error::new("Unexpected reply from JANODI ClearHistory"))
}

/// Hide any currently visible notification on JANODI's island into history.
pub fn hide_active() -> Result<bool, Error> {
    let reply = call_control(METHOD_HIDE_ACTIVE, None)?;
    reply
        .get::<(bool,)>()
        .map(|(hid,)| hid)
        .ok_or_else(|| Error::new("Unexpected reply from JANODI HideActive"))
}

/// Broadcast `HistoryChanged(count)` from the JANODI daemon.
pub fn emit_history_changed(conn: &DBusConnection, count: u32) -> Result<(), Error> {
    conn.emit_signal(
        None,
        OBJECT_PATH,
        INTERFACE,
        SIGNAL_HISTORY_CHANGED,
        Some(&(count,).to_variant()),
    )
    .map_err(|err| Error::new(format!("Could not emit {SIGNAL_HISTORY_CHANGED}: {err}")))
}

/// Live session D-Bus watcher for JANODI's `HistoryChanged` signal and service availability.
pub struct HistoryWatcher {
    conn: DBusConnection,
    subs: Vec<SignalSubscriptionId>,
}

impl HistoryWatcher {
    /// Connect to the session bus and subscribe to `HistoryChanged` and `NameOwnerChanged`.
    /// Returns `None` if the session bus is unavailable.
    pub fn connect(
        on_history_changed: impl Fn(u32) + 'static,
        on_running_changed: impl Fn(bool) + 'static,
    ) -> Option<Self> {
        let conn = session_bus().ok()?;
        Some(Self::connect_on(&conn, on_history_changed, on_running_changed))
    }

    /// Non-blocking connect to the session bus and subscribe to `HistoryChanged` and
    /// `NameOwnerChanged`.
    ///
    /// Must be called on a thread with an active `glib::MainContext`.
    pub fn connect_async(
        on_history_changed: impl Fn(u32) + 'static,
        on_running_changed: impl Fn(bool) + 'static,
        on_ready: impl FnOnce(Option<Self>) + 'static,
    ) {
        gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |res| {
            let watcher = res
                .ok()
                .map(|conn| Self::connect_on(&conn, on_history_changed, on_running_changed));
            on_ready(watcher);
        });
    }

    /// Subscribe on an existing session [`DBusConnection`].
    pub fn connect_on(
        conn: &DBusConnection,
        on_history_changed: impl Fn(u32) + 'static,
        on_running_changed: impl Fn(bool) + 'static,
    ) -> Self {
        let on_history: Rc<dyn Fn(u32)> = Rc::new(on_history_changed);
        let on_running: Rc<dyn Fn(bool)> = Rc::new(on_running_changed);

        let sub_history = conn.signal_subscribe(
            Some(BUS_NAME),
            Some(INTERFACE),
            Some(SIGNAL_HISTORY_CHANGED),
            Some(OBJECT_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, params| {
                let count = params.get::<(u32,)>().map(|(n,)| n).unwrap_or(0);
                on_history(count);
            },
        );

        let sub_owner = conn.signal_subscribe(
            Some(DBUS_NAME),
            Some(DBUS_INTERFACE),
            Some("NameOwnerChanged"),
            Some(DBUS_PATH),
            Some(BUS_NAME),
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, params: &Variant| {
                if let Some((name, _old_owner, new_owner)) =
                    params.get::<(String, String, String)>()
                {
                    if name == BUS_NAME {
                        on_running(!new_owner.is_empty());
                    }
                }
            },
        );

        Self {
            conn: conn.clone(),
            subs: vec![sub_history, sub_owner],
        }
    }
}

impl Drop for HistoryWatcher {
    fn drop(&mut self) {
        for sub in self.subs.drain(..) {
            self.conn.signal_unsubscribe(sub);
        }
    }
}

/// Load a cached notification icon image from disk, scaling down to `max_px` while preserving aspect ratio.
pub fn load_icon_from_path(path: &str, max_px: i32) -> Option<Pixbuf> {
    if max_px <= 0 {
        let pb = Pixbuf::from_file(path).ok()?;
        return (pb.width() > 0 && pb.height() > 0).then_some(pb);
    }
    if let Some((_fmt, w, h)) = Pixbuf::file_info(path) {
        if w <= 0 || h <= 0 {
            return None;
        }
        let max_dim = w.max(h);
        if max_dim <= max_px {
            return Pixbuf::from_file(path).ok();
        }
        let scale = f64::from(max_px) / f64::from(max_dim);
        let nw = ((f64::from(w) * scale).round() as i32).max(1);
        let nh = ((f64::from(h) * scale).round() as i32).max(1);
        return Pixbuf::from_file_at_scale(path, nw, nh, false).ok();
    }
    let pb = Pixbuf::from_file(path).ok()?;
    let w = pb.width();
    let h = pb.height();
    if w <= 0 || h <= 0 {
        return None;
    }
    let max_dim = w.max(h);
    if max_dim <= max_px {
        return Some(pb);
    }
    let scale = f64::from(max_px) / f64::from(max_dim);
    let nw = ((f64::from(w) * scale).round() as i32).max(1);
    let nh = ((f64::from(h) * scale).round() as i32).max(1);
    pb.scale_simple(nw, nh, InterpType::Bilinear)
}

/// Resolve a `.desktop` entry icon via `gio::DesktopAppInfo` and the default GTK icon theme.
pub fn load_desktop_icon(desktop_entry: &str, size: i32) -> Option<Pixbuf> {
    let trimmed = desktop_entry.trim();
    if trimmed.is_empty() {
        return None;
    }
    let filename = if trimmed.ends_with(".desktop") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.desktop")
    };
    let icon = gio::DesktopAppInfo::new(&filename)?.icon()?;
    gtk::IconTheme::default()?
        .lookup_by_gicon(&icon, size, gtk::IconLookupFlags::FORCE_SIZE)?
        .load_icon()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(id: u32, critical: bool) -> HistoryEntry {
        HistoryEntry {
            id,
            revision: 1,
            app: "Discord".into(),
            summary: "Alex".into(),
            body: "Hey, are you free tonight?".into(),
            urgency: if critical {
                NotificationUrgency::Critical
            } else {
                NotificationUrgency::Normal
            },
            critical,
            timestamp_ms: 1_796_045_528_123,
            age_secs: 42,
            active: false,
            app_icon: "discord".into(),
            desktop_entry: Some("discord".into()),
            icon_path: None,
        }
    }

    #[test]
    fn parses_and_serializes_janodi_history_json_with_defaults() {
        let raw = r#"[
            {
                "id": 14,
                "revision": 15,
                "app": "Discord",
                "summary": "Alex",
                "body": "Hey, are you free tonight?",
                "urgency": "normal",
                "critical": false,
                "timestamp_ms": 1796045528123,
                "age_secs": 42,
                "active": false,
                "app_icon": "discord",
                "desktop_entry": "discord",
                "icon_path": "/run/user/1000/janodi/icons/icon-8421-9.png"
            },
            {
                "id": 15,
                "app": "Battery",
                "summary": "Low Battery",
                "body": "5% remaining",
                "urgency": "critical",
                "critical": true,
                "age_secs": 3
            }
        ]"#;
        let items = parse_history_json(raw).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, 14);
        assert_eq!(items[0].urgency, NotificationUrgency::Normal);
        assert_eq!(
            items[0].icon_path.as_deref(),
            Some("/run/user/1000/janodi/icons/icon-8421-9.png")
        );
        assert_eq!(items[1].id, 15);
        assert_eq!(items[1].urgency, NotificationUrgency::Critical);
        assert!(items[1].critical);
        assert_eq!(items[1].desktop_entry, None);

        let serialized = serialize_history_json(&items).unwrap();
        let reparsed = parse_history_json(&serialized).unwrap();
        assert_eq!(reparsed, items);

        // Optional empty fields are omitted from serialized output.
        let value: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        let second = value[1].as_object().unwrap();
        assert!(!second.contains_key("app_icon"));
        assert!(!second.contains_key("desktop_entry"));
        assert!(!second.contains_key("icon_path"));
    }

    #[test]
    fn formats_relative_ages_labels_and_matches_queries() {
        assert_eq!(format_relative_age(0), "just now");
        assert_eq!(format_relative_age(4), "just now");
        assert_eq!(format_relative_age(5), "5s ago");
        assert_eq!(format_relative_age(59), "59s ago");
        assert_eq!(format_relative_age(60), "1m ago");
        assert_eq!(format_relative_age(3599), "59m ago");
        assert_eq!(format_relative_age(3600), "1h ago");
        assert_eq!(format_relative_age(86_399), "23h ago");
        assert_eq!(format_relative_age(86_400), "1d ago");

        let normal = sample_entry(1, false);
        assert_eq!(normal.display_app(), "Discord");
        assert_eq!(normal.display_label(), "Alex");
        assert!(normal.detail().contains("Discord · 42s ago"));
        assert!(normal.matches_query(""));
        assert!(normal.matches_query("discord alex"));
        assert!(normal.matches_query("tonight"));
        assert!(!normal.matches_query("critical"));

        let crit = sample_entry(2, true);
        assert!(crit.detail().starts_with("Critical · "));
        assert!(crit.matches_query("critical"));
        assert!(crit.matches_query("urgent discord"));
        assert!(crit.matches_query("   \t\n "));
        assert!(crit.matches_query("DISCORD   aLeX   ToNiGhT"));
        assert!(crit.matches_query("CRITICAL URGENT"));
        assert!(!crit.matches_query("discord nonexistent_super_long_token"));

        let mut utf8_entry = sample_entry(3, false);
        utf8_entry.summary = "Café žltá čučoriedka".into();
        assert!(utf8_entry.matches_query("CAFé žltá"));
        assert!(!utf8_entry.matches_query("žltá missing"));
    }

    #[test]
    fn maps_unavailable_dbus_errors_cleanly() {
        assert_eq!(
            map_dbus_error(
                "GetHistoryJson",
                "GDBus.Error:org.freedesktop.DBus.Error.ServiceUnknown: The name dev.rekosk.Janodi was not provided"
            )
            .as_str(),
            "JANODI is not running"
        );
        assert_eq!(
            map_dbus_error("Remove", "Timeout was reached").as_str(),
            "JANODI Remove failed: Timeout was reached"
        );
    }
}
