use std::rc::Rc;

use gtk::gio::{self, FileMonitor};
use gtk::prelude::{FileExt, FileMonitorExt};

use super::config::ConfigStore;

/// Live directory watcher for `reko.json` and `themes/*.json` using `gio::FileMonitor`.
pub struct ConfigWatcher {
    monitors: Vec<FileMonitor>,
}

impl ConfigWatcher {
    /// Watch both the configuration directory and its `themes/` subdirectory for JSON changes.
    /// Keep the returned [`ConfigWatcher`] alive for as long as live reloads are desired.
    pub fn watch(store: &ConfigStore, on_change: impl Fn() + 'static) -> Self {
        let on_change: Rc<dyn Fn()> = Rc::new(on_change);
        let mut monitors = Vec::with_capacity(2);

        for path in [store.dir().to_path_buf(), store.themes_dir()] {
            let file = gio::File::for_path(&path);
            if let Ok(monitor) =
                file.monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
            {
                let callback = Rc::clone(&on_change);
                monitor.connect_changed(move |_, changed_file, _, event| {
                    if matches!(
                        event,
                        gio::FileMonitorEvent::Changed
                            | gio::FileMonitorEvent::ChangesDoneHint
                            | gio::FileMonitorEvent::Created
                            | gio::FileMonitorEvent::Deleted
                            | gio::FileMonitorEvent::MovedIn
                            | gio::FileMonitorEvent::Renamed
                    ) {
                        let relevant = changed_file
                            .path()
                            .and_then(|p| {
                                p.extension()
                                    .and_then(|e| e.to_str())
                                    .map(|e| e.eq_ignore_ascii_case("json"))
                            })
                            .unwrap_or(true);
                        if relevant {
                            callback();
                        }
                    }
                });
                monitors.push(monitor);
            }
        }

        Self { monitors }
    }

    pub fn is_empty(&self) -> bool {
        self.monitors.is_empty()
    }
}
