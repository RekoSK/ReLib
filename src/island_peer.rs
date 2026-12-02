//! D-Bus state exchange and shared placement calculation between JAMeWi (`dev.rekosk.Jamewi`)
//! and JANODI (`dev.rekosk.Janodi`), so that when both islands show at once whichever appeared
//! first shifts left side-by-side, and when JAMeWi is minimized to the top edge JANODI sits
//! centered directly beneath it.

use std::cell::Cell;
use std::rc::Rc;

use gtk::gio::{self, DBusConnection, SignalSubscriptionId};
use gtk::glib::{self, Variant};
use gtk::prelude::*;

use crate::Error;

const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const DBUS_INTERFACE: &str = "org.freedesktop.DBus";

pub const METHOD_GET_ISLAND_STATE: &str = "GetIslandState";
pub const SIGNAL_ISLAND_STATE_CHANGED: &str = "IslandStateChanged";

pub const SURFACE_TOP: f64 = 12.0;
pub const CIRCLE_SIZE: f64 = 50.0;
pub const CIRCLE_RADIUS: f64 = CIRCLE_SIZE * 0.5;
pub const ISLAND_GAP: f64 = 12.0;
pub const MINIMIZED_WIDTH: f64 = 108.0;
pub const MINIMIZED_VISIBLE_HEIGHT: f64 = 14.0;
pub const UNDER_MINIMIZED_GAP: f64 = 8.0;
pub const UNDER_MINIMIZED_TOP: f64 = MINIMIZED_VISIBLE_HEIGHT + UNDER_MINIMIZED_GAP;

/// Well-known session D-Bus endpoint for a dynamic island peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerEndpoint {
    pub bus_name: &'static str,
    pub interface: &'static str,
    pub object_path: &'static str,
}

pub const JAMEWI_ENDPOINT: PeerEndpoint = PeerEndpoint {
    bus_name: "dev.rekosk.Jamewi",
    interface: "dev.rekosk.Jamewi",
    object_path: "/dev/rekosk/Jamewi",
};

pub const JANODI_ENDPOINT: PeerEndpoint = PeerEndpoint {
    bus_name: "dev.rekosk.Janodi",
    interface: "dev.rekosk.Janodi",
    object_path: "/dev/rekosk/Janodi",
};

/// Which dynamic island app owns the current process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IslandRole {
    Jamewi,
    Janodi,
}

impl IslandRole {
    pub const fn own_endpoint(self) -> PeerEndpoint {
        match self {
            Self::Jamewi => JAMEWI_ENDPOINT,
            Self::Janodi => JANODI_ENDPOINT,
        }
    }

    pub const fn peer_endpoint(self) -> PeerEndpoint {
        match self {
            Self::Jamewi => JANODI_ENDPOINT,
            Self::Janodi => JAMEWI_ENDPOINT,
        }
    }

    /// Deterministic tie-breaker when both islands report the exact same `shown_at_us`:
    /// JAMeWi takes the left slot (`true`), JANODI takes the right slot (`false`).
    pub const fn tie_breaks_left(self) -> bool {
        matches!(self, Self::Jamewi)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct IslandSlotState {
    pub visible: bool,
    pub shown_at_us: u64,
    pub target_width: f64,
    pub minimized: bool,
}

impl IslandSlotState {
    pub const HIDDEN: Self = Self {
        visible: false,
        shown_at_us: 0,
        target_width: 0.0,
        minimized: false,
    };

    pub fn sanitized(self) -> Self {
        if !self.visible {
            Self::HIDDEN
        } else if self.minimized {
            Self {
                visible: true,
                shown_at_us: self.shown_at_us,
                target_width: if self.target_width.is_finite() && self.target_width > 0.0 {
                    self.target_width.clamp(32.0, 600.0)
                } else {
                    MINIMIZED_WIDTH
                },
                minimized: true,
            }
        } else if !self.target_width.is_finite() || self.target_width <= 0.0 {
            Self::HIDDEN
        } else {
            Self {
                visible: true,
                shown_at_us: self.shown_at_us,
                target_width: self.target_width.clamp(32.0, 600.0),
                minimized: false,
            }
        }
    }

    /// `true` when this island occupies a horizontal left/right slot in the primary top row.
    pub fn occupies_horizontal_row(self) -> bool {
        let s = self.sanitized();
        s.visible && !s.minimized
    }

    /// `true` when this island is tucked into the top-edge minimized tray above the primary row.
    pub fn is_docked_top(self) -> bool {
        let s = self.sanitized();
        s.visible && s.minimized
    }

    pub fn approx_eq(self, other: Self) -> bool {
        let a = self.sanitized();
        let b = other.sanitized();
        if a.visible != b.visible || a.minimized != b.minimized {
            return false;
        }
        if !a.visible {
            return true;
        }
        a.shown_at_us == b.shown_at_us && (a.target_width - b.target_width).abs() < 0.25
    }

    pub fn to_variant(self) -> Variant {
        let s = self.sanitized();
        (s.visible, s.shown_at_us, s.target_width, s.minimized).to_variant()
    }

    pub fn from_variant(v: &Variant) -> Option<Self> {
        if let Some((visible, shown_at_us, target_width, minimized)) =
            v.get::<(bool, u64, f64, bool)>()
        {
            return Some(
                Self {
                    visible,
                    shown_at_us,
                    target_width,
                    minimized,
                }
                .sanitized(),
            );
        }
        // Backward compatibility with 3-tuple (visible, shown_at_us, target_width).
        let (visible, shown_at_us, target_width) = v.get::<(bool, u64, f64)>()?;
        Some(
            Self {
                visible,
                shown_at_us,
                target_width,
                minimized: false,
            }
            .sanitized(),
        )
    }

    /// Returns `true` if `self` appeared first and should occupy the left slot.
    /// Ties break deterministically (`self_tie_left`: `true` for JAMeWi, `false` for JANODI).
    pub fn is_left_of(self, peer: Self, self_tie_left: bool) -> bool {
        if self.shown_at_us != peer.shown_at_us {
            self.shown_at_us < peer.shown_at_us
        } else {
            self_tie_left
        }
    }
}

/// Parameters controlling dual-island slot placement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacementConfig {
    pub surface_top: f64,
    pub under_minimized_top: f64,
    pub island_gap: f64,
    pub circle_radius: f64,
    pub max_half_span: f64,
    pub self_tie_left: bool,
}

impl PlacementConfig {
    pub fn for_role(role: IslandRole, max_half_span: f64) -> Self {
        Self {
            surface_top: SURFACE_TOP,
            under_minimized_top: UNDER_MINIMIZED_TOP,
            island_gap: ISLAND_GAP,
            circle_radius: CIRCLE_RADIUS,
            max_half_span,
            self_tie_left: role.tie_breaks_left(),
        }
    }
}

/// Resolved target coordinates for an island given its own state and its peer's state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotPlacement {
    /// Resting horizontal offset from display center (`0.0` = centered).
    pub x_offset: f64,
    /// Horizontal spawn offset when opening from hidden beside an already-visible peer.
    pub spawn_x_offset: f64,
    /// Resting vertical top offset (`surface_top` normally, or `under_minimized_top`
    /// when sitting beneath a top-docked minimized peer).
    pub top_y: f64,
    /// `true` when both islands share the primary horizontal row side-by-side.
    pub side_by_side: bool,
    /// `true` when this island sits directly beneath a top-docked (minimized) peer.
    pub under_minimized_peer: bool,
}

/// Compute target placement for an island given its own state and its peer's state.
pub fn compute_placement(
    own: IslandSlotState,
    peer: IslandSlotState,
    config: PlacementConfig,
) -> SlotPlacement {
    let own = own.sanitized();
    let peer = peer.sanitized();
    let under_minimized_peer = peer.is_docked_top() && !own.is_docked_top();
    let top_y = if under_minimized_peer {
        config.under_minimized_top
    } else {
        config.surface_top
    };

    if !own.occupies_horizontal_row() || !peer.occupies_horizontal_row() {
        return SlotPlacement {
            x_offset: 0.0,
            spawn_x_offset: 0.0,
            top_y,
            side_by_side: false,
            under_minimized_peer,
        };
    }

    let left = own.is_left_of(peer, config.self_tie_left);
    let sign = if left { -1.0 } else { 1.0 };
    let limit = (config.max_half_span - own.target_width * 0.5).max(0.0);
    let x_offset = (sign * (peer.target_width + config.island_gap) * 0.5).clamp(-limit, limit);

    let spawn_limit = (config.max_half_span - config.circle_radius).max(0.0);
    let spawn_x_offset =
        (sign * (peer.target_width * 0.5 + config.island_gap + config.circle_radius))
            .clamp(-spawn_limit, spawn_limit);

    SlotPlacement {
        x_offset,
        spawn_x_offset,
        top_y,
        side_by_side: true,
        under_minimized_peer: false,
    }
}

/// Compute the horizontal offset for an exiting island's circular icon (`CIRCLE_SIZE`)
/// while its peer still occupies the primary horizontal row.
/// Returns `None` when the peer does not occupy the horizontal row.
pub fn compute_exit_circle_x_offset(
    shown_at_us: u64,
    peer: IslandSlotState,
    config: PlacementConfig,
) -> Option<f64> {
    let peer = peer.sanitized();
    if !peer.occupies_horizontal_row() {
        return None;
    }
    let self_for_order = IslandSlotState {
        visible: true,
        shown_at_us,
        target_width: config.circle_radius * 2.0,
        minimized: false,
    };
    let left = self_for_order.is_left_of(peer, config.self_tie_left);
    let sign = if left { -1.0 } else { 1.0 };
    let limit = (config.max_half_span - config.circle_radius).max(0.0);
    Some(
        (sign * (peer.target_width * 0.5 + config.island_gap + config.circle_radius))
            .clamp(-limit, limit),
    )
}

pub fn connect_session() -> Result<DBusConnection, Error> {
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .map_err(|err| Error::new(format!("Could not connect to the session D-Bus: {err}")))
}

/// Request exclusive ownership of `bus_name` on the session bus (`DO_NOT_QUEUE`).
/// Returns `Ok(true)` if acquired (or already owned), `Ok(false)` if owned by another instance.
pub fn request_bus_name(conn: &DBusConnection, bus_name: &str) -> Result<bool, Error> {
    let reply = conn
        .call_sync(
            Some(DBUS_NAME),
            DBUS_PATH,
            DBUS_INTERFACE,
            "RequestName",
            Some(&(bus_name, 4u32).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            5_000,
            gio::Cancellable::NONE,
        )
        .map_err(|err| Error::new(format!("RequestName({bus_name}) failed: {err}")))?;
    Ok(matches!(reply.get::<(u32,)>(), Some((1 | 4,))))
}

/// Broadcast `IslandStateChanged` on `endpoint`.
pub fn emit_island_state_changed(
    conn: &DBusConnection,
    endpoint: PeerEndpoint,
    state: IslandSlotState,
) -> Result<(), Error> {
    conn.emit_signal(
        None,
        endpoint.object_path,
        endpoint.interface,
        SIGNAL_ISLAND_STATE_CHANGED,
        Some(&state.to_variant()),
    )
    .map_err(|err| Error::new(format!("Could not emit {SIGNAL_ISLAND_STATE_CHANGED}: {err}")))
}

/// Subscribes to a peer island's `IslandStateChanged` and `NameOwnerChanged` signals
/// and performs an initial non-blocking `GetIslandState` query.
pub struct PeerWatcher {
    conn: DBusConnection,
    state: Rc<Cell<IslandSlotState>>,
    subs: Vec<SignalSubscriptionId>,
}

impl PeerWatcher {
    pub fn connect_for_role(
        conn: &DBusConnection,
        role: IslandRole,
        on_change: impl Fn(IslandSlotState) + 'static,
    ) -> Self {
        Self::connect(conn, role.peer_endpoint(), on_change)
    }

    pub fn connect(
        conn: &DBusConnection,
        peer: PeerEndpoint,
        on_change: impl Fn(IslandSlotState) + 'static,
    ) -> Self {
        let state = Rc::new(Cell::new(IslandSlotState::HIDDEN));
        let on_change: Rc<dyn Fn(IslandSlotState)> = Rc::new(on_change);

        let update: Rc<dyn Fn(IslandSlotState)> = {
            let state = Rc::clone(&state);
            let on_change = Rc::clone(&on_change);
            Rc::new(move |next: IslandSlotState| {
                let next = next.sanitized();
                let prev = state.get();
                if !prev.approx_eq(next) {
                    state.set(next);
                    on_change(next);
                }
            })
        };

        let mut subs = Vec::with_capacity(2);

        let update_sig = Rc::clone(&update);
        let sub_state = conn.signal_subscribe(
            Some(peer.bus_name),
            Some(peer.interface),
            Some(SIGNAL_ISLAND_STATE_CHANGED),
            Some(peer.object_path),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, params| {
                if let Some(parsed) = IslandSlotState::from_variant(params) {
                    update_sig(parsed);
                }
            },
        );
        subs.push(sub_state);

        let update_owner = Rc::clone(&update);
        let conn_for_owner = conn.clone();
        let sub_owner = conn.signal_subscribe(
            Some(DBUS_NAME),
            Some(DBUS_INTERFACE),
            Some("NameOwnerChanged"),
            Some(DBUS_PATH),
            Some(peer.bus_name),
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, params| {
                if let Some((name, _old_owner, new_owner)) =
                    params.get::<(String, String, String)>()
                {
                    if name == peer.bus_name {
                        if new_owner.is_empty() {
                            update_owner(IslandSlotState::HIDDEN);
                        } else {
                            query_peer_state(&conn_for_owner, peer, Rc::clone(&update_owner));
                        }
                    }
                }
            },
        );
        subs.push(sub_owner);

        query_peer_state(conn, peer, update);

        Self {
            conn: conn.clone(),
            state,
            subs,
        }
    }

    pub fn state(&self) -> IslandSlotState {
        self.state.get()
    }
}

impl Drop for PeerWatcher {
    fn drop(&mut self) {
        for sub in self.subs.drain(..) {
            self.conn.signal_unsubscribe(sub);
        }
    }
}

fn query_peer_state(
    conn: &DBusConnection,
    peer: PeerEndpoint,
    update: Rc<dyn Fn(IslandSlotState)>,
) {
    conn.call(
        Some(peer.bus_name),
        peer.object_path,
        peer.interface,
        METHOD_GET_ISLAND_STATE,
        None,
        None,
        gio::DBusCallFlags::NONE,
        1_500,
        gio::Cancellable::NONE,
        move |res| {
            if let Ok(reply) = res {
                if let Some(parsed) = IslandSlotState::from_variant(&reply) {
                    glib::idle_add_local_once(move || update(parsed));
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earlier_island_wins_left_slot_and_ties_break_deterministically() {
        let early = IslandSlotState {
            visible: true,
            shown_at_us: 1_000,
            target_width: 240.0,
            minimized: false,
        };
        let late = IslandSlotState {
            visible: true,
            shown_at_us: 2_000,
            target_width: 260.0,
            minimized: false,
        };
        assert!(early.is_left_of(late, false));
        assert!(!late.is_left_of(early, true));

        // Exact timestamp tie: JAMeWi (`true`) goes left, JANODI (`false`) goes right.
        assert!(!early.is_left_of(early, IslandRole::Janodi.tie_breaks_left()));
        assert!(early.is_left_of(early, IslandRole::Jamewi.tie_breaks_left()));
    }

    #[test]
    fn sanitizes_invalid_or_hidden_slot_states_and_roundtrips_variants() {
        let nan_state = IslandSlotState {
            visible: true,
            shown_at_us: 50,
            target_width: f64::NAN,
            minimized: false,
        };
        assert!(!nan_state.sanitized().visible);
        assert!(nan_state.approx_eq(IslandSlotState::HIDDEN));

        let minimized_state = IslandSlotState {
            visible: true,
            shown_at_us: 50,
            target_width: 108.0,
            minimized: true,
        };
        assert!(minimized_state.is_docked_top());
        assert!(!minimized_state.occupies_horizontal_row());
        assert!(IslandSlotState::from_variant(&minimized_state.to_variant())
            .is_some_and(|parsed| parsed.approx_eq(minimized_state)));

        let legacy = (true, 50u64, 240.0f64).to_variant();
        let parsed_legacy = IslandSlotState::from_variant(&legacy).unwrap();
        assert!(parsed_legacy.occupies_horizontal_row());
        assert!(!parsed_legacy.is_docked_top());
    }

    #[test]
    fn computes_side_by_side_minimized_and_exit_circle_placements() {
        let janodi_cfg = PlacementConfig::for_role(IslandRole::Janodi, 480.0);
        let jamewi_cfg = PlacementConfig::for_role(IslandRole::Jamewi, 480.0);

        let jamewi_min = IslandSlotState {
            visible: true,
            shown_at_us: 100,
            target_width: MINIMIZED_WIDTH,
            minimized: true,
        };
        let janodi_active = IslandSlotState {
            visible: true,
            shown_at_us: 200,
            target_width: 300.0,
            minimized: false,
        };

        // JANODI sits centered directly beneath minimized JAMeWi.
        let p_under = compute_placement(janodi_active, jamewi_min, janodi_cfg);
        assert_eq!(p_under.x_offset, 0.0);
        assert_eq!(p_under.top_y, UNDER_MINIMIZED_TOP);
        assert!(p_under.under_minimized_peer);
        assert!(!p_under.side_by_side);

        // Minimized JAMeWi stays centered at x = 0 even while JANODI is visible.
        let p_min_self = compute_placement(jamewi_min, janodi_active, jamewi_cfg);
        assert_eq!(p_min_self.x_offset, 0.0);
        assert_eq!(p_min_self.top_y, SURFACE_TOP);
        assert!(!p_min_self.side_by_side);

        // Both active side-by-side: earlier JANODI shifts left, later JAMeWi shifts right.
        let jamewi_expanded = IslandSlotState {
            visible: true,
            shown_at_us: 300,
            target_width: 340.0,
            minimized: false,
        };
        let p_janodi = compute_placement(janodi_active, jamewi_expanded, janodi_cfg);
        let p_jamewi = compute_placement(jamewi_expanded, janodi_active, jamewi_cfg);
        assert!(p_janodi.side_by_side);
        assert!(p_jamewi.side_by_side);
        assert_eq!(p_janodi.top_y, SURFACE_TOP);
        assert!((p_janodi.x_offset - -(340.0 + ISLAND_GAP) * 0.5).abs() < 1e-6);
        assert!((p_jamewi.x_offset - (300.0 + ISLAND_GAP) * 0.5).abs() < 1e-6);
        assert!(
            (p_janodi.spawn_x_offset - -(340.0 * 0.5 + ISLAND_GAP + CIRCLE_RADIUS)).abs() < 1e-6
        );

        // Exit circle keeps clear of active peer on the horizontal row.
        let exit_x = compute_exit_circle_x_offset(200, jamewi_expanded, janodi_cfg).unwrap();
        assert!((exit_x - -(340.0 * 0.5 + ISLAND_GAP + CIRCLE_RADIUS)).abs() < 1e-6);
        assert!(compute_exit_circle_x_offset(200, jamewi_min, janodi_cfg).is_none());
    }
}
