# GPExit

GPExit is a desktop app for taking control of your Google Photos archive. Import Takeout ZIP files, browse your photos, correct capture dates, review cleanup suggestions, and create encrypted annual backups. All processing happens locally on your computer. The interface is available in English (default) and Italian; switch it in Settings.

## Get started

Install the package for your system from [Releases](https://github.com/gregogalante/gpexit/releases):

| System | Package |
| --- | --- |
| macOS, Apple Silicon | `macos-arm64.dmg` |
| macOS, Intel | `macos-x64.dmg` |
| Windows, x64 | `windows-x64-setup.exe` or `windows-x64.msi` |
| Linux, x64 | `linux-x64.AppImage` or `linux-x64.deb` |

### Opening GPExit on macOS

GPExit is not yet notarized by Apple, so macOS blocks the first launch with a message that the app cannot be verified or is damaged. Drag GPExit to Applications, then allow it once in either way:

- Try to open GPExit, then go to **System Settings → Privacy & Security** and click **Open Anyway**.
- Or run in Terminal:

  ```sh
  xattr -dr com.apple.quarantine /Applications/GPExit.app
  ```

Later launches open normally. Verify the download against `SHA256SUMS.txt` before allowing it.

On first launch, choose your **archive folder**: the one that holds your yearly ZIP files, or an empty one. GPExit keeps in it:

- **`2013.zip`, `2014.zip`, …:** Your archive, one ZIP per year.
- **Gallery:** The working copy of the years you are using.
- **Previous versions:** The ZIP files replaced by an update, until you delete them.

Choosing a folder does not change its contents, and changing it later does not move anything. If an earlier version used three folders, choose the one with your yearly ZIP files; the others are not touched. Passwords are never saved in settings or logs.

### Add new photos to your archive

Everything happens in **Archive**:

1. Choose the new Takeout ZIP files. They can stay in Downloads.
2. Enter your archive password, if it has one.
3. Click **Load new photos**. GPExit opens only the years those photos belong to and recognizes the ones you already have.
4. Review them in **Gallery** if you like, then click **Update archive**.
5. Optionally click **Empty the gallery** to free the space taken by the working copy.

If your last backup was in mid-2026, only `2026.zip` is read and rewritten; older years stay closed. Under **Your years** you can open any other year to browse, correct, or clean up its photos.

Each new ZIP is read back before it takes the place of the old one, and the update stops without changes if an archived photo is neither in the gallery nor in the trash. Photos you removed are remembered in `.gpexit-removed.json` and do not return with the next Takeout. Metadata files that match no photo are not carried into rewritten ZIP files. An archive keeps the password it was created with.

The gallery can be emptied only when everything in it is saved. Its trash stays, and so do the photos you marked to keep: they are recognized when you open their year again.

### External disks

Choose a folder on the disk; APFS and exFAT both work. If the disk is disconnected, GPExit pauses and resumes when it returns; start an interrupted import again to complete it. Quit GPExit before ejecting: it holds a lock on the gallery while open.

## Import and organize

GPExit supports AES and traditional ZipCrypto archives, associates Google JSON metadata across the ZIP files loaded together, and organizes media by year, month, and type. SHA-256 deduplication avoids storing identical media twice. Streaming extraction uses four workers and checkpoints completed work for resume.

Folder statistics show logical file sizes and file counts, and how much of the gallery disk is used by GPExit, used by other files, and free. Activity shows progress and the latest 500 log lines for the current session. Tasks can be cancelled; closing GPExit requests cancellation and waits for cleanup.

## Browse and correct dates

Filter the gallery by year, month, and review status. Inspect a photo, mark it to keep, or move it with its metadata to recoverable trash. Restore files from Trash without overwriting existing files.

Date review compares filename timestamps, Google metadata, and supported original EXIF dates. Manual corrections move the media and JSON together, update `photoTakenTime`, preserve its first original value in `gpexitOriginalPhotoTakenTime`, and record `gpexitDate`. These corrections remain portable without the SQLite database. Export the review as CSV through the native save dialog.

Manual decisions take priority over inferred dates. Google timestamps use UTC; choosing a new calendar date preserves the existing UTC clock, or uses midnight when no valid clock exists.

JPEG, PNG, GIF, WebP, TIFF, and BMP have cached image previews. Other formats remain available for archive operations and metadata review. Video playback depends on system WebView codecs. Thumbnails are generated on demand with bounded decoding and an approximately 512 MiB cache outside the gallery.

## Assisted cleanup

GPExit offers three local review tools:

- **Double shots:** Photos that look alike and were taken within a minute of each other, or at any time. GPExit recommends the sharpest one, or the largest file when they are equally sharp. Keep it and select the others, or keep them all.
- **Large files:** Photos and videos above a chosen size, largest first.
- **Low detail:** Photos with low estimated thumbnail sharpness.

Run photo analysis to populate visual suggestions. No models are downloaded and no photos are uploaded. Analysis results are cached incrementally; unchanged photos reuse their results after restarting.

Suggestions need human review: similar photos may contain different moments, and low detail does not prove blur. No files are preselected. Select files or the alternatives to a photo and review the count and size before moving them to recoverable trash. Files marked to keep are protected. Bulk operations support cancellation and reject stale selections. GPExit does not permanently delete media.

## Yearly ZIP files

Yearly archives are ZIP64 files, optionally encrypted with AES-256; a new archive asks for its password twice. An interrupted update does not replace existing ZIP files.

The yearly ZIP files hold your photos, metadata, and date corrections. Back up the **Gallery folder too, including hidden files**, only if you want to keep review marks and recoverable removals:

```text
Gallery/
  YYYY/MM/photos/...
  YYYY/MM/videos/...
  .gpexit-dates.sqlite3
  .gpexit-progress.sqlite3
  .gpexit-cleanup.sqlite3
  .gpexit-library.sqlite3
  .gpexit-trash/...
```

Trash is excluded from browsing and from updated ZIP files. Photo/JSON pairs carry date corrections independently of SQLite; yearly ZIP files also include the manual-date manifest. Cleanup analysis is derived data and can be rebuilt.

GPExit locks the selected gallery to prevent concurrent app instances from modifying it. Avoid modifying gallery contents with another archive tool while a task is running.

## Build and develop

Requires Rust 1.91 or newer and [Tauri platform prerequisites](https://v2.tauri.app/start/prerequisites/). The interface is bundled with the app; no Node installation, frontend build, HTTP server, or separate runtime is needed.

```sh
cargo run --locked
```

For a local macOS app:

```sh
cargo install tauri-cli --version 2.12.4 --locked
scripts/bundle-macos.sh
```

Output: `target/release/bundle/macos/GPExit.app`. Other platform packages and release signing are covered in [Release builds](docs/releasing.md).

Run verification:

```sh
cargo test --locked --all-targets
cargo clippy --all-targets --locked -- -D warnings
cargo fmt -- --check
```

The engine can also be tested without the native WebView:

```sh
cargo test --no-default-features --locked --all-targets
```

Integration tests use temporary synthetic archives and cover encryption, deduplication, metadata association, resume, date corrections, trash and restore, persistence, locks, previews, cleanup, IPC, and cancellation. Development probes in `examples/` support interoperability and performance checks.

On macOS, settings are stored in `~/Library/Application Support/it.gpexit.desktop/folders.json`; previews are under `~/Library/Caches/it.gpexit.desktop/previews`. `GPEXIT_CONFIG_DIR` and `GPEXIT_CACHE_DIR` override these locations for isolated tests. Other systems use their platform application directories.

See [AGENTS.md](AGENTS.md) for source structure and development conventions.
