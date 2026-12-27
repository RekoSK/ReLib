# ReLib

Shared Rust library (`reko-lib`, imported in Rust as `reko_lib`) for **JAMeWi**, **JANODI**, **ReIsland**, and **ReCircles**.

## Modules and Cargo features

| Module                 | Feature                        | Default | Used by                     | What it provides                                                                                                                                                                                                                                     |
| ---------------------- | ------------------------------ | ------- | --------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `appearance`           | *(always on)* + `config-watch` | Yes     | All four                    | Shared `reko.json` appearance config (including on/off `blur` and separate `translucency`), built-in and local theme parsing, `Palette` resolution, frosted-glass `Material` opacity math, and optional live `ConfigWatcher`.                        |
| `motion`               | *(always on)*                  | Yes     | All four                    | Closed-form critically damped / underdamped `Spring` physics and refresh-rate-independent interpolation (`lerp`, `smoothstep`, `ease`, `exp_blend`, `ease_dt`).                                                                                      |
| `silk_progress`        | `silk-progress`                | No      | All four                    | Cairo renderer and animation (`SilkBar`, `SilkMotion`, `SilkFlow`) for a flat progress bar that opens into flowing ribbons while active. Handles known and unknown totals and scales with the height of the bar.                                     |
| `lens`                 | `lens`                         | No      | All four                    | Cairo renderer and springs for glass that stretches while it moves (`shell`, `bead`, `pour`, `Edges`, `Lift`, `Shape`) and settles into the app's own look, with a matching blur region. Runs on one thread and uses AVX2 where the processor has it.                               |
| `wayland_blur`         | `wayland-blur`                 | Yes     | All four                    | Per-surface live Wayland blur via `ext_background_effect_manager_v1` on GTK's Wayland connection (zero idle polling) plus reusable scanline rounded-rectangle Cairo region helpers (`RegionScratch`).                                                |
| `island_peer`          | `island-peer`                  | No      | JAMeWi, JANODI, ReIsland    | Session D-Bus state exchange (`IslandSlotState`, `PeerWatcher`, `MultiPeerWatcher`) and shared multi-island placement math (side-by-side, clock-centered on odd counts, beneath a minimized top-docked peer, and one shared lip for all minimized islands).                                    |
| `notification_history` | `notification-history`         | No      | JANODI, ReIsland, ReCircles | Shared `HistoryEntry` / `NotificationUrgency` JSON format, `dev.rekosk.Janodi` D-Bus client (`is_running`, `list`, `get_count`, `remove`, `remove_many`, `clear_history`, `hide_active`, plus async variants), live `HistoryWatcher`, and icon loaders. |
| `snake_progress`       | `snake-progress`               | No      | None                        | Deprecated. The earlier wavy progress bar (`SnakeBar`, `SnakeWave`, `SnakeMotion`, `SnakeSweep`), kept for compatibility. Use `silk_progress` instead.                                                                                               |

## Adding `reko-lib` as a Git dependency

In your `Cargo.toml`, under `[dependencies]`, pin an exact release using a release tag (`tag = "v2.1.1"`) or full commit SHA (`rev = "<release-commit-sha>"`) and enable its optional features as needed. Keep local `[patch]` overrides out of release manifests.

Choose one dependency entry for your application.

```toml
# JAMeWi
reko-lib = { git = "https://github.com/RekoSK/ReLib", tag = "v2.1.1", features = ["island-peer", "lens", "silk-progress"] }

# JANODI
reko-lib = { git = "https://github.com/RekoSK/ReLib", tag = "v2.1.1", features = ["island-peer", "lens", "notification-history", "silk-progress"] }

# ReIsland
reko-lib = { git = "https://github.com/RekoSK/ReLib", tag = "v2.1.1", features = ["island-peer", "lens", "notification-history", "silk-progress"] }

# ReCircles
reko-lib = { git = "https://github.com/RekoSK/ReLib", tag = "v2.1.1", features = ["lens", "notification-history", "silk-progress"] }

# Pure-Rust headless usage (appearance + motion only, no GTK/Wayland system libs)
reko-lib = { git = "https://github.com/RekoSK/ReLib", tag = "v2.1.1", default-features = false }
```

To pin an immutable commit instead of a release tag, replace `tag = "v2.1.1"` with `rev = "<release-commit-sha>"`.

## Build and test

ReLib 2.1.1 requires Rust 1.88 or newer. The GTK-backed features (`wayland-blur`, `config-watch`, `island-peer`, `lens`, `notification-history`, `silk-progress` and `snake-progress`) require GTK 3 development files. The `wayland-blur` feature also requires `libwayland-client`. On Arch Linux, install `gtk3`, `wayland` and `pkgconf`.

```sh
cargo test
cargo test --all-features
cargo test --no-default-features
```

## License

ReLib is licensed under the [MIT License](LICENSE).

Copyright © 2026 Andrej "Reko" Revák.

Third-party licenses and redistribution details are in [LICENSES](LICENSES/README.md).
