# Contributing

## Getting started

You need Rust, GTK 4, libadwaita and GStreamer, plus `glib-compile-resources` from GLib's development tools. The package lists for Fedora, Debian and Ubuntu, and macOS (Homebrew) are under "From source" in [README.md](README.md#install); they are the same ones CI installs. On Linux, `xvfb` is also needed to run the GTK checks without a display.

```sh
cargo build --workspace
```

## The gate

Before every commit, all three must pass with no warnings:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Tests

- Tests talk to `fake-kvmd`, the in-repo test server, only. Never point a test at a real PiKVM.
- A test that can't run on the current host (no loopback UDP, missing GStreamer elements, no display) prints one line to stderr and passes: `SKIPPED <test> [<need>]: <reason>`, where `<need>` is `self-udp`, `gst-elements` or `display`. A skip is not a pass; look for these lines.
- Set `PIKVM_TEST_REQUIRE` to make a skip fail instead: a comma-separated list of needs, for example `PIKVM_TEST_REQUIRE=self-udp,gst-elements,display`, or `PIKVM_TEST_REQUIRE=all`. CI uses `all` on Linux.
- The GTK checks are in `crates/pikvm-viewer/tests/gtk_widgets.rs`. They run on the main thread (the test target has its own harness), and skip when there is no display. Run them alone with `cargo test -p pikvm-viewer --test gtk_widgets`.
- On Linux without a display, run the whole suite under a virtual one: `xvfb-run -a cargo test --workspace`.

## Safety rules

- Tests never connect to a real PiKVM.
- Don't commit host names, IP addresses, user names or secrets.
- Never log passwords or tokens. Text and macro contents are logged at debug level only.
- Keys must never stick on the remote machine. Every new popover or dialog opened from the command bar goes through the bar's tracking (`ViewerWindow::track_bar_dialog`), so held keys are released while it is open.

## Layout

- `crates/kvmd-client`: the protocol client, with no GTK. Pinned TLS, HTTP, the WebSockets and the stream sources live here.
- `crates/fake-kvmd`: the test server and the test-skip helpers.
- `crates/pikvm-viewer`: the GTK application.
- `docs/superpowers/`: design specs and implementation plans.
- `packaging/`: Flatpak and macOS packaging. `data/`: desktop file and AppStream metadata.

## Icons

Draw new icons by the rules in [`crates/pikvm-viewer/resources/icons/README.md`](crates/pikvm-viewer/resources/icons/README.md). Don't add third-party icons unless their licence is compatible and recorded in that file.

## Commits

Use `type(scope): summary`, for example `fix(bar): release keys when a menu opens`.

## Licence

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

"As above" refers to the project's licence: MIT or Apache-2.0, at your option (`LICENSE-MIT`, `LICENSE-APACHE`).
