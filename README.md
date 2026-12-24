# rdswitch

[English](README.md) · [繁體中文](README.zh-TW.md)

A small system-tray app for switching between [RustDesk](https://rustdesk.com) servers (ID / relay / API server and public key) with one click. Built with [Tauri 2](https://tauri.app) (Rust core + the OS WebView), targeting Windows, macOS and Linux.

> **Unofficial.** This project is not affiliated with, endorsed by, or sponsored by RustDesk.
> Status: only verified on Windows so far — see [Known limitations](#known-limitations).

## Download

Get the latest build from the [Releases](https://github.com/shen8909/rdswitch/releases/latest) page and pick the file for your system:

| System | File | Notes |
|---|---|---|
| Windows | `rdswitch_<version>_x64-setup.exe` | Installs for all users under `Program Files` (asks for administrator). Not code-signed, so SmartScreen will warn. |
| macOS | `rdswitch_<version>_universal.dmg` | Intel and Apple silicon. Not notarized, so Gatekeeper will warn. Only partly tested, on one Apple silicon Mac; see [Known limitations](#known-limitations). |
| Linux | `.deb` (Debian/Ubuntu), `.rpm` (Fedora/RHEL), `.AppImage` (others) | Not tested on a real machine. |

The `.sig` files are update signatures used by the in-app updater; you do not need them.

## Features

- **One-click switching** from the tray menu or the main window. Each profile holds an ID server, relay server, API server and public key; empty fields mean "RustDesk default".
- **Default profile**: built in and read-only; it represents RustDesk's official defaults.
- **Favorites**: star profiles to pin them to the top of the list and to the top level of the tray menu (the rest go into a submenu).
- **Server status**: every row shows whether the ID server is reachable (TCP *and* UDP on port 21116) with its latency; hover for the details.
- **Paste to fill**: paste a RustDesk config string, JSON, or `ID server: … / Key: …` text into the add/edit dialog and the fields are filled in for you.
- **Languages**: English, 繁體中文, 简体中文, 日本語 — follows the system language by default and can be changed in Settings. Adding another language is a matter of adding one dictionary per side (see [Architecture](#architecture)).
- **Responsive layout** and a light/dark theme that follows the system.
- **Start at login** (optional).
- **Server switching service on macOS** (optional) when RustDesk is installed as a system service, see [below](#server-switching-service-on-macos).
- **In-app updates** (optional, see [Updates](#updates)).

Tray menu (right-click; left-click opens the window):

```
  Current: Office                        ← greyed out, not clickable
────────────────────────
✓ Office                                 ← favorites are listed directly (✓ = in use)
  Home
  More ▸                                 ← everything else; with no favorites, all profiles are listed directly
────────────────────────
  Open window
✓ Start at login
────────────────────────
  Quit
```

## How switching takes effect

If RustDesk is installed as a **system service**, the running service keeps its settings in memory, so **editing the config file alone does not take effect**. The app therefore does this:

| RustDesk installation | What the app does | Privileges |
|---|---|---|
| Installed as a system service | Calls `rustdesk --option <key> <value>` so the running service is notified, then reads the value back to verify | Administrator / root. Windows: the app is launched as administrator. Linux: a system password dialog (`pkexec`) appears at switch time, once per switch. **macOS: works differently**, see [Server switching service on macOS](#server-switching-service-on-macos) |
| Portable / no service | Closes the RustDesk GUI → backs up → atomically rewrites `RustDesk2.toml` → restarts the GUI | Normal user |

When RustDesk is installed as a system service, the service must be **running**. If it is stopped, `rustdesk --option` does not fail: it writes to the settings of whoever runs it and reads the same value back, so the switch would look successful without reaching the service. The app therefore checks the service first and refuses to switch, without changing anything, when it is not running or its state cannot be determined; the window then shows the current server as unknown. Start the service and try again (Windows: "RustDesk Service" in the Services app; Linux: `sudo systemctl start rustdesk`). On Linux the check is repeated after you enter the password, before every write.

On macOS the app never runs RustDesk with administrator privileges: `/Applications` is `root:admin 0775`, so it cannot be sure that a regular user has not replaced it. When RustDesk is installed as a system service, switching needs the helper described in the next section. Without it, use RustDesk without the system service, or change the server in RustDesk's own settings.

The Windows build carries a `requireAdministrator` manifest, so it asks for UAC at launch. For the same reason, "Start at login" uses a scheduled task with highest privileges (a plain `Run` registry entry cannot start an elevated program at logon).

On Windows, the app runs the RustDesk registered as a service with administrator privileges only after checking the owner and permissions of the executable, of the files it loads from its folder (every DLL and everything under `data`), and of every folder above them. If someone other than an administrator could change or replace any of these, or if this cannot be confirmed, the switch is refused, and both the message and the log name the location and the reason. Folder links in the path are accepted only under the conditions described in the next paragraph. Any drive is fine as long as the permissions are: a normal installation under `Program Files` passes, while a folder created directly on a data drive usually lets every user modify it and does not.

On Windows, the app also applies the same rules to **its own install location** every time it starts (the executable, the DLLs in its folder, and every folder above). If someone other than an administrator could change any of these, or if this cannot be confirmed, the app explains why, writes it to the log and exits, because other programs could gain administrator rights by replacing its files. The default `Program Files` location passes; only an install into a custom folder can be affected, and updates keep using that folder. If this happens, run the installer again, change the folder to `C:\Program Files\rdswitch` (the installer fills in the previous location), then delete `rdswitch.exe` and `uninstall.exe` from the previous location; your profiles and settings are kept. If `Program Files` itself is a link on your computer (for example because it was moved to another drive), the app can start, switch a RustDesk installed there, and update itself as long as only administrators can change the link, the actual location, and every folder above either of them; a link that leads to a network location, or that other users can change, is refused. A junction you create yourself in the root of a drive (`mklink /J`) usually inherits permissions that let every user change it, so tighten the link itself first, in an administrator Command Prompt: `icacls "C:\Program Files" /inheritance:r /grant:r *S-1-5-32-544:F *S-1-5-18:F *S-1-5-32-545:RX /L` (without `/L`, the command changes the folder the link points to). Then restart the computer: a program that opened the link while it could still be changed keeps that access until it closes it. If the app does not start because the link is refused, the message shows the actual location to install to instead; both are the same folder, so do not delete the files in it. If a file is merely in use by another program (such as antivirus software), the app retries for about 1.5 seconds and exits only if it still cannot check; start it again later, there is no need to reinstall. The check has one limit: Windows loads some DLLs before the program itself starts, so a malicious DLL already placed in the install folder may run first, and the check cannot stop it.

On Windows, the app shows its window with Microsoft Edge WebView2, which then runs with administrator privileges too. The app therefore only accepts a WebView2 that is **installed for all users (per machine) and is version 150 or later**, applies the same rules to its files, and always ignores `WEBVIEW2_*` environment variables. A copy installed for a single user can be changed by other programs, and older versions accept settings that other programs can change. If the requirements are not met, the app explains why, writes it to the log and exits. Windows 11 and most Windows 10 computers already have the per-machine version and keep it up to date, so nothing needs to be done. If the per-machine version is missing or older than 150, this app's installer and in-app updates install or update it as well (an internet connection is needed); if that fails they stop, never fall back to a single-user copy, and leave the installed app as it is. To install or update it yourself, download [Microsoft's WebView2 installer](https://developer.microsoft.com/microsoft-edge/webview2/consumer/), right-click it and choose “Run as administrator”. On Windows 7, 8.1, Server 2012 and 2012 R2, WebView2 stops at version 109, so the app cannot be used there.

WebView2 keeps its own data (such as caches) in `C:\Program Files\rdswitch-webview-data`, with one subfolder per account. Only administrators can access it, because the browser reads what is stored there. If the folder cannot be created, or other users can change it, the app explains why and exits. It holds no profiles or settings: you can delete it while the app is closed, the next start creates it again, and uninstalling removes it. Opening it in File Explorer and choosing “Continue” may permanently add permissions for your own account, after which the app refuses to start; deleting the whole folder fixes that. `%LOCALAPPDATA%\dev.rdswitch.app`, used up to 0.2.0, is no longer used: delete it yourself, or tick the option to delete the application data when uninstalling (it is deleted with your normal, non-administrator rights; with UAC turned off that is not possible, so it is kept and you are told). That option does not delete profiles or settings.

When switching a portable / no-service RustDesk on Windows, the app reopens RustDesk with the **desktop user's normal privileges**; it does not inherit administrator rights. If privileges cannot be lowered (for example Explorer is not running), the app shows an error instead of starting RustDesk as administrator, and you need to open RustDesk yourself. The only exception is a computer whose desktop has no normal privileges to begin with (UAC is turned off, or you are signed in as the built-in Administrator): RustDesk is then reopened as administrator, the same as when you double-click it yourself.

Because that task runs the app with the highest privileges at every logon, the app only creates it when it is installed under `Program Files`, where regular users cannot replace the executable. The Windows installer therefore installs per machine (`Program Files`) in releases after 0.1.3. **If you installed 0.1.3 or earlier** (a per-user install under `%LOCALAPPDATA%`), "Start at login" is refused there: uninstall that version and install the new one; your profiles and settings in `%APPDATA%\rdswitch` are kept. A task left behind by the old version still points to the old location, so the new version shows "Start at login" as off, together with a warning and a button that removes the old task; turning the option on also replaces it. The task also runs on battery power and has no time limit; tasks created by 0.2.0 or earlier stop when the laptop is unplugged and after 72 hours, so turn the option off and on once to update them. Uninstalling also removes the task that starts this app (in-app updates keep it).

If you sign in to Windows with one account and enter **another administrator's account** in the UAC prompt, the app runs as that administrator and would change that account's RustDesk settings and startup task instead of yours. The app therefore compares the two accounts (by SID); when they differ, or when it runs elevated and the signed-in account cannot be determined, it explains why in the main window and turns off what would act on the wrong account:

- Portable / no-service RustDesk: switching is refused and nothing is changed. Change the server in RustDesk's own settings, or install RustDesk as a system service.
- RustDesk installed as a system service: switching still works, because those settings belong to the computer rather than to an account.
- "Start at login" cannot be turned on. A task that already exists can still be removed.

Profiles and settings of this app are stored per account, so in this situation you see the administrator's.

The same restrictions apply when Windows 11's [Administrator protection](https://learn.microsoft.com/en-us/windows/security/application-security/application-control/administrator-protection/) is turned on (it is off by default), even if you approve the prompt as yourself: Windows then runs elevated programs under a separate, system-managed account with its own profile. Install RustDesk as a system service to switch with this app on such a computer.

The settings that are switched: `custom-rendezvous-server`, `relay-server`, `api-server` and `key`. A backup of the previous config is written to the app data folder before every change.

Each call to RustDesk may take at most 15 seconds. If RustDesk stops responding, the app ends that call, restores the previous settings and shows the reason. On Linux, an unanswered password prompt is cancelled after 5 minutes.

If you choose “Quit” or install an update while a switch is in progress, the app waits for the switch to finish first. If the switch fails, the app stays open so that you can read the error. The installation step of an update is done by the system's installer and is never cut off halfway, which could leave the app half installed; if you choose “Quit” during it, the app waits at most 7 minutes and then quits while the installation finishes on its own. On Linux, an unanswered password prompt for an update is cancelled after 5 minutes.

## Server status

For each profile's ID server the app tries, in parallel:

- **TCP**: opens a connection to port 21116 (default) and measures the time.
- **UDP**: UDP has no connections, so the app sends one minimal RustDesk protocol request (`RegisterPeer` with the throw-away ID `rdswitch-probe`) and validates the reply. The server answers with `RegisterPeerResponse` and does not store the fake ID. The packet layout follows RustDesk's published `rendezvous.proto` and was verified against real `hbbs` servers; no RustDesk source code is included in this project.

The label shows one latency (the TCP connect time); the dot color combines both results — green: both work, amber: only TCP works, red: TCP failed. Hover for both measurements. Checks run when profiles are added, when the window gains focus, every 30 seconds while it is visible, and on demand (refresh button). The default profile has no fixed address and is not checked.

Only the ID server is checked; the relay (21117), NAT-test (21115) and API ports are not.

## Updates

The app can check for a newer version and install it in place — no need to download an installer from GitHub by hand.

- A few seconds after start and then every 6 hours, the app asks the release feed whether a newer version exists. If so, a banner appears at the top of the window showing the new version and its release notes. **Nothing is installed without your click**: choose *Update now* (the update is downloaded, its signature verified, installed, and the app restarts) or *Later* (dismisses the banner until the next launch).
- Every update is signed. The app only installs updates whose signature matches the public key embedded in the app; an update without a valid signature is rejected. The release feed itself (`latest.json`) is *not* signed, so the app also requires the signature to carry the version it was signed for (`requireSignedVersion`) and rejects the update if that differs from the version the feed announces. This blocks a forged feed from pairing a high version number with an older, genuinely signed (but outdated) build.
- On Windows the verified installer is placed in `C:\Program Files\rdswitch-update` (in the actual location if `Program Files` is a link), which only administrators can write to, and started from there. The installer's own temporary files go to a `temp` folder inside it instead of your `%TEMP%`; an installer hook (`src-tauri/windows/hooks.nsh`) puts the original `TEMP`/`TMP` back before the app is restarted. If the protected folders cannot be set up, the update stops with an error. The app removes the folder a few seconds after its next start.
- On Linux, a `.deb`/`.rpm` install asks for authorization with a `pkexec` password dialog. Root copies the package to a folder only root can write to, checks that its SHA-256 matches the content whose signature was verified, and only then runs `dpkg`/`rpm`. If the installed version is already the same or newer, nothing is installed. Without `pkexec` the app asks you to download the package yourself. The AppImage is replaced without authorization.
- On macOS the app is replaced directly when your account is allowed to. Otherwise a password dialog asks for an administrator, and root verifies the downloaded archive the same way, unpacks it itself and installs it. An app installed that way belongs to `root:wheel`, so later updates ask for an administrator again, even on an administrator account. Either way, the app is left alone if the installed version is already the same or newer, or cannot be read.
- **Updating from 0.2.0 or earlier**: the version already installed performs the update, so this one update still uses the old, less safe steps. If you installed the `.deb`/`.rpm`, or use macOS with a non-administrator account, download the new version from [Releases](https://github.com/shen8909/rdswitch/releases/latest) and install it manually instead of choosing *Update now*.
- Checks only contact the configured release feed (GitHub Releases) over HTTPS. There is no telemetry.
- The updater only runs when both `plugins.updater.pubkey` and `plugins.updater.endpoints` are configured; this repository ships with both, so official builds check for updates. If either is missing (for example in a fork that has not set up its own key), the updater stays off and Settings shows "no update source is configured". See [Releasing](#releasing-and-enabling-updates).

## Privacy

- No telemetry, analytics or accounts.
- Profiles (including public keys) are stored in plain text in the app data folder (permissions `0600` on macOS/Linux). They never leave your computer.
- The app's only network traffic is: the TCP/UDP status probes to *the servers you configured*, and — if the updater is configured — the update check and download from the release feed. On Windows, the installer also connects to Microsoft if WebView2 has to be installed or updated.

## Server switching service on macOS

Only for macOS, and only needed when RustDesk is installed as a system service. Once it is installed, switching to a server you approved no longer asks for a password. The design and its trade-offs are in [ADR 0001](docs/adr/0001-macos-passwordless-helper.md) (in Chinese).

If the service is needed, the setup screen appears once by itself the first time you open the app. Choose *Later* to skip it; you can install the service at any time from the notice on the main screen or from *Settings → Server switching service*. Nothing on the system changes until you choose to install and enter an administrator password.

**What installation does** (one administrator password):

- Copies a small helper to `/Library/PrivilegedHelperTools/rdswitch-helper`. It runs as root, edits the settings of the RustDesk service and restarts the service. It never runs RustDesk itself.
- Adds the sudo rule `/etc/sudoers.d/rdswitch` (`NOPASSWD`) for your account. It covers only this helper and only without arguments, which means "switch". Installing, approving and uninstalling always need an administrator.
- Creates the approved list `/Library/Application Support/rdswitch/approved.json` with the official RustDesk default (*Default*) and the servers you selected. Every user of the Mac can read this file; it contains the server addresses and public keys. An edited profile has to be approved again; the dialog lists every field and highlights what differs from the approved settings. Do not approve changes you did not make yourself.

**Risks that remain:**

- Any program running under your account can switch between the approved servers, and restart the RustDesk service repeatedly, without asking.
- Before stopping the service, the helper checks that `/Applications/RustDesk.app` is signed by the RustDesk team; self-built and custom versions are refused. A gap of a few seconds remains between the check and the restart. A program that replaces the app in that time would run as root.
- The app has no Apple signature, so macOS cannot confirm that it is the original. If malware has replaced the app or the helper inside it before you install, the installation cannot tell, and **the malware gets root once you enter an administrator password**. The same applies whenever you enter the password later to update, uninstall or change the approved list. Use only a copy that you downloaded from the releases page or built yourself, and do not install this if you suspect the Mac is infected.
- It works for one user account. Installing it from another account moves it there and resets the approved list.

If the service cannot be started again after a switch, the message tells you how to load it by hand; restarting the Mac also works. The app does not start a service that was already stopped.

**Uninstalling:** choose *Uninstall* in the same window **before** deleting the app; deleting the app removes neither the helper nor the rule. If the app is already gone, remove them in Terminal, the rule first:

```
sudo rm /etc/sudoers.d/rdswitch
sudo rm /Library/PrivilegedHelperTools/rdswitch-helper
sudo rm -r "/Library/Application Support/rdswitch"
```

Uninstalling from the app keeps the helper's own log in `/Library/Application Support/rdswitch/logs`, so that uninstalling cannot be used to erase it. The last command above deletes it.

## Data locations

| OS | Folder |
|---|---|
| Windows | `%APPDATA%\rdswitch` |
| macOS | `~/Library/Application Support/rdswitch` |
| Linux | `~/.config/rdswitch` |

Files: `profiles.json`, `favorites.json`, `settings.json` (language, whether the server switching service is used and whether its setup screen has been shown), `backups/`.

### Logs

| Runs as | Log folder |
|---|---|
| Windows | `C:\Windows\Logs\rdswitch` (read-only for standard users) |
| macOS / Linux | `logs/` inside the data folder |
| root | `/Library/Logs/rdswitch` (macOS), `/var/log/rdswitch` (Linux) |
| macOS helper | `/Library/Application Support/rdswitch/logs` (only root can read it) |

`app_*.log` holds application and error records, `audit_*.log` records actions (switching, adding/editing/deleting profiles, favorites, language, autostart, updates, installing/approving/uninstalling the macOS helper, plus restores after a failed switch and the clean-up of old config backups). Records are JSON Lines with UTC timestamps. Profile names are logged, and action records include the OS account the app runs as (`account`: `DOMAIN\user` on Windows, the uid elsewhere) and, on Windows, the account signed in to the session (`session_account`); server fields and keys are not logged. On Windows every user of the computer can read them.

When several people are signed in to the same Windows computer, their rdswitch instances write to the same log files, and the size limits below apply to all of them together. The `*.lock` files in the log folder coordinate this; only administrators can open them. Changes other than favorites and language are also made one at a time across the computer: if another rdswitch is still changing settings after 15 seconds, the operation is refused with a message and nothing is changed. On Linux the same applies to switches that need the system password. The lock is kept where only administrators can open it: `C:\Windows\Logs\rdswitch-lock` on Windows; root's home folder on Linux, or `/run/rdswitch.lock` if other users can read that folder. Installing, updating and uninstalling on Windows use the same lock: they wait for a change in progress to finish before closing rdswitch in every session. After about 60 seconds they ask whether to keep waiting or cancel; an unattended run (`/S`) stops instead. Versions up to 0.2.0 do not use the lock and are not protected. Uninstalling on Windows removes the lock folder and keeps the logs.

Files rotate daily and at 10 MB, and old files are gzip-compressed. Application logs are kept for 30 days (200 MB at most), action logs for 180 days (300 MB at most). To change this, put a `logging.json` in the log folder and restart; values outside the allowed range are clamped, and if the file cannot be read or parsed the action log uses the maximum retention so nothing is deleted early:

```json
{ "level": "INFO", "max_file_mb": 10, "compress": true,
  "app_retention_days": 30, "app_total_mb": 200,
  "audit_retention_days": 180, "audit_total_mb": 300 }
```

## Build

Requirements: Node 18+, [rustup](https://rustup.rs) (the exact Rust version, with `rustfmt` and `clippy`, is pinned in `rust-toolchain.toml` and installed for you with `rustup install`), and the [Tauri prerequisites](https://tauri.app/start/prerequisites/) for your OS (Linux: `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev`).

```
npm install
npm run tauri dev                 # development (on Windows, run from an elevated terminal)
cargo test --locked --manifest-path src-tauri/Cargo.toml
node scripts/check-i18n.mjs      # front-end translation consistency
node scripts/check-version.mjs   # the five version numbers must agree
npm run tauri build               # installers: nsis, dmg, deb/rpm/AppImage
```

On Windows, release builds refuse to run from a folder regular users can write to, including `src-tauri\target\release`; to try a release build, install it under `Program Files`. Debug builds (`npm run tauri dev`, `cargo run`) skip this check.

`cargo test` never touches a real RustDesk installation. The end-to-end checks below **temporarily change your real RustDesk settings** and need administrator/root:

```
RDS_E2E_PROFILE=<name of an existing profile> cargo test --manifest-path src-tauri/Cargo.toml --lib -- --ignored --nocapture --test-threads=1
```

> **If you distribute your own build**, rewrite local paths so they are not embedded in the binary (they appear in panic messages):
> `RUSTFLAGS="--remap-path-prefix=$PWD=/build --remap-path-prefix=$HOME/.cargo=/cargo --remap-path-prefix=$HOME/.rustup=/rustup"`.
> The release workflow already does this.

## Releasing and enabling updates

Installers for all three platforms are built by `.github/workflows/release.yml` when a `v*` tag is pushed. To turn on in-app updates the maintainer needs to:

1. Generate a signing key pair (once), **outside the repository**, from a normal terminal (it asks for a password): `npx tauri signer generate -w ~/.tauri/rdswitch.key`. **Never commit the private key** (`*.key` is git-ignored as a safety net). If it is lost, existing installs can no longer be updated.
2. Put the **public** key (`rdswitch.key.pub`) into `src-tauri/tauri.conf.json` → `plugins.updater.pubkey`. This repository already contains the public key of the official release key; a fork must use its own.
3. `plugins.updater.endpoints` already points to `https://github.com/shen8909/rdswitch/releases/latest/download/latest.json`. If you fork the project, change it to your own repository.
4. Add the repository secrets `TAURI_SIGNING_PRIVATE_KEY` (the key's contents) and, if you set one, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
5. Bump the version in all five files (`package.json`, `package-lock.json`, `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, `src-tauri/tauri.conf.json`; `node scripts/check-version.mjs` verifies them), push a `v*` tag, and **publish** the draft release the workflow creates. Clients only see published, non-draft, non-prerelease releases.

Before announcing it, test the whole chain once with a prerelease, as described below. (The automated tests below cover the signature checks, **not** the real feed or the installer/restart step.)

**Prereleases and testing an update on a real machine (Windows).** A prerelease such as `v0.3.0-rc.1` needs `0.3.0-rc.1` in all five files, identical to the tag; otherwise the build calls itself `0.3.0` and never receives the final `0.3.0`. The workflow marks any tag containing `-` as a prerelease. Installed copies ignore it, because `releases/latest` skips prereleases, so to test an update you build an "old" version that points at the prerelease feed:

1. Push the tag, wait for the workflow, then publish the draft **as a prerelease** (assets of a draft cannot be downloaded anonymously): `gh release edit v0.3.0-rc.1 --draft=false --prerelease --latest=false`.
2. Check out the currently released version in a separate folder: `git worktree add ../rdswitch-old v0.2.0`.
3. Outside the repository, save `../rds-test-endpoint.json`:
   ```json
   { "plugins": { "updater": { "endpoints": ["https://github.com/shen8909/rdswitch/releases/download/v0.3.0-rc.1/latest.json"] } } }
   ```
4. In `../rdswitch-old`, run `npm ci --ignore-scripts`, then `npx tauri build --bundles nsis --config ../rds-test-endpoint.json`. No signing key is needed: the build keeps the official public key and produces no updater artifacts.
5. Run the installer from `src-tauri/target/release/bundle/nsis/` (it replaces the installed rdswitch; profiles are kept). A few seconds after start the banner should offer `0.3.0-rc.1`. Choose *Update now*, then confirm that the app restarts, reports the new version and still has your profiles.
6. The installed prerelease uses the official feed again, so it updates to `0.3.0` once that is published. Remove the test folder with `git worktree remove ../rdswitch-old`.

For Linux and macOS, follow sections 16 and 17 of [docs/release-checklist.md](docs/release-checklist.md) (in Chinese).

**Signature tests.** `src-tauri/tests/updater_e2e.rs` runs the real updater plugin against a local fake feed, without installing anything. It checks that a genuine update verifies and downloads byte-for-byte, that a tampered file, a wrong key, and a forged higher version number are all rejected, and what `requireSignedVersion` protects against. A plain `cargo test` (and CI) runs them with throwaway keys generated in memory. To run them against a real signed installer instead, set all three variables below:

```
npx tauri signer generate --ci -w /tmp/test.key            # throw-away key, not your release key
npx tauri signer generate --ci -w /tmp/other.key           # an unrelated key
# build a signed installer with the throw-away key (TAURI_SIGNING_PRIVATE_KEY=<key contents>, plus
# --config src-tauri/tauri.release.conf.json and a config that sets plugins.updater.pubkey to /tmp/test.key.pub)
RDS_UPDATER_TEST_EXE=<path to the signed *-setup.exe> \
RDS_UPDATER_TEST_PUB=/tmp/test.key.pub \
RDS_UPDATER_TEST_OTHER_PUB=/tmp/other.key.pub \
cargo test --manifest-path src-tauri/Cargo.toml --test updater_e2e -- --nocapture
```

## Architecture

```
src/                  Front end (plain HTML/CSS/JS, no bundler): top bar + status bar + list
  i18n.js             Front-end dictionaries (UI text)
  passwordless-vm.js  macOS server switching service: view model (state and actions)
  passwordless.js     macOS server switching service: dialog (rendering and events)
src-tauri/src/
  platform.rs         Platform adapter: paths, privileges, RustDesk lookup & service detection,
  platform/           --option, start-at-login, system language, file trust checks and update
                      installation (per-OS implementations)
  switch.rs           Switches a set of options: read old values, write, verify, roll back
  elevate.rs          Builds and parses the elevated command on Linux
  trust.rs            Whether a program may be run as root
  account.rs          What to turn off when the signed-in and running accounts differ
  autostart.rs        Safety checks for the Windows startup task
  gate.rs             One settings-changing operation at a time
  updater.rs          In-app updates (records in updater/)
  logging.rs          Application and action logs (implementation in logging/)
  backup.rs           RustDesk config backups and their clean-up
  atomicfile.rs       Atomic file writes
  validate.rs         Field format validation
  cache.rs            Shares a query result for a short time
  tomledit.rs         Edits only [options] in RustDesk2.toml; everything else is kept as is
  parse.rs            Parser for the "paste config text" box (config string / JSON / labelled text)
  probe.rs            Server status: TCP connect + UDP protocol probe (DNS lookups are time-boxed)
  profiles.rs         Profiles and favorites: storage, Default protection, applying a profile
  i18n.rs             Back-end dictionaries (tray menu, error messages)
  settings.rs         User settings (language, server switching service)
  passwordless/       macOS server switching service: installing, approving and calling the helper
  machelper/          Core of the macOS root helper (also compiled into the helper itself)
  lib.rs              Tray menu, Tauri commands, single instance, close-to-tray
src-tauri/helper/                  Entry point of the macOS root helper (bundled only on macOS)
src-tauri/windows-admin.manifest   Run as administrator on Windows
```

To add a language: add it to `Lang`/`ALL`/`TABLE` in `i18n.rs`, to `LANGS`/`DICT` in `src/i18n.js`, and an `<option>` in the language select. Both dictionaries are covered by consistency checks (every key in every language, same placeholders).

## Relationship to RustDesk

- This is an independent, unofficial tool. "RustDesk" is the name of a project and product owned by others; this project does not use RustDesk's logo or artwork. It is deliberately named `rdswitch` rather than after RustDesk, and the name "RustDesk" appears only to say what the tool works with. I could not find a published RustDesk trademark policy, so the absence of a rule is not a grant of permission; if you are unsure, ask the RustDesk team.
- RustDesk's client is released under the AGPL-3.0. This project contains none of its source code; it only edits RustDesk's configuration, calls its command line (`rustdesk --option`), and sends one small packet to servers you configured. This is not legal advice.
- `rustdesk --option <key> <value>` is what makes a switch take effect when RustDesk runs as a service, but the public client-configuration documentation only describes `rustdesk --config <string>`; I could not find `--option` documented. It works with the versions tested so far, but it is not a documented interface and may change.

## Known limitations

- Apart from the next item, only verified on Windows. The macOS/Linux config paths, `--option`, service detection and the way RustDesk is closed/started have not been tested on real machines. With an installed service, switching needs root; on Linux the app asks for it with a `pkexec` password dialog at switch time. That path is implemented and its command building is unit-tested (including injection attempts), but the dialog itself has not been tried on a real Linux machine.
- [The server switching service on macOS](#server-switching-service-on-macos) has been confirmed to install and to switch on one Apple silicon Mac (macOS 27.3). The setup screen that appears on first launch, restoring after a failed switch and uninstalling have not been tried on a real Mac yet, only in automated tests with simulated services. The behavior after a restart or with several users logged in at once, and Intel Macs, have not been checked either. The steps for a real Mac are in [docs/macos-helper-test.md](docs/macos-helper-test.md) (in Chinese).
- The macOS update step that asks for an administrator has not been tried on a real Mac yet; its root script is covered by automated tests that run without administrator rights.
- The check for a different administrator account in the UAC prompt is covered by automated tests with simulated accounts; it has not been tried with two real accounts yet. The effect of Windows Administrator protection is derived from Microsoft's documentation and has not been tried either.
- Installers are not code-signed (Windows Authenticode / macOS notarization), so the OS will show a security warning.
- Every switch needs administrator privileges when RustDesk runs as a service (on Windows: the UAC prompt at launch; on Linux: a password dialog per switch). Only macOS has a privileged helper.
- UDP/relay/API reachability is only partly covered; see [Server status](#server-status).

## License

[MIT](LICENSE) © 2026 SHEN. Third-party dependencies (Tauri and others) keep their own licenses; if you distribute binaries, include their license notices (for example generated with `cargo about`).
