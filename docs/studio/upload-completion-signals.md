# Upload completion signals (when is it safe to delete the local file?)

Studied read-only on 2027-01-01 in the user's signed-in Chrome (Studio UI in pt-BR).
Observed channel state: every listed video was already fully processed, so no
live draft, processing or failed rows were present. Items marked **(observed)** were
seen in live data. Items marked **(expected, not observed)** come from known Studio
behavior and still need checking against a real in-flight upload.

## 1. Screen and URL

- Content > Videos: `/channel/<CHANNEL_ID>/videos/upload?filter=[]&sort={"columnType":"date","sortOrder":"DESCENDING"}`
  (the filter and sort values are URL-encoded JSON).
- Video editor: `/video/<VIDEO_ID>/edit`.
- Upload dialog: `ytcp-uploads-dialog`, opened over any Studio page. See `upload-flow.md`.

## 2. Data source: `youtubei/v1/creator/list_creator_videos` (observed)

The Content list loads through `POST /youtubei/v1/creator/list_creator_videos`. Other calls
on the same page include `creator/check_creator_bulk_action`,
`creator/check_creator_bulk_delete`, `creator/list_creator_playlists`, `upload/feedback`,
`att/get`, `notification/get_unseen_count` and `log_event`.
Each `ytcp-video-row` element carries the parsed video object in its JS property `row.video`,
so the easiest way to read the data is from the DOM, without replaying the request.

Fields on each video object that matter for completion (observed keys):

| Field | Observed values | Meaning |
|---|---|---|
| `videoId` | `<VIDEO_ID>` | join key with the upload session |
| `status` | `VIDEO_STATUS_PROCESSED` | overall pipeline state. Expected others: `VIDEO_STATUS_UPLOADED` (received, still processing), `VIDEO_STATUS_FAILED`, `VIDEO_STATUS_REJECTED` (for example a duplicate), `VIDEO_STATUS_DELETED` |
| `draftStatus` | `DRAFT_STATUS_NONE`, `DRAFT_STATUS_PUBLIC` | whether the upload wizard was finished. Expected: `DRAFT_STATUS_DRAFT` for wizard-abandoned uploads (shown as "Draft" / "Rascunho" with an "Edit draft" link) |
| `videoResolutions.statusSd/statusHd/status2k/status4k` | `RESOLUTION_STATUS_DONE`, `RESOLUTION_STATUS_UNKNOWN` | per-tier transcode. SD `DONE` means it can be played. HD/4K may finish later. `UNKNOWN` was seen on short or low-resolution sources |
| `videoPrechecks.copyrightPrechecksDone` | `true` | copyright precheck finished |
| `videoPrechecks.videoUploadChecksNotMonetized.checksSummary.status` (also `...Monetized`) | `UPLOAD_CHECKS_DATA_SUMMARY_STATUS_COMPLETED` | this is the "Checks complete" state |
| `...copyrightCheck.checkStatus` | `UPLOAD_CHECKS_DATA_COPYRIGHT_STATUS_COMPLETED` | |
| `...adSuitabilityCheck.checkStatus` | `..._CHANNEL_NOT_MONETIZED` | not applicable on this channel |
| `...communityGuidelinesCheck.checkStatus` | `..._NOT_AVAILABLE_ON_PUBLISHED_VIDEO` (key missing on some rows) | |
| `inlineEditProcessingStatus` | `VIDEO_PROCESSING_STATUS_UNEDITED` | Studio-editor (trim/blur) reprocessing, not the upload |
| `lengthSeconds`, `videoDurationMs` | numbers | non-zero means the media was decoded |
| `allRestrictions.summary.severity` | `VIDEO_RESTRICTIONS_SEVERITY_UNSPECIFIED` | no restriction |
| `statusDetails` | `{}` or a `feedbackServiceContinuationToken` | opaque |
| `userCanDeleteVideo`, `meetsEditPreconditions` | booleans | |

A `processingProgress` object was not present on processed videos. It is expected
(not observed) only while `status` is `VIDEO_STATUS_UPLOADED`, with fields like
`processingStatus`, `partsProcessed`, `partsTotal` and `timeLeftMs`. Use it only if it is present.

Redaction: requests carry the `SAPISIDHASH` authorization header, cookies and an
`INNERTUBE_API_KEY`. Never log these.

## 3. Visible row states in Content > Videos

Observed on processed rows: the visibility cell showed Public or Unlisted, and the
restrictions cell showed an em dash (no restriction). The row checkbox aria-label is
"Selecionar <title>" ("Select <title>" in English).

Expected (not observed) rows while an upload is in flight. Text is in English; the pt-BR UI translates it.
- Uploading: the row has a progress label such as "Uploading 37%" in place of the visibility and date cells.
- Processing: "Processing..." with a spinner, and for long files "Processing will begin shortly" or "SD processing complete" / "HD processing...".
- Draft: the visibility cell shows "Draft" with an "EDIT DRAFT" button (`ytcp-button` in the row).
- Checks in progress: the restrictions cell shows "Checking..." or a clock icon, then "None" or a copyright or other restriction.
- Failed: a red error icon with "Upload failed", "Processing abandoned", or "Duplicate video" (or "Rejected (duplicate upload)"). The only available action is Delete.

## 4. Upload dialog and editor indicators (expected, confirm on a real upload)

- `ytcp-uploads-dialog` footer: `ytcp-video-upload-progress` shows text like "Uploading 45% ... X minutes left",
  then "Upload complete ... Processing will begin shortly", then "Processing SD/HD...",
  then "Checks complete. No issues found." The left side has upload, SD/HD and checks icons with `aria-label`s.
- The Checks step (`ytcp-uploads-checks` / `ytcp-checks-summary`) shows "Checking...", then "No issues found" or a list of issues.
- The editor `/video/<VIDEO_ID>/edit` shows the same status under the preview ("Video link" card) plus a "Restrictions" line.
- Error banners inside the dialog:
  - "Upload failed" or "Network error", with Retry.
  - "Daily upload limit reached" / "You've reached the upload limit for today". Uploads stay as drafts.
  - Unverified account: "Videos longer than 15 minutes require verification". The file gets uploaded but is rejected or stays blocked until the account is verified.
  - Unsupported format or "Processing abandoned".

## 5. Safe-to-delete rule (recommendation)

Delete the local file only when **all** of these hold for the `videoId` in a fresh
`list_creator_videos` read:
1. `status == VIDEO_STATUS_PROCESSED`
2. `videoResolutions.statusSd == RESOLUTION_STATUS_DONE`. If the source is HD or higher, also wait for `statusHd` to be `DONE` or stay final after a timeout.
3. `videoPrechecks.*.checksSummary.status == UPLOAD_CHECKS_DATA_SUMMARY_STATUS_COMPLETED`
4. `lengthSeconds` is greater than 0 and close to the local file's duration (within about 1 s)
5. `draftStatus` is not `DRAFT_STATUS_DRAFT`, unless DriveYT intentionally keeps drafts. A draft is still stored server-side, so this check is optional for backup-style use.

Never delete when `status` is `FAILED` or `REJECTED`, when `processingProgress` is present, or when the
video is missing from the list. Before deleting, confirm that the local duration and size
match. As an option, re-download with Studio's `downloadUrl` (the row's Download action) and compare hashes.

## 6. Automation notes

- Selectors: `ytcp-video-row` (the `row.video` property holds the object), `ytcp-video-list-cell-video`,
  `ytcp-uploads-dialog`, `ytcp-video-upload-progress`. Prefer reading `row.video` fields over the
  localized text.
- The list is paginated at 30 rows. Poll by reloading the list or calling the same
  endpoint from the page context. The list refreshes itself while uploads are active (expected).
- Pitfall: `inlineEditProcessingStatus` is not upload processing. `communityGuidelinesCheck`
  can be missing. Monetized and NotMonetized check blocks both exist, so read whichever summary is present.

## 7. DriveYT notes

- Keep one status object per upload with these states: `uploading → uploaded → processing(SD/HD) → checks → done | failed`.
- Drive it from the `list_creator_videos` fields above, polling every 30-60 s with backoff.
- Show the local file as "safe to delete" only after rule 5 passes. Offer auto-delete as an
  opt-in setting.
- TODO: capture a real in-flight upload (with the user's consent) to confirm the expected enums and error texts.
