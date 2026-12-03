# Ruby Remote

Control a PC, or let someone control yours, over your local network. Each PC has a 10-digit number:
type the other one's number, they accept, and you see their screen. The connection is encrypted, and
nothing goes through the Internet.

![Ruby Remote](assets/screenshot.png)

| | Control another PC | Be controlled |
|---|---|---|
| Windows 10 / 11 | Yes | Yes |
| Linux: Hyprland, Sway and other wlroots desktops | Yes | Yes |
| Linux: KDE, GNOME, X11 | Untested | Not yet |

## Download

Get the latest version from the [releases page](https://github.com/yukariuni/Ruby-Remote/releases):

- **Windows:** `RubyRemote-Setup.exe`. It is not signed, so Windows may show a warning.
- **Linux:** `RubyRemote-x86_64.AppImage`. Make it executable (`chmod +x`) and run it. It needs `ffmpeg`,
  and `xkbcli` to be controlled.

If a firewall blocks the connection, allow port 47815 (TCP and UDP). Press F11 for full screen.

## Build

Install [Rust](https://rustup.rs), then clone the project:

```sh
git clone https://github.com/yukariuni/Ruby-Remote
cd Ruby-Remote
```

### Windows

1. Install the [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)
   with "Desktop development with C++".
2. Install [NASM](https://www.nasm.us) and add it to `PATH`. It is optional, but the video is much slower without it.
3. Build the program, `target\release\ruby-remote.exe`:

   ```sh
   cargo build --release
   ```

4. For the installer, install [Inno Setup 6](https://jrsoftware.org/isinfo.php) and run:

   ```sh
   iscc packaging\windows.iss
   ```

### Linux

1. Install a C compiler (`gcc`), then build the program, `target/release/ruby-remote`:

   ```sh
   cargo build --release
   ```

2. For the AppImage, install `desktop-file-utils`, put [appimagetool](https://github.com/AppImage/appimagetool/releases) in `PATH` and run:

   ```sh
   sh packaging/appimage.sh
   ```

The installers are written to `dist`.
