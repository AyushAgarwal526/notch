<div align="center">

# Notch

**A small frosted-glass media player that lives at the top of your Windows 11 screen.**

[![Build](https://github.com/AyushAgarwal526/notch/actions/workflows/build.yml/badge.svg)](https://github.com/AyushAgarwal526/notch/actions/workflows/build.yml)
[![Release](https://img.shields.io/github/v/release/AyushAgarwal526/notch)](https://github.com/AyushAgarwal526/notch/releases/latest)
[![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue)](LICENSE)

<img src="docs/demo.webp" width="760" alt="A song starts and a small notch drops from the top of the screen. The pointer moves onto it and it opens into a player, the music is paused, and the notch slips away again.">

### [Download for Windows 11](https://github.com/AyushAgarwal526/notch/releases/latest)

Less than 1 MB, and nothing to install.

</div>

## Why

Changing a song should not mean looking for the right window or tab. Notch shows what is playing when a
song starts, opens when you point at it, and otherwise keeps to a faint tab that is easy to forget.

## What you can do

| Do this | And this happens |
| --- | --- |
| Point at the notch | The player opens |
| Click the cover | You go to the app or, in browsers like Brave, to the exact tab that is playing |
| Scroll on it | The volume changes |
| Press a volume key | The level shows in the notch |
| Click the small app icon | The slider changes only that app's volume |
| Click the speaker icon | You pick speakers or headphones |
| Click another player's icon | You control that one instead |
| Right-click | The settings open |

It also has a seek bar, shuffle and repeat, takes its colours from the cover, and moves its bars to the
sound that is really playing.

It works with **Spotify**, **YouTube and other sites**, **mpv**, and most apps that show up in Windows'
own media controls. VLC 3 does not, so Notch cannot see it.

## Get started

1. [Download the zip](https://github.com/AyushAgarwal526/notch/releases/latest) and unpack it to a folder
   where it can stay.
2. Start `notch.exe` and play something.
3. Right-click the notch and turn on **Start with Windows** if you want to keep it.

> [!NOTE]
> Notch is not signed yet, so Windows may warn you the first time. Choose **More info**, then **Run
> anyway**. You can also [check your download](#check-your-download) or
> [build it yourself](#build-it-yourself).

## Settings

<img src="docs/menu.png" width="400" align="right" alt="The settings: output, show notch, pin at medium size, draggable, volume keys in notch, app volume only, battery saver, start with Windows, quit.">

- **Pin at medium size** keeps the small notch in view instead of letting it shrink.
- **Draggable** lets you move it along the top edge. It snaps back to the middle.
- **Volume keys in notch** replaces Windows' own volume pop-up.
- **App volume only** makes the slider change just the app that is playing.
- **Battery saver** stops the bars and colours from moving when you are unplugged.

The same settings open from its icon near the clock. If you cannot see that icon, look behind the
taskbar's **^** arrow.

<br clear="right">

## Light enough to forget

Notch is made to run all day. Measured on a laptop with a Ryzen 7 5800HS:

| | Processor (one core) | Memory |
| --- | --- | --- |
| Resting | 0.02% | 6 MB, up to about 17 MB after use |
| Small, music playing | about 1% | about 10 MB |
| Open, music playing | about 2% | about 14 MB |
| Small, music playing, on battery | under 0.1% | about 10 MB |

Windows itself draws the glass, colours and bars on the graphics chip, which takes it roughly another 6%
of one core while they move. When the notch is only a tab, behind a full-screen app, or the display is
off, nothing moves and nothing is drawn.

## Private by design

Notch never connects to the internet and collects nothing. To move the bars, it listens to the sound your
computer plays, not to the microphone. It turns that sound into eight bar heights and keeps none of it.

## Questions

<details>
<summary><b>How do I remove it?</b></summary>

Turn off **Start with Windows**, choose **Quit**, and delete the folder. Its settings are in the registry
under `HKEY_CURRENT_USER\Software\Notch`.
</details>

<details>
<summary><b>It disappeared. Where is it?</b></summary>

It hides behind full-screen apps and comes back afterwards. If you turned off **Show notch**, turn it on
again from the icon near the clock, or start `notch.exe` once more.
</details>

<details>
<summary><b>Does it work with several screens?</b></summary>

It stays on the main one for now.
</details>

<details>
<summary><b>Can I use it without a mouse?</b></summary>

The settings work with the keyboard and with screen readers. The player does not yet.
</details>

<details>
<summary><b>Changing the sound output stopped working. Why?</b></summary>

Windows has no official way for apps to do that. Notch uses the same unofficial one as other volume
tools, and a Windows update could break it. Please [open an
issue](https://github.com/AyushAgarwal526/notch/issues).
</details>

## Check your download

GitHub builds every release from the code in this repository. With the [GitHub CLI](https://cli.github.com)
you can check that a download is one of them:

    gh attestation verify Notch-1.0.1-windows-x64.zip --repo AyushAgarwal526/notch

## Build it yourself

Install [rustup](https://rustup.rs), then run this in the project's folder:

    powershell -ExecutionPolicy Bypass -File install.ps1

It builds Notch, puts it in `%LOCALAPPDATA%\Programs\Notch` and starts it. Run it again to update. You do
not need Visual Studio.

<details>
<summary><b>How it is made</b></summary>

Notch is written in Rust directly on Windows' own APIs, without a browser or a UI framework.

| File | What it does |
| --- | --- |
| `src/main.rs` | The window, input, animation, and the one loop that drives everything |
| `src/media.rs` | Reads and controls the app that is playing |
| `src/audio.rs` | Volume, sound outputs and the live bars |
| `src/glass.rs` | Everything that moves, on the graphics chip |
| `src/render.rs` | Layout, text and icons |
| `src/panel.rs` | The settings |
| `src/apps.rs` | Finds the window and browser tab that is playing |

    cargo test                           # the tests
    cargo test preview -- --ignored      # draws the main states to target/preview.bmp
    cargo test make_icon -- --ignored    # makes the icon again after a change in src/icon.rs
    powershell -File release.ps1         # builds the zip of a release

To publish a release, change the version in `Cargo.toml`, make the icon again, describe the changes in
`CHANGELOG.md`, and push a tag like `v1.2.3`.
</details>

## Contributing

Bug reports and ideas are welcome in the [issues](https://github.com/AyushAgarwal526/notch/issues). For a
bug, please add your Windows version and the app that was playing.

## Licence

[MIT](LICENSE). The code of others that Notch contains is listed in [THIRD-PARTY.txt](THIRD-PARTY.txt).

Notch is not affiliated with Spotify, YouTube or Microsoft. Their names and logos belong to them. The song
and cover in the pictures are made up.
