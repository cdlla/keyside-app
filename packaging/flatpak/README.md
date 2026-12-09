# Flatpak packaging

Manifest: `io.github.cdlla.pikvm_desktop_viewer.yml`. It builds against the GNOME 49 runtime, with the Rust SDK extension, and builds libnice itself (the runtime lacks `nicesrc` and `nicesink`, which WebRTC needs).

## Prerequisites

Install these yourself; nothing here installs them:

- `flatpak` and `flatpak-builder`
- the GNOME 49 platform and SDK, and the Rust extension:
  `flatpak install flathub org.gnome.Platform//49 org.gnome.Sdk//49 org.freedesktop.Sdk.Extension.rust-stable//25.08`
- Python 3 with `aiohttp` and `tomlkit`, for the cargo sources generator

## Build and run

From the repository root:

```sh
./packaging/flatpak/update-cargo-sources.sh
flatpak-builder --user --install --force-clean packaging/flatpak/build-dir packaging/flatpak/io.github.cdlla.pikvm_desktop_viewer.yml
flatpak run io.github.cdlla.pikvm_desktop_viewer --add work --host HOST --user USER
flatpak run io.github.cdlla.pikvm_desktop_viewer
```

`update-cargo-sources.sh` downloads `flatpak-cargo-generator.py` at a pinned commit and writes `cargo-sources.json` from `Cargo.lock`. That file is generated and gitignored; regenerate it whenever `Cargo.lock` changes.

Inside the sandbox the profiles live in the Flatpak's own config directory, so add them in the app, or with `flatpak run ... --add` as above.

## Permissions

The manifest grants `--socket=pulseaudio` for sound and the microphone. PipeWire serves that socket through pipewire-pulse, and there is no audio-capture portal to use instead. The microphone opens only after a click on the bar's microphone button, and is off at the start of every session.

## Notes

- H.264 decoding: the runtime decodes H.264 through the `openh264` extension (downloaded from Cisco at install time) or the `ffmpeg-full` extension. The viewer falls back from `avdec_h264` to `openh264dec`. Which one your runtime provides is not confirmed.
- Bumping the runtime: change `runtime-version`, then install the `rust-stable` extension branch of the freedesktop SDK release that GNOME version is based on (GNOME 49 uses freedesktop-sdk 25.08, so `//25.08`; the extension is branched by freedesktop SDK release, not GNOME version). Rebuild and check that libnice is still needed.
- The libnice `sha256` was computed locally; verify it against upstream before submitting to Flathub.
