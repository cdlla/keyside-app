# Privacy

PiKVM Desktop Viewer is published by Codilla.

- **No data collection.** The app collects no data. It has no analytics, no telemetry, no tracking and no
  advertising, and it contains no third-party analytics code.
- **Only your PiKVM.** The app connects only to the PiKVM devices you add, with one exception for WebRTC video:
  when your PiKVM announces a STUN server (often a public, third-party one, configured on the PiKVM) and its
  address isn't a local, private or VPN (`100.64.0.0/10`) IP address or a `.local` name, the app contacts that server to set up the
  connection. As with the PiKVM's own web interface, the STUN server then sees your public IP address. Nothing
  else is contacted.
- **Stored on your Mac.** Your device profiles (name, address and settings) stay on your Mac. Passwords are kept in
  the macOS keychain, or in the system keyring on other systems, and are never written to the profile files.
- **Microphone.** The microphone is used only when you turn it on, and its audio goes only to your PiKVM.
- **Screenshots and uploads.** A screenshot is saved only where you choose, and an image you upload goes only to
  your PiKVM.
- **Codilla receives nothing.** No data is sent to Codilla.

Questions: please open an issue at <https://github.com/cdlla/pikvm-desktop-viewer/issues>.
