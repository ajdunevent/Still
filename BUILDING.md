# Building Still

## Flatpak

```
./build-aux/dev.sh
```

The script asks which architectures to build, whether to write a `.flatpak` bundle to `dist/`, install it for the current user, or both, and which Cargo profile to use. Builds are incremental: crates and compiled output are cached in `.flatpak/`.

Requirements: `flatpak`, `org.flatpak.Builder` (or `flatpak-builder`), and the Flathub remote. The first run installs the GNOME 51 SDK with the `rust-stable` and `llvm22` extensions.

## Cargo

```
cargo build --release
target/release/still
```

Requirements:

- GTK 4.14 or later, libadwaita 1.5 or later, and WebKitGTK 6.0
- GStreamer 1.22 or later with the base, good, and bad plugins, and decoders for Vorbis, AAC, and H.264
- A Secret Service provider, such as GNOME Keyring
- CMake and Clang, for the BoringSSL build in `wreq`

## Layout

- `crates/still-rest`: the Calm API client
- `crates/still-core`: playback, downloads, and media controls, without GTK
- `crates/still-service`: plays audio in its own process, so the window can close
- `crates/still-app`: the GTK app, which also plays video
- `build-aux`: the Flatpak manifest and `dev.sh`
- `data`: the desktop file, metainfo, D-Bus services, and screenshots
