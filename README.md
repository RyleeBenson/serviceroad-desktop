# Service Road desktop

The Service Road dispatcher command center as a desktop app for Windows 11 and macOS. It is a [Tauri 2](https://v2.tauri.app) shell around the Ops web app: a native window shows the real product (by default `https://solutions.serviceroad.ca`), and the shell adds what a browser tab can't do well:

- **Native window.** On Windows it uses the standard Windows 11 title bar, so Snap Layouts and the caption buttons work as normal, with a Mica backdrop behind it. The window uses the light theme.
- **Tray icon.** Closing the window keeps the app running in the tray (the menu bar on a Mac), so notifications keep coming. The tray menu has Open, Notify me about new tickets (on/off, remembered), the workspace switch, Reload, Open in browser (the page you're on), and Quit. On Windows a left click opens the window and a right click opens the menu; on a Mac a click opens the menu, and clicking the Dock icon brings the window back.
- **New-ticket notifications (the Wire).** While you are signed in, the page checks `/api/ops/tickets` every 30 seconds. When a ticket appears that this computer hasn't seen before, you get a Windows toast (or a macOS notification). The first check after install only records the existing tickets, so you don't get a burst of old ones. The check keeps running while the window is closed to the tray (a Web Lock on Windows, background throttling turned off on macOS 14 and later). If your session runs out, you get one notification saying alerts are paused until you sign in again.
- **One running copy.** Starting the app again brings the existing window to the front.
- **Links to other sites** open in your default browser. Only Service Road hosts and localhost stay inside the app.
- **Loading screen.** A light screen shows while Ops loads. If the server can't be reached, or takes more than 15 seconds, an offline screen with a Try again button appears, and it also retries on its own every 20 seconds and as soon as the network comes back.
- **Small screens.** On a screen smaller than the default window (a 1366x768 laptop, or 1080p at 150%), the window opens maximized.

Security: the Ops pages can call exactly three desktop commands, all from the Wire watcher: `wire_new` and `wire_signed_out` only show a notification, and `wire_signed_in` only clears a flag. Pages have no file system, shell or other native access. This is set in [`src-tauri/capabilities/ops-remote.json`](src-tauri/capabilities/ops-remote.json) and [`src-tauri/build.rs`](src-tauri/build.rs).

## Point it at a different server

```bash
SR_URL=http://localhost:8792 npm run dev
```

An address that isn't http(s) is ignored and the app opens the saved workspace instead. While `--url` or `SR_URL` is set, the workspace switch in the tray is greyed out. You can also use the installed app with `--url`, for example `"Service Road.exe" --url http://localhost:8792`. The default is `https://solutions.serviceroad.ca`. To use the demo workspace, pass `https://demo.serviceroad.ca`.

## One-time setup on a Mac

These tools are all free and open source.

```bash
brew install rustup llvm
```

```bash
rustup default stable && rustup target add x86_64-pc-windows-msvc x86_64-apple-darwin aarch64-apple-darwin
```

```bash
cargo install --locked cargo-xwin
```

```bash
npm install
```

Homebrew's `rustup` lives at `/opt/homebrew/opt/rustup/bin`; put it and `~/.cargo/bin` on your PATH.

**NSIS runs in Docker.** Homebrew's `makensis` 3.13 crashes with `std::bad_alloc` on macOS 27, even on a ten-line script and even when built from source. `npm run build:win` puts [`scripts/makensis-docker/makensis`](scripts/makensis-docker/makensis) first on PATH. That wrapper runs Debian's NSIS 3.11 in a container with the same paths mounted. Docker Desktop must be running. The first build creates a small local image called `sr-makensis`.

## Build

Windows installer, cross-compiled on the Mac. Tauri documents this route and marks it experimental. The first build downloads the Windows SDK into `XWIN_CACHE_DIR`.

```bash
XWIN_CACHE_DIR="$HOME/Library/Caches/cargo-xwin" npm run build:win
```

Output: `src-tauri/target/x86_64-pc-windows-msvc/release/bundle/nsis/Service Road_<version>_x64-setup.exe` (about 1.7 MB). The app inside links only Windows system DLLs, with the C runtime built in, so no Visual C++ redistributable is needed.

macOS disk image, as one universal build for Apple silicon and Intel Macs:

```bash
npm run build:mac
```

Output: `src-tauri/target/universal-apple-darwin/release/bundle/dmg/Service Road_<version>_universal.dmg`

## Install

**Windows 11.** Run `Service Road_<version>_x64-setup.exe`. It installs for the current user, so no admin prompt appears. It adds a Start menu entry under **Service Road** and an uninstaller in Settings > Apps. WebView2 is already part of Windows 11; if a PC is missing it, the installer downloads it silently.

The installer is not code-signed yet, so Windows SmartScreen shows "Windows protected your PC". Click **More info**, then **Run anyway**. Signing it requires a code-signing certificate, which is a paid purchase and has not been made.

**macOS.** Open the .dmg and drag Service Road to Applications. The app isn't notarized by Apple yet; that needs an active Apple Developer Program membership, and enrollment is pending. Until then, macOS says it "could not verify Service Road is free of malware". Click **Done**, open **System Settings > Privacy & Security**, scroll down, click **Open Anyway** next to Service Road, then confirm. You only do this once. On macOS 15 and later, right-click > Open no longer gets past this warning.

**Northbound demo or your workspace.** The tray icon (menu bar on a Mac) lets you switch between **My workspace** (solutions.serviceroad.ca) and **Northbound demo**. The demo is a made-up oilfield service company with sample data, and you can open every section as owner, dispatcher, office, sales, crew or customer. The demo is read-only. The app remembers which one you picked.

## Download

Installers are published on the public repo's [Releases page](https://github.com/RyleeBenson/serviceroad-desktop/releases). Each release has `Service.Road_<version>_x64-setup.exe` for Windows, `Service.Road_<version>_universal.dmg` for macOS, and `SHA256SUMS.txt`.

## What a real Windows PC still needs to confirm

The Mac can build the Windows installer but cannot run it. On a Windows 11 PC, check:

1. The installer runs, the Start menu entry appears, and the uninstaller removes the app cleanly.
2. The Mica backdrop shows in the title bar and on the loading screen, and Snap Layouts appear when you hover the maximize button.
3. Toast notifications appear. Tauri notes these only work in the installed app, not in `tauri dev`. Also confirm they show the Service Road name and icon.
4. The tray icon appears and its menu works. Closing the window hides it to the tray, and Quit exits.
5. Sign-in to `solutions.serviceroad.ca` persists across restarts (the WebView2 profile keeps the `sh_session` cookie).
6. High-DPI scaling looks right at 125% and 150%.

## MSI

A `.msi` can only be built on Windows, because WiX only runs on Windows. On a Windows PC with Rust and Node installed, run `npx tauri build --bundles msi`. The NSIS `setup.exe` built on the Mac covers normal installs. An MSI is useful mainly for IT deployment through Intune or Group Policy.

## Layout

```
src/index.html                    loading and offline screen (the window's first page)
src-tauri/src/lib.rs              window, tray, notifications, link handling, Wire watcher script
src-tauri/tauri.conf.json         app name, identifier, installer settings
src-tauri/capabilities/           what the Ops pages are allowed to call
src-tauri/icons/                  generated from assets/icon-source.png with `npm run icons`
```
