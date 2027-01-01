# DriveYT architecture (proposal)

DriveYT uses a YouTube channel as storage for a local folder. It does not use the YouTube Data API (and its quota). Instead, the Rust app drives the **user's own browser session** on YouTube Studio and calls Studio's internal `youtubei/v1/*` endpoints from inside the page, so everything runs on the user's account, cookies and limits. Source material: [studio/README.md](studio/README.md).

## 1. Components

```
+-------------------- DriveYT (Rust) ---------------------+
| UI (tray/TUI)  | Scheduler/Queue | Store (SQLite)        |
|                |  rate limiter   | folders, files, jobs  |
|        Studio Driver (trait)                              |
|   CdpDriver (chromiumoxide)  |  WebviewDriver (wry)      |
+------------------------------|---------------------------+
               | CDP / IPC     |
     user's Chrome profile  or embedded WebView2 profile
               |
        studio.youtube.com  ->  youtubei/v1/*, upload.youtube.com
```

- **StudioDriver trait**: `preflight()`, `list_videos(filter, page)`, `upload(file, meta) -> VideoId`, `update_metadata`, `get_status(ids)`, `delete(id)`, `playlist_*`. Two backends share it.
- **CdpDriver** (primary): `chromiumoxide` connects to the user's Chrome started with `--remote-debugging-port` (or launches Chrome with a dedicated `--user-data-dir` the user signs into once). It opens/keeps one Studio tab and runs JS via `Runtime.evaluate`.
- **WebviewDriver** (fallback): embedded WebView2/WebKit via `wry` with a persistent profile; user signs in inside the app. One shared environment per profile (lesson from YTune).
- **In-page bridge**: a small injected JS module (`window.__driveyt`) that wraps `fetch` to `youtubei/v1/*` using `ytcfg` (`INNERTUBE_API_KEY`, `INNERTUBE_CONTEXT`, delegation context). The page adds cookies and SAPISIDHASH itself, and any botguard attestation stays inside the page. Rust never reads or stores tokens.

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
Optional strong mode: download via the row's `downloadUrl` and compare duration/size (hash only if the original is served byte-exact, open question). Deletion moves the file to the OS recycle bin first; a grace period (default 24 h) before it counts as gone. Poll backoff: 30 s, 1 min, 5 min, then every 15 min, max 48 h before flagging.

## 5. Local metadata store (SQLite)

```sql
profile(id, channel_id, datasync_prefix, channel_name, created_at)
folder(id, profile_id, local_path, playlist_id NULL, privacy, delete_after_verify BOOL)
file(id, folder_id, rel_path, size, mtime, sha256, duration_s, state, video_id NULL,
     frontend_upload_id, upload_url NULL, committed_offset, last_error, updated_at)
video(video_id PK, profile_id, title, status, sd_status, hd_status, checks_status,
      length_s, draft, last_seen_at, raw_json)
job_event(id, file_id, ts, from_state, to_state, detail)
rate_bucket(key, tokens, refreshed_at)
```
- Folder structure maps to playlists (one per folder) and a machine-readable tag block in the description, e.g. `driveyt:v1 path=<rel_path> sha256=<hash>`, so the DB can be rebuilt from the channel (reconcile by listing all videos and parsing the block).
- `rel_path` + `sha256` dedupe re-uploads; a changed file becomes a new version video.
- WAL mode, migrations via `rusqlite_migration` or `sqlx`.

## 6. Rate limiting

- Token buckets per action class: reads (list/status) e.g. 30/min, writes (metadata/playlist) 10/min, createvideo/upload start e.g. 1 per 2-5 min, deletes 5/min. Jitter on all.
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

## 9. Next steps

1. Observe one consented real upload to confirm protocol, headers, enums (studio open questions).
2. Spike: chromiumoxide attaches, preflight, `list_creator_videos` via bridge.
3. Spike byte transfer option (a) vs (b).
4. SQLite schema + queue state machine, then verification and reconcile.
