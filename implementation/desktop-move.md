# Moving desktop users from Electron to Tauri

Nobody may lose message keys or history. This document says how the last
Electron release (the "bridge") hands its data to the Tauri shell, and how
both sides behave when something goes wrong.

## Two update addresses

electron-updater installs whatever `latest.yml` names, so a computer that was
off during the bridge release would jump over it and arrive in Tauri without
an export. Therefore:

- `<address>/latest.yml` (the address in package.json) stays on the bridge
  release for good.
- `<address>/desktop/` holds the Tauri releases: `hichat-setup.exe`,
  `latest.yml` for the bridge, `update.json` for the Tauri shell.
- Only the bridge looks into `desktop/`, and it installs from there only after
  a finished export.

## Why not `deviceHandoff.ts`

It moves one signed-in account, needs the server, limits the size to 32 MB,
encodes some values with loss (`undefined`, typed arrays) and marks the source
database as retired before the target has anything. A failed import would not
leave everything as it was. One idea is reused: resealing pending group sends,
whose key cannot be exported.

## Export (Electron, off by default)

Flag: `desktopBridge: true` in the packaged package.json
(`electron-builder -c.extraMetadata.desktopBridge=true`). Without it no code
path changes.

1. At every start the bridge deletes an export left from an earlier attempt:
   ratchet state has moved on since then.
2. When the update from `desktop/` is downloaded and the person asks for the
   restart, a hidden window opens on a static file of `app://hichat`, so no
   client code runs in it. Then all other windows are destroyed; nothing
   writes any more.
3. A preload in its isolated world reads every IndexedDB database and
   localStorage. Left out: `*.search.v1` (index, rebuilt from the messages)
   and `mqvi_wallpaper` (picture cache, downloaded again).
4. Values use a tagged encoding that keeps `undefined`, dates, maps, sets,
   ArrayBuffer and each typed array, blobs and files apart. An unknown type
   fails the export.
5. `group_pending_key:*` cannot be read out. Its records are opened with it in
   that page's memory and sealed again with a new key and the same additional
   data; the new key is in the export and becomes non-extractable on import.
6. The main process adds app-settings.json, registered-games.json,
   overlay-layout-v2.json, the remembered login, the server's two cookies and
   the start-at-login state.
7. The file is read back, then the installer starts. If anything fails, the
   file is deleted, the window comes back and nothing is installed. The bridge
   never installs a Tauri package on a plain quit.

### File

`%APPDATA%\HiChat!\desktop-move.bin`: one JSON header line, then chunks of
`u32 length | 12-byte nonce | AES-256-GCM`. The additional data has the export
id, the chunk number and whether it is the last one, so a cut or reordered
file does not open. The random file key is sealed with Electron's safeStorage;
the header carries that and the DPAPI-protected key of `Local State`, so only
this Windows user can open it. Contents are never logged.

## Import (Tauri)

State is in `%LOCALAPPDATA%\net.hichat.app\move.json`, decided before the
WebView2 profile, cookie jar and settings are opened.

| State | At start |
| --- | --- |
| none, no old profile | normal start |
| none, own profile exists | normal start, never an import |
| none, old profile and good export | `importing`, native files, import page |
| none, old profile, no usable export | `waiting`; page that says so; the client does not start |
| `waiting` | looks for an export again |
| `importing` | everything again from the beginning |
| `imported` | page checks the data is on disk, then `confirmed` |
| `confirmed` | finishes the clean-up below, then `done` |
| `done`, `skipped` | normal start |

The import page is part of the program, served at `app://hichat/.move/`. It
clears whatever a broken attempt left (the client has never run at that
point), writes with strict durability, reads everything back and compares,
writes localStorage last, and only then the client starts. On an error the
page offers a retry and, as a second choice, a start without the old data. The
export and the old profile are untouched until `confirmed`.

`confirmed` comes 30 seconds after the import, when the browser has written
localStorage to disk, or at the next start if the program ended before. Then
the export is deleted and `%APPDATA%\HiChat!` is renamed to
`HiChat!.moved`. It must not be used again next to the new one: two copies of
the same ratchet state would encrypt different messages with the same key.
Deleting it for good is the user's decision.

The Run entry of Electron (`net.hichat.app`) becomes the Tauri one
(`net.hichat.app.shell`), so HiChat does not start twice.

Debug builds look for an old profile only when `HICHAT_DESKTOP_OLD_PROFILE`
names one.

## Updates of the Tauri shell

`update.json` is `{ "manifest": "<text>", "signature": "<base64>" }`. The
manifest names version, file, size and SHA-512; the signature is Ed25519 over
the exact text, so an old signed installer cannot be offered as a new version.
The public key is in `crates/desktop/update-key.pub`. The file is checked
after the download and again right before it runs, while it is held open
against changes. Without a key the shell installs nothing.

### What the owner does once

1. `node scripts/update-signing.mjs keygen <folder outside the repository>`
2. Keep `hichat-update-private.pem` offline, with a backup. If it is lost,
   installed programs can never be updated again; if it leaks, whoever has it
   can publish updates to everyone who reaches the release address.
3. Put the line from `hichat-update-public.txt` into
   `crates/desktop/update-key.pub` and commit that.

For each release: `node scripts/update-signing.mjs sign <hichat-setup.exe>
<version> <private key>` writes `update.json` next to the installer. Upload
the installer first, `update.json` and `latest.yml` last.

## Installer

electron-builder's own NSIS target packs the Tauri program
(`--prepackaged`). It is the installer Electron users already have, so the
registry id, folder, shortcuts, uninstall entry and the arguments
`--updated /S --force-run` are the same by construction. Tauri's bundler uses
another registry layout and other arguments; it would leave two HiChats.

WebView2: the installer looks for the runtime before it touches the old
version. If it is missing it runs Microsoft's bootstrapper, which needs the
network. If the runtime is still missing, the installer stops and the old
version stays installed.

`node scripts/build-tauri-installer.mjs` makes it, in `release/desktop`: the
release build, the client, the licence texts of
`scripts/third-party-notices.mjs`, and the packing. It refuses to run without
an update key, because such a program could never be updated. electron-builder
runs a stub of the installer to make the uninstaller; outside GitHub Actions
the script therefore packs in a container with Wine.

`scripts/verify-windows-upgrade.ps1 -TauriInstaller <file>` installs Electron
and then Tauri over it. It runs on a GitHub-hosted runner only.

`scripts/verify-desktop-move.ps1` goes the whole way with data: it installs a
bridge, which finds, downloads and starts the new installer by itself, and then
looks for the data in the new program. Both run in the `clean-windows` job of
`desktop-tauri.yml`, started by hand. Its artifact is a kit for a trial by a
person; `serve-desktop-trial.ps1` in it plays the release address.

## Order of a release

1. Key made, public half committed.
2. Tauri version higher than the bridge's, built, tested on a clean Windows,
   signed. Upload `hichat-setup.exe`, then `update.json` and `latest.yml`, to
   `desktop/`.
3. The bridge (`desktopBridge: true`) as an ordinary Electron release. From
   then on the `latest.yml` outside `desktop/` does not change any more.
