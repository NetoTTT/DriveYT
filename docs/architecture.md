# DriveYT architecture

DriveYT is a native desktop wrapper around YouTube Studio that treats a channel as a video drive: a batch upload queue, optional safe deletion of local files after processing is confirmed, virtual folders (optionally mirrored to playlists), a paged/filtered/sorted video list, and single or bulk editing of details, thumbnails and visibility. It does not use the YouTube Data API. The app drives a **browser session on YouTube Studio** (by default DriveYT's own embedded webview and profile) and calls Studio's internal `youtubei/v1/*` endpoints from inside the page. Source material: [studio/README.md](studio/README.md).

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
| BridgeDriver<P: PageEval> | payloads.rs | bridge.js       |
|   WebviewPage (default)   |   CdpPage (advanced)          |
| ChromeLaunch helper | HTTP thumbnail fetcher              |
+-------------|-----------------------------|--------------+
   crates/app/src/webview (wry)        CDP on 127.0.0.1
   WebView2 / WebKitGTK, DriveYT      dedicated Chrome profile
   profile -> studio.youtube.com      -> studio.youtube.com
```

- **core** has no UI or browser dependencies. `AppService` is the only API the UI uses; it returns view-model friendly data (`viewmodel.rs`). Bulk operations live in `service/bulk.rs`.
- **StudioDriver trait**: preflight, list/get videos, resumable upload, create video, metadata and thumbnail updates, delete, playlist create/delete/list/add/remove. `MockDriver` implements it for tests and `--mock` runs.
- **BridgeDriver**: implements `StudioDriver` once, over a `PageEval` (evaluate a bridge expression, read the session channel, send chunk bytes). Logs each backend call (endpoint, status, duration, error text) to the file log.
- **WebviewStudioDriver** (default live mode, see "WebviewDriver" below).
- **CdpStudioDriver** (advanced): connects to a Chrome started with `--remote-debugging-port`, keeps one Studio tab and runs the bridge via `Runtime.evaluate`. All request bodies are built in `payloads.rs` and parsed leniently (serde defaults, unknown fields ignored).
- **In-page bridge** (`window.__driveyt`): wraps `fetch` to `youtubei/v1/*` using `ytcfg`; the page adds cookies and SAPISIDHASH itself. Rust never reads or stores tokens.
- **app** only holds `.slint` files and glue, so the UI can be redesigned without touching core or studio.

## WebviewDriver

DriveYT does not depend on the user's browser. The default live backend is an embedded webview via `wry` (WebView2 on Windows, WebKitGTK on Linux) with a DriveYT-owned profile: `%APPDATA%/DriveYT/webview-profile` on Windows, `$XDG_DATA_HOME/DriveYT/webview-profile` (or `~/.local/share/...`) on Linux.

- **Split**: `crates/studio/src/webview.rs` is the platform-free driver side (`WebviewPage`, `PageLink`, `Pending`, `FileTokens`, `WebviewPort` trait). `crates/app/src/webview/` owns the wry webviews on the UI thread (`mod.rs` common, `windows.rs`, `linux.rs`).
- **Call flow**: tokio task -> `WebviewPage::eval` registers a request id and a oneshot in `Pending` -> `UiPort` hands the script to the UI thread with `slint::invoke_from_event_loop` -> `evaluate_script` of the hidden Studio webview runs `wrap_script(id, expr)` (bridge.js + the call) -> the page posts `{id, ok, value|error}` through `window.ipc.postMessage` -> the ipc handler resolves the oneshot. Calls time out (60 s; chunks scale with size, min 120 s). If the page is not loaded the port fails the request at once. A page navigation (`PageLoadEvent::Started`) fails every pending call and forgets the cached channel.
- **Hidden webview**: Windows: a 1x1 invisible child of the main window (`build_as_child`). Linux: an off-screen GTK popup window, GTK pumped from a Slint timer.
- **Shared environment**: on Windows every WebView2 (hidden Studio, sign-in window) is built on ONE `ICoreWebView2Environment` (`with_shared_env`); otherwise closing the sign-in window crashes msedgewebview2 and the Studio webview.
- **Upload bytes**: the page cannot read local files. For each chunk the driver grants a single-use token bound to (path, offset, len) in `FileTokens`, and bridge.js `uploadChunkFrom` fetches `https://driveyt.localhost/file/<token>` (Windows, `with_https_scheme`) or `driveyt://localhost/file/<token>` (Linux) from the async custom protocol handler, then POSTs the bytes to the resumable URL. The token is revoked when the call returns; unknown tokens are 403, out-of-file ranges 416, nothing but granted ranges can be read. If the page cannot fetch the protocol (error marker `DRIVEYT_SOURCE_FAILED`), the driver falls back to inlining the chunk as base64 for the rest of the run. Resumable offsets/query logic is unchanged.
- **Session**: `window.__driveyt.session()` returns host, `LOGGED_IN`, `CHANNEL_ID`, `DELEGATION_CONTEXT.externalChannelId` and role. Not on studio.youtube.com, not logged in or no channel -> `AuthRequired` (yellow "not signed in"); delegation channel differing from `CHANNEL_ID` -> error.
- **Sign-in**: when the session is not signed in the app shows "Connect your YouTube account". "Sign in" opens a visible DriveYT window (same profile and environment) on `accounts.google.com/ServiceLogin?service=youtube&continue=https://studio.youtube.com/`. DriveYT never types or submits anything. When that window finishes loading a studio.youtube.com page it is closed, the hidden Studio webview reloads, and the finished load triggers a connection check (green on `LOGGED_IN` + channel). Settings has "Switch account" and "Sign out" (clears the profile's browsing data, then reloads Studio).
- **Safety**: the first start with a live backend pauses every watched folder once (`Settings.live_guard_done`) and shows "Watched folders were paused. Resume them when you are ready." Local delete stays off unless the user enabled it.
- **Log**: `%APPDATA%/DriveYT/logs/driveyt.log` (rotated at 5 MB to `driveyt.log.1`): backend calls, webview lifecycle and queue state transitions. Never cookies, tokens, upload URLs or request bodies.

## Running modes

- `--mock`: 137 fake videos, in-memory store, no network.
- `--webview`: built-in browser backend (the default live mode in Settings).
- `--cdp <url>` or `DRIVEYT_CDP=<url>`: advanced Chrome mode against a DevTools endpoint (default `http://127.0.0.1:9222`).
- No flag: backend and URL from saved settings.
- Settings picks Mock / Built-in browser / Chrome (CDP, advanced). Saved `backend=studio` from older versions migrates to the built-in browser. The advanced Chrome card has a **Launch Chrome** helper (`crates/studio/src/launch.rs`) that starts Chrome with `--remote-debugging-port`, `--remote-debugging-address=127.0.0.1` and a dedicated `--user-data-dir` (default `<data dir>/chrome-profile`), opening Studio. The user's normal Chrome profile is never driven.

## Data location

`%APPDATA%\DriveYT` (fallback `$HOME/DriveYT`): `driveyt.db` (SQLite), `thumbnails/`, `logs/`, `webview-profile/` (Windows), `chrome-profile/` (CDP mode only). Mock mode keeps only settings on disk.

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
