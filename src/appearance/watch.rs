use std::rc::Rc;

use gtk::gio::{self, FileMonitor};
use gtk::prelude::{FileExt, FileMonitorExt};

use super::config::ConfigStore;

/// Live directory watcher for `reko.json` and `themes/*.json` using `gio::FileMonitor`.
pub struct ConfigWatcher {
    monitors: Vec<FileMonitor>,
}

fn is_reko_config_file(file: &gio::File) -> bool {
    file.path().map_or(true, |p| {
        p.file_name().and_then(|n| n.to_str()) == Some("reko.json")
    })
}

fn is_json_file(file: &gio::File) -> bool {
    file.path().map_or(true, |p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
    })
}

impl ConfigWatcher {
    /// Watch both the configuration directory (`reko.json`) and its `themes/` subdirectory
    /// (`*.json`) for changes. Keep the returned [`ConfigWatcher`] alive for as long as live
    /// reloads are desired.
    pub fn watch(store: &ConfigStore, on_change: impl Fn() + 'static) -> Self {
        let on_change: Rc<dyn Fn()> = Rc::new(on_change);
        let mut monitors = Vec::with_capacity(2);

        for (path, exact_reko_config) in [
            (store.dir().to_path_buf(), true),
            (store.themes_dir(), false),
        ] {
            let file = gio::File::for_path(&path);
            if let Ok(monitor) =
                file.monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
            {
                let callback = Rc::clone(&on_change);
                monitor.connect_changed(move |_, changed_file, other_file, event| {
                    if matches!(
                        event,
                        gio::FileMonitorEvent::Changed
                            | gio::FileMonitorEvent::ChangesDoneHint
                            | gio::FileMonitorEvent::Created
                            | gio::FileMonitorEvent::Deleted
                            | gio::FileMonitorEvent::MovedIn
                            | gio::FileMonitorEvent::Renamed
                    ) {
                        let matcher = if exact_reko_config {
                            is_reko_config_file
                        } else {
                            is_json_file
                        };
                        let relevant = matcher(changed_file)
                            || other_file.is_some_and(matcher);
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
