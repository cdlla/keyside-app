# Flatpak packaging

Manifest: `io.github.cdlla.keyside.yml`. It builds against the GNOME 51 runtime, with the Rust SDK extension. The runtime has every GStreamer plugin the app needs, and brings H.264 decoding: `avdec_h264`, from its `codecs-extra` extension, and the graphics chip's own decoder where its driver supports that.

## Prerequisites

Install these yourself; nothing here installs them:

- `flatpak` and `flatpak-builder`
- the GNOME 51 platform and SDK, and the Rust extension:
  `flatpak install flathub org.gnome.Platform//51 org.gnome.Sdk//51 org.freedesktop.Sdk.Extension.rust-stable//26.08`
- Python 3 with `aiohttp` and `tomlkit`, for the cargo sources generator

## Build and run

From the repository root:

```sh
./packaging/flatpak/update-cargo-sources.sh
flatpak-builder --user --install --force-clean packaging/flatpak/build-dir packaging/flatpak/io.github.cdlla.keyside.yml
flatpak run io.github.cdlla.keyside --add work --host HOST --user USER
flatpak run io.github.cdlla.keyside
```

`update-cargo-sources.sh` downloads `flatpak-cargo-generator.py` at a pinned commit and writes `cargo-sources.json` from `Cargo.lock`. That file is generated and gitignored; regenerate it whenever `Cargo.lock` changes.

Inside the sandbox the profiles live in the Flatpak's own config directory, so add them in the app, or with `flatpak run ... --add` as above.

## Permissions

The manifest grants `--socket=pulseaudio` for sound and the microphone. PipeWire serves that socket through pipewire-pulse, and there is no audio-capture portal to use instead. The microphone opens only after a click on the bar's microphone button, and is off at the start of every session.

## Notes

- Bumping the runtime: change `runtime-version`, then install the `rust-stable` extension branch of the freedesktop SDK release that GNOME version is based on (GNOME 51 uses freedesktop-sdk 26.08, so `//26.08`; the extension is branched by freedesktop SDK release, not GNOME version).
- `.github/workflows/flatpak.yml` builds a bundle for x86_64 when the app or its packaging changes, and keeps it as the run's artifact.
- A `v*` tag also publishes the bundle as a GitHub release. Its notes are that version's section of `CHANGELOG.md`, which must be there. A tag with a suffix, such as `v0.2.0-test.1`, makes a pre-release, which needs none.
