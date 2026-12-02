//! Per-surface live Wayland background blur via `ext_background_effect_manager_v1`
//! on GTK's existing Wayland connection, plus scanline rounded-rectangle Cairo region builders.

use gtk::{
    cairo::{self, RectangleInt, Region},
    gdk, glib,
    prelude::*,
};
use std::{
    cell::RefCell,
    ffi::{c_char, c_void},
    os::fd::{AsFd, AsRawFd},
    rc::Rc,
};
use wayland_client::{
    backend::{Backend, ObjectId},
    delegate_noop,
    globals::{registry_queue_init, GlobalListContents},
    protocol::{
        wl_compositor::WlCompositor, wl_region::WlRegion, wl_registry, wl_surface::WlSurface,
    },
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::{self as manager, ExtBackgroundEffectManagerV1 as Manager},
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1 as Effect,
};

// GDK 3's Wayland interop functions return borrowed libwayland pointers.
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
        }
    }
}

delegate_noop!(Capabilities: ignore Effect);
delegate_noop!(Capabilities: ignore WlRegion);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Capabilities {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

struct Events {
    queue: EventQueue<Capabilities>,
    capabilities: Capabilities,
}

impl Events {
    fn dispatch(&mut self) {
        if self.queue.dispatch_pending(&mut self.capabilities).is_err() {
            self.capabilities.blur = false;
        }
    }
}

/// Handle to a Wayland `ext_background_effect_surface_v1` blur effect bound to a mapped GTK toplevel.
pub struct Blur {
    events: Rc<RefCell<Events>>,
    watch: Option<glib::SourceId>,
    manager: Manager,
    effect: Effect,
    compositor: WlCompositor,
    window: gdk::Window,
    surface_ptr: *mut c_void,
    previous: Option<cairo::Region>,
}

impl Blur {
    /// Attach once per mapped GTK toplevel. Drop the effect on unmap.
    pub fn attach(widget: &gtk::Window) -> Option<Self> {
        let window = widget.window()?;
        let display = window.display();
        let display_ptr = display.as_ptr();
        let (native, compositor_ptr, surface_ptr) = unsafe {
            if gdk_wayland_display_query_registry(
                display_ptr,
                c"ext_background_effect_manager_v1".as_ptr(),
            ) == 0
            {
                return None;
            }
            (
                gdk_wayland_display_get_wl_display(display_ptr),
                gdk_wayland_display_get_wl_compositor(display_ptr),
                gdk_wayland_window_get_wl_surface(window.as_ptr()),
            )
        };
        if native.is_null() || compositor_ptr.is_null() || surface_ptr.is_null() {
            return None;
        }
        let (conn, compositor, surface) = unsafe {
            let conn = Connection::from_backend(Backend::from_foreign_display(native.cast()));
            let compositor = WlCompositor::from_id(
                &conn,
                ObjectId::from_ptr(WlCompositor::interface(), compositor_ptr.cast()).ok()?,
            )
            .ok()?;
            let surface = WlSurface::from_id(
                &conn,
                ObjectId::from_ptr(WlSurface::interface(), surface_ptr.cast()).ok()?,
            )
            .ok()?;
            (conn, compositor, surface)
        };
        let (globals, mut queue) = registry_queue_init(&conn).ok()?;
        let qh = queue.handle();
        let manager = globals.bind::<Manager, _, _>(&qh, 1..=1, ()).ok();
        globals.destroy();
        let manager = manager?;
        let mut capabilities = Capabilities::default();
        queue.roundtrip(&mut capabilities).ok()?;
        let effect = manager.get_background_effect(&surface, &qh, ());
        let events = Rc::new(RefCell::new(Events {
            queue,
            capabilities,
        }));
        let fd = conn.as_fd().as_raw_fd();
        let pending = Rc::clone(&events);
        let weak_widget = widget.downgrade();
        // Run at lower priority than GDK's Wayland source so GDK reads incoming events into
        // libwayland's queues first, then we dispatch our capability queue with zero idle polling.
        let watch = glib::source::unix_fd_add_local(fd, glib::IOCondition::IN, move |_, _| {
            let mut events = pending.borrow_mut();
            let previous = events.capabilities.blur;
            events.dispatch();
            if previous != events.capabilities.blur {
                if let Some(widget) = weak_widget.upgrade() {
                    widget.queue_draw();
                }
            }
            glib::ControlFlow::Continue
        });
        if let Some(src) = glib::MainContext::default().find_source_by_id(&watch) {
            use glib::translate::{IntoGlib, ToGlibPtr};
            unsafe {
                glib::ffi::g_source_set_priority(
                    src.to_glib_none().0,
                    glib::Priority::LOW.into_glib(),
                );
            }
        }
        Some(Self {
            events,
            watch: Some(watch),
            manager,
            effect,
            compositor,
            window,
            surface_ptr,
            previous: None,
        })
    }

    /// Returns `true` when the compositor currently advertises live blur capability
    /// and the GTK window still maps to the same underlying `wl_surface`.
    pub fn available(&self) -> bool {
        let mut events = self.events.borrow_mut();
        events.dispatch();
        events.capabilities.blur && self.current_surface()
    }

    fn current_surface(&self) -> bool {
        !self.window.is_destroyed()
            && unsafe {
                gdk_wayland_window_get_wl_surface(self.window.as_ptr()) == self.surface_ptr
            }
    }

    /// Update the live blur region in logical surface coordinates.
    /// No-ops when the region is unchanged or blur is unavailable.
    pub fn update(&mut self, region: &cairo::Region) {
        if self.previous.as_ref() == Some(region) || !self.available() {
            return;
        }
        if region.is_empty() {
            self.effect.set_blur_region(None);
        } else {
            let native = self
                .compositor
                .create_region(&self.events.borrow().queue.handle(), ());
            for i in 0..region.num_rectangles() {
                let rect = region.rectangle(i);
                native.add(rect.x(), rect.y(), rect.width(), rect.height());
            }
            self.effect.set_blur_region(Some(&native));
            native.destroy(); // set_blur_region copies the server-side region
        }
        self.previous = Some(region.copy());
    }
}

impl Drop for Blur {
    fn drop(&mut self) {
        if let Some(watch) = self.watch.take() {
            watch.remove();
        }
        self.effect.destroy();
        self.manager.destroy();
    }
}

/// Build a scanline-approximated rounded-rectangle [`cairo::Region`] centered at `(cx, cy)`.
pub fn rounded_rect_region(cx: f64, cy: f64, width: f64, height: f64, radius: f64) -> Region {
    if width <= 0.0 || height <= 0.0 || !cx.is_finite() || !cy.is_finite() {
        return Region::create();
    }
    let r = radius.max(0.0).min(width * 0.5).min(height * 0.5);
    let half_h = height * 0.5;
    let first_pixel = |edge: f64| (edge - 0.5).ceil() as i32;
    let rows: Vec<_> = (first_pixel(cy - half_h)..first_pixel(cy + half_h))
        .filter_map(|y| {
            let dy = ((f64::from(y) + 0.5 - cy).abs() - (half_h - r)).max(0.0);
            let reach = width * 0.5 - r + (r * r - dy * dy).max(0.0).sqrt();
            let left = first_pixel(cx - reach);
            let right = first_pixel(cx + reach);
            (right > left).then(|| RectangleInt::new(left, y, right - left, 1))
        })
        .collect();
    Region::create_rectangles(&rows)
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
    if surface_width <= 0
        || width <= 0.0
        || height <= 0.0
        || !cx.is_finite()
        || !cy.is_finite()
    {
        return Region::create();
    }
    let r = radius.max(0.0).min(width * 0.5).min(height * 0.5);
    let half_h = height * 0.5;
    let first_pixel = |edge: f64| (edge - 0.5).ceil() as i32;
    let y0 = first_pixel(cy - half_h).max(0);
    let y1 = first_pixel(cy + half_h).max(0);
    let rows: Vec<_> = (y0..y1)
        .filter_map(|y| {
            let dy = ((f64::from(y) + 0.5 - cy).abs() - (half_h - r)).max(0.0);
            let reach = width * 0.5 - r + (r * r - dy * dy).max(0.0).sqrt();
            let left = first_pixel(cx - reach).max(0);
            let right = first_pixel(cx + reach).min(surface_width);
            (right > left).then(|| RectangleInt::new(left, y, right - left, 1))
        })
        .collect();
    Region::create_rectangles(&rows)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
