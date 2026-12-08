# pikvm-viewer

A native desktop viewer for PiKVM devices. It shows the H.264 video stream and sends keyboard and mouse input over the kvmd WebSocket API, without a browser.

On macOS, Command maps to the remote Meta (Super) key and Option to Alt; add a profile with `--swap-cmd-ctrl` to swap Command and Control.

## Stream modes

The viewer can get the picture four ways. Pick one with `--stream <auto|direct|webrtc|mjpeg>` (saved with `--add`; with `--profile` it applies to that run only) or from the window menu's Stream section, which also saves the choice to the profile.

- **Auto** (default): tries Direct H.264, then WebRTC H.264, then Legacy MJPEG, and stays on the first one that works.
- **Direct H.264**: H.264 over the kvmd WebSocket. Lowest overhead, no extra plugins.
- **WebRTC H.264**: the same stream the PiKVM web UI uses by default. Needs GStreamer's WebRTC plugins.
- **Legacy MJPEG**: motion JPEG, for devices without H.264. Needs GStreamer's JPEG plugins.

If a fixed choice fails twice, the window offers a "Use Auto" button.

The viewer links the GStreamer WebRTC and SDP libraries (`libgstwebrtc-1.0` from gst-plugins-bad, `libgstsdp-1.0` from gst-plugins-base), so they are needed to build and run it in every mode; Homebrew's `gstreamer` includes them, on Fedora they come with `gstreamer1-plugins-bad-free-devel` and `gstreamer1-plugins-base-devel`. Beyond those, Direct H.264 needs only the core GStreamer set; the other modes need these plugins:

- macOS: `brew install libnice-gstreamer` (WebRTC).
- Fedora: `gstreamer1-plugins-good`, `gstreamer1-plugins-bad-free` and `libnice-gstreamer1`.

WebRTC uses the STUN server the PiKVM announces, except when the PiKVM's address is on the local network or a VPN (a private, CGNAT `100.64.0.0/10`, link-local or loopback IP address, an IPv6 unique-local address, or a `.local` name): there the direct addresses suffice and skipping STUN avoids a slow start. Contacting a STUN server reveals your public IP address to it, as the PiKVM web UI does. Media is protected by DTLS-SRTP, with the fingerprint taken from the offer received over the pinned connection.

Status: early development.

Licensed under either of MIT or Apache-2.0, at your option (see `LICENSE-MIT` and `LICENSE-APACHE`).
