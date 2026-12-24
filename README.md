# Notch

A small media notch for Windows 11, at the top centre of the main screen. It controls whatever app
Windows is currently playing media from: play/pause, next, previous, seek, volume, mute, and live
audio bars. Written in Rust on plain Win32, with no browser. Windows' compositor draws everything that
moves on the graphics chip; text and icons are drawn on the CPU, only when they change.

- A tiny, faint tab most of the time. When a song starts, the cover and live bars show for 10 seconds.
  Point at it for the full player, or, with nothing playing, for shortcuts and the volume.
- Shuffle and repeat appear for apps that have them, such as Spotify. Click the cover to go to the app,
  or in a browser to the tab that is playing. VLC 3 does not report to Windows, so it does not show.
- The background is frosted glass. While music plays, the cover's colours drift through it, and the
  outline swings like a drop when it opens and closes. It is solid black if Transparency effects are
  off in Windows, and moves without animation if Animation effects are off.
- It hides behind full-screen apps and stops drawing when the display is off.
- Scroll on it to change the volume. The app icon next to the volume slider switches the slider to
  that app's own volume. The volume keys show the level in the notch instead of in Windows' pop-up.
- The speaker or headphones icon lists the sound outputs, to switch between them.
- On battery the bars and the colour stand still, which saves nearly all of the work.
- With several players open, their icons switch between them. Long titles glide while you point at them.
- Right-click it, or its icon near the clock, for a small panel of settings. The arrow keys, Enter and
  Escape work there too, and with a screen reader it is a standard Windows menu. You can hide the notch, pin it at the medium size, let it
  be dragged along the top edge, and more. If the icon is missing, look behind the taskbar's ^ arrow.

## Install or update

    powershell -ExecutionPolicy Bypass -File install.ps1

This needs [rustup](https://rustup.rs); the right toolchain is chosen by `rust-toolchain.toml`.

## Uninstall

Right-click the notch, untick "Start with Windows", choose "Quit", then delete
`%LOCALAPPDATA%\Programs\Notch` and the registry key `HKEY_CURRENT_USER\Software\Notch`.

## Develop

    cargo test
    cargo test preview -- --ignored    # draws every state to target/preview.bmp
    cargo test make_icon -- --ignored  # makes the icon again after a change in src/icon.rs
