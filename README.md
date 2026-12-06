# ReLib

Shared Rust library (`reko-lib`, imported in Rust as `reko_lib`) for **JAMeWi**, **JANODI**, and **ReCircles**.

## Modules and Cargo features

| Module                 | Feature                        | Default | Used by           | What it provides                                                                                                                                                                                                                   |
| ---------------------- | ------------------------------ | ------- | ----------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `appearance`           | *(always on)* + `config-watch` | Yes     | All three         | Shared `reko.json` appearance config (including on/off `blur` and separate `translucency`), built-in and local theme parsing, `Palette` resolution, frosted-glass `Material` opacity math, and optional live `ConfigWatcher`.      |
| `motion`               | *(always on)*                  | Yes     | All three         | Closed-form critically damped / underdamped `Spring` physics and refresh-rate-independent interpolation (`lerp`, `smoothstep`, `ease`, `exp_blend`, `ease_dt`).                                                                    |
| `snake_progress`       | `snake-progress`               | No      | JAMeWi, JANODI    | Cairo renderer, wave shape, and animation for the wavy progress indicator. |
| `wayland_blur`         | `wayland-blur`                 | Yes     | All three         | Per-surface live Wayland blur via `ext_background_effect_manager_v1` on GTK's Wayland connection (zero idle polling) plus scanline rounded-rectangle Cairo region helpers.                                                         |
| `island_peer`          | `island-peer`                  | No      | JAMeWi, JANODI    | Session D-Bus state exchange (`IslandSlotState`, `PeerWatcher`) and shared dual-island placement math (side-by-side and beneath a minimized top-docked peer).                                                                      |
| `notification_history` | `notification-history`         | No      | JANODI, ReCircles | Shared `HistoryEntry` / `NotificationUrgency` JSON format, `dev.rekosk.Janodi` D-Bus client (`is_running`, `list`, `get_count`, `remove`, `remove_many`, `clear_history`, `hide_active`), live `HistoryWatcher`, and icon loaders. |

## Adding `reko-lib` as a Git dependency

In your `Cargo.toml`, under `[dependencies]`, you can declare this library as a dependency + it's non-default/optional features.

Example:

```toml
# JAMeWi
reko-lib = { git = "https://github.com/<owner>/<repo>", features = ["island-peer", "snake-progress"] }

# JANODI
reko-lib = { git = "https://github.com/<owner>/<repo>", features = ["island-peer", "notification-history", "snake-progress"] }

# ReCircles
reko-lib = { git = "https://github.com/<owner>/<repo>", features = ["notification-history"] }

# Pure-Rust headless usage (appearance + motion only, no GTK/Wayland system libs)
reko-lib = { git = "https://github.com/<owner>/<repo>", default-features = false }
```

## Build and test

Requires Rust 1.85 or newer. When default features (`wayland-blur`, `config-watch`) or the D-Bus features are enabled, GTK 3 and `libwayland-client` development files are needed (on Arch Linux: `gtk3`, `wayland`, and `pkgconf`).

```sh
cargo test --all-features
cargo test --no-default-features
```

## License

ReLib is licensed under the [MIT License](LICENSE).

Copyright © 2026 Andrej "Reko" Revák.

Third-party licenses and redistribution details are in [LICENSES](LICENSES/README.md).
