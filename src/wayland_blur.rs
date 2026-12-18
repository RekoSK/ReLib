//! Per-surface live Wayland background blur via `ext_background_effect_manager_v1`
//! on GTK's existing Wayland connection, plus scanline rounded-rectangle Cairo region builders.

use gtk::{
    cairo::{self, RectangleInt, Region},
    gdk, glib,
    prelude::*,
};
use std::{
    cell::{Cell, RefCell},
    ffi::{c_char, c_int, c_void},
    rc::{Rc, Weak},
};
use wayland_client::{
    backend::{Backend, ObjectId},
    delegate_noop,
    protocol::{
        wl_compositor::WlCompositor,
        wl_region::WlRegion,
        wl_registry::{self, WlRegistry},
        wl_surface::WlSurface,
    },
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::{self as manager, ExtBackgroundEffectManagerV1 as Manager},
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1 as Effect,
};

// SAFETY: GDK 3's Wayland interop functions are stable C symbols in libgdk-3 that return
// borrowed libwayland pointers valid for the lifetime of the associated GdkDisplay/GdkWindow.
#[link(name = "gdk-3")]
unsafe extern "C" {
    fn gdk_wayland_display_get_wl_display(display: *mut gdk::ffi::GdkDisplay) -> *mut c_void;
    fn gdk_wayland_display_get_wl_compositor(display: *mut gdk::ffi::GdkDisplay) -> *mut c_void;
    fn gdk_wayland_window_get_wl_surface(window: *mut gdk::ffi::GdkWindow) -> *mut c_void;
    fn gdk_wayland_display_query_registry(
        display: *mut gdk::ffi::GdkDisplay,
        name: *const c_char,
    ) -> i32;
}

#[derive(Default)]
struct Capabilities {
    manager: Option<Manager>,
    manager_name: Option<u32>,
    capabilities_received: bool,
    blur: bool,
}

impl Dispatch<Manager, ()> for Capabilities {
    fn event(
        state: &mut Self,
        _: &Manager,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let manager::Event::Capabilities { flags } = event {
            // Test just the known bit, including when newer flags accompany it.
            state.blur = u32::from(flags) & manager::Capability::Blur.bits() != 0;
            state.capabilities_received = true;
        }
    }
}

delegate_noop!(Capabilities: ignore Effect);
delegate_noop!(Capabilities: ignore WlRegion);

impl Dispatch<WlRegistry, ()> for Capabilities {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == Manager::interface().name
                && state.manager.is_none()
                && version >= 1 =>
            {
                state.manager = Some(registry.bind::<Manager, _, _>(name, 1, qh, ()));
                state.manager_name = Some(name);
            }
            wl_registry::Event::GlobalRemove { name } if state.manager_name == Some(name) => {
                state.manager_name = None;
                if let Some(mgr) = state.manager.take() {
                    mgr.destroy();
                }
                state.blur = false;
                state.capabilities_received = false;
            }
            _ => {}
        }
    }
}

struct SharedSurfaceState {
    cancelled: bool,
    effect: Option<Effect>,
    pending_rects: Option<Vec<RectangleInt>>,
    window: gdk::Window,
    surface_ptr: *mut c_void,
    wl_surface: WlSurface,
    compositor: WlCompositor,
    conn: Connection,
    widget: glib::WeakRef<gtk::Window>,
}

impl SharedSurfaceState {
    fn current_surface(&self) -> bool {
        !self.window.is_destroyed()
            // SAFETY: `self.window` is a live GdkWindow (`!is_destroyed()`), and GDK returns
            // either null or its borrowed `wl_surface*` on the main thread.
            && unsafe { gdk_wayland_window_get_wl_surface(self.window.as_ptr()) == self.surface_ptr }
    }
}

struct DisplayBlur {
    conn: Connection,
    queue: EventQueue<Capabilities>,
    capabilities: Capabilities,
    blur_available: Rc<Cell<bool>>,
    has_pending: Rc<Cell<bool>>,
    watch: Option<glib::Source>,
    broken: bool,
    surfaces: Vec<Weak<RefCell<SharedSurfaceState>>>,
}

impl Drop for DisplayBlur {
    fn drop(&mut self) {
        if let Some(watch) = self.watch.take() {
            watch.destroy();
        }
        if let Some(mgr) = self.capabilities.manager.take() {
            mgr.destroy();
        }
    }
}

/// Custom zero-FD `GSource` attached at `glib::Priority::LOW` so we never register a second
/// `GPollFD` watch on GDK's shared `wl_display` fd. Checking `prepare_read().is_none()` tests only
/// whether libwayland's queue already has buffered events for our queue without racing or starving
/// GDK's frame clock when `event_pause_count > 0`.
#[repr(C)]
struct BlurQueueSource {
    base: glib::ffi::GSource,
    entry: Weak<RefCell<DisplayBlur>>,
}

fn blur_source_ready(entry: &Weak<RefCell<DisplayBlur>>) -> bool {
    let Some(entry) = entry.upgrade() else {
        return true;
    };
    let Ok(db) = entry.try_borrow() else {
        return false;
    };
    db.broken || db.queue.prepare_read().is_none()
}

unsafe extern "C" fn blur_source_prepare(
    source: *mut glib::ffi::GSource,
    timeout: *mut c_int,
) -> glib::ffi::gboolean {
    // SAFETY: GLib calls `prepare` with a live `BlurQueueSource` initialized in
    // `attach_blur_queue_source_in`.
    let src = unsafe { &*source.cast::<BlurQueueSource>() };
    if !timeout.is_null() {
        // SAFETY: When non-null, `timeout` is a caller-provided writable `gint` out-parameter.
        unsafe { *timeout = -1 };
    }
    if blur_source_ready(&src.entry) {
        glib::ffi::GTRUE
    } else {
        glib::ffi::GFALSE
    }
}

unsafe extern "C" fn blur_source_check(source: *mut glib::ffi::GSource) -> glib::ffi::gboolean {
    // SAFETY: GLib calls `check` with a live `BlurQueueSource` initialized in
    // `attach_blur_queue_source_in`.
    let src = unsafe { &*source.cast::<BlurQueueSource>() };
    if blur_source_ready(&src.entry) {
        glib::ffi::GTRUE
    } else {
        glib::ffi::GFALSE
    }
}

unsafe extern "C" fn blur_source_dispatch(
    source: *mut glib::ffi::GSource,
    _callback: glib::ffi::GSourceFunc,
    _user_data: glib::ffi::gpointer,
) -> glib::ffi::gboolean {
    // SAFETY: GLib calls `dispatch` on the context's thread with a valid `BlurQueueSource`.
    let weak = unsafe { &(*source.cast::<BlurQueueSource>()).entry };
    let Some(entry) = weak.upgrade() else {
        return glib::ffi::G_SOURCE_REMOVE;
    };
    DisplayBlur::process_pending(&entry);
    if entry.borrow().broken {
        glib::ffi::G_SOURCE_REMOVE
    } else {
        glib::ffi::G_SOURCE_CONTINUE
    }
}

unsafe extern "C" fn blur_source_finalize(source: *mut glib::ffi::GSource) {
    // SAFETY: GLib invokes `finalize` once on final unref; `entry` was initialized via `ptr::write`.
    unsafe {
        std::ptr::drop_in_place(&raw mut (*source.cast::<BlurQueueSource>()).entry);
    }
}

static BLUR_SOURCE_FUNCS: glib::ffi::GSourceFuncs = glib::ffi::GSourceFuncs {
    prepare: Some(blur_source_prepare),
    check: Some(blur_source_check),
    dispatch: Some(blur_source_dispatch),
    finalize: Some(blur_source_finalize),
    closure_callback: None,
    closure_marshal: None,
};

fn attach_blur_queue_source_in(
    entry: Weak<RefCell<DisplayBlur>>,
    context: &glib::MainContext,
) -> glib::Source {
    use glib::translate::{IntoGlib, ToGlibPtr, from_glib_full};
    let size = std::mem::size_of::<BlurQueueSource>() as u32;
    // SAFETY: `BLUR_SOURCE_FUNCS` is `'static` and read-only, `size == size_of::<BlurQueueSource>()`
    // starts with `GSource`, `g_source_new` returns a fresh refcounted allocation, and `entry` is
    // initialized via `ptr::write` before `g_source_attach` and `from_glib_full` ownership transfer.
    unsafe {
        let raw = glib::ffi::g_source_new((&raw const BLUR_SOURCE_FUNCS).cast_mut(), size)
            .cast::<BlurQueueSource>();
        std::ptr::write(&raw mut (*raw).entry, entry);
        glib::ffi::g_source_set_priority(raw.cast(), glib::Priority::LOW.into_glib());
        glib::ffi::g_source_attach(raw.cast(), context.to_glib_none().0);
        from_glib_full(raw.cast())
    }
}

thread_local! {
    static DISPLAY_BLURS: RefCell<Vec<(usize, Rc<RefCell<DisplayBlur>>)>> =
        const { RefCell::new(Vec::new()) };
}

impl DisplayBlur {
    fn get_or_init(display: &gdk::Display) -> Option<Rc<RefCell<Self>>> {
        let display_ptr = display.as_ptr();
        let key = display_ptr as usize;
        if let Some(existing) = DISPLAY_BLURS.with(|cell| {
            cell.borrow()
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| Rc::clone(v))
        }) {
            return Some(existing);
        }

        // SAFETY: `display_ptr` is a valid GdkDisplay pointer on the GTK main thread,
        // and the C string literal is NUL-terminated.
        let native = unsafe {
            if gdk_wayland_display_query_registry(
                display_ptr,
                c"ext_background_effect_manager_v1".as_ptr(),
            ) == 0
            {
                return None;
            }
            gdk_wayland_display_get_wl_display(display_ptr)
        };
        if native.is_null() {
            return None;
        }
        // SAFETY: `native` is a valid borrowed `wl_display*` owned by `display` for at
        // least as long as `display` remains open (cleaned up in `display.connect_closed`).
        let conn = unsafe { Connection::from_backend(Backend::from_foreign_display(native.cast())) };
        let queue = conn.new_event_queue::<Capabilities>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let _ = conn.flush();

        let entry = Rc::new(RefCell::new(Self {
            conn,
            queue,
            capabilities: Capabilities::default(),
            blur_available: Rc::new(Cell::new(false)),
            has_pending: Rc::new(Cell::new(false)),
            watch: None,
            broken: false,
            surfaces: Vec::new(),
        }));

        let watch =
            attach_blur_queue_source_in(Rc::downgrade(&entry), &glib::MainContext::default());
        entry.borrow_mut().watch = Some(watch);

        DISPLAY_BLURS.with(|cell| {
            cell.borrow_mut().push((key, Rc::clone(&entry)));
        });

        display.connect_closed(move |_, _| {
            DISPLAY_BLURS.with(|cell| {
                cell.borrow_mut().retain(|(k, _)| *k != key);
            });
        });

        Self::process_pending(&entry);

        Some(entry)
    }

    fn process_pending(entry: &Rc<RefCell<Self>>) {
        let mut to_draw: Vec<glib::WeakRef<gtk::Window>> = Vec::new();
        {
            let mut db = entry.borrow_mut();
            let had_manager = db.capabilities.manager.is_some();
            let prev_blur = db.capabilities.blur;
            let prev_caps_received = db.capabilities.capabilities_received;

            let Self {
                conn,
                queue,
                capabilities,
                blur_available,
                has_pending,
                broken,
                surfaces,
                ..
            } = &mut *db;

            let dispatch_err = queue.dispatch_pending(capabilities);
            let dispatched = match dispatch_err {
                Ok(n) if conn.backend().last_error().is_none() => n,
                _ => {
                    capabilities.blur = false;
                    blur_available.set(false);
                    *broken = true;
                    return;
                }
            };
            let has_manager = capabilities.manager.is_some();
            let mut need_flush = !had_manager && has_manager;
            blur_available.set(capabilities.blur);

            let blur_changed = prev_blur != capabilities.blur;
            let became_ready = capabilities.capabilities_received && !prev_caps_received;
            if dispatched == 0 && !blur_changed && !became_ready && !need_flush && !has_pending.get() {
                return;
            }

            let qh = queue.handle();
            let mut still_pending = false;
            surfaces.retain(|weak| {
                let Some(shared_rc) = weak.upgrade() else {
                    return false;
                };
                let mut shared = shared_rc.borrow_mut();
                let shared = &mut *shared;
                if shared.cancelled {
                    return false;
                }
                if !shared.current_surface() {
                    still_pending |= shared.effect.is_none() || shared.pending_rects.is_some();
                    return true;
                }
                let mut created_or_applied = false;
                if shared.effect.is_none() {
                    if let Some(mgr) = capabilities.manager.as_ref() {
                        shared.effect =
                            Some(mgr.get_background_effect(&shared.wl_surface, &qh, ()));
                        created_or_applied = true;
                        need_flush = true;
                    }
                }
                if capabilities.blur {
                    if let (Some(effect), Some(rects)) =
                        (shared.effect.as_ref(), shared.pending_rects.take())
                    {
                        apply_rects_to_effect(effect, &shared.compositor, &qh, &rects);
                        created_or_applied = true;
                        need_flush = true;
                    }
                }
                still_pending |= shared.effect.is_none() || shared.pending_rects.is_some();
                if blur_changed
                    || (became_ready && capabilities.blur)
                    || (created_or_applied && capabilities.blur)
                {
                    to_draw.push(shared.widget.clone());
                }
                true
            });
            has_pending.set(still_pending);

            if need_flush {
                let _ = conn.flush();
            }
        }
        for weak in to_draw {
            if let Some(widget) = weak.upgrade() {
                widget.queue_draw();
            }
        }
    }
}

#[inline]
fn apply_rects_to_effect(
    effect: &Effect,
    compositor: &WlCompositor,
    qh: &QueueHandle<Capabilities>,
    rects: &[RectangleInt],
) {
    if rects.is_empty() {
        effect.set_blur_region(None);
    } else {
        let native = compositor.create_region(qh, ());
        for rect in rects {
            native.add(rect.x(), rect.y(), rect.width(), rect.height());
        }
        effect.set_blur_region(Some(&native));
        native.destroy(); // set_blur_region copies the server-side region
    }
}

/// Reusable scratch buffer for scanline rounded-rectangle spans, eliminating per-frame
/// `Vec` and `cairo::Region` allocations when updating [`Blur`] regions.
#[derive(Clone, Debug, Default)]
pub struct RegionScratch {
    rects: Vec<RectangleInt>,
}

impl RegionScratch {
    pub fn new() -> Self {
        Self { rects: Vec::new() }
    }

    pub fn clear(&mut self) {
        self.rects.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rects.len()
    }

    pub fn rectangles(&self) -> &[RectangleInt] {
        &self.rects
    }

    pub fn push_rect(&mut self, rect: RectangleInt) {
        if rect.width() > 0 && rect.height() > 0 {
            let right = rect.x().saturating_add(rect.width());
            push_span(&mut self.rects, rect.x(), rect.y(), right, rect.height());
        }
    }

    /// Clear the scratch buffer, fill it with scanline-merged spans for a rounded rectangle
    /// centered at `(cx, cy)`, and return the resulting slice.
    pub fn fill_rounded_rect(
        &mut self,
        cx: f64,
        cy: f64,
        width: f64,
        height: f64,
        radius: f64,
    ) -> &[RectangleInt] {
        self.rects.clear();
        self.append_rounded_rect(cx, cy, width, height, radius);
        &self.rects
    }

    /// Clear the scratch buffer, fill it with scanline-merged spans clamped to `0..surface_width`
    /// horizontally and `y >= 0` vertically, and return the resulting slice.
    pub fn fill_clamped_rounded_rect(
        &mut self,
        cx: f64,
        cy: f64,
        width: f64,
        height: f64,
        radius: f64,
        surface_width: i32,
    ) -> &[RectangleInt] {
        self.rects.clear();
        self.append_clamped_rounded_rect(cx, cy, width, height, radius, surface_width);
        &self.rects
    }

    /// Append scanline-merged spans for a rounded rectangle centered at `(cx, cy)` without
    /// clearing existing rectangles (useful for multi-shape regions).
    pub fn append_rounded_rect(
        &mut self,
        cx: f64,
        cy: f64,
        width: f64,
        height: f64,
        radius: f64,
    ) {
        fill_rounded_rect_spans(&mut self.rects, cx, cy, width, height, radius, None);
    }

    /// Append clamped rounded-rectangle spans without clearing existing rectangles.
    pub fn append_clamped_rounded_rect(
        &mut self,
        cx: f64,
        cy: f64,
        width: f64,
        height: f64,
        radius: f64,
        surface_width: i32,
    ) {
        fill_rounded_rect_spans(
            &mut self.rects,
            cx,
            cy,
            width,
            height,
            radius,
            Some(surface_width),
        );
    }

    /// Materialize the accumulated spans into a [`cairo::Region`].
    pub fn to_region(&self) -> Region {
        Region::create_rectangles(&self.rects)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BlurRectKey {
    cx: u64,
    cy: u64,
    width: u64,
    height: u64,
    radius: u64,
    surface_width: Option<i32>,
}

impl BlurRectKey {
    fn new(
        cx: f64,
        cy: f64,
        width: f64,
        height: f64,
        radius: f64,
        surface_width: Option<i32>,
    ) -> Self {
        Self {
            cx: cx.to_bits(),
            cy: cy.to_bits(),
            width: width.to_bits(),
            height: height.to_bits(),
            radius: radius.to_bits(),
            surface_width,
        }
    }
}

/// Handle to a Wayland `ext_background_effect_surface_v1` blur effect bound to a mapped GTK toplevel.
pub struct Blur {
    qh: QueueHandle<Capabilities>,
    blur_available: Rc<Cell<bool>>,
    has_pending: Rc<Cell<bool>>,
    shared: Rc<RefCell<SharedSurfaceState>>,
    scratch: RegionScratch,
    previous_rects: Vec<RectangleInt>,
    previous_key: Option<BlurRectKey>,
    has_sent: bool,
}

impl Blur {
    /// Non-blocking startup prewarm on the default GDK display.
    ///
    /// Sends `wl_display.get_registry` and flushes immediately so the compositor's
    /// `ext_background_effect_manager_v1` global and `Capabilities` arrive asynchronously
    /// during early app startup, allowing a subsequent [`Blur::attach`] to complete with
    /// zero blocking roundtrips.
    pub fn prewarm() {
        if let Some(display) = gdk::Display::default() {
            Self::prewarm_display(&display);
        }
    }

    /// Non-blocking startup prewarm on a specific [`gdk::Display`].
    pub fn prewarm_display(display: &gdk::Display) {
        let _ = DisplayBlur::get_or_init(display);
    }

    /// Attach once per mapped GTK toplevel. Drop the effect on unmap.
    ///
    /// When [`Blur::prewarm`] has already completed (or another `Blur` is attached on the
    /// same display), this completes with **0 blocking Wayland roundtrips**. Otherwise it
    /// completes only the remaining roundtrips so Frame 0 already has [`Blur::available`] ready.
    pub fn attach(widget: &gtk::Window) -> Option<Self> {
        Self::attach_inner(widget, false)
    }

    /// Opt-in zero-roundtrip attach for mapped GTK toplevels.
    ///
    /// Never performs a blocking Wayland roundtrip. If `Capabilities` has not arrived yet,
    /// `available()` returns `false` on initial frames and automatically calls
    /// `widget.queue_draw()` (and replays any pending region) once `Capabilities` arrives.
    pub fn attach_nonblocking(widget: &gtk::Window) -> Option<Self> {
        Self::attach_inner(widget, true)
    }

    fn attach_inner(widget: &gtk::Window, nonblocking: bool) -> Option<Self> {
        let window = widget.window()?;
        let display = window.display();
        let display_blur = DisplayBlur::get_or_init(&display)?;
        let display_ptr = display.as_ptr();

        // SAFETY: `display_ptr` and `window.as_ptr()` are live GDK objects on the main thread.
        let (compositor_ptr, surface_ptr) = unsafe {
            (
                gdk_wayland_display_get_wl_compositor(display_ptr),
                gdk_wayland_window_get_wl_surface(window.as_ptr()),
            )
        };
        if compositor_ptr.is_null() || surface_ptr.is_null() {
            return None;
        }

        if !nonblocking {
            DisplayBlur::process_pending(&display_blur);
            let mut db = display_blur.borrow_mut();
            let DisplayBlur {
                queue,
                capabilities,
                blur_available,
                ..
            } = &mut *db;
            if capabilities.manager.is_none() {
                queue.roundtrip(capabilities).ok()?;
            }
            capabilities.manager.as_ref()?;
            if !capabilities.capabilities_received {
                queue.roundtrip(capabilities).ok()?;
            }
            blur_available.set(capabilities.blur);
        } else {
            DisplayBlur::process_pending(&display_blur);
        }

        let mut db = display_blur.borrow_mut();
        let qh = db.queue.handle();
        // SAFETY: `compositor_ptr` and `surface_ptr` are valid borrowed libwayland proxies
        // from `display`'s connection, which `db.conn` wraps as a foreign display.
        let (compositor, wl_surface) = unsafe {
            let compositor = WlCompositor::from_id(
                &db.conn,
                ObjectId::from_ptr(WlCompositor::interface(), compositor_ptr.cast()).ok()?,
            )
            .ok()?;
            let wl_surface = WlSurface::from_id(
                &db.conn,
                ObjectId::from_ptr(WlSurface::interface(), surface_ptr.cast()).ok()?,
            )
            .ok()?;
            (compositor, wl_surface)
        };
        let effect = db
            .capabilities
            .manager
            .as_ref()
            .map(|mgr| mgr.get_background_effect(&wl_surface, &qh, ()));
        let blur_available = Rc::clone(&db.blur_available);
        let has_pending = Rc::clone(&db.has_pending);
        if effect.is_none() {
            has_pending.set(true);
        }
        let conn = db.conn.clone();
        let shared = Rc::new(RefCell::new(SharedSurfaceState {
            cancelled: false,
            effect,
            pending_rects: None,
            window,
            surface_ptr,
            wl_surface,
            compositor,
            conn,
            widget: widget.downgrade(),
        }));
        db.surfaces.push(Rc::downgrade(&shared));
        let _ = db.conn.flush();

        Some(Self {
            qh,
            blur_available,
            has_pending,
            shared,
            scratch: RegionScratch::new(),
            previous_rects: Vec::new(),
            previous_key: None,
            has_sent: false,
        })
    }

    /// Returns `true` when the compositor currently advertises live blur capability
    /// and the GTK window still maps to the same underlying `wl_surface`.
    pub fn available(&self) -> bool {
        self.blur_available.get() && self.current_surface()
    }

    fn current_surface(&self) -> bool {
        self.shared.borrow().current_surface()
    }

    /// Clear the live blur region (equivalent to sending an empty region).
    pub fn clear(&mut self) {
        self.previous_key = None;
        self.update_rectangles_internal(&[]);
    }

    /// Update the live blur region in logical surface coordinates.
    /// No-ops when the region is unchanged or blur is unavailable.
    pub fn update(&mut self, region: &cairo::Region) {
        let count = region.num_rectangles();
        if self.has_sent
            && self.previous_rects.len() == count as usize
            && (0..count).all(|i| region.rectangle(i) == self.previous_rects[i as usize])
        {
            return;
        }
        if !self.available() {
            let mut shared = self.shared.borrow_mut();
            self.scratch.clear();
            self.scratch.rects.reserve(count as usize);
            for i in 0..count {
                self.scratch.rects.push(region.rectangle(i));
            }
            let buf = shared.pending_rects.get_or_insert_with(Vec::new);
            if buf.as_slice() != self.scratch.rectangles() {
                buf.clear();
                buf.extend_from_slice(self.scratch.rectangles());
                self.has_pending.set(true);
            }
            return;
        }
        let mut shared = self.shared.borrow_mut();
        shared.pending_rects = None;
        let Some(effect) = shared.effect.as_ref() else {
            return;
        };
        if region.is_empty() {
            effect.set_blur_region(None);
            self.previous_rects.clear();
        } else {
            let native = shared.compositor.create_region(&self.qh, ());
            self.previous_rects.clear();
            self.previous_rects.reserve(count as usize);
            for i in 0..count {
                let rect = region.rectangle(i);
                native.add(rect.x(), rect.y(), rect.width(), rect.height());
                self.previous_rects.push(rect);
            }
            effect.set_blur_region(Some(&native));
            native.destroy(); // set_blur_region copies the server-side region
        }
        self.previous_key = None;
        self.has_sent = true;
    }

    /// Update the live blur region from pre-built rectangles without allocating a [`cairo::Region`].
    pub fn update_rectangles(&mut self, rects: &[RectangleInt]) {
        self.previous_key = None;
        self.update_rectangles_internal(rects);
    }

    /// Update the live blur region using an internal [`RegionScratch`] buffer.
    pub fn update_with_scratch(&mut self, build: impl FnOnce(&mut RegionScratch)) {
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear();
        build(&mut scratch);
        self.previous_key = None;
        self.update_rectangles_internal(scratch.rectangles());
        self.scratch = scratch;
    }

    /// Update the live blur region to a rounded rectangle without allocating a [`cairo::Region`].
    /// Skips both span computation and Wayland IPC when the geometry key is unchanged.
    pub fn update_rounded_rect(
        &mut self,
        cx: f64,
        cy: f64,
        width: f64,
        height: f64,
        radius: f64,
    ) {
        let key = BlurRectKey::new(cx, cy, width, height, radius, None);
        if self.has_sent && self.previous_key == Some(key) {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.fill_rounded_rect(cx, cy, width, height, radius);
        let sent = self.update_rectangles_internal(scratch.rectangles());
        self.scratch = scratch;
        if sent {
            self.previous_key = Some(key);
        }
    }

    /// Update the live blur region to a surface-clamped rounded rectangle without allocating
    /// a [`cairo::Region`]. Skips both span computation and Wayland IPC when unchanged.
    pub fn update_clamped_rounded_rect(
        &mut self,
        cx: f64,
        cy: f64,
        width: f64,
        height: f64,
        radius: f64,
        surface_width: i32,
    ) {
        let key = BlurRectKey::new(cx, cy, width, height, radius, Some(surface_width));
        if self.has_sent && self.previous_key == Some(key) {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.fill_clamped_rounded_rect(cx, cy, width, height, radius, surface_width);
        let sent = self.update_rectangles_internal(scratch.rectangles());
        self.scratch = scratch;
        if sent {
            self.previous_key = Some(key);
        }
    }

    fn update_rectangles_internal(&mut self, rects: &[RectangleInt]) -> bool {
        if self.has_sent && self.previous_rects.as_slice() == rects {
            return true;
        }
        if !self.available() {
            let mut shared = self.shared.borrow_mut();
            let buf = shared.pending_rects.get_or_insert_with(Vec::new);
            if buf.as_slice() != rects {
                buf.clear();
                buf.extend_from_slice(rects);
                self.has_pending.set(true);
            }
            return false;
        }
        let mut shared = self.shared.borrow_mut();
        shared.pending_rects = None;
        let Some(effect) = shared.effect.as_ref() else {
            return false;
        };
        apply_rects_to_effect(effect, &shared.compositor, &self.qh, rects);
        self.previous_rects.clear();
        self.previous_rects.extend_from_slice(rects);
        self.has_sent = true;
        true
    }
}

impl Drop for Blur {
    fn drop(&mut self) {
        let mut shared = self.shared.borrow_mut();
        shared.cancelled = true;
        shared.pending_rects = None;
        if let Some(effect) = shared.effect.take() {
            effect.destroy();
            let _ = shared.conn.flush();
        }
    }
}

#[inline]
fn push_span(rects: &mut Vec<RectangleInt>, left: i32, y: i32, right: i32, h: i32) {
    if right <= left || h <= 0 {
        return;
    }
    let w = right - left;
    if let Some(last) = rects.last_mut() {
        if last.x() == left
            && last.width() == w
            && last.y().checked_add(last.height()) == Some(y)
            && let Some(new_h) = last.height().checked_add(h)
        {
            *last = RectangleInt::new(left, last.y(), w, new_h);
            return;
        }
    }
    rects.push(RectangleInt::new(left, y, w, h));
}

#[inline]
fn first_pixel(edge: f64) -> i32 {
    (edge - 0.5).ceil() as i32
}

fn fill_rounded_rect_spans(
    rects: &mut Vec<RectangleInt>,
    cx: f64,
    cy: f64,
    width: f64,
    height: f64,
    radius: f64,
    clamp_x: Option<i32>,
) {
    if !cx.is_finite()
        || !cy.is_finite()
        || !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
    {
        return;
    }
    if let Some(sw) = clamp_x
        && sw <= 0
    {
        return;
    }

    let r = radius.max(0.0).min(width * 0.5).min(height * 0.5);
    let half_h = height * 0.5;
    let half_w = width * 0.5;
    let (y0, y1) = match clamp_x {
        Some(_) => (
            first_pixel(cy - half_h).max(0),
            first_pixel(cy + half_h).max(0),
        ),
        None => (first_pixel(cy - half_h), first_pixel(cy + half_h)),
    };
    if y1 <= y0 {
        return;
    }
    rects.reserve(((y1 - y0) as usize).min((r.ceil() as usize).saturating_mul(2) + 3));

    let flat_half = half_h - r;
    let r_sq = r * r;
    let x_base = half_w - r;
    let (inner_top, inner_bot) = if flat_half > 0.0 {
        let mut top = ((cy - flat_half - 0.5).ceil() as i32).clamp(y0, y1);
        let mut bot = ((cy + flat_half - 0.5).floor() as i32)
            .saturating_add(1)
            .clamp(top, y1);
        while top < bot && (f64::from(top) + 0.5 - cy).abs() > flat_half {
            top += 1;
        }
        while bot > top && (f64::from(bot - 1) + 0.5 - cy).abs() > flat_half {
            bot -= 1;
        }
        (top, bot)
    } else {
        (y0, y0)
    };

    let emit_row = |rects: &mut Vec<RectangleInt>, y: i32| {
        let dy = ((f64::from(y) + 0.5 - cy).abs() - flat_half).max(0.0);
        let reach = x_base + (r_sq - dy * dy).max(0.0).sqrt();
        let (left, right) = match clamp_x {
            Some(sw) => (
                first_pixel(cx - reach).max(0),
                first_pixel(cx + reach).min(sw),
            ),
            None => (first_pixel(cx - reach), first_pixel(cx + reach)),
        };
        push_span(rects, left, y, right, 1);
    };

    for y in y0..inner_top {
        emit_row(rects, y);
    }
    if inner_bot > inner_top {
        let mid_reach = half_w;
        let (left, right) = match clamp_x {
            Some(sw) => (
                first_pixel(cx - mid_reach).max(0),
                first_pixel(cx + mid_reach).min(sw),
            ),
            None => (first_pixel(cx - mid_reach), first_pixel(cx + mid_reach)),
        };
        push_span(rects, left, inner_top, right, inner_bot - inner_top);
    }
    for y in inner_bot..y1 {
        emit_row(rects, y);
    }
}

/// Build a scanline-approximated rounded-rectangle [`cairo::Region`] centered at `(cx, cy)`.
pub fn rounded_rect_region(cx: f64, cy: f64, width: f64, height: f64, radius: f64) -> Region {
    let mut rects = Vec::new();
    fill_rounded_rect_spans(&mut rects, cx, cy, width, height, radius, None);
    if rects.is_empty() {
        Region::create()
    } else {
        Region::create_rectangles(&rects)
    }
}

/// Build a rounded-rectangle [`cairo::Region`] clamped to `0..surface_width` horizontally
/// and `y >= 0` vertically (suitable for top-edge Wayland surfaces such as Dynamic Islands).
pub fn clamped_rounded_rect_region(
    cx: f64,
    cy: f64,
    width: f64,
    height: f64,
    radius: f64,
    surface_width: i32,
) -> Region {
    let mut rects = Vec::new();
    fill_rounded_rect_spans(
        &mut rects,
        cx,
        cy,
        width,
        height,
        radius,
        Some(surface_width),
    );
    if rects.is_empty() {
        Region::create()
    } else {
        Region::create_rectangles(&rects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_rounded_rect_region(
        cx: f64,
        cy: f64,
        width: f64,
        height: f64,
        radius: f64,
    ) -> Region {
        if width <= 0.0
            || height <= 0.0
            || !cx.is_finite()
            || !cy.is_finite()
            || !width.is_finite()
            || !height.is_finite()
        {
            return Region::create();
        }
        let r = radius.max(0.0).min(width * 0.5).min(height * 0.5);
        let half_h = height * 0.5;
        let first_px = |edge: f64| (edge - 0.5).ceil() as i32;
        let rows: Vec<_> = (first_px(cy - half_h)..first_px(cy + half_h))
            .filter_map(|y| {
                let dy = ((f64::from(y) + 0.5 - cy).abs() - (half_h - r)).max(0.0);
                let reach = width * 0.5 - r + (r * r - dy * dy).max(0.0).sqrt();
                let left = first_px(cx - reach);
                let right = first_px(cx + reach);
                (right > left).then(|| RectangleInt::new(left, y, right - left, 1))
            })
            .collect();
        Region::create_rectangles(&rows)
    }

    fn reference_clamped_rounded_rect_region(
        cx: f64,
        cy: f64,
        width: f64,
        height: f64,
        radius: f64,
        surface_width: i32,
    ) -> Region {
        if surface_width <= 0
            || width <= 0.0
            || height <= 0.0
            || !cx.is_finite()
            || !cy.is_finite()
            || !width.is_finite()
            || !height.is_finite()
        {
            return Region::create();
        }
        let r = radius.max(0.0).min(width * 0.5).min(height * 0.5);
        let half_h = height * 0.5;
        let first_px = |edge: f64| (edge - 0.5).ceil() as i32;
        let y0 = first_px(cy - half_h).max(0);
        let y1 = first_px(cy + half_h).max(0);
        let rows: Vec<_> = (y0..y1)
            .filter_map(|y| {
                let dy = ((f64::from(y) + 0.5 - cy).abs() - (half_h - r)).max(0.0);
                let reach = width * 0.5 - r + (r * r - dy * dy).max(0.0).sqrt();
                let left = first_px(cx - reach).max(0);
                let right = first_px(cx + reach).min(surface_width);
                (right > left).then(|| RectangleInt::new(left, y, right - left, 1))
            })
            .collect();
        Region::create_rectangles(&rows)
    }

    #[test]
    fn rounded_rect_region_covers_center_and_clips_corners() {
        let region = rounded_rect_region(100.0, 50.0, 100.0, 50.0, 25.0);
        assert!(!region.is_empty());
        assert!(region.contains_point(100, 50));
        // Outer bounding corner of the pill must be excluded by the rounded corner.
        assert!(!region.contains_point(50, 25));
        assert!(!region.contains_point(149, 25));

        assert!(rounded_rect_region(100.0, 50.0, 0.0, 50.0, 10.0).is_empty());
    }

    #[test]
    fn clamped_rounded_rect_region_respects_surface_bounds() {
        // Minimized lip extending above y = 0 should only emit rows with y >= 0.
        let region = clamped_rounded_rect_region(100.0, -2.0, 108.0, 32.0, 16.0, 200);
        assert!(!region.is_empty());
        assert!(region.num_rectangles() > 0);
        for i in 0..region.num_rectangles() {
            let rect = region.rectangle(i);
            assert!(rect.y() >= 0);
            assert!(rect.x() >= 0);
            assert!(rect.x() + rect.width() <= 200);
        }
        assert!(!region.contains_point(100, -1));
        assert!(region.contains_point(100, 5));

        assert!(clamped_rounded_rect_region(100.0, 20.0, 50.0, 50.0, 25.0, 0).is_empty());
    }

    #[test]
    fn span_merged_regions_match_reference_pixel_for_pixel() {
        let cases = [
            (100.0, 50.0, 100.0, 50.0, 0.0),
            (100.0, 50.0, 100.0, 50.0, 0.5),
            (100.0, 50.0, 100.0, 50.0, 25.0),
            (100.5, 50.25, 101.0, 51.0, 17.5),
            (744.0, 140.0, 420.0, 280.0, 26.0),
            (960.0, 540.0, 520.0, 420.0, 24.0),
            (500.0, 400.0, 640.0, 800.0, 18.0),
            (10.0, -2.0, 108.0, 32.0, 16.0),
            (5.0, 5.0, 1.0, 1.0, 0.0),
            (5.0, 5.0, 2.0, 2.0, 1.0),
            (5.0, 5.0, 3.0, 3.0, 99.0),
            (50.0, 50.0, 20.0, 20.0, -4.0),
            (50.0, 50.0, 20.0, 20.0, f64::NAN),
            (50.0, 50.0, 20.0, 20.0, f64::INFINITY),
            (50.0, 50.0, 0.0, 20.0, 5.0),
            (50.0, 50.0, 20.0, -1.0, 5.0),
            (f64::NAN, 50.0, 20.0, 20.0, 5.0),
            (50.0, f64::INFINITY, 20.0, 20.0, 5.0),
            (50.0, 50.0, f64::INFINITY, 20.0, 5.0),
            (50.0, 50.0, 20.0, f64::NAN, 5.0),
        ];

        let mut scratch = RegionScratch::new();
        for (cx, cy, w, h, r) in cases {
            let expected = reference_rounded_rect_region(cx, cy, w, h, r);
            let actual = rounded_rect_region(cx, cy, w, h, r);
            assert!(
                actual == expected,
                "rounded mismatch for ({cx}, {cy}, {w}, {h}, {r})"
            );

            scratch.fill_rounded_rect(cx, cy, w, h, r);
            assert!(
                scratch.to_region() == expected,
                "scratch rounded mismatch for ({cx}, {cy}, {w}, {h}, {r})"
            );

            for sw in [0, 1, 10, 200, 1488] {
                let expected_c = reference_clamped_rounded_rect_region(cx, cy, w, h, r, sw);
                let actual_c = clamped_rounded_rect_region(cx, cy, w, h, r, sw);
                assert!(
                    actual_c == expected_c,
                    "clamped mismatch for ({cx}, {cy}, {w}, {h}, {r}, sw={sw})"
                );

                scratch.fill_clamped_rounded_rect(cx, cy, w, h, r, sw);
                assert!(
                    scratch.to_region() == expected_c,
                    "scratch clamped mismatch for ({cx}, {cy}, {w}, {h}, {r}, sw={sw})"
                );
            }
        }
    }

    #[test]
    fn span_merging_collapses_flat_middle_and_sharp_rects() {
        let sharp = rounded_rect_region(200.0, 200.0, 520.0, 420.0, 0.0);
        assert_eq!(sharp.num_rectangles(), 1);

        let tall_box = rounded_rect_region(500.0, 400.0, 600.0, 800.0, 18.0);
        assert!(
            tall_box.num_rectangles() < 50,
            "expected <50 merged rects for 800px box, got {}",
            tall_box.num_rectangles()
        );
    }

    #[test]
    fn scratch_append_and_blur_rect_key_behave_correctly() {
        let mut scratch = RegionScratch::new();
        scratch.append_clamped_rounded_rect(150.0, 30.0, 200.0, 60.0, 16.0, 400);
        scratch.append_clamped_rounded_rect(150.0, 100.0, 120.0, 40.0, 12.0, 400);

        let expected = clamped_rounded_rect_region(150.0, 30.0, 200.0, 60.0, 16.0, 400);
        expected
            .union(&clamped_rounded_rect_region(
                150.0, 100.0, 120.0, 40.0, 12.0, 400,
            ))
            .unwrap();
        assert!(scratch.to_region() == expected);

        let k1 = BlurRectKey::new(100.0, 50.0, 200.0, 40.0, 20.0, None);
        let k2 = BlurRectKey::new(100.0, 50.0, 200.0, 40.0, 20.0, None);
        let k3 = BlurRectKey::new(100.0, 50.0, 200.0, 40.0, 20.0, Some(1920));
        let k4 = BlurRectKey::new(100.5, 50.0, 200.0, 40.0, 20.0, None);
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
        assert_ne!(k1, k4);
    }

    #[test]
    fn blur_queue_source_cleans_up_on_destroy_and_dead_entry() {
        use glib::translate::IntoGlib;

        let ctx = glib::MainContext::new();
        let src = attach_blur_queue_source_in(Weak::new(), &ctx);
        assert_eq!(src.priority(), glib::Priority::LOW.into_glib());
        assert!(!src.is_destroyed());
        // Dead `Weak` entry makes `prepare` return true once, then `dispatch` returns `G_SOURCE_REMOVE`.
        assert!(ctx.iteration(false));
        assert!(src.is_destroyed());
        // Calling `destroy()` after self-removal is idempotent.
        src.destroy();
        drop(src);

        let src2 = attach_blur_queue_source_in(Weak::new(), &ctx);
        src2.destroy();
        assert!(src2.is_destroyed());
        assert!(!ctx.iteration(false));
    }
}
