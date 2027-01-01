# Upload errors, limits and session prompts

Status: partial. Observed read-only in the live Studio (Content list, drafts, ytcfg)
plus public YouTube Help behaviour. The channel studied had no failed, blocked,
or copyright-flagged items, so several states below are from docs/knowledge and
are marked **(unverified)**. No upload was triggered.

## 1. Where these states surface

| Signal | Surface | URL |
|---|---|---|
| Daily upload limit | Upload dialog (`ytcp-uploads-dialog`) after file pick; error in file row | `/channel/<CHANNEL_ID>/videos/upload?d=ud` |
| Unverified account (15 min cap) | Upload dialog file-row error + link to `https://www.youtube.com/verify` | same |
| Upload failed / processing abandoned | Content row (Restrictions/Status cell), upload dialog progress row | `/videos/upload` |
| Duplicate | Content row/Checks step "Duplicate" notice **(unverified)** | editor `/video/<VIDEO_ID>/edit` |
| Unsupported file | Upload dialog error immediately after pick | `?d=ud` |
| Copyright / Content ID | Content row Restrictions = "Copyright claim"; upload wizard "Checks" step | `/videos/upload`, wizard |
| Session expired | Full redirect to `accounts.google.com/ServiceLogin...` or in-app "Sign in again" dialog | any |

## 2. Observed live

- Content list rows: `ytcp-video-row` (30 per page). Restrictions cell:
  `div.cell-body.tablecell-restrictions` - shows an em dash when none.
  Restriction values seen in Studio UI generally: "None", "Copyright claim",
  "Made for kids", "Age restriction", "Terms and policies", "Processing abandoned"
  **(last ones unverified here)**. Hovering the cell opens a `tp-yt-paper-tooltip`
  with explanation and "See details" link.
- Drafts: thumbnail container `#video-thumbnail-container.draft-thumbnail`
  (inside `ytcp-video-list-cell-video`); row actions `ytcp-button.edit-draft-button`
  ("Edit draft") and `ytcp-button.delete-draft-button` ("Delete video"). A draft
  with a failed/abandoned upload shows the same buttons but the status text
  reads e.g. "Upload failed" / "Processing abandoned" **(unverified)**.
- Draft filter URL: `?filter=[{"name":"VISIBILITY","value":["DRAFT"]}]`.
- Opening a draft's editor sets `?d=ud&udvid=<VIDEO_ID>` on the list URL.
- `ytcfg.data_.UPLOAD_CONFIG` keys: `scottyUrl`
  (`https://upload.youtube.com/upload/studio?authuser=N`),
  `thumbnailsScottyUrl`, `audioTracksScottyUrl`, `localStorageUserKey`,
  `showKrNotice`, `maxShortVideoDuration` ({seconds}). **No limit/verification
  flags are exposed in ytcfg** - limits are only known from server responses.
- Session-related ytcfg keys: `LOGGED_IN`, `SESSION_INDEX`, `USER_SESSION_ID`,
  `CHANNEL_ID`, `DELEGATION_CONTEXT`. Check `LOGGED_IN === true` before acting.
- A bad Studio route renders a blank page with "Oops, something went wrong"
  (PT: "Ops! Algo deu errado.") - treat as a route/permission error, not logout.

## 3. Text patterns (EN / PT-BR UI) to match

Match case-insensitively on `innerText`; Studio UI language follows account.

| State | EN pattern | PT-BR pattern |
|---|---|---|
| Daily limit | "Daily upload limit reached" / "You've reached your daily upload limit" | "Limite diário de envios" |
| Unverified 15 min | "longer than 15 minutes" / "Verify your account" | "mais de 15 minutos" / "Verifique" |
| Upload failed | "Upload failed" / "Upload canceled" | "Falha no envio" / "Envio cancelado" |
| Processing abandoned | "Processing abandoned" | "Processamento abandonado" |
| Unsupported | "Invalid file format" / "unsupported" | "Formato de arquivo inválido" |
| Too large | "File is too big" (max 256 GB or 12 h) | "arquivo é muito grande" |
| Duplicate | "Duplicate" / "appears to be a duplicate" | "duplicado" |
| Copyright | "Copyright claim" / "Copyright-protected content found" | "Reivindicação de direitos autorais" |
| Checks ok | "No issues found" | "Nenhum problema encontrado" |
| Session | "Sign in again" / "session expired" | "Faça login novamente" |

All patterns except "Editar rascunho"/"Excluir vídeo"/"Ops! Algo deu errado."
are **unverified** on this channel.

## 4. Network signals

- Upload bytes go to Scotty (`upload.youtube.com/upload/studio`, resumable
  protocol: `x-goog-upload-command: start|upload, finalize`). Failure = non-2xx
  or `x-goog-upload-status: final` without success.
- Video creation: `POST youtubei/v1/upload/createvideo`. Limit/verification
  errors come back here as an error payload (`errorMessage`/`error` with a
  reason enum) rather than HTTP error **(unverified field names)**.
- Status polling: `youtubei/v1/creator/get_creator_videos` / `list_creator_videos`
  with mask fields `status`, `processingProgress`, `uploadErrorMessage`,
  `processingFailureReason`, `contentOwnershipResult`, `responseStatus`
  (see upload-completion-signals.md).
  Known enum values: status `VIDEO_STATUS_UPLOADED|PROCESSED|FAILED|REJECTED|
  DELETED`; failure reasons like `UPLOAD_FAILURE_REASON_*`, rejection reasons
  `duplicate`, `copyright`, `length`, `tooSmall`, `invalidFile` (mirror Data API
  `uploadStatus`/`rejectionReason`).
- Session expiry: youtubei returns HTTP 401 or a body redirect; Studio then
  navigates to `accounts.google.com/ServiceLogin?service=youtube&continue=...`.

## 5. Automation notes

- Always watch for: URL leaving `studio.youtube.com` (login), `ytcfg.data_.LOGGED_IN`,
  `tp-yt-paper-dialog` / `ytcp-dialog` containing sign-in text, and toasts in
  `ytcp-toast-manager tp-yt-paper-toast` (text in `#text`).
- Upload dialog file rows: `ytcp-uploads-dialog` -> progress area
  (`ytcp-video-upload-progress`, `.progress-label`) and error text
  (`.error-area` / `#error-message`) **(selectors partly unverified)**.
- Checks step: `ytcp-uploads-checks` / `ytcp-checks-summary`; copyright result
  text under it. Do not block on checks, they can finish after publish.
- Prefer status fields from `get_creator_videos` over DOM text (locale-free).
- Never auto-retry an upload that hit daily limit: it resets ~24 h later.
- Unverified channels: cap file duration to 15 min client-side and surface a
  "Verify at youtube.com/verify" link; do not try to automate phone verification.

## 6. DriveYT notes

- Pre-flight: check extension/container against supported list (MOV, MP4, AVI,
  WMV, FLV, 3GPP, WebM, MPEG-PS, ProRes, etc.), size <= 256 GB, duration <= 12 h,
  and <= 15 min if channel unverified. Cache "verified" flag after first 15+ min
  success or failure.
- Map server states to one native enum: `Uploading`, `Processing`, `Failed(reason)`,
  `Rejected(duplicate|copyright|invalid|length)`, `LimitReached(until)`,
  `NeedsVerification`, `SessionExpired`, `Done`.
- SessionExpired -> pause the queue, open the user's browser to the Studio login,
  resume when `LOGGED_IN` returns true.
- Copyright claims are informational (video stays up); show a badge, link to
  Studio's copyright page, do not block the queue.
- TODO: verify exact strings/selectors when a real failure/claim occurs on a
  test channel.
