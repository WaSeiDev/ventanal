# Ventanal

**English** · [Español](README.es.md)

A file explorer for Linux (Wayland), written in Rust and GTK4, with a layout that feels familiar if
you come from Windows. *Ventanal* is Spanish for a large window.

[![Tests](https://github.com/WaSeiDev/ventanal/actions/workflows/tests.yml/badge.svg?branch=main)](https://github.com/WaSeiDev/ventanal/actions/workflows/tests.yml)

![Ventanal with two tabs, thumbnails and the preview pane](docs/screenshot.png)

> Independent project, not affiliated with or endorsed by Microsoft. Windows is a trademark of the
> Microsoft group of companies.

## Features

- **Tabs**, with drag and drop of files between them. "View" has an option to reopen them next time.
- **Thumbnails and previews** of images, videos, PDFs and text.
- **Quick look:** `Space` shows the file large and the arrows move to the next one.
- **Home page** with pinned folders and recent files.
- **Search** in subfolders, with filters by type, date and size, and **grouping** by date, type or size.
- **Compress and extract:** creates ZIP, 7z, TAR.GZ and GZIP; also opens RAR and other TAR files.
- **Copy and move** with a floating window showing speed, time left and the current file.
- **Shortcuts** (symbolic links) from the context menu.
- **Batch rename** (`F2`): find and replace or number, with a preview of the result.
- **Path bar:** middle-click to open in a new tab, drop files onto it and get suggestions as you type.
- **Templates:** "New" offers the files in your Templates folder.
- **Recycle bin**, including those of other disks, and undo.
- **Disks and USB drives** in the sidebar, and "Show in folder" from other programs.
- In **English and Spanish**.

## Install

This is a young project, tested mostly on Arch Linux (CachyOS) with KDE Plasma. Keep backups of
anything important.

You need Rust ≥ 1.92, GTK ≥ 4.16 and libadwaita ≥ 1.7. On Arch and its derivatives:

```sh
sudo pacman -S --needed rust gtk4 libadwaita bubblewrap 7zip libarchive poppler ffmpegthumbnailer
```

| Package | What for | Without it |
|---|---|---|
| `bubblewrap` | Isolating the programs that read untrusted files | No thumbnails, image previews, compressing or extracting |
| `7zip` | ZIP, 7z, RAR, GZIP | Can't be opened or created |
| `libarchive` | TAR files | Can't be opened or created |
| `poppler` | PDF | No thumbnail or preview |
| `ffmpegthumbnailer` | Video and audio | No thumbnail or preview |

On Fedora, 7-Zip comes without RAR support. Ventanal then uses `libarchive`, which can't open
password-protected or split RAR files.

Package names differ on other distributions. The automated tests also run on Fedora; others haven't been
tested.

Then, in the project folder:

```sh
./install.sh              # builds and installs for your user only
./install.sh --uninstall  # removes it
```

To try it without installing: `cargo run --release`, or `cargo run --release -- ~/Downloads`.

## Shortcuts

| Shortcut | Action |
|---|---|
| Ctrl+T / Ctrl+W / Ctrl+Tab | New tab / close / next |
| Ctrl+N | New window |
| Alt+← → ↑, Backspace | Back, forward, up; back |
| Ctrl+L, F4 | Type a path |
| Ctrl+F, F3 | Search in the folder |
| Ctrl+C / X / V / Z | Copy, cut, paste, undo |
| Ctrl+Shift+C | Copy as path |
| Ctrl+Shift+N | New folder |
| Space | Quick look |
| F2, Del, Shift+Del | Rename, recycle bin, delete permanently |
| Ctrl+H | Show hidden items |
| Drag onto a tab | Move there; hover to open it |
| Alt+P | Preview pane |
| F5, Alt+Enter | Refresh, properties |
| Type letters | Jump to the item starting with them |

## Security

- Images, videos, audio and PDFs are read in a process confined with `bwrap`: no network, no access to
  your files and nowhere to write. If `bwrap` is missing or doesn't work, they have no thumbnail or
  preview.
- `7z` and `bsdtar` are confined too: they only read what is being compressed or extracted (when
  compressing, the folders that contain it) and only write to a temporary folder next to the
  destination.
- Extraction stops and asks if the contents take up more than 1 GB and more than 100 times the size of
  the archive, or if something in it can't be measured. The disk is never filled completely.
- Names with characters that reverse the text direction are shown with "�".

To report a vulnerability, read [SECURITY.md](SECURITY.md).

## Contributing

The code, its comments and the interface strings are written in Spanish; translations live in `po/`.
To add a language, for example French:

1. `po/update.sh && msginit -i po/ventanal.pot -l fr -o po/fr.po` (needs `gettext`)
2. Translate `po/fr.po` by hand or with Poedit. Anything left empty is shown in English.
3. Add `("fr", include_str!("../po/fr.po"))` to `CATALOGS` in `src/i18n.rs`.

`LANGUAGE=fr ventanal` tries a language without changing the system's. `cargo test` checks the
translations as well as the code. There is a guide to the source files in the
[Spanish README](README.es.md#código).

## License

Ventanal is free software: you can use, modify and distribute it under the GNU General Public License,
version 3 or, at your option, any later version. It comes with no warranty. See [LICENSE](LICENSE).

It includes no third-party fonts or icons: it uses those installed on the system.
