# Notch

A small frosted-glass media notch for Windows 11. It sits at the top of the screen, shows what is
playing and gets out of the way.

![The open notch: cover, title, live audio bars, seek line, controls and volume](docs/player.png)

**[Download the latest release](../../releases/latest)** (under 1 MB, nothing to install)

## What it does

- **Controls whatever is playing:** Spotify, YouTube and other sites in your browser, mpv, and any
  other app that uses Windows' media controls. Play, pause, skip, seek, shuffle and repeat.
- **Stays out of the way.** When a song starts, the cover and live audio bars show for 10 seconds.
  Then it shrinks to a faint tab. Point at it to open the player.
- **Goes to the right place.** Click the cover to jump to the app, or in browsers like Brave to
  the exact tab that is playing.
- **Handles the volume.** Scroll on it, use the slider, or set the volume of just the playing app.
  The volume keys show the level in the notch.
- **Switches** between several open players, and between speakers and headphones.
- **Takes its colours from the cover.** They drift through the glass while music plays.

| While a song starts | Settings, on right-click |
| --- | --- |
| ![The small notch with cover and bars](docs/small.png) | ![The settings panel](docs/menu.png) |

## Install

1. Download the zip from the [latest release](../../releases/latest) and unpack it to a folder where
   it can stay.
2. Start `notch.exe`.
3. Right-click the notch and turn on **Start with Windows** if you like.

The program is not signed, so Windows may warn you the first time. Choose **More info**, then **Run
anyway**, or build it yourself as described below.

It needs Windows 11. Its icon near the clock may be hidden behind the taskbar's **^** arrow.

**To remove it,** turn off **Start with Windows**, choose **Quit**, and delete the folder. Its settings
are in the registry under `HKEY_CURRENT_USER\Software\Notch`.

## Easy on your computer

It was built to run all day without being noticed. Measured on a laptop with a Ryzen 7 5800HS:

| | Processor, one core | Memory (private) |
| --- | --- | --- |
| Resting | 0.02% | 6 MB, up to about 17 MB after use |
| Small notch, playing | about 1% | about 10 MB |
| Open, playing | about 2% | about 14 MB |
| Small notch, playing, on battery | less than 0.1% | about 10 MB |

Windows' own compositor draws the glass, the colours and the bars on the graphics chip. It adds
roughly 6% of one core while they move. Everything stops while the notch is a tab, behind a
full-screen app, or the display is off.

## Privacy

Notch makes no network connections and collects nothing. To draw the bars it listens to the sound your
computer plays, never to the microphone. That sound is turned into eight bar heights and not kept.

## Good to know

- VLC 3 does not report to Windows, so Notch cannot see it.
- To move the notch, turn on **Draggable** and drag it along the top edge. It snaps to the middle.
- While **Volume keys in notch** is on, Windows' own volume pop-up does not appear.
- Windows has no official way for apps to change the sound output. Notch uses the same unofficial one
  as other volume tools, so a Windows update could break that part.
- The notch itself cannot be used with the keyboard or a screen reader. The settings can.

## Build it yourself

Install [rustup](https://rustup.rs), then run:

    powershell -ExecutionPolicy Bypass -File install.ps1

This builds Notch, installs it to `%LOCALAPPDATA%\Programs\Notch` and starts it. Run it again to
update. Neither Visual Studio nor MinGW is needed; `rust-toolchain.toml` picks the right toolchain.

    cargo test                           # the tests
    cargo test preview -- --ignored      # draws the main states to target/preview.bmp
    cargo test make_icon -- --ignored    # makes the icon again after a change in src/icon.rs
    powershell -File release.ps1         # builds the zip for a release

It is written in Rust on plain Windows APIs, without a browser or a UI framework:

| File | What it does |
| --- | --- |
| `src/main.rs` | the window, input, animation and the one loop that drives everything |
| `src/media.rs` | reads and controls the playing app |
| `src/audio.rs` | volume, sound outputs and the live bars |
| `src/glass.rs` | everything that moves, on the graphics chip |
| `src/render.rs` | layout, text and icons |
| `src/panel.rs` | the settings panel |
| `src/apps.rs` | finds the window and browser tab that is playing |

## Notes

Notch is not affiliated with Spotify, YouTube or Microsoft; their names and logos belong to them. The
song and cover in the pictures are made up. Licences of the code it contains are in
[THIRD-PARTY.txt](THIRD-PARTY.txt).
