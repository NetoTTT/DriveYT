# DriveYT

A native desktop wrapper around YouTube Studio that makes your channel feel like a video drive.

DriveYT is built with **Rust** and **Slint**. It does not use the YouTube Data API: it drives your own signed-in browser session on `studio.youtube.com` and calls Studio's internal `youtubei/v1` endpoints from inside the page.

## Features

- **Upload queue**: drop many files (or folders) at once; they upload automatically with resumable chunks, rate limiting and a configurable number of concurrent uploads. Per-job title, description and visibility can be edited before upload.
- **Safe local delete**: optionally remove the local file, but only after the upload is verified as processed on YouTube, after a grace period, and (by default) into the OS recycle bin.
- **Virtual folders**: organize channel videos in a local folder tree (create, rename, move, drag and drop), optionally mirrored to a playlist per folder.
- **Video list**: pagination, filter, sort, thumbnails, multi-select.
- **Editing**: title, description, visibility and thumbnail, individually or in bulk.

## Crate layout

| Crate | Role |
|---|---|
| `crates/core` | Pure domain: models, upload queue state machine, SQLite store, rate limiter, verification and deletion rules, folder tree, the async `StudioDriver` trait, a `MockDriver`, and the `AppService` facade the UI calls. No UI or browser dependencies. |
| `crates/studio` | `CdpStudioDriver` over CDP (chromiumoxide), the in-page JS bridge (`window.__driveyt`), endpoint payloads in one module, and the Chrome launch helper. |
| `crates/app` | Thin Slint UI: `.slint` pages/components plus glue binding to the facade. |

## Running

Requires stable Rust.

```sh
cargo build --workspace
cargo test --workspace
cargo run -p driveyt-app -- --mock                          # fake channel, no YouTube access
cargo run -p driveyt-app -- --cdp http://127.0.0.1:9222     # real Studio via Chrome DevTools
```

Without flags the backend saved in Settings is used (Mock by default). `DRIVEYT_CDP=<url>` also selects Studio mode for one run.

For Studio mode, use **Launch Chrome** in Settings. It starts a separate Chrome with `--remote-debugging-port` bound to `127.0.0.1` and a dedicated profile (`<data dir>/chrome-profile` unless overridden), opens Studio, and you sign in once there. Your everyday Chrome profile is never used. The exact command line is shown in Settings.

## Data

Stored under `%APPDATA%\DriveYT` (or `$HOME/DriveYT`):

- `driveyt.db`: SQLite store (settings, folders, video cache, upload jobs and events, playlist mirror, rate-limit state).
- `thumbnails/`: thumbnail cache.
- `chrome-profile/`: default profile for the launched Chrome.

In `--mock` mode only settings are persisted; everything else is in memory.

## Safety

- Local files are deleted only when enabled per job, after a fresh read confirms the video is processed (SD/HD transcodes done, checks complete, duration within tolerance, size unchanged), after the grace period (default 24 h), and into the recycle bin by default.
- Rate limits per action class and a daily upload cap; limit errors pause the queue instead of retrying.
- The channel bound to the session is checked before work; auth loss pauses the queue.

## Limitations

Studio endpoint shapes for uploads, createvideo, metadata updates, deletes and playlists are built from partial observation and have only been tested against fixtures. See [docs/studio/unverified.md](docs/studio/unverified.md). Automating Studio may conflict with YouTube's Terms of Service; use a dedicated channel and keep local copies.

More: [docs/architecture.md](docs/architecture.md), [docs/studio](docs/studio).

## License

[GPL-3.0](LICENSE)
