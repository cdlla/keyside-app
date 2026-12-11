# Screenshots

The README and the AppStream metainfo use `viewer.png`, `command-bar.png` and `device-controls.png`, and the README also `onscreen-keyboard.png`; the App Store listing also uses `viewer-dark.png`. `pikvms-empty.png` and `pikvms-add.png` are not used anywhere yet. To regenerate them, run this from the repository root:

```sh
cargo run -p keyside --example screenshots
```

The command opens a real viewer window for a few seconds and writes `viewer.png`, `viewer-dark.png`, `command-bar.png`, `onscreen-keyboard.png` and `device-controls.png` at 2× scale (2560×1600). It then shows the PiKVMs window over an empty scratch profile store and writes `pikvms-empty.png` and `pikvms-add.png` (the Add PiKVM dialog, filled in but never submitted) at 1280×1120. It then closes the windows and exits.

## How the shots are made

- The viewer is connected to an in-process `fake-kvmd`, which runs on a free local port. The fake serves `source/desktop.jpg` as a static MJPEG screen (`FakeOptions::mjpeg_image`, or `fake-kvmd --mjpeg-image` on the command line). It lists made-up drive images.
- The desktop picture is made up. To change it, edit `source/desktop.svg`, then render it again:

  ```sh
  rsvg-convert -w 1600 -h 900 docs/screenshots/source/desktop.svg | magick - -strip -quality 92 docs/screenshots/source/desktop.jpg
  ```

- Each shot is drawn by GTK's own renderer from the window's widgets (`gtk::WidgetPaintable` and `gsk::Renderer::render_texture`). The tool never captures the screen.
- A popover is a separate surface, so the Keys menu is drawn from its own widget and placed at the spot where GTK put it on screen.
- The Mass storage dialog is an `adw::Dialog` that draws inside the window, so it shows up in the window's own rendering.
- Every event controller in the window is switched off, so nothing reaches the device. The tool doesn't use the clipboard, audio devices or the keyring.

## From your own PiKVM

```sh
cargo run -p keyside --example screenshots -- --profile <name>
```

This uses a saved profile instead of the fake and connects the way the viewer does. The TLS pin comes from the profile and the password from the OS keyring.

- The tool never prompts. It exits with a message if the profile has no pinned certificate, uses two-factor codes, or has no password in the keyring. If that happens, open the profile in the viewer once and turn on "Remember".
- No input is sent to the device. Sound stays off.
- The profile is copied to a scratch directory, so nothing is written back.
- The host, user and password are never printed.
- The PNGs show whatever is on that machine's screen. Check them before you commit them.

Other options: `--out <dir>` (default `docs/screenshots`), `--image <jpg>` (the fake's screen) and `--scale <n>` (default 2).
