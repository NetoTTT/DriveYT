# DriveYT status

DriveYT is a native desktop wrapper of YouTube Studio that makes a channel feel like a video drive. It drives the user's own signed-in Chrome session on studio.youtube.com through CDP and youtubei/v1 calls made inside the page. It does not use the YouTube Data API.

## Implemented

### crates/core (pure domain, no UI, no browser)
- Models: Profile, Video, Folder, UploadJob, NewUploadJob, JobEvent, Visibility, UploadState.
- SQLite store (rusqlite bundled, migrations via `user_version`): profiles, folder tree (cycle-checked moves, case-insensitive sibling names, per-folder auto-delete with inheritance), folder membership, video cache with search/filter/sort/paging, upload jobs and events, playlist mirror table, rate state, settings.
- Upload queue state machine (`queue.rs`): queued, uploading, created, metadata_set, processing, verified, local_deleted, plus failed, blocked_auth, blocked_limit, cancelled. Resumable uploads with crash resume, backoff retries, concurrency limit, circuit breaker, pause/resume, live config updates.
- Verification rules (`verification.rs`) and safe local deletion (`deletion.rs`): fresh recheck, 24 h grace period, size match, recycle bin by default.
- Rate limiter (`rate_limit.rs`): token buckets per action class, daily upload cap, YouTube-reported limit blocks, jitter, persisted daily state.
- Media probe (`media.rs`): MP4/MOV duration.
- Thumbnails (`thumbnails.rs`): validation and local cache.
- Settings (`settings.rs`), view-model helpers (`viewmodel.rs`), folder tree helpers (`folders.rs`).
- `StudioDriver` trait and `MockDriver` (uploads, processing, playlists, delete, thumbnails, session states, injected failures).
- Audience: `made_for_kids` on jobs (default false, sent on every upload), cached per video, optional in `VideoMetadata`.
- Bulk edit (`BulkEdit`: visibility, audience, add to folder) applied video by video through `set_metadata`, never through Studio's bulk-edit jobs; skips no-ops, halts on auth/limit/rate errors, emits `BulkProgress`.
- Watched folders (`service/watch.rs`, `store/watch.rs`, migration 7): a watched local folder becomes a DriveYT folder and its subfolders nested DriveYT folders. Polled every 5 s by the app; a video file is enqueued once its size and mtime are unchanged between two scans. `watch_files` remembers rel_path + size + mtime per file, so nothing uploads twice, also across restarts and after finished jobs are cleared; a file that changes size/mtime later is uploaded again. Options per watch (visibility, made for kids, title from file name, delete local after verified, parent DriveYT folder) default from Settings. Pause, resume and remove (keeps files, folders and jobs). `watched_files` groups files as Waiting, Uploading, Uploaded on disk, Uploaded and removed.
- Video identity (`identity.rs`, migration 11, see `docs/ideas/video-identity.md`): content id = first 160 bits of BLAKE3 over the file, lowercase base32 (32 chars), hashed while chunks are sent (background full hash only after a resume gap over 64 MiB). Fingerprint = BLAKE3 of size + first/middle/last 4 MiB, computed by the queue on a background thread before the upload starts (jobs from enqueue and watched folders alike), kept in the `fingerprints` table (fingerprint -> content id); videos and jobs store the content id. A fingerprint hit (or, after a reinstall, any channel id with no local fingerprint) triggers a background full hash; a confirmed match links the job to the existing video (state verified, `linked`, no upload, local file kept; watched files show as Uploaded). Marker: tag `dyt<id>` and last description line `dyt:<id>`, sent in createvideo when the id is known before the upload and always in the first metadata_update. Edits (details, bulk) strip the line from what the user sees and re-append exactly one. Sync parses tags/description from list results and calls `get_creator_videos` (up to 25 per refresh, rate limited) for listed videos that came without both. Enqueue flags unmarked channel videos with the same title and duration (within 1 s) as `possible_duplicates`, never blocks.
- Upload limit notice: `QueueSnapshot.upload_limit` (resume time, local cap vs YouTube). The limiter counts uploads per UTC day, so both the local cap and a YouTube-reported block resume at the next UTC midnight (or a later retry time on blocked jobs). YouTube's real reset window is unknown; this is an estimate.
- Folder persistence (`folder_index.rs`, `service/persist.rs`, `store/persist.rs`, migration 12, see `docs/ideas/folder-persistence.md`): permanent base62 folder ids from a per-profile counter (existing folders numbered in id order); the tree is written to private "DriveYT index" playlists (`dyt1 n/m` plain or `dyt1z` zlib+base64, 4900-char parts, spill and shrink), debounced 10 s; memberships go into each video's marker (`dyt:<id>.<folder ids>`, `dyt:-.<ids>` without content id) through queued, coalesced per-video saves run by `run_persist_tick` in the app loop, with 60 s backoff and status-bar text. Refresh rebuilds folders and memberships from the channel (fresh install) or merges by the documented rule.
- `AppService` facade: video list and refresh, folders and counts, Unfiled view, breadcrumbs, playlist mirroring (link/unlink/resync), bulk ops, metadata and thumbnail edits, enqueue with job editing, queue snapshot and control, settings, connection polling, events.

### crates/studio (Studio drivers)
- `BridgeDriver<P: PageEval>`: one `StudioDriver` implementation over a page evaluator, with per-call file logging.
- `WebviewStudioDriver` (default live backend): request-id correlation over `window.ipc`, timeouts, single-use file tokens served through the `driveyt` custom protocol, inline base64 fallback. Webview host in `crates/app/src/webview/` (wry; WebView2 shared environment on Windows, WebKitGTK on Linux).
- `CdpStudioDriver` (advanced) over chromiumoxide, connecting to Chrome on a debug port (default `http://127.0.0.1:9222`).
- In-page bridge `window.__driveyt` (`bridge.js`): youtubei/v1 calls with SAPISIDHASH auth, resumable upload start/query/chunk.
- `payloads.rs`: all endpoint names and bodies, lenient parsing, error mapping to `CoreError`.
- `launch.rs`: Chrome command line with a dedicated DriveYT profile. `thumbs.rs`: allowlisted thumbnail fetcher.

### crates/app (Slint, thin)
- Pages: sidebar (folder tree, Unfiled, breadcrumb, playlist link), video list (paging, search, filters, sort, checkboxes, thumbnails), details editor, upload queue (progress, inline job editor, pause banner, OS file drop), settings (backend selector, connection, sign in / switch account / sign out, log path, advanced Chrome card), "Connect your YouTube account" screen, watched-folder pause notice.
- Components: selection bar (N selected, Edit, Delete, Clear), bulk edit dialog (visibility, audience, add to folder, progress x / N, per-video failures), job editor. Drag video rows and folders onto sidebar folders.
- Glue only in `glue.rs`; decisions live in `core::viewmodel`.

## How to run

All cargo commands use `CARGO_TARGET_DIR=E:/driveyt-target`.

- Mock mode (default, in-memory data, 137 sample videos):
  `cargo run -p driveyt-app -- --mock`
- Built-in browser mode: `cargo run -p driveyt-app -- --webview` (or pick it in Settings), then "Sign in" in the app.
- CDP mode (advanced): start Chrome with remote debugging (Settings page "Launch Chrome (DriveYT profile)" or the printed command), sign in to Studio, then
  `cargo run -p driveyt-app -- --cdp [http://127.0.0.1:9222]` or set `DRIVEYT_CDP`. Data lives in `%APPDATA%/DriveYT`.
- Tests: `cargo test --workspace`.

## What was tested
- Core unit tests and `crates/core/tests/end_to_end.rs` with MockDriver, fake clock, temp files and SQLite (queue lifecycle, crash resume, verification, deletion, limits, folders, playlists, bulk ops, restart persistence).
- Studio unit tests on fixture JSON only (payload building, parsing variance, error mapping, launch args, URL allowlist).
- App: build, clippy, and a short `--mock` launch without panic. No clicking through the UI.

## Untested against the real Studio (needs a consented live test)
Use a throwaway video and only with the user's explicit consent:
0. Built-in browser: hidden WebView2 loads Studio, sign-in window flow (Google sign-in inside WebView2/WebKitGTK), window closes on reaching Studio, session goes green; Switch account / Sign out; closing the sign-in window does not crash the hidden webview; the `driveyt` file protocol is fetchable from studio.youtube.com (CORS / mixed content; on WebKitGTK the scheme is not CORS-registered so the inline fallback is expected); chunk uploads end to end.
1. Connect to Chrome and detect the signed-in channel.
2. List videos and read processing fields from `list_creator_videos`/`get_creator_videos`.
3. Resumable upload start/query/chunk headers and `upload/createvideo` body.
4. `metadata_update` for title/description/visibility, the `tags.newTags` body, and the thumbnail `videoStill` body; tags/description marker in `upload/createvideo` `initialMetadata`; `tags` in the list/get mask and its response shape.
5. Processing verification signals on a freshly uploaded video.
6. `video/delete`.
7. `playlist/create`, `browse/edit_playlist`, `creator/list_creator_playlist_videos`, `playlist/delete`.
7b. Folder persistence: index playlist create + description edit (`ACTION_SET_PLAYLIST_DESCRIPTION`), `description` in the playlist list, folder marker tags with `.`/`,`, rebuild on a fresh profile.
8. Real quota, auth-expired and signed-out responses.
9. Manual UI pass: drag and drop (files, videos, folders), bulk bar, job editor, settings and Chrome launch.
See `docs/studio/unverified.md` for the guessed shapes.

## Pending
- cdp-upload-error-mapping: route resumable upload and createvideo responses through `payloads::check_response`, handle 308 and Range leniently, fixture tests.
- app-headless-smoke: Slint testing-backend smoke test of the glue with MockDriver.
- queue-job-diagnostics-ui: per-job diagnostics (duration, error, attempts, next attempt, pending reason, events) and `job_events(id)`, shown in the queue page.
- unfiled-drop-and-folder-dnd-rules: Unfiled row accepts video drops as "remove from folder"; viewmodel tests for folder/video drop decisions.
- mkv-webm-duration-probe: EBML duration probe and composite probe by signature.

## UI theme
- The app front is themed from `crates/app/ui/theme.slint` (colors, spacing, borders, shadows, font sizes) and built from shared components in `crates/app/ui/components/kit.slint`, following the site art direction.
- Control language: cards have a thin rule-colored frame; only buttons have the hard offset shadow; text inputs and selects are white fields with a thin border and a blue focus ring; options are pill segmented tracks; checkboxes show a check mark.
- Fonts use system fallbacks (Bahnschrift, Segoe UI, Consolas). Bricolage Grotesque and IBM Plex Sans/Mono could be embedded later via `import "font.ttf";` in Slint.
