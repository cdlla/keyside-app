<img src="crates/keyside/resources/icons/scalable/apps/io.github.cdlla.keyside.svg" width="96" alt="">

# Keyside

A desktop client for [PiKVM](https://pikvm.org), for Linux and macOS. It shows the remote computer's screen and sends your keyboard and mouse to it over the kvmd API, without a browser.

Free and open source, made by Codilla and Claude. If it saves you time, you can support it on [Buy Me a Coffee](https://buymeacoffee.com/codilla) ☕

## Screenshots

![The viewer showing a remote desktop, with the command bar at the top](docs/screenshots/viewer.png)

![The Keys menu open on the command bar](docs/screenshots/command-bar.png)

![The on-screen keyboard under the remote desktop](docs/screenshots/onscreen-keyboard.png)

![The Mass storage dialog listing the images on the PiKVM](docs/screenshots/device-controls.png)

The screenshots show a made-up desktop served by the test server; [`docs/screenshots/README.md`](docs/screenshots/README.md) says how to regenerate them.

## Install

**Linux.** Keyside is a Flatpak, for 64-bit Intel and AMD computers and tablets. Paste this into a terminal:

```sh
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user -y flathub org.gnome.Platform//51
curl -fLO https://github.com/cdlla/keyside-app/releases/latest/download/keyside-x86_64.flatpak
flatpak install --user -y --reinstall ./keyside-x86_64.flatpak
```

It is then among your apps as Keyside, or start it with `flatpak run io.github.cdlla.keyside`. To update it, run the last two commands again: your saved PiKVMs and settings stay. [`CHANGELOG.md`](CHANGELOG.md) says what is new. (The second command takes the GNOME runtime from Flathub, since Fedora's own can't play H.264.) To build the Flatpak yourself, see [`packaging/flatpak/README.md`](packaging/flatpak/README.md).

**macOS.** There is no downloadable app yet; build from source as below. `packaging/macos/make-app.sh` builds a self-contained, redistributable `Keyside.app` from Homebrew's libraries on an Apple silicon Mac; it runs on a Mac without Homebrew. Homebrew's build of cairo's script interpreter, which GTK links, uses the GPL library `liblzo2`, so the script rebuilds that one library from cairo's source without it, and the bundle holds no GPL code. See [`packaging/macos/README.md`](packaging/macos/README.md) for the licence and Gatekeeper notes. A Mac App Store version is being prepared.

**From source.** Install Rust and the packages for your system, then:

```sh
cargo build --release -p keyside
```

The binary is `target/release/keyside`. The build needs `glib-compile-resources` (GLib's development tools) to compile the icons into the binary.

- Fedora: `sudo dnf install gtk4-devel libadwaita-devel gstreamer1-devel gstreamer1-plugins-base-devel gstreamer1-plugins-bad-free-devel`
- Debian and Ubuntu (the packages CI installs):

  ```sh
  sudo apt-get install --no-install-recommends \
    pkg-config libglib2.0-dev-bin \
    libgtk-4-dev libadwaita-1-dev \
    libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libgstreamer-plugins-bad1.0-dev \
    gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad \
    gstreamer1.0-libav gstreamer1.0-nice
  ```

- macOS: `brew install gtk4 libadwaita gstreamer libnice-gstreamer pkgconf`

The playback plugins each stream mode needs are listed under [Stream modes](#stream-modes).

## First run

Start the app and choose **Add PiKVM…**. Fill in a name, your PiKVM's address and your user name, then choose **Add and Connect**.

The viewer shows the certificate your PiKVM presents and asks you to confirm it before pinning it; check the fingerprint against one you trust. If the system keyring has no password for that user and address yet, it asks for one; with "Remember password in the system keyring" on (the default), the password is kept there, and later starts connect with it without asking. A profile that uses two-factor authentication asks every time, with the saved password filled in.

**Edit…** and **Remove…** are on each PiKVM's row menu in the PiKVMs window. The viewer's System menu has **Edit PiKVM…** for the PiKVM it shows, and **PiKVMs…** to get back to the list. Editing a PiKVM whose viewer is open closes that viewer first; saving connects again with the new settings. Close a PiKVM's viewer before removing it.

From a terminal (replace `HOST` and `USER` with your PiKVM's address and user name):

```sh
keyside --add work --host HOST --user USER
```

This saves the profile and opens it. Open the saved profile later with:

```sh
keyside --profile work
```

Started with no arguments, the viewer opens your PiKVM if only one is saved; otherwise it shows the PiKVMs window, which also says so if the saved profiles can't be read. `keyside --list` shows the saved profiles.

## macOS keyboard

On macOS, Command maps to the remote Meta (Super) key and Option to Alt; add a profile with `--swap-cmd-ctrl` to swap Command and Control.

## Stream modes

The viewer can get the picture four ways. Pick one with `--stream <auto|direct|webrtc|mjpeg>` (saved with `--add`; with `--profile` it applies to that run only) or from the Stream section of the command bar's System menu, which also saves the choice to the profile.

- **Auto** (default): tries Direct H.264, then WebRTC H.264, then Legacy MJPEG, and stays on the first one that works.
- **Direct H.264**: H.264 over the kvmd WebSocket. Lowest overhead, no extra plugins.
- **WebRTC H.264**: the same stream the PiKVM web UI uses by default. Needs GStreamer's WebRTC plugins.
- **Legacy MJPEG**: motion JPEG, for devices without H.264. Needs GStreamer's JPEG plugins.

If a fixed choice fails twice, the window offers a "Use Auto" button.

On macOS, while the window can't be seen (it is minimised, on another desktop or behind other windows), the Direct H.264 and MJPEG streams pause, so the PiKVM has nothing to send. The connection stays up, and the picture is back as soon as the window is. WebRTC goes on, since it may be playing sound.

The viewer links the GStreamer WebRTC and SDP libraries (`libgstwebrtc-1.0` from gst-plugins-bad, `libgstsdp-1.0` from gst-plugins-base), so they are needed to build and run it in every mode; Homebrew's `gstreamer` includes them, on Fedora they come with `gstreamer1-plugins-bad-free-devel` and `gstreamer1-plugins-base-devel`. Beyond those, Direct H.264 needs only the core GStreamer set; the other modes need these plugins:

- macOS: `brew install libnice-gstreamer` (WebRTC).
- Fedora: `gstreamer1-plugins-good`, `gstreamer1-plugins-bad-free` and `libnice-gstreamer1`.

WebRTC uses the STUN server the PiKVM announces, except when the PiKVM's address is on the local network or a VPN (a private, CGNAT `100.64.0.0/10`, link-local or loopback IP address, an IPv6 unique-local address, or a `.local` name): there the direct addresses suffice and skipping STUN avoids a slow start. Contacting a STUN server reveals your public IP address to it, as the PiKVM web UI does. Media is protected by DTLS-SRTP, with the fingerprint taken from the offer received over the pinned connection.

## Sound and microphone

Sound works in WebRTC mode only, on devices that serve audio (a PiKVM V4, or a V3 with audio enabled). Turn it on with System → Stream → Play sound (WebRTC). The choice is saved per profile and is off by default. While it is on, the speaker button on the bar mutes and unmutes without restarting the stream. Direct H.264, MJPEG and Auto's other fallbacks play no sound.

The microphone sends your voice to the remote machine. The microphone button on the bar appears only on devices with the USB audio gadget (`otg.devices.audio.enabled: true` in the PiKVM's `/etc/kvmd/override.yaml`; see https://docs.pikvm.org/audio/) and shows while the WebRTC stream is live. It is off at the start of every session, so click it each time. On macOS the first click asks the system for permission; if you deny it, the viewer says how to turn it on in System Settings. The Flatpak uses the PulseAudio socket (PipeWire serves it).

## Touch

On a touchscreen:

| Do this | To |
|---|---|
| Tap | Left-click |
| Tap twice | Double-click |
| Drag one finger | Drag with the left button held |
| Hold one finger still for half a second | Right-click |
| Slide two fingers | Scroll |
| Pinch two fingers | Zoom your view, up to five times; the remote screen doesn't change |
| Slide two fingers while zoomed in | Move around the zoomed view (pinch back out to scroll again) |

**Touchpad mode.** For small targets, press the touchpad button on the [command bar](#command-bar). The whole screen then works like a laptop's touchpad: your finger moves the remote pointer from wherever it is, and a tap clicks there. Press the button again to go back. The choice is saved per profile.

| Do this | To |
|---|---|
| Slide one finger | Move the pointer: slowly for precision, fast to cross the screen |
| Tap | Left-click where the pointer is |
| Tap twice | Double-click |
| Tap, then slide straight away | Drag |
| Tap with two fingers | Right-click |
| Slide two fingers | Scroll |
| Pinch two fingers | Zoom your view, which then follows the pointer |

The PiKVM doesn't report where the remote pointer is. If something else has moved it, such as another viewer, it jumps back to where this one left it when you next slide your finger.

Three or more fingers are left to your desktop.

**On-screen keyboard.** To type without a hardware keyboard, press the keyboard button on the [command bar](#command-bar); in full screen, tap the small keyboard tab at the bar's edge. (On any machine, with a mouse too: Keys → On-screen keyboard.) The picture makes room for it, so you always see what you type. The key in its top right corner hides it.

| Do this | To |
|---|---|
| Hold a key | Repeat it |
| Tap Shift, Ctrl or Alt | Use it with the next key or click; several add up, as in Ctrl, Alt, Del |
| Tap one of them twice | Lock it, until you tap it again |
| Hold one with another finger | Use it like on a real keyboard |
| Tap Win | Open the Start menu. Hold it for half a second to use it with the next key |

The keys are labelled like a US keyboard's. What each one types is up to the remote machine's layout. For longer text, Text → Type text… is quicker.

## Command bar

A grey bar like the PiKVM web UI's holds the viewer's controls: the profile name, the stream kind with a status dot, the System, Keys and Text menus, the Power, Drive and GPIO menus (see [Device controls](#device-controls)), full screen and disconnect. With a touchscreen there are buttons for the [on-screen keyboard and touchpad mode](#touch) too.

- **System:** the stream choice, Device settings…, Reset video stream, Save screenshot…, Bar position, Reconnect, Trust new certificate…, and Quit.
- **Keys:** built-in combinations (Ctrl+Alt+Del, Ctrl+Alt+Backspace, Alt+Tab, Alt+F4, Super, Print Screen, Ctrl+Alt+F1…F12), your saved combinations and macros, and:
  - **On-screen keyboard** shows or hides the [keyboard for touchscreens](#touch).
  - **Send combination…** captures one combination from your keyboard and sends it, optionally saving it under a name. This is also how to send a combination your own system would otherwise intercept.
  - **Record macro…** records key presses with their timing (up to 5 minutes or 2,000 events). Choosing a saved macro plays it; the bar shows "Playing <name>… Stop", and any key press or click also stops it.
  - Esc pressed on its own cancels Send combination… and stops recording in Record macro… (you can still save what was recorded), so a lone Esc can't be sent or recorded this way. Esc pressed while another key is held is captured like any other key.
  - **Manage…** renames and deletes saved combinations and macros.
- **Text:**
  - **Paste clipboard** types your clipboard's text on the remote machine.
  - **Type text…** opens a box to write text, then types it.
  - **Keyboard layout** types in the remote machine's layout, saved per profile; PiKVM default is kvmd's configured keymap.

  Typing uses the PiKVM's own typer (`/api/hid/print`) with the keyboard layout chosen under Text → Keyboard layout (by default the one set on the PiKVM server), not your local one. Characters that layout can't type are skipped. Text over 1,024 characters is confirmed first, and text over 256 KiB (of UTF-8) isn't typed at all. The bar shows "Typing…" until the PiKVM accepts the text; with long text the remote machine may still be typing after that. If typing fails, the error shows in the bar for 5 seconds.

**Bar position:** top (default), bottom, left or right, from System → Bar position. On the left and right the menus show as icons.

**Full screen:** the bar hides. Rest the pointer on the bar's edge of the screen for a moment to show it; it hides again a second after the pointer leaves. Pin it with the pin button to keep it shown. On a touchscreen, tap the small plain tab at the bar's edge to show the bar, and tap outside it to hide it.

While the pointer is on the bar or one of its menus or dialogs is open, held keys and buttons are released on the remote machine, and the mouse isn't forwarded. Mouse movement and scrolling are forwarded only while the viewer is the active window.

**Storage:** the bar position, the pin, touchpad mode, saved combinations (`[[profile.shortcut]]`) and macros (`[[profile.macro]]`) are kept per profile in `profiles.toml`, in `keyside` under your user config directory (for example `~/.config/keyside/profiles.toml` on Linux), or in `$KEYSIDE_CONFIG_DIR` if that is set.

## Device controls

The Power, Drive and GPIO menus come after Text on the bar, in the PiKVM web UI's order. Each one is hidden when the PiKVM doesn't have the feature: no ATX board (or ATX disabled), no mass storage drive, or no GPIO view configured. A kvmd-compatible device that reports none of them shows none of these menus. While the connection to the PiKVM is down they stay on the bar, greyed out, with "Not connected" as their tooltip.

- **Power:** the power and HDD LEDs, then Power on… (only while the power LED is off), Power off… (only while it is on), Force off (long press)… and Reset…. All four ask first: if the power LED isn't wired to the PiKVM, it reads as off, and Power on then presses the power button of a machine that may be running. The actions are unavailable while the PiKVM's ATX is busy or an action from the viewer hasn't finished.
- **Drive:** the drive's status, Connect to remote machine, Disconnect from remote machine… (it asks first only for a connected read-write flash drive), Mass storage…, which opens a dialog to:
  - choose the drive's image (or None), its mode (CD-ROM or Flash) and Read-write, and connect it. These can only change while the drive is disconnected;
  - see the images on the PiKVM and remove one (asked first);
  - upload an image with Upload image….

  Then **Reset drive…** disconnects the drive from the remote machine and resets the PiKVM's mass storage; it asks first. It is greyed out while the drive is busy or an upload is running.

  Drive is greyed out with "Storage not found" when the PiKVM's mass storage has no storage.
- **GPIO:** the PiKVM's own GPIO view: the labels, LEDs, switches and buttons it lists, in its table layout. A switch shows the state the PiKVM reports, not your click: it changes once the PiKVM says it has. Items the PiKVM marks for confirmation ask "Are you sure you want to perform this action?" first, and items it marks to hide close the menu after the click. A control is greyed out while its channel is busy or offline.
- **System → Reset video stream:** restarts the PiKVM's video streamer, for a black or frozen picture; video drops for a few seconds for every client. The viewer restarts its own stream in the same mode after 3 seconds, if it was showing one. A failure shows in the bar for 5 seconds.
- **System → Device settings…:** the PiKVM's video stream (JPEG quality, frame rate limit, resolution, H.264 bitrate and keyframe interval; changing these restarts the stream) and its keyboard and mouse (mouse mode, mouse jiggler, keyboard output, whether they are connected to the remote machine, and a reset). Only the settings the PiKVM supports are shown. These settings live on the PiKVM, not in the viewer's profile: they apply to every client, including the web UI. When the PiKVM mouse is in relative mode, a banner says so and, where the PiKVM can switch, offers "Use absolute".
- **System → Save screenshot…:** saves the PiKVM's current frame as a JPEG. The file dialog opens in your Pictures folder (`~/Pictures` on macOS; the XDG Pictures folder, or your home folder without one, elsewhere) with a name like `<profile>-2026-12-09-140322.jpg`.

**Uploads:** the image streams from disk, so even a large ISO isn't read into memory. The file name becomes the image name on the PiKVM; the upload is refused before it starts if that name can't be used, an image with that name is already there, the PiKVM hasn't enough free space, the drive is connected, or another upload is running. Progress shows in the Mass storage dialog and on the bar ("Uploading <name>… <n>%"). Cancel in the dialog cancels it, and so does Stop on the bar while the bar shows the upload; the viewer then asks the PiKVM to remove the partial image. Closing the window during an upload asks first: "Keep uploading" or "Cancel upload and close".

Keyside is young. If something doesn't work, please [open an issue](https://github.com/cdlla/keyside-app/issues).

Keyside is an independent project, not affiliated with or endorsed by PiKVM. PiKVM is a trademark of PiKVM LTD.

Contributing: see `CONTRIBUTING.md`.

Support development: [buymeacoffee.com/codilla](https://buymeacoffee.com/codilla).

Licensed under either of MIT or Apache-2.0, at your option (see `LICENSE-MIT` and `LICENSE-APACHE`).
