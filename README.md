# OSMOSIS desktop, by Service Road

OSMOSIS is Service Road's business workspace, and OSMO is the AI agent inside it. This is the desktop app for Windows 11 and macOS. It is a [Tauri 2](https://v2.tauri.app) shell around the OSMOSIS web app: a native window shows the real product (by default `https://app.serviceroad.ca`; the old address solutions.serviceroad.ca still works), and the shell adds what a browser tab can't do well:

- **Native window.** On Windows it uses the standard Windows 11 title bar, so Snap Layouts and the caption buttons work as normal, with a Mica backdrop behind it. The window uses the light theme.
- **Tray icon.** Closing the window keeps the app running in the tray (the menu bar on a Mac), so notifications keep coming. The tray menu has Open, Notify me about new tickets (on/off, remembered), the workspace switch, Reload, Open in browser (the page you're on), and Quit. On Windows a left click opens the window and a right click opens the menu; on a Mac a click opens the menu, and clicking the Dock icon brings the window back.
- **New-ticket notifications (the Wire).** While you are signed in, the page checks `/api/ops/tickets` every 30 seconds. When a ticket appears that this computer hasn't seen before, you get a Windows toast (or a macOS notification). The first check after install only records the existing tickets, so you don't get a burst of old ones. The check keeps running while the window is closed to the tray (a Web Lock on Windows, background throttling turned off on macOS 14 and later). If your session runs out, you get one notification saying alerts are paused until you sign in again.
- **First run asks where to start.** A fresh install shows two choices: **Sign in to my company** or **Look around the demo first**, and says where the switch lives later. If you reach your company's workspace from inside the demo (a sign-in link, say), the app remembers it and opens there next time.
- **Right-click** works in text fields (cut, copy, paste) and on selected text (copy). Elsewhere the browser's own menu (Back, Save as, Print) is turned off.
- **One running copy.** Starting the app again brings the existing window to the front.
- **Links to other sites** open in your default browser. Only Service Road hosts and localhost stay inside the app.
- **Loading screen.** A light screen shows while Ops loads. If the server can't be reached, or takes more than 15 seconds, an offline screen with a Try again button appears, and it also retries on its own every 20 seconds and as soon as the network comes back.
- **Small screens.** On a screen smaller than the default window (a 1366x768 laptop, or 1080p at 150%), the window opens maximized.

**Computer access (0.2.0).** Off until someone turns it on. You link the computer, then pick chosen folders or the whole computer, and a level: Look only, Look and change, or Full access (which adds deleting to the bin and running commands). The app asks before each change unless you pick Run without asking, which ends when the app closes. A company's owner sets the most each person may allow.

**Local tools (0.2.2).** OSMO can use tool servers (MCP, over stdio) that run on your own computer. Add one by hand, or import from Claude Desktop, Cursor or a Cursor project: import reads that file only when you press it, shows what it found, and turns nothing on. You see the whole command before you turn a server on. Only you, at that computer, can turn it on or use it, and only while the app is open; your company's owner decides how far OSMO may go with it. The app asks before a tool runs, and "Always allow" covers one tool. Steps the app recognizes as deletes, merges, money, messages, settings or keys ask every time.

A tool server is a program you chose to run. The app does not hold it to a folder: it can do anything your account can, so turn on only what you trust. The app won't run one whose program, script or project folder sits where OSMO may change files, and it asks again if those files change. Your workspace gets the server's name, its list of tools and what comes back, never the command or your settings' values. Those values are kept in the Mac's Keychain, or encrypted for your Windows account, and the app removes them from anything a server sends back when it recognizes them. What comes back goes to the AI to answer you.

Security: the web pages can only call the named commands in [`src-tauri/capabilities/ops-remote.json`](src-tauri/capabilities/ops-remote.json): ticket notifications, the title bar look, restarting onto a checked update, printing, the folder chooser for setup, and linking this computer and reading for setup what you opened. They have no general file or shell access. Opening access and answering a prompt happen only in the app's own local windows, which no web page can call. Once you open access, file work stays inside what you opened. On a Mac, commands are held to it too. On Windows nothing holds a command to one folder, so every command there asks first. What it reads is sent to the AI to do that work. Files that look like passwords or keys (by name, or by the text inside), system folders and the bin stay shut at every level. The app can't check inside a PDF or a photo, so don't open a folder with a password list saved that way. An allowed command on Windows can reach anything your Windows account can. Each grant, read, change and refusal is written to a log on the computer. The full list is in [`src-tauri/capabilities/`](src-tauri/capabilities/) and [`src-tauri/build.rs`](src-tauri/build.rs).

## Point it at a different server

```bash
SR_URL=http://localhost:8792 npm run dev
```

An address that isn't http(s) is ignored and the app opens the saved workspace instead. While `--url` or `SR_URL` is set, the workspace switch in the tray is greyed out. You can also use the installed app with `--url`, for example `serviceroad-desktop.exe --url http://localhost:8792`. The default is `https://app.serviceroad.ca`. To use the demo workspace, pass `https://demo.serviceroad.ca`.

## One-time setup on a Mac

These tools are all free and open source.

```bash
brew install rustup
```

```bash
rustup default stable && rustup target add x86_64-apple-darwin aarch64-apple-darwin
```

```bash
npm install
```

Homebrew's `rustup` lives at `/opt/homebrew/opt/rustup/bin`; put it and `~/.cargo/bin` on your PATH.

## Build

macOS disk image, as one universal build for Apple silicon and Intel Macs:

```bash
npm run build:mac
```

Output: `src-tauri/target/universal-apple-darwin/release/bundle/dmg/OSMOSIS_<version>_universal.dmg`. The build runs at low priority on half the cores, and a second build refuses to start while one is running.

Windows installers are built on Windows, not cross-compiled on the Mac. On a Windows machine with the Visual Studio C++ Build Tools, Rust and Node installed:

```bash
npm ci
```

```bash
npx tauri build --bundles nsis,msi
```

Output: `src-tauri/target/release/bundle/nsis/OSMOSIS_<version>_x64-setup.exe` and `src-tauri/target/release/bundle/msi/OSMOSIS_<version>_x64_en-US.msi`. Tauri downloads NSIS and WiX itself. The app inside links only Windows system DLLs, with the C runtime built in, so no Visual C++ redistributable is needed.

## Install

**Windows 11.** Run `OSMOSIS_<version>_x64-setup.exe`. It installs for the current user, so no admin prompt appears. It adds **OSMOSIS** to the Start menu and an uninstaller in Settings > Apps. WebView2 is already part of Windows 11; if a PC is missing it, the installer downloads it silently.

The installer is not code-signed yet, so Windows SmartScreen shows a blue box, "Windows protected your PC", with only a **Don't run** button. Click the small **More info** link under the message; a **Run anyway** button appears. Click it. Your browser may also warn that the file "isn't commonly downloaded": choose **Keep** (in Edge, open the **...** menu next to the download first). Signing it requires a code-signing certificate, which is a paid purchase and has not been made.

**macOS.** Open the .dmg and drag OSMOSIS to Applications. The app isn't notarized by Apple yet; that needs an active Apple Developer Program membership, and enrollment is pending. Until then, macOS says it "could not verify OSMOSIS is free of malware". Click **Done**, open **System Settings > Privacy & Security**, scroll down, click **Open Anyway** next to OSMOSIS, then confirm. You only do this once. On macOS 15 and later, right-click > Open no longer gets past this warning.

**Demo company or your workspace.** The first time it opens, the app asks which one you want. After that, the tray icon (bottom right next to the clock on Windows, possibly under the ^ arrow; the menu bar at the top right on a Mac) lets you switch between **My workspace** (app.serviceroad.ca) and **Demo company (sample data)**. The demo is Fairmeasure Instruments, a made-up company that calibrates, repairs and rents scales and instruments, and you can open every section as owner, dispatcher, office, sales, crew or customer. The demo is read-only. The app remembers which one you picked.

**Coming from "Service Road" (0.1.12 or older).** Same app, new name from 0.2.0. It updates in place: your sign-in and settings stay, and the old copy does not stay beside it.

**Updates.** From 0.1.7 the app updates itself. It checks for a new version when it starts and every 6 hours, downloads it in the background, and checks it against Service Road's update key. When an update is ready, a notification and a small bar in the window offer **Restart now** or **Later**. You can also check any time from **Check for updates…** in the tray or menu bar menu. Copies on 0.1.6 or older need one more download by hand.

## Download

Installers are published on the public repo's [Releases page](https://github.com/RyleeBenson/serviceroad-desktop/releases). Each release has `OSMOSIS_<version>_x64-setup.exe` for Windows, `OSMOSIS_<version>_universal.dmg` for macOS, and `SHA256SUMS.txt`. From 0.1.7 it also has the update files the apps read: `latest.json`, `OSMOSIS_<version>_universal.app.tar.gz` and a `.sig` signature for each update file.

## What a real Windows PC still needs to confirm

The Mac can build the Windows installer but cannot run it. On a Windows 11 PC, check:

1. The installer runs, the Start menu entry appears, and the uninstaller removes the app cleanly.
2. The Mica backdrop shows in the title bar and on the loading screen, and Snap Layouts appear when you hover the maximize button.
3. Toast notifications appear. Tauri notes these only work in the installed app, not in `tauri dev`. Also confirm they show the OSMOSIS name and icon.
4. The tray icon appears and its menu works. Closing the window hides it to the tray, and Quit exits.
5. Sign-in to `app.serviceroad.ca` persists across restarts (the WebView2 profile keeps the `sh_session` cookie).
6. High-DPI scaling looks right at 125% and 150%.

## MSI

The `.msi` is built alongside the setup.exe (see Build). The setup.exe covers normal installs; the MSI is useful mainly for IT deployment through Intune or Group Policy.

## Layout

```
src/index.html                    loading and offline screen (the window's first page)
src-tauri/src/lib.rs              window, tray, notifications, link handling, Wire watcher script
src-tauri/tauri.conf.json         app name, identifier, installer settings
src-tauri/capabilities/           what the Ops pages are allowed to call
src-tauri/icons/                  generated from assets/icon-source.png with `npm run icons`
```
