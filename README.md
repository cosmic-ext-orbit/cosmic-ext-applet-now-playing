# cosmic-ext-applet-now-playing

A small COSMIC panel applet that shows what is currently playing via MPRIS.

It displays:
- Current track title and artist in the panel
- A popup with album art and media controls
- Configurable Previous, Play/Pause, and Next controls in the panel
- Album-color inspired panel button styling
- Compact controls on vertical panels, with track details in the popup
- Optional automatic switching to a player when it starts or resumes playback
- Independently configurable 10-second seek backward and seek forward controls in the panel

Open the popup and select Settings to configure panel controls, automatic player switching,
and album colors. Automatic switching and both seek controls are disabled by default;
existing settings are preserved when upgrading. Seeking requires support from the selected MPRIS player.

With automatic switching enabled, the most recent player to start or resume playback is
selected. Manual selection stays in effect until another player starts or resumes.
Pausing the selected player does not switch away from it.

Local and HTTP(S) JPEG, PNG, and WebP covers are processed in the background and cached
for the current applet session. Local SVG covers are also supported. Failed loads are
retried after a cooldown; unavailable artwork uses the standard media icon.

![screenshot of the applet](./res/screenshot-1.png)
![screenshot of the applet 2](./res/screenshot-2.png)

## Build

```bash
just build-release
```

## Run (Local)

```bash
just run
```

## Install (System-Wide)

Build and install using the provided `just` recipes:

```bash
just build-release
sudo just install
```

To rebuild and reinstall after code changes:

```bash
just build-release && sudo just install
```

For a fully clean rebuild:

```bash
just clean && just build-release && sudo just install
```

Then add the applet from COSMIC panel settings.

## Compatibility and Flatpak

Version 0.2.3 retains the COSMIC Epoch 1.11.0 dependency baseline from v0.2.2.
Building requires Rust 1.93 or newer and the native development dependencies used by libcosmic.

The Flatpak manifest retains Freedesktop 26.08 and the existing application ID and permissions.
Install the Freedesktop 26.08 SDK and its `org.freedesktop.Sdk.Extension.rust-stable` extension,
then build with:

```bash
just flatpak-build
```

## Changelog

See [CHANGELOG.md](./CHANGELOG.md) for release notes.

## Feedback

Feedback is very welcome.

If you report an issue, please include:
- COSMIC version
- Distro and kernel
- Player app used
- Steps to reproduce
- Expected vs actual behavior

## License

This project is licensed under the [GPL-3.0-only license](./LICENSE)
