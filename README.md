# Rustglide

One keyboard and mouse for every Windows, Mac and Linux computer on your desk.
Move the pointer off the edge of one screen and it carries on onto the next
computer's screen, over an Ethernet cable or Wi-Fi.

- **One inbound port.** One computer is the *hub* and accepts connections;
  every other computer only dials out to it. A locked-down work laptop that
  can't accept incoming connections just connects out.
- **Pick the main computer.** The main computer's mouse and keyboard drive
  all the others, so its drivers (Razer Synapse and the like) and its pointer
  settings shape the feel everywhere. Any computer can be main; change it in
  *Computers*.
- **Any layout.** Every display of every computer goes on one canvas: side
  by side, stacked, or any mix of rows and columns. Edges snap together.
- **Fast.** Pointer moves ride a UDP fast path (a late packet is simply
  superseded, so Wi-Fi hiccups never pile up), clicks and keys ride TCP with
  Nagle off, and absolute positions mean a lost packet can never make the
  pointer drift. If UDP is blocked, it falls back to TCP by itself.
- **Reconnects by itself.** Computers that connect out race every address
  they know (the typed ones, the last one that worked, and any hub found by a
  LAN broadcast) and keep the fastest, so a cable plugged back in or a new
  Wi-Fi address is picked up within a second or two.
- **Encrypted.** Every link is X25519 + ChaCha20-Poly1305, keyed with the
  pairing key you share between your computers.
- **Shared clipboard:** text, images and files (folders too, up to 512 MB).
  Copy on one computer, paste on the one the pointer moved to. Big
  clipboards stream in the background at full link speed, backing off
  as soon as the link starts to queue, so the pointer stays smooth;
  received files are kept under `%LOCALAPPDATA%\Rustglide\Clipboard`
  (`~/Library/Caches/Rustglide/Clipboard` on a Mac,
  `~/.cache/rustglide/Clipboard` on Linux), the last few only.
- Ctrl ↔ Cmd mapping between Windows and Mac, per-computer pointer speed,
  keep-clear screen corners.

The window uses the same UI kit as [Rustshot](https://github.com/nappsllc/rustshot).

## Install

- **Windows:** run `Rustglide-<version>-setup.exe`. It installs for the current
  user only (no administrator rights needed, so it works on locked-down work
  laptops) into `%LOCALAPPDATA%\Programs\Rustglide`, can start at sign-in, and
  uninstalls from Settings → Apps. `rustglide.exe` alone also runs portably.
- **macOS:** unzip `Rustglide-macos.zip` and move `Rustglide.app` to
  Applications.
- **Linux** (x86_64): `Rustglide-<version>-linux-amd64.deb` for Debian, Ubuntu
  and Mint (`sudo apt install ./Rustglide-*.deb`), or the `.AppImage` for any
  distribution (make it executable and run it), or the `.tar.gz`. See
  [Linux](#linux) for which desktops work.

Rustglide keeps running in the tray (notification area on Windows, menu bar
on macOS, system tray on Linux) when its window is closed: click the icon to open it, or use its
menu to bring the pointer home or quit. Starting it again opens the running
one.

## Set up

1. Start Rustglide on the computer that can accept incoming connections and
   set **Connection → Role** to **Hub**. Allow it through the firewall when
   asked (TCP and UDP port 24850; LAN discovery uses UDP 24851).
2. Copy its **Pairing key** (Copy button).
3. On every other computer, set **Role** to **Connects to hub**, paste the
   pairing key and click **Apply**. Leave **Hub address** empty to find the hub
   on the network, or type its address (several, comma separated: the cable
   one and the Wi-Fi one; the fastest wins).
4. In **Layout**, drag each computer to the side of another where it sits on
   your desk: left, right, above or below. A computer's displays move
   together; hold **Alt** (Option) to move one display alone. A dropped
   computer always ends up touching another, so the pointer can cross.
5. In **Computers**, make the computer your mouse and keyboard are plugged
   into the **main** one.

Hotkeys on the main computer: **Ctrl+Alt+Home** brings the pointer home,
**Ctrl+Alt+End** jumps to the next computer.

### macOS

Rustglide needs **Accessibility** (System Settings → Privacy & Security →
Accessibility) to read and send mouse and keyboard input. The CI build is
ad-hoc signed: the first time, right-click the app and choose **Open**.

### Linux

Rustglide works in both kinds of session; *General → Input sharing* says which
one you are in and whether it is ready.

- **X11:** any desktop, nothing to allow.
- **Wayland:** GNOME 45 or newer and KDE Plasma 6.1 or newer. Wayland lets no
  program read or send input by itself, so your desktop asks for permission
  when another computer first connects: switch on *Allow* and click *Share*.
  - A computer that is *controlled* remembers the permission.
  - On the *main* computer, today's desktops ask again each time Rustglide
    starts, because their permission for capturing input can't be saved yet.
  - The pointer leaves by the screen edge only: **Ctrl+Alt+End** can't start
    from the main computer (it works once the pointer is on another one), and
    **Ctrl+Alt+Home** always brings it back.
- Sway, Hyprland and other wlroots desktops don't offer these permissions yet:
  use an X11 session there.

GNOME shows no tray icons without the AppIndicator extension (Ubuntu has it
built in). Without a tray, start Rustglide again to open its window.

### Windows

Windows does not let any app send input to a window running as
administrator unless the app also runs as administrator; run Rustglide
elevated on a computer where you need to control elevated windows.

## Build

```
cargo build --release
makensis /DPRODUCT_VERSION=0.1.0 packaging\windows\installer.nsi   # Windows installer → dist\
packaging/linux/package.sh        # Linux .deb, AppImage and .tar.gz → dist/
```

On Linux the build needs `libx11-dev` (Debian, Ubuntu) or `libX11-devel` (Fedora).

CI (`.github/workflows/build.yml`) builds the Windows installer and exe, a
universal macOS app and the Linux packages on every push.

`cargo test` runs the protocol, crypto, layout, engine and network tests on
any OS, and renders the window's sections to `target/preview/*.png`.

## License

Licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE)
for credits (Rustshot's window kit, the Inter font, Lucide icons).
