# app_image_icons

A single binary that turns AppImages in `~/Applications` into proper
applications in your menu — and does nothing else.

It watches exactly one directory, through inotify, with no polling.

## Why

`appimaged` from go-appimage does the same job, but it also: scans `/opt`,
`~/Downloads` and `*/Applications` on every mount point, keeps AppImages
mounted under `/tmp/.mount_*`, stores icons in `~/.cache/thumbnails` (where any
cache cleanup wipes them), injects a custom action into Thunar, and writes
`Exec=` through itself.

This one keeps to one directory, two folders of entries, and nothing else.

## Install

```bash
cargo build --release --target x86_64-unknown-linux-musl   # static, ~475 KB
install -m755 target/x86_64-unknown-linux-musl/release/app_image_icons ~/.local/bin/
app_image_icons install
```

A plain `cargo build --release` (glibc) works too, but RSS is then ~2.4 MB
instead of 0.5 — the difference is libc being paged in.

`install` pins the exact binary you ran: `ExecStart=` points at its absolute
path, and the service is restarted so an upgrade takes effect immediately. It
copies nothing, so keep the binary somewhere stable (`~/.local/bin`, not
`~/Downloads`) — the daemon will not survive that directory being cleaned up.

Upgrading is therefore just running `install` from the new binary. Copying over
the old path while the service is running fails with `ETXTBSY`: stop the service
first, or let `install` re-point the unit instead.

## Modes

```
app_image_icons install   # install the systemd --user service and start it
app_image_icons remove    # stop it, remove the service, its entries and icons
app_image_icons daemon    # daemon mode (this is what systemd runs)
app_image_icons           # help
```

## How it works

**Subscribing to changes.** `inotify_add_watch` on `~/Applications` with the
mask `IN_CLOSE_WRITE | IN_MOVED_TO | IN_MOVED_FROM | IN_DELETE`.
`IN_CLOSE_WRITE` catches the end of a copy (`cp`, a browser download),
`IN_MOVED_TO` catches a file moved in from another directory. No timers, no
periodic rescans.

**What counts as an AppImage.** The signature is checked: bytes `AI` and the
type `0x01`/`0x02` at offset 8. A file without it is ignored even if it sits in
the directory. A missing executable bit is added.

**Metadata.** `*.desktop` is extracted from the image (falling back to
`usr/share/applications/*.desktop` when the root has none), along with
`.DirIcon`. The top-level `.desktop` in an AppImage is often a symlink into the
AppDir, so symlink targets are extracted as well. `Name`, `Comment`,
`Categories`, `StartupWMClass` and `Terminal` are taken from it.

**The entry.** `~/.local/share/applications/<slug>.desktop`:

* `Exec=` and `TryExec=` — the absolute path to the AppImage itself;
* `Icon=<slug>`;
* `X-AppImage-Path=` — how the entry is found again when the file goes away;
* `X-AppImage-Icons-Managed=true` — the "mine" marker, so foreign entries are
  never touched.

**The icon.** PNG goes to `hicolor/256x256/apps/<slug>.png`, SVG to
`hicolor/scalable/apps/<slug>.svg`. If the directory is missing from
`Directories=` in `index.theme`, it is appended. The thumbnail cache is not
used.

After an icon is written or removed, `gtk-update-icon-cache -f -t
~/.local/share/icons/hicolor` is run. This is not a ritual: GTK validates
`icon-theme.cache` against the mtime of the theme **root** only, so an icon
dropped into a subdirectory stays invisible until the cache is rebuilt — the
menu falls back to the generic gear instead.

**Removal.** On `IN_DELETE`/`IN_MOVED_FROM` the entry whose `X-AppImage-Path`
matches is found and dropped together with its icon. On startup the daemon does
the same for every entry at once, so files deleted while it was not running are
cleaned up.

**If the directory disappears.** inotify delivers `IN_IGNORED`, the daemon
exits, and systemd (`Restart=always`) brings it back — it recreates
`~/Applications` and re-subscribes.

## Footprint

| | |
|---|---|
| RSS | **488 KB** (same PSS; static musl build) |
| threads | 1 |
| dependencies | none (`libc` through `std`, inotify through `extern "C"`) |
| binary | 475 KB, static-pie, stripped |

## Limitations

* AppImage type 1/2 only. `.deb`, Flatpak and plain ELF are ignored on purpose.
* Integration extracts two or three files from the image. For a 300 MB AppImage
  that takes about a second the first time the file appears; nothing happens
  afterwards.
* No MIME handlers are registered (`application/vnd.appimage`,
  `x-scheme-handler/*`) — menu entries and icons only.
* Foreign `.desktop` files are never touched. If you already have a hand-written
  entry for the same AppImage, you will see two in the menu.
* An SVG icon stays an SVG: there is no PNG converter inside.

## Uninstall

```bash
app_image_icons remove
```

Stops the service, deletes `~/.config/systemd/user/app-image-icons.service` and
every `.desktop`/icon carrying the marker. Your own entries are left alone.

## Releasing

```bash
scripts/release.sh
```

Builds the static binary, checks that the tree is clean and pushed, tags
`v<version>` from `Cargo.toml`, and publishes a GitHub release with `gh`,
attaching the binary and its checksum. Release notes are the commit subjects
since the previous tag — GitHub's `--generate-notes` only reports pull
requests, and this repository is pushed to directly.
