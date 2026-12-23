# Orbit Download Manager

<p align="center"><img src="docs/images/logo.png" alt="Orbit Download Manager logo" width="160"></p>

Orbit Download Manager is a free, open source download manager for **Windows 10 and 11**.
Maintained by **Mithila Prabashwara**.

**Derived from [Mister Download Manager](https://github.com/anefzaoui/misterdownloadmanager),
created by Ahmed Nefzaoui.** Orbit continues that project as a Windows-only fork under the
GNU GPL, version 3 or later. Original contributors and third-party credits are retained in
[ATTRIBUTION.md](ATTRIBUTION.md).

[Latest release](https://github.com/mthlpbs/Orbit-Download-Manager/releases/latest) ·
[User guide](docs/README.md) ·
[Changelog](CHANGELOG.md) ·
[Roadmap](ROADMAP.md) ·
[Report a problem](https://github.com/mthlpbs/Orbit-Download-Manager/issues)

## Features

- **High-speed downloads & queue management**: multi-connection parallel downloads, pause/resume, queues, scheduling, per-download and global speed limits, checksum verification, and configurable **After download** actions (`Nothing`, `Open file`, `Open folder`, `Exit Orbit`, `Shut down computer`) under **Preferences → Settings → Downloads**.
- **Pick files before downloading**: inspect remote `.zip` archives via HTTP Range requests (with CRC-32 checks on extraction), and scan GitHub Releases, Hugging Face repositories (preserving LFS SHA-256 checksums), shared Google Drive folders (Office export), HTTP "Index of" directories, and FTP/FTPS folders in Link grabber.
- **Live video preview while downloading**: opt-in **Preview** mode uses sequential + tail-first scheduling to buffer and launch videos in your default player automatically while minimizing the progress window cleanly.
- **Smart Proxy & proxy profiles**: per-download rotating Smart Proxy pool with random or sequential rotation, failure bans, quota failover, and **Force Smart Proxy** safety (no silent fallback to direct connections), plus named **Saved Proxies** selectable per download in **Download File Info**.
- **Browser integration**: Chromium (Chrome, Edge, Brave, Opera, Vivaldi, Helium) and Firefox extensions with automatic capture, selection-aware right-click menus (**Download via Orbit Download Manager**, **Download this image**, **Download selected links**), video overlay quality picker, and per-site toolbar popup controls.
- **Video & image gallery downloads**: verified `yt-dlp`, `ffmpeg`, and `gallery-dl` helpers, quality presets, **Advanced** format picker, MKV output with embedded metadata/subtitles/thumbnails/chapters, and optional `yt-dlp.conf` mode.
- **Public MEGA files & folders**: native public link and folder downloads (`#`, `#!`, `#F!`), decryption, CBC-MAC verification, quota-safe resume, and proxy support (adapted from MegaBasterd).
- **Torrents, RSS & Debrid**: magnet links and `.torrent` files (TCP + uTP), RSS feeds with download rules, blocklists, and Debrid accounts (Real-Debrid, AllDebrid, Premiumize, TorBox, Mega-Debrid).
- **Desktop UX & automation**: themes and Dark Mode / Always dark, circular status icons and concise tooltips, optional Categories sidebar (**View → Show categories**), hideable toolbar (**View → Hide toolbar**), drag finished files out of the list, fast pre-warmed Windows Shell context menu (`Ctrl+Click`), `Alt+Click` to open files, portable mode, phone/LAN remote control, CLI (`orbitdownloadmanager-cli`), and MCP server (`orbitdownloadmanager-mcp`).

## Download for Windows

After the first [automated release](tools/release/README.md), install the portable
edition from Orbit's Scoop bucket with the following commands.

```powershell
scoop bucket add orbit https://github.com/mthlpbs/Orbit-Download-Manager.git
scoop install orbit/orbit-download-manager
```

Once Microsoft accepts the WinGet submission, install the desktop edition with
`winget install --exact --id MithilaPrabashwara.OrbitDownloadManager`.

Windows x64, ARM64 and 32-bit x86 builds are supported. Release files use the prefix
`OrbitDownloadManager-<version>-`:

| Processor | Installer | Portable archive | Plain archive |
| --- | --- | --- | --- |
| x64 | `setup.exe` | `portable.zip` | `x64.zip` |
| ARM64 | `setup-arm64.exe` | `portable-arm64.zip` | `arm64.zip` |
| x86 (32-bit Windows) | `setup-x86.exe` | `portable-x86.zip` | `x86.zip` |

The installer registers browser integration and optional torrent associations. The portable
archive keeps settings beside the application in its `data` folder. Orbit uses its own
installation identity, executables and data directory, separate from Mister Download Manager.

Browser extensions are included in the installer and published as Chromium ZIP, Chromium CRX
(CRX3 with persistent ID) and Firefox XPI release assets. Load the Chromium extension unpacked
from its extracted folder, or install the CRX where the browser allows it. Firefox's unsigned
XPI can be loaded temporarily through `about:debugging`; permanent installation in standard
Firefox requires a separately signed Orbit add-on. Orbit has no browser store listing yet. See
[browser integration](docs/browser-integration.md).

## Pick files and live video preview

- **Remote ZIP picker**: when downloading a `.zip` file, click **Pick files…** in the Download File Info dialog to inspect its Central Directory over HTTP Range requests, filter entries, select only the files you want, and verify CRC-32 checksums on extraction.
- **Folder and release scanning**: paste a GitHub Releases page, Hugging Face model/dataset/space URL (preserving LFS SHA-256 checksums), shared Google Drive folder (Google Docs, Sheets and Slides export to `.docx`, `.xlsx` and `.pptx`), FTP/FTPS folder, or click **Scan folder…** on an HTTP "Index of" page to pick files in Link grabber while preserving folder structure. Configure max recursion depth and file-type filters under **Preferences → Settings → Archives**.
- **Video preview while downloading**: click **Preview** on a video download (from Download File Info, the progress window, or the context menu). Orbit enables sequential + tail-first chunk scheduling for that download only, minimizes the progress window, exposes the playable file in the download folder via hard link, and opens it automatically in your default video player once buffered—completing cleanly even while the player has the file open.

## Smart Proxy and saved proxies

- Configure the rotating **Smart Proxy** pool and named **Saved Proxies** under **Preferences → Settings → Proxy / Socks** (**Smart Proxy...** and **Saved Proxies...**).
- Enable **Use proxy** and select **Smart Proxy** (default) or a saved profile directly in **Download File Info** for an individual download.
- Smart Proxy operates per download without modifying global or browser proxy settings. It supports HTTP, HTTPS, and SOCKS endpoints, rotates on failures or transfer-quota limits, and with **Force Smart Proxy** enabled never falls back to a direct connection.

## MEGA downloads

Use **Tasks → Add download → URL** and paste the complete public link, including the
`#` decryption key. Public folders open in Link grabber so you can select their files.
Classic `#!` and `#F!` links are supported too. Account-only and password-protected links
require a public share link first.

MEGA API and file requests use **Preferences → Settings → Proxy / Socks**, including
authenticated HTTP/SOCKS proxies and Smart Proxy. Pause/resume keeps decrypted progress,
and Orbit checks MEGA's CBC-MAC before completing each file. A transfer-quota error keeps
the partial file for later resume. The protocol implementation is adapted from MegaBasterd;
see [ATTRIBUTION.md](ATTRIBUTION.md).

## Preferences, video helpers, and caching

**Preferences** contains **YT-DLP**, **Torrent**, and **Settings**.
The **YT-DLP** settings detect existing `yt-dlp` and `ffmpeg` installs, accept custom
executable paths, and keep Orbit's verified helper-download option for missing programs.

The video download window starts with quality presets; **Advanced** reveals individual
formats and their IDs. Set a default quality, container and preferred source codec in
**Preferences → YT-DLP → Download defaults**. MKV is the default container. Source codec
selection does not re-encode video. Subtitle languages, automatic captions, SRT embedding,
thumbnails, chapters, metadata and info JSON attachments are configurable. Missing thumbnails
or subtitles are skipped. Thumbnails and info JSON attachments work with MKV; container
support varies for other embedded content.

The default filename template is `%(title)s.%(ext)s`; `id`, `uploader` and `upload_date`
are also supported. Use a filename without directory components. Deno is detected
automatically, or select its executable under **Programs and configuration**. YouTube's
`ejs:github` remote components are enabled by default and can be disabled.

Select **Use yt-dlp configuration file** before looking up a video to use a discovered
user-folder `yt-dlp.conf` or a custom file selected in settings. The button changes to
**Download** and manual controls are disabled; clear the checkbox to restore them.
This choice stays visible after lookup and can be saved as the default. Settings also
provide an editor for the selected config. Merely discovering a config does not enable it.
Format, sort, audio, subtitle, cookie and metadata preferences are supported.
Orbit manages transfer and output paths; external downloaders, executable
hooks, nested configs, and mode/progress overrides are ignored. Streams unsupported by
Orbit's engine fail with an explanation instead of launching another downloader.
Lookup metadata is reused when starting the download to avoid a second page lookup.

Category folders are configured under **Preferences → Settings → Save to**. The Categories
sidebar starts hidden and can be shown using **View → Show categories**. **Add new download**
and **Batch from clipboard** extract links from surrounding prose while retaining MEGA link
fragments and keys. Temporary `.odm.part` and `.odm.json` files for all downloads (including
MEGA) are stored in Orbit's `cache/downloads` folder; only verified, completed files are
moved to their destination or category folder.

## Build from source

Use Windows, Rust stable 1.98 or later with the MSVC toolchain, Visual Studio Build Tools
(C++ desktop workload and Windows SDK), CMake, LLVM (`libclang`), and NASM. Install Inno
Setup 6.3 or later to produce installers, and Node.js for version bumping and extension
packaging/checks.

```powershell
git clone https://github.com/mthlpbs/Orbit-Download-Manager.git
cd Orbit-Download-Manager
cargo build --release -p odm-app -p odm-nmhost -p odm-cli -p odm-mcp
cargo run -p odm-app
powershell -ExecutionPolicy Bypass -File tools/release/build-windows.ps1 -Date 2026-12-20 -Arch x64 -InstallerOnly
```

Replace `x64` with `arm64` or `x86` for another Windows processor, and omit `-InstallerOnly`
to also build portable/plain ZIP archives and `SHA256SUMS.txt`. Internal Rust crate names
retain the `odm-` prefix; the installed executables use `orbitdownloadmanager`.

## Versioning and release updates

Orbit uses release-date versioning: **26.12.20** means December 20, 2026 (release tags use
the date format such as `26.12.20`). Before building, run
`node tools/release/set-version.mjs 2026-12-20` (or omit the date to use today). This
updates `VERSION`, `Cargo.toml`, `Cargo.lock`, `tools/installer/odm.iss`, and both extension
manifests together; Cargo and extension `version` fields omit leading zeroes while `VERSION`,
the installer, and Chrome's `version_name` keep `YY.MM.DD`.

Update checks, downloads, crash reports, and source/help links target
[mthlpbs/Orbit-Download-Manager](https://github.com/mthlpbs/Orbit-Download-Manager).
Automatic in-app installation requires verifying `SHA256SUMS.txt` against a valid OpenPGP
signature using a compile-time public key supplied via the `ORBIT_RELEASE_PUBLIC_KEY`
environment variable (use a legacy Ed25519 / OpenPGP algorithm 22 or RSA signing key).
Without a configured key, releases remain downloadable and update checks work, but automatic
installation refuses unsigned/untrusted releases. The upstream project's key is never
trusted by Orbit.

## Logo

The **Orbit-Fold** logo is saved as [art/Orbit Download Manager.svg](art/Orbit%20Download%20Manager.svg)
and powers the Windows executable, setup wizard, app and tray icons, browser extension icons,
toolbar icon, and media overlays. Regenerate the raster and ICO assets with:

```powershell
npm ci --prefix tools/icon
node tools/icon/build_icon.mjs
```

## License, security, and credits

[GNU GPL-3.0-or-later](LICENSE). Derived from Mister Download Manager by Ahmed Nefzaoui and
its contributors. Orbit maintainer: Mithila Prabashwara. See [ATTRIBUTION.md](ATTRIBUTION.md),
[SECURITY.md](SECURITY.md), [CHANGELOG.md](CHANGELOG.md), and the [user guide](docs/README.md).
