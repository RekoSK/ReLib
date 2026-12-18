# Third-party notices for ReLib

[Cargo.txt](Cargo.txt) indexes the direct and transitive Rust packages for x86-64 and AArch64 GNU/Linux. Each entry gives the version, upstream license expression, and references to the full notices below the index. The inventory includes build dependencies and optional features.

This inventory reflects the development lockfile. Applications using ReLib resolve their own dependency versions and features. When distributing ReLib or substantial portions of it, retain its [MIT copyright and permission notice](../LICENSE).

## Native libraries

ReLib’s GTK and Wayland features use system-provided libraries. GTK 3 and GDK, GLib (including GIO and GObject), and ATK use LGPL-2.1-or-later. Pango and GdkPixbuf permit LGPL-2.0-or-later. Cairo permits LGPL-2.1-only or MPL-1.1. The included LGPL version 2.1 covers these uses. The Wayland client library uses the MIT license. [GTK licensing](https://docs.gtk.org/gtk3/) · [LGPL version 2.1](LGPL-2.1.txt) · [Wayland notice](Wayland-MIT.txt)

## Preparing a release

To refresh Cargo.txt, resolve the dependencies with Cargo, then run `python3 tools/update-notices.py .` from the ReLib checkout. Review new dependencies for embedded or separately supplied notices.
