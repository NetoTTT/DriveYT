# YouTube Studio study

Read-only notes on each YouTube Studio screen that DriveYT drives from the user's own signed-in browser: layout, selectors, youtubei calls and DriveYT implications. See [../architecture.md](../architecture.md) for how these are used.

## Index

- [navigation-shell.md](navigation-shell.md) - global drawer, header, channel switcher, settings and upload defaults; botguard (`att/get`) note.
- [session-and-account.md](session-and-account.md) - ytcfg keys, DOM signals and load calls to confirm signed-in channel/role before jobs; signed-out behavior.
- [content-videos.md](content-videos.md) - Content > Videos list, `list_creator_videos` request/response shape, row actions.
- [content-filter-and-search.md](content-filter-and-search.md) - filter bar, search, sorting and pagination (page tokens, 30 rows).
- [content-other-tabs.md](content-other-tabs.md) - other Content tabs, focus on Playlists list and create dialog.
- [playlist-detail.md](playlist-detail.md) - playlist details/videos pages, bulk bar, "Add to playlist" dialog.
- [video-details.md](video-details.md) - per-video details editor (basics, advanced, side panel) and its calls.
- [thumbnails-and-elements.md](thumbnails-and-elements.md) - thumbnail block, video editor, subtitles/languages, end screens, cards.
- [upload-flow.md](upload-flow.md) - Create > Upload, resumable upload to `upload.youtube.com`, `upload/createvideo`, `metadata_update`.
- [upload-wizard-steps.md](upload-wizard-steps.md) - upload dialog and the 4 wizard steps (Details observed; later steps partly not reached).
- [upload-completion-signals.md](upload-completion-signals.md) - processing/resolution/checks fields and the safe-to-delete-local-file rule.
- [upload-errors-and-limits.md](upload-errors-and-limits.md) - daily limit, unverified cap, failures, duplicates, copyright, session expiry (partial).
- [delete-and-bulk-jobs.md](delete-and-bulk-jobs.md) - delete forever and bulk action menus/dialogs; expected bulk job endpoints.

## Coverage checklist

- [x] Navigation shell and settings
- [x] Session / account detection
- [x] Content list (videos tab, filters, search, pagination)
- [x] Playlists (list, detail, add-to-playlist)
- [x] Video details editor
- [x] Thumbnails and video elements
- [x] Upload flow (dialog, protocol, createvideo) - protocol from public knowledge, not observed
- [~] Upload wizard steps 2-4 and multi-file queue - not reached
- [x] Completion signals / safe-to-delete rule - enums for in-flight states unconfirmed
- [~] Upload errors and limits - mostly unverified
- [~] Delete and bulk jobs - UI observed, write endpoints not observed
- [ ] Download original (`downloadUrl`) for hash verification
- [ ] Captured request bodies (fetch hook) for writes

## Open questions

- Exact resumable upload headers/chunk size and `scottyResourceId` response as sent by Studio today (needs one consented real upload).
- In-flight enums for `status`, `processingProgress`, checks summary; failure/claim text and selectors.
- Exact endpoint names for delete (`video/delete`?), bulk enqueue and bulk status polling.
- `playlist/create` body and add-to-playlist write call.
- Predicate names for TITLE/DESCRIPTION/VIEWS/DRAFT/HAS_SCHEDULE filters.
- Does replaying youtubei outside the page require botguard attestation, or is in-page `fetch` mandatory?
- Daily upload limit value and how it is reported before vs after file pick.
- Can `downloadUrl` be fetched by the app for hash-based verification, and at what quality?
