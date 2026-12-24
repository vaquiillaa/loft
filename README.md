# Loft

**Alt+Tab, but your real windows lift off the desktop.**

![Loft with nine windows open](docs/loft.png)

Press **Alt+Q** and every open window floats up in 3D, live. Type to find one, press Enter and it flies back to its place, focused. If the window you want is not open yet, type the name of the app and Loft launches it.

| | |
|---|---|
| ![Windows lifting off](docs/lift.png) | ![Searching](docs/search.png) |

## Why it is nice to use

- **Live previews.** Videos keep playing. Minimised windows show their last picture, not just an icon.
- **Several monitors.** Loft opens on the one your mouse is on and brings the windows of all of them.
- **Small when idle.** About 2.6 MB of private memory while hidden. The graphics run in a second process that leaves 10 seconds after you close Loft.
- **Private.** Loft never writes your screen to disk and never uses the network. Windows are only captured while Loft is open.

## Controls

| Key | Action |
|---|---|
| Alt+Q | Open or close (Alt+W if Alt+Q is taken) |
| Type | Find a window or an app |
| Arrows, Tab | Move the selection |
| Enter, click | Go there |
| Middle click, Delete, × | Close that window |
| Esc | Clear the search, then go back |

Right-click the tray icon to start Loft with Windows or to quit.

## Install

Download `Loft.exe` from [Releases](../../releases) and run it. There is no installer.

The file is not code-signed, so Windows SmartScreen will warn you the first time. If you would rather not trust it, build it yourself.

## Build

You need [Rust](https://rustup.rs) and the Visual Studio C++ Build Tools.

```
cargo build --release
```

`loft --demo <folder>` renders the interface with made-up windows, which is where the pictures above come from.

## Status

Early version. Built and tested on one Windows 11 laptop, alone and with a second monitor of another size and scale. If something breaks on your PC, please open an issue with your Windows version and graphics card.

## How it works

Rust and Direct3D 11, with no engine or UI framework. Windows.Graphics.Capture supplies the live pictures, and DWM thumbnails cover minimised windows. The scene is one HLSL file: [`src/scene.hlsl`](src/scene.hlsl).

## License

[MIT](LICENSE)

Set in a small cut of Familjen Grotesk, carried inside the app under the [SIL Open Font License](fonts/OFL.txt).
