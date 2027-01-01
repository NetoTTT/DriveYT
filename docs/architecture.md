# DriveYT architecture

DriveYT is a native desktop wrapper around YouTube Studio that treats a channel as a video drive: a batch upload queue, optional safe deletion of local files after processing is confirmed, virtual folders (optionally mirrored to playlists), a paged/filtered/sorted video list, and single or bulk editing of details, thumbnails and visibility. It does not use the YouTube Data API. The app drives the **user's own browser session** on YouTube Studio and calls Studio's internal `youtubei/v1/*` endpoints from inside the page. Source material: [studio/README.md](studio/README.md).

## 1. Components

```
+---------------- crates/app (Slint, thin) ----------------+
|  ui/pages/*.slint  ui/components/*.slint   glue.rs        |
+--------------------------|-------------------------------+
                           v  AppService facade + view models
+---------------- crates/core (pure domain) ---------------+
| queue state machine | Store (SQLite) | RateLimiter        |
| verification/deletion rules | folders | settings          |
| StudioDriver trait (async)  | MockDriver                  |
+--------------------------|-------------------------------+
                           v
+---------------- crates/studio ---------------------------+
| CdpStudioDriver (chromiumoxide) | payloads.rs | bridge.js |
| ChromeLaunch helper | HTTP thumbnail fetcher              |
+--------------------------|-------------------------------+
                  CDP on 127.0.0.1
        dedicated Chrome profile -> studio.youtube.com
```

- **core** has no UI or browser dependencies. `AppService` is the only API the UI uses; it returns view-model friendly data (`viewmodel.rs`). Bulk operations live in `service/bulk.rs`.
- **StudioDriver trait**: preflight, list/get videos, resumable upload, create video, metadata and thumbnail updates, delete, playlist create/delete/list/add/remove. `MockDriver` implements it for tests and `--mock` runs.
- **CdpStudioDriver**: connects to a Chrome started with `--remote-debugging-port`, keeps one Studio tab and runs the bridge via `Runtime.evaluate`. All request bodies are built in `payloads.rs` and parsed leniently (serde defaults, unknown fields ignored).
- **In-page bridge** (`window.__driveyt`): wraps `fetch` to `youtubei/v1/*` using `ytcfg`; the page adds cookies and SAPISIDHASH itself. Rust never reads or stores tokens.
- **app** only holds `.slint` files and glue, so the UI can be redesigned without touching core or studio.
- A WebView-based driver remains a possible future backend; it is not implemented.

## Running modes

- `--mock`: 137 fake videos, in-memory store, no network.
- `--cdp <url>` or `DRIVEYT_CDP=<url>`: Studio mode against a DevTools endpoint (default `http://127.0.0.1:9222`).
- No flag: backend and URL from saved settings.
- Settings has a **Launch Chrome** helper (`crates/studio/src/launch.rs`) that starts Chrome with `--remote-debugging-port`, `--remote-debugging-address=127.0.0.1` and a dedicated `--user-data-dir` (default `<data dir>/chrome-profile`), opening Studio. The user's normal Chrome profile is never driven.

## Data location

`%APPDATA%\DriveYT` (fallback `$HOME/DriveYT`): `driveyt.db` (SQLite), `thumbnails/`, `chrome-profile/`. Mock mode keeps only settings on disk.

## 2. Session and auth

- Auth = the browser's Google session. DriveYT never sees passwords or cookies.
- **Preflight** before every job batch (see session-and-account.md): read `ytcfg` `CHANNEL_ID`, `DATASYNC_ID`, client name `WEB_CREATOR`/62, role; compare with the bound profile stored in SQLite. Mismatch or signed out -> pause queue, show "open Studio and pick channel <name>".
- Session expiry (HTTP 401, redirect to `accounts.google.com`): mark jobs `blocked_auth`, pause, resume on next successful preflight.
- `clientVersion` is read live from `ytcfg` each session; never hardcoded.

## 3. Upload queue and resumable uploads

Job states: `queued -> uploading -> created -> metadata_set -> processing -> verified -> local_deleted` plus `failed`, `blocked_auth`, `blocked_limit`.

Per file (upload-flow.md):
1. Compute size, SHA-256, duration (ffprobe) and store.
2. `POST https://upload.youtube.com/upload/studio` with `X-Goog-Upload-Protocol: resumable`, `Command: start`, `frontendUploadId` -> save `X-Goog-Upload-URL` in SQLite.
3. Send chunks (e.g. 8-16 MiB, multiple of 256 KiB) with `Command: upload` and `X-Goog-Upload-Offset`; last chunk `upload, finalize` -> `scottyResourceId`. On crash/restart use `Command: query` to get the committed offset and continue.
4. `youtubei/v1/upload/createvideo` with `scottyResourceId`, `frontendUploadId`, `initialMetadata` (title, description, privacy `PRIVATE` or `UNLISTED`), `channelId` -> `videoId`, persisted immediately.
5. `video_manager/metadata_update` for description tags/playlist, check per-field `resultCode`.

Moving bytes: the page cannot read local files directly. Options, in order: (a) Rust streams chunks into the page over CDP (`Runtime.evaluate` with base64 chunks, or `Fetch.fulfillRequest` interception serving a local URL the page fetches); (b) `DOM.setFileInputFiles` on the upload dialog file input and let Studio upload (most robust to protocol change, least control); (c) Rust performs the upload request itself with headers obtained from the page (only if no attestation is needed). Start with (b) as a fallback and (a) as the main path; decide after one observed real upload.

Concurrency: 1 active upload by default (configurable to 2), one Studio tab.

## 4. Confirming processing before deleting the local file

Local deletion is optional and never immediate. Follow upload-completion-signals.md. Poll `list_creator_videos` (filtered to the id, or paged) and require **all**:
- `status == VIDEO_STATUS_PROCESSED`
- `videoResolutions.statusSd == RESOLUTION_STATUS_DONE` (and HD done, or final after a timeout, for HD sources)
- checks summary `COMPLETED`; no `processingProgress`
- `lengthSeconds` within about 1 s of local duration
- not `FAILED`/`REJECTED`, not missing
Optional strong mode: download via the row's `downloadUrl` and compare duration/size (hash only if the original is served byte-exact, open question). Deletion is decided by `DeletionPolicy`: only for jobs with local delete enabled, only after `verified_at` + grace period (default 24 h), only if a fresh channel read still verifies and the local size still matches, and into the OS recycle bin by default (configurable). Poll backoff: 30 s, 1 min, 5 min, then every 15 min, max 48 h before flagging.

## 5. Local store (SQLite)

Tables: `profiles`, `folders` (virtual tree, optional mirrored playlist), `videos` (cached channel rows), `folder_videos`, `upload_jobs` (state, upload URL, committed offset, per-job metadata, delete flag, verification timestamps), `job_events`, `playlist_mirror`, `rate_state` (persisted limiter buckets and daily count), `settings`. See `crates/core/src/store.rs`.

Folders are app-level: a video can be filed in folders without changing anything on YouTube. When mirroring is enabled for a folder, DriveYT creates a playlist and keeps its items in sync with the folder contents.

## 6. Rate limiting

- Token buckets per action class (defaults): reads 30/min, writes 10/min, upload start 1 per 3 min, deletes 5/min, up to 20 s jitter, daily upload cap 50. State is persisted in `rate_state`.
- Respect YouTube's own daily upload limit: on limit error (upload-errors-and-limits.md) set `blocked_limit` until the next day, never retry in a loop.
- Exponential backoff with cap on 429/5xx; stop the whole queue after N consecutive failures.
- Human-like pacing and the single tab keep behavior close to a user working in Studio.

## 7. Resilience to change

- Endpoint layer isolated in the JS bridge plus a Rust schema module; responses parsed leniently (`serde` with defaults, unknown fields ignored), raw JSON kept for debugging.
- Startup self-test (read-only): preflight + one `list_creator_videos` page; failure switches to DOM mode or disables writes.
- DOM fallback uses ids/tag names/test-ids (never localized text), as recorded in the studio notes.
- Version the bridge; record the `clientVersion` seen with each error.

## 8. Risks

- **ToS**: automating Studio and using undocumented internal endpoints likely violates YouTube Terms (automated access, using the service as generic storage). Risk of strikes, upload restrictions or channel termination; data could be lost. Mitigate: user-visible warnings, private/unlisted only, never delete the local copy by default, encourage a dedicated channel, keep the DB exportable.
- **Endpoint/UI changes**: `youtubei` and Studio DOM change without notice; botguard may start gating in-page calls differently. Mitigate as in section 7.
- **Re-encoding**: YouTube transcodes; the stored video is not the original file. "Download original" is not guaranteed byte-exact, so DriveYT is a lossy archive unless verified otherwise. Non-video files are out of scope.
- **Content ID / policy takedowns** can remove or block videos after verification. Periodic re-check of stored videos.
- **Account security**: CDP port exposes the whole browser profile to local processes. Bind to localhost, prefer a dedicated Chrome profile, close the port when idle.
- **Limits**: daily upload caps and the 15-minute cap on unverified accounts.

## 9. Status and unverified parts

Implemented and tested against `MockDriver` and fixture JSON: queue, verification, deletion, rate limiting, folders and playlist mirror, bulk edit, thumbnails, settings, Chrome launch.

Not yet verified against a real Studio session: the resumable upload protocol and headers, `createvideo` body/response, metadata and thumbnail update bodies, delete endpoint, playlist endpoints, processing progress fields, and error/limit enums. The full list is in [studio/unverified.md](studio/unverified.md). These must be confirmed with a consented capture before trusting writes on a real channel.
