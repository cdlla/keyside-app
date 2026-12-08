# pikvm-viewer

A native desktop viewer for PiKVM devices. It shows the H.264 video stream and sends keyboard and mouse input over the kvmd WebSocket API, without a browser.

On macOS, Command maps to the remote Meta (Super) key and Option to Alt; add a profile with `--swap-cmd-ctrl` to swap Command and Control.

## Stream modes

The viewer can get the picture four ways. Pick one with `--stream <auto|direct|webrtc|mjpeg>` (saved with `--add`; with `--profile` it applies to that run only) or from the Stream section of the command bar's System menu, which also saves the choice to the profile.

- **Auto** (default): tries Direct H.264, then WebRTC H.264, then Legacy MJPEG, and stays on the first one that works.
- **Direct H.264**: H.264 over the kvmd WebSocket. Lowest overhead, no extra plugins.
- **WebRTC H.264**: the same stream the PiKVM web UI uses by default. Needs GStreamer's WebRTC plugins.
- **Legacy MJPEG**: motion JPEG, for devices without H.264. Needs GStreamer's JPEG plugins.

If a fixed choice fails twice, the window offers a "Use Auto" button.

The viewer links the GStreamer WebRTC and SDP libraries (`libgstwebrtc-1.0` from gst-plugins-bad, `libgstsdp-1.0` from gst-plugins-base), so they are needed to build and run it in every mode; Homebrew's `gstreamer` includes them, on Fedora they come with `gstreamer1-plugins-bad-free-devel` and `gstreamer1-plugins-base-devel`. Beyond those, Direct H.264 needs only the core GStreamer set; the other modes need these plugins:

- macOS: `brew install libnice-gstreamer` (WebRTC).
- Fedora: `gstreamer1-plugins-good`, `gstreamer1-plugins-bad-free` and `libnice-gstreamer1`.

WebRTC uses the STUN server the PiKVM announces, except when the PiKVM's address is on the local network or a VPN (a private, CGNAT `100.64.0.0/10`, link-local or loopback IP address, an IPv6 unique-local address, or a `.local` name): there the direct addresses suffice and skipping STUN avoids a slow start. Contacting a STUN server reveals your public IP address to it, as the PiKVM web UI does. Media is protected by DTLS-SRTP, with the fingerprint taken from the offer received over the pinned connection.

## Command bar

A grey bar like the PiKVM web UI's holds the viewer's controls: the profile name, the stream kind with a status dot, the System, Keys and Text menus, full screen and disconnect.

- **System:** the stream choice, Bar position, Reconnect, Trust new certificate…, and Quit.
- **Keys:** built-in combinations (Ctrl+Alt+Del, Ctrl+Alt+Backspace, Alt+Tab, Alt+F4, Super, Print Screen, Ctrl+Alt+F1…F12), your saved combinations and macros, and:
  - **Send combination…** captures one combination from your keyboard and sends it, optionally saving it under a name. This is also how to send a combination your own system would otherwise intercept.
  - **Record macro…** records key presses with their timing (up to 5 minutes or 2,000 events). Choosing a saved macro plays it; the bar shows "Playing <name>… Stop", and any key press or click also stops it.
  - Esc pressed on its own cancels Send combination… and stops recording in Record macro… (you can still save what was recorded), so a lone Esc can't be sent or recorded this way. Esc pressed while another key is held is captured like any other key.
  - **Manage…** renames and deletes saved combinations and macros.
- **Text:**
  - **Paste clipboard** types your clipboard's text on the remote machine.
  - **Type text…** opens a box to write text, then types it.

  Typing uses the PiKVM's own typer (`/api/hid/print`) with the keyboard layout set on the PiKVM server, not your local one. Characters that layout can't type are skipped. Text over 1,024 characters is confirmed first, and text over 256 KiB (of UTF-8) isn't typed at all. The bar shows "Typing…" until the PiKVM accepts the text; with long text the remote machine may still be typing after that. If typing fails, the error shows in the bar for 5 seconds.

**Bar position:** top (default), bottom, left or right, from System → Bar position. On the left and right the menus show as icons.

**Full screen:** the bar hides. Rest the pointer on the bar's edge of the screen for a moment to show it; it hides again a second after the pointer leaves. Pin it with the pin button to keep it shown. On a touchscreen, tap the small tab at the bar's edge to show the bar, and tap outside it to hide it.

While the pointer is on the bar or one of its menus or dialogs is open, held keys and buttons are released on the remote machine, and the mouse isn't forwarded.

**Storage:** the bar position, the pin, saved combinations (`[[profile.shortcut]]`) and macros (`[[profile.macro]]`) are kept per profile in `profiles.toml`, in `pikvm-viewer` under your user config directory (for example `~/.config/pikvm-viewer/profiles.toml` on Linux), or in `$PIKVM_VIEWER_CONFIG_DIR` if that is set.

Status: early development.

Licensed under either of MIT or Apache-2.0, at your option (see `LICENSE-MIT` and `LICENSE-APACHE`).
