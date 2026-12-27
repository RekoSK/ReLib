//! D-Bus state exchange and shared placement calculation between JAMeWi (`dev.rekosk.Jamewi`),
//! JANODI (`dev.rekosk.Janodi`), and ReIsland (`dev.rekosk.Reisland`), so that when multiple
//! islands show at once they arrange side-by-side by arrival order without overlapping, and
//! when a peer is minimized to the top edge active islands sit directly beneath it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::gio::{self, DBusConnection, SignalSubscriptionId};
use gtk::glib::Variant;
use gtk::prelude::*;

use crate::Error;
use crate::motion::{GATHER, SPREAD, SpringTuning};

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
/// Full height of a minimized island. All but [`MINIMIZED_VISIBLE_HEIGHT`] is above the screen.
pub const MINIMIZED_HEIGHT: f64 = 32.0;
pub const MINIMIZED_TOP_Y: f64 = MINIMIZED_VISIBLE_HEIGHT - MINIMIZED_HEIGHT;
/// How much wider the lip at the top edge gets for each further island rolled into it.
pub const DOCK_STEP: f64 = 36.0;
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

pub const REISLAND_ENDPOINT: PeerEndpoint = PeerEndpoint {
    bus_name: "dev.rekosk.Reisland",
    interface: "dev.rekosk.Reisland",
    object_path: "/dev/rekosk/Reisland",
};

/// Which dynamic island app owns the current process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IslandRole {
    Jamewi,
    Janodi,
    Reisland,
}

impl IslandRole {
    pub const fn own_endpoint(self) -> PeerEndpoint {
        match self {
            Self::Jamewi => JAMEWI_ENDPOINT,
            Self::Janodi => JANODI_ENDPOINT,
            Self::Reisland => REISLAND_ENDPOINT,
        }
    }

    pub const fn peer_endpoint(self) -> PeerEndpoint {
        match self {
            Self::Jamewi => JANODI_ENDPOINT,
            Self::Janodi => JAMEWI_ENDPOINT,
            Self::Reisland => JAMEWI_ENDPOINT,
        }
    }

    /// All peer island roles that can coexist with `self` on the top edge.
    pub const fn peer_roles(self) -> [Self; 2] {
        match self {
            Self::Jamewi => [Self::Janodi, Self::Reisland],
            Self::Janodi => [Self::Jamewi, Self::Reisland],
            Self::Reisland => [Self::Jamewi, Self::Janodi],
        }
    }

    /// Deterministic left-to-right tie-break rank when two islands share `shown_at_us`:
    /// `ReIsland (0) < JAMeWi (1) < JANODI (2)`.
    pub const fn tie_rank(self) -> u8 {
        match self {
            Self::Reisland => 0,
            Self::Jamewi => 1,
            Self::Janodi => 2,
        }
    }

    /// Deterministic tie-breaker when two islands report the exact same `shown_at_us`:
    /// JAMeWi takes the left slot (`true`), JANODI takes the right slot (`false`).
    pub const fn tie_breaks_left(self) -> bool {
        matches!(self, Self::Jamewi | Self::Reisland)
    }
}

/// A peer island's role paired with its latest advertised [`IslandSlotState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PeerSlot {
    pub role: IslandRole,
    pub state: IslandSlotState,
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

/// Order active horizontal islands left-to-right.
///
/// - For even counts (or when `ReIsland` is absent), orders by `(shown_at_us, role.tie_rank())`.
/// - For odd counts containing `ReIsland` (e.g. 3 islands: `ReIsland`, `JAMeWi`, `JANODI`),
///   `ReIsland` is always placed at the center index `len / 2`. The remaining peers are placed
///   so an already-visible peer keeps its side of `ReIsland` without crossing over when a 3rd
///   island arrives.
const PLACEHOLDER_SLOT: (IslandRole, IslandSlotState) =
    (IslandRole::Reisland, IslandSlotState::HIDDEN);

enum SlotBuf {
    Inline {
        data: [(IslandRole, IslandSlotState); 4],
        len: usize,
    },
    Heap(Vec<(IslandRole, IslandSlotState)>),
}

impl SlotBuf {
    #[inline]
    fn new() -> Self {
        Self::Inline {
            data: [PLACEHOLDER_SLOT; 4],
            len: 0,
        }
    }

    #[inline]
    fn push(&mut self, item: (IslandRole, IslandSlotState)) {
        match self {
            Self::Inline { data, len } if *len < 4 => {
                data[*len] = item;
                *len += 1;
            }
            Self::Inline { data, len } => {
                let mut vec = Vec::with_capacity(8);
                vec.extend_from_slice(&data[..*len]);
                vec.push(item);
                *self = Self::Heap(vec);
            }
            Self::Heap(vec) => vec.push(item),
        }
    }

    #[inline]
    fn remove(&mut self, idx: usize) -> (IslandRole, IslandSlotState) {
        match self {
            Self::Inline { data, len } => {
                let item = data[idx];
                data.copy_within(idx + 1..*len, idx);
                *len -= 1;
                item
            }
            Self::Heap(vec) => vec.remove(idx),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[(IslandRole, IslandSlotState)] {
        match self {
            Self::Inline { data, len } => &data[..*len],
            Self::Heap(vec) => vec.as_slice(),
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [(IslandRole, IslandSlotState)] {
        match self {
            Self::Inline { data, len } => &mut data[..*len],
            Self::Heap(vec) => vec.as_mut_slice(),
        }
    }
}

fn order_horizontal_islands(mut active: SlotBuf) -> (SlotBuf, Option<usize>) {
    active
        .as_mut_slice()
        .sort_by_key(|(role, s)| (s.shown_at_us, role.tie_rank()));
    let slice = active.as_slice();
    if slice.len() % 2 == 1 {
        if let Some(re_pos) = slice.iter().position(|(r, _)| *r == IslandRole::Reisland) {
            let re = active.remove(re_pos);
            let half = active.as_slice().len() / 2;
            let mut left = SlotBuf::new();
            let mut right = SlotBuf::new();
            // Peers that appeared before ReIsland were already to its left; peers that appeared
            // after ReIsland were already to its right. Fill their existing sides first so adding
            // a 3rd island puts the newcomer on the open flank without crossing over ReIsland.
            for &item in active.as_slice() {
                let before_re = (item.1.shown_at_us, item.0.tie_rank())
                    < (re.1.shown_at_us, re.0.tie_rank());
                if before_re && left.as_slice().len() < half {
                    left.push(item);
                } else if !before_re && right.as_slice().len() < half {
                    right.push(item);
                } else if left.as_slice().len() < half {
                    left.push(item);
                } else {
                    right.push(item);
                }
            }
            let mut ordered = SlotBuf::new();
            for &item in left.as_slice() {
                ordered.push(item);
            }
            let center_idx = ordered.as_slice().len();
            ordered.push(re);
            for &item in right.as_slice() {
                ordered.push(item);
            }
            return (ordered, Some(center_idx));
        }
    }
    (active, None)
}

/// Compute horizontal center `x_offset` for `own_idx` within `ordered`.
/// When `pinned_center_idx` is `Some(c)` (odd count with `ReIsland`), `ordered[c]` stays pinned
/// at exact display center `x = 0.0` and neighbors flank it cleanly on left and right.
fn slot_x_in_ordered(
    ordered: &[(IslandRole, IslandSlotState)],
    own_idx: usize,
    pinned_center_idx: Option<usize>,
    gap: f64,
) -> f64 {
    if let Some(center_idx) = pinned_center_idx {
        let center_w = ordered[center_idx].1.target_width;
        if own_idx == center_idx {
            return 0.0;
        } else if own_idx < center_idx {
            let between_w: f64 = ordered[own_idx + 1..center_idx]
                .iter()
                .map(|(_, s)| s.target_width + gap)
                .sum();
            return -(center_w * 0.5 + gap + between_w + ordered[own_idx].1.target_width * 0.5);
        } else {
            let between_w: f64 = ordered[center_idx + 1..own_idx]
                .iter()
                .map(|(_, s)| s.target_width + gap)
                .sum();
            return center_w * 0.5 + gap + between_w + ordered[own_idx].1.target_width * 0.5;
        }
    }

    let total_w: f64 = ordered.iter().map(|(_, s)| s.target_width).sum::<f64>()
        + gap * ordered.len().saturating_sub(1) as f64;
    let left_span: f64 = ordered[..own_idx]
        .iter()
        .map(|(_, s)| s.target_width + gap)
        .sum();
    -total_w * 0.5 + left_span + ordered[own_idx].1.target_width * 0.5
}

/// The lip at the top edge, shared by every minimized island. One of them draws it for all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dock {
    /// How many islands are rolled into the lip, including this one.
    pub islands: usize,
    /// `true` for the one island that draws the lip and answers the pointer.
    pub leads: bool,
}

impl Dock {
    /// The lip this island is part of, or `None` while it is not minimized.
    pub fn of(own_role: IslandRole, own: IslandSlotState, peers: &[PeerSlot]) -> Option<Self> {
        if !own.is_docked_top() {
            return None;
        }
        let mut dock = Self { islands: 1, leads: true };
        for peer in peers.iter().filter(|p| p.role != own_role && p.state.is_docked_top()) {
            dock.islands += 1;
            dock.leads &= own_role.tie_rank() < peer.role.tie_rank();
        }
        Some(dock)
    }

    pub fn width(self) -> f64 {
        MINIMIZED_WIDTH + DOCK_STEP * self.islands.saturating_sub(1) as f64
    }
}

/// Whether a peer rolled back out of the lip, which takes every other island out with it.
/// A peer that closes while it is minimized leaves the others where they are.
pub fn dock_opened(before: &[PeerSlot], after: &[PeerSlot]) -> bool {
    before.iter().filter(|p| p.state.is_docked_top()).any(|was| {
        after
            .iter()
            .any(|now| now.role == was.role && now.state.occupies_horizontal_row())
    })
}

/// Spring for sliding aside when the peers change from `before` to `after`.
///
/// Every island grows with [`SPREAD`] and shrinks with [`GATHER`], so its neighbours move the same
/// way and the gap between them holds.
pub fn slide_tuning(before: &[PeerSlot], after: &[PeerSlot]) -> SpringTuning {
    let room = |peers: &[PeerSlot], role: IslandRole| {
        peers
            .iter()
            .find(|p| p.role == role && p.state.visible && !p.state.minimized)
            .map_or(0.0, |p| p.state.target_width)
    };
    let change = [IslandRole::Reisland, IslandRole::Janodi, IslandRole::Jamewi]
        .into_iter()
        .map(|role| room(after, role) - room(before, role))
        .fold(0.0_f64, |most, c| if c.abs() > most.abs() { c } else { most });
    if change < 0.0 { GATHER } else { SPREAD }
}

/// Compute target placement for an island when coordinating with zero, one, or multiple peers
/// (`ReIsland`, `JAMeWi`, `JANODI`).
///
/// Active non-minimized islands share the primary horizontal row with `config.island_gap` between
/// adjacent pills. When an odd number of islands is visible and `ReIsland` is among them,
/// `ReIsland` stays centered at `x = 0.0` with the other islands flanking it. Any top-docked
/// minimized peer pushes active islands down to `config.under_minimized_top`.
pub fn compute_multi_placement(
    own_role: IslandRole,
    own: IslandSlotState,
    peers: &[PeerSlot],
    config: PlacementConfig,
) -> SlotPlacement {
    let own = own.sanitized();
    let under_minimized_peer =
        !own.is_docked_top() && peers.iter().any(|p| p.state.is_docked_top());
    let top_y = if under_minimized_peer {
        config.under_minimized_top
    } else {
        config.surface_top
    };

    if !own.occupies_horizontal_row() {
        return SlotPlacement {
            x_offset: 0.0,
            spawn_x_offset: 0.0,
            top_y,
            side_by_side: false,
            under_minimized_peer,
        };
    }

    let mut active = SlotBuf::new();
    for p in peers {
        if p.role != own_role {
            let s = p.state.sanitized();
            if s.occupies_horizontal_row() {
                active.push((p.role, s));
            }
        }
    }

    if active.as_slice().is_empty() {
        return SlotPlacement {
            x_offset: 0.0,
            spawn_x_offset: 0.0,
            top_y,
            side_by_side: false,
            under_minimized_peer,
        };
    }

    let peers_total_w: f64 = active
        .as_slice()
        .iter()
        .map(|(_, s)| s.target_width)
        .sum::<f64>()
        + config.island_gap * active.as_slice().len().saturating_sub(1) as f64;

    active.push((own_role, own));
    let (ordered, pinned_center_idx) = order_horizontal_islands(active);
    let ordered_slice = ordered.as_slice();

    let own_idx = ordered_slice
        .iter()
        .position(|(role, _)| *role == own_role)
        .unwrap_or(0);
    let raw_x = slot_x_in_ordered(ordered_slice, own_idx, pinned_center_idx, config.island_gap);
    let limit = (config.max_half_span - own.target_width * 0.5).max(0.0);
    let x_offset = raw_x.clamp(-limit, limit);

    let spawn_limit = (config.max_half_span - config.circle_radius).max(0.0);
    let raw_spawn = if own_idx == 0 {
        -(peers_total_w * 0.5 + config.island_gap + config.circle_radius)
    } else if own_idx + 1 == ordered_slice.len() {
        peers_total_w * 0.5 + config.island_gap + config.circle_radius
    } else {
        raw_x
    };
    let spawn_x_offset = raw_spawn.clamp(-spawn_limit, spawn_limit);

    SlotPlacement {
        x_offset,
        spawn_x_offset,
        top_y,
        side_by_side: true,
        under_minimized_peer,
    }
}

/// Compute the horizontal offset for an exiting island's circular icon (`CIRCLE_SIZE`)
/// while one or more peers occupy the primary horizontal row.
pub fn compute_multi_exit_circle_x_offset(
    own_role: IslandRole,
    shown_at_us: u64,
    peers: &[PeerSlot],
    config: PlacementConfig,
) -> Option<f64> {
    let mut active = SlotBuf::new();
    for p in peers {
        if p.role != own_role {
            let s = p.state.sanitized();
            if s.occupies_horizontal_row() {
                active.push((p.role, s));
            }
        }
    }
    if active.as_slice().is_empty() {
        return None;
    }

    let peers_total_w: f64 = active
        .as_slice()
        .iter()
        .map(|(_, s)| s.target_width)
        .sum::<f64>()
        + config.island_gap * active.as_slice().len().saturating_sub(1) as f64;
    let self_circle = IslandSlotState {
        visible: true,
        shown_at_us,
        target_width: config.circle_radius * 2.0,
        minimized: false,
    };
    active.push((own_role, self_circle));
    let (ordered, pinned_center_idx) = order_horizontal_islands(active);
    let ordered_slice = ordered.as_slice();

    let own_idx = ordered_slice
        .iter()
        .position(|(role, _)| *role == own_role)
        .unwrap_or(0);
    let limit = (config.max_half_span - config.circle_radius).max(0.0);
    let raw = if own_idx == 0 {
        -(peers_total_w * 0.5 + config.island_gap + config.circle_radius)
    } else if own_idx + 1 == ordered_slice.len() {
        peers_total_w * 0.5 + config.island_gap + config.circle_radius
    } else {
        slot_x_in_ordered(ordered_slice, own_idx, pinned_center_idx, config.island_gap)
    };
    Some(raw.clamp(-limit, limit))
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

type MultiPeerCallback = Rc<dyn Fn(&[PeerSlot])>;

/// Watches all peer islands for a given [`IslandRole`] (`JAMeWi`, `JANODI`, `ReIsland`)
/// and delivers the full [`PeerSlot`] slice whenever any peer's state changes.
pub struct MultiPeerWatcher {
    _watchers: Vec<PeerWatcher>,
    slots: Rc<RefCell<([PeerSlot; 2], usize)>>,
}

impl MultiPeerWatcher {
    pub fn connect_for_role(
        conn: &DBusConnection,
        role: IslandRole,
        on_change: impl Fn(&[PeerSlot]) + 'static,
    ) -> Self {
        let peer_roles = role.peer_roles();
        let len = peer_roles.len().min(2);
        let init = [
            PeerSlot {
                role: peer_roles[0],
                state: IslandSlotState::HIDDEN,
            },
            PeerSlot {
                role: peer_roles.get(1).copied().unwrap_or(peer_roles[0]),
                state: IslandSlotState::HIDDEN,
            },
        ];
        let slots = Rc::new(RefCell::new((init, len)));
        let on_change: MultiPeerCallback = Rc::new(on_change);
        let mut watchers = Vec::with_capacity(peer_roles.len());

        for (idx, peer_role) in peer_roles.into_iter().take(2).enumerate() {
            let slots_cb = Rc::clone(&slots);
            let notify = Rc::clone(&on_change);
            let watcher = PeerWatcher::connect(conn, peer_role.own_endpoint(), move |next| {
                let (snapshot, n) = {
                    let mut list = slots_cb.borrow_mut();
                    if idx < list.1 {
                        list.0[idx].state = next;
                    }
                    *list
                };
                notify(&snapshot[..n]);
            });
            watchers.push(watcher);
        }

        Self {
            _watchers: watchers,
            slots,
        }
    }

    pub fn states(&self) -> Vec<PeerSlot> {
        let list = self.slots.borrow();
        list.0[..list.1].to_vec()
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
        gio::DBusCallFlags::NO_AUTO_START,
        1_500,
        gio::Cancellable::NONE,
        move |res| {
            if let Ok(reply) = res {
                if let Some(parsed) = IslandSlotState::from_variant(&reply) {
                    update(parsed);
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbours_slide_at_the_pace_of_the_island_that_changed() {
        let slot = |role, target_width| PeerSlot {
            role,
            state: IslandSlotState { visible: true, shown_at_us: 1, target_width, minimized: false },
        };
        let pill = slot(IslandRole::Janodi, 180.0);
        let card = slot(IslandRole::Janodi, 380.0);
        let song = slot(IslandRole::Jamewi, 336.0);
        assert_eq!(slide_tuning(&[], &[pill]), SPREAD);
        assert_eq!(slide_tuning(&[pill, song], &[card, song]), SPREAD);
        assert_eq!(slide_tuning(&[card], &[pill]), GATHER);
        assert_eq!(slide_tuning(&[card], &[]), GATHER);
        assert_eq!(slide_tuning(&[card], &[card, song]), SPREAD);
        assert_eq!(slide_tuning(&[card, song], &[card]), GATHER);
        assert_eq!(slide_tuning(&[card, song], &[pill, song]), GATHER);
    }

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

    #[test]
    fn minimized_islands_share_one_lip_and_leave_it_together() {
        let slot = |role, visible, minimized| PeerSlot {
            role,
            state: IslandSlotState { visible, shown_at_us: 1, target_width: 120.0, minimized },
        };
        let (re, ja, jn) = (IslandRole::Reisland, IslandRole::Jamewi, IslandRole::Janodi);
        let docked = slot(re, true, true).state;

        assert_eq!(Dock::of(re, slot(re, true, false).state, &[slot(ja, true, true)]), None);
        let alone = Dock::of(ja, docked, &[slot(re, true, false), slot(jn, false, true)]).unwrap();
        assert_eq!(alone, Dock { islands: 1, leads: true });
        assert_eq!(alone.width(), MINIMIZED_WIDTH);

        // Exactly one of any number of rolled islands leads, and all agree on the width.
        let all = [slot(re, true, true), slot(ja, true, true), slot(jn, true, true)];
        let docks = [re, ja, jn].map(|role| Dock::of(role, docked, &all).unwrap());
        assert_eq!(docks.map(|d| d.leads), [true, false, false]);
        assert!(docks.iter().all(|d| d.width() == MINIMIZED_WIDTH + DOCK_STEP * 2.0));

        let rolled = [slot(ja, true, true), slot(jn, true, false)];
        assert!(dock_opened(&rolled, &[slot(ja, true, false), slot(jn, true, false)]));
        assert!(!dock_opened(&rolled, &rolled));
        // Its music stopped, or it was never rolled up.
        assert!(!dock_opened(&rolled, &[slot(ja, false, false), slot(jn, true, false)]));
        assert!(!dock_opened(&[slot(ja, false, false)], &[slot(ja, true, false)]));
    }

    #[test]
    fn computes_three_island_centered_placement_and_minimized_row() {
        let re_cfg = PlacementConfig::for_role(IslandRole::Reisland, 600.0);
        let jm_cfg = PlacementConfig::for_role(IslandRole::Jamewi, 600.0);
        let jn_cfg = PlacementConfig::for_role(IslandRole::Janodi, 600.0);

        let re = IslandSlotState {
            visible: true,
            shown_at_us: 100,
            target_width: 180.0,
            minimized: false,
        };
        let jm = IslandSlotState {
            visible: true,
            shown_at_us: 200,
            target_width: 240.0,
            minimized: false,
        };
        let jn = IslandSlotState {
            visible: true,
            shown_at_us: 300,
            target_width: 260.0,
            minimized: false,
        };

        let p_re = compute_multi_placement(
            IslandRole::Reisland,
            re,
            &[
                PeerSlot { role: IslandRole::Jamewi, state: jm },
                PeerSlot { role: IslandRole::Janodi, state: jn },
            ],
            re_cfg,
        );
        let p_jm = compute_multi_placement(
            IslandRole::Jamewi,
            jm,
            &[
                PeerSlot { role: IslandRole::Reisland, state: re },
                PeerSlot { role: IslandRole::Janodi, state: jn },
            ],
            jm_cfg,
        );
        let p_jn = compute_multi_placement(
            IslandRole::Janodi,
            jn,
            &[
                PeerSlot { role: IslandRole::Reisland, state: re },
                PeerSlot { role: IslandRole::Jamewi, state: jm },
            ],
            jn_cfg,
        );

        assert!(p_re.side_by_side && p_jm.side_by_side && p_jn.side_by_side);
        // Odd count (3 islands): ReIsland (clock) stays dead-center at x = 0.0,
        // existing right-side peer JAMeWi stays on the right, newcomer JANODI takes the left flank.
        assert_eq!(p_re.x_offset, 0.0);
        let jn_right = p_jn.x_offset + jn.target_width * 0.5;
        let re_left = p_re.x_offset - re.target_width * 0.5;
        let re_right = p_re.x_offset + re.target_width * 0.5;
        let jm_left = p_jm.x_offset - jm.target_width * 0.5;

        assert!((re_left - jn_right - ISLAND_GAP).abs() < 1e-6);
        assert!((jm_left - re_right - ISLAND_GAP).abs() < 1e-6);

        // When JAMeWi arrived BEFORE ReIsland, JAMeWi stays on the left and JANODI takes the right,
        // with ReIsland still pinned dead-center at x = 0.0.
        let jm_early = IslandSlotState {
            shown_at_us: 50,
            ..jm
        };
        let p_re2 = compute_multi_placement(
            IslandRole::Reisland,
            re,
            &[
                PeerSlot { role: IslandRole::Jamewi, state: jm_early },
                PeerSlot { role: IslandRole::Janodi, state: jn },
            ],
            re_cfg,
        );
        let p_jm2 = compute_multi_placement(
            IslandRole::Jamewi,
            jm_early,
            &[
                PeerSlot { role: IslandRole::Reisland, state: re },
                PeerSlot { role: IslandRole::Janodi, state: jn },
            ],
            jm_cfg,
        );
        let p_jn2 = compute_multi_placement(
            IslandRole::Janodi,
            jn,
            &[
                PeerSlot { role: IslandRole::Reisland, state: re },
                PeerSlot { role: IslandRole::Jamewi, state: jm_early },
            ],
            jn_cfg,
        );
        assert_eq!(p_re2.x_offset, 0.0);
        assert!(p_jm2.x_offset < 0.0);
        assert!(p_jn2.x_offset > 0.0);
        assert!(
            ((p_re2.x_offset - re.target_width * 0.5) - (p_jm2.x_offset + jm_early.target_width * 0.5) - ISLAND_GAP).abs() < 1e-6
        );
        assert!(
            ((p_jn2.x_offset - jn.target_width * 0.5) - (p_re2.x_offset + re.target_width * 0.5) - ISLAND_GAP).abs() < 1e-6
        );

        // Minimized JAMeWi pushes both active ReIsland and JANODI beneath it while staying side-by-side.
        let jm_min = IslandSlotState {
            visible: true,
            shown_at_us: 200,
            target_width: MINIMIZED_WIDTH,
            minimized: true,
        };
        let p_re_under = compute_multi_placement(
            IslandRole::Reisland,
            re,
            &[
                PeerSlot { role: IslandRole::Jamewi, state: jm_min },
                PeerSlot { role: IslandRole::Janodi, state: jn },
            ],
            re_cfg,
        );
        assert!(p_re_under.side_by_side);
        assert!(p_re_under.under_minimized_peer);
        assert_eq!(p_re_under.top_y, UNDER_MINIMIZED_TOP);
        assert!((p_re_under.x_offset - -(jn.target_width + ISLAND_GAP) * 0.5).abs() < 1e-6);

        // Exit circle for JANODI (which sat on the left flank in case 1) clears both remaining peers on the left.
        let exit_jn = compute_multi_exit_circle_x_offset(
            IslandRole::Janodi,
            300,
            &[
                PeerSlot { role: IslandRole::Reisland, state: re },
                PeerSlot { role: IslandRole::Jamewi, state: jm },
            ],
            jn_cfg,
        )
        .unwrap();
        let expected_left = -((re.target_width + jm.target_width + ISLAND_GAP) * 0.5
            + ISLAND_GAP
            + CIRCLE_RADIUS);
        assert!((exit_jn - expected_left).abs() < 1e-6);
    }
}
