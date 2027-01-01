# Upload flow (Create > Upload videos) and Video details editor

Observed read-only in the user's signed-in Studio session (UI locale pt-BR). No file was selected and nothing was saved.
Sections marked **[public knowledge]** were not observed live and should be confirmed before implementing them.

## 1. Purpose and URLs

- Upload dialog: a modal over any Studio page. Opening it from the Create menu leaves the URL unchanged. It can also be deep-linked with `/channel/<CHANNEL_ID>/videos/upload?d=ud&udvid=<VIDEO_ID>` (observed: "Edit draft" sets this). See upload-wizard-steps.md.
- `/channel/<CHANNEL_ID>/videos/upload?filter=[]&sort={"columnType":"date","sortOrder":"DESCENDING"}` is the Content > Videos list, not the dialog.
- Existing video details editor: `/video/<VIDEO_ID>/edit`. Sibling routes seen: `/video/<VIDEO_ID>/editor`, `/translations`, `/analytics/tab-overview/period-default`.

## 2. Layout

### Create menu
- Top bar button `ytcp-button` with aria-label "Criar" (Create). Its menu items (`tp-yt-paper-item` / menuitem): **Upload videos** ("Enviar vídeos"), **Go live** ("Transmitir ao vivo"), **Create post** ("Criar post").
- The dashboard also has its own "Enviar vídeos" button that opens the same dialog.

### Upload dialog (initial state, observed)
- Root: `ytcp-uploads-dialog` > `tp-yt-paper-dialog#dialog`.
- Header: `div#title` ("Upload videos"), a send-feedback button, close button `ytcp-button#ytcp-uploads-dialog-close-button`.
- Body: `ytcp-uploads-file-picker#ytcp-uploads-dialog-file-picker`:
  - drop zone with animation `ytcp-uploads-file-picker-animation#animation`
  - `ytcp-button#select-files-button` ("Select files")
  - hidden `input[type=file][name=Filedata][multiple]` with no `accept` filter
  - `p#disclaimer-html` (ToS / community guidelines notice)
  - `div#error-message`
- Already in the DOM but hidden until a file is picked:
  - `ytcp-animatable#scrollable-content`: the stepper pages
  - `div#error-block` with `ytcp-button#error-retry-button`
  - footer `ytcp-button#back-button`, `#next-button`, `#done-button`
  - `ytcp-video-upload-progress`, `ytcp-uploads-file-analyzer#file-analyzer`, `video#local-video-player` (used for a local preview and analysis)
  - `ytcp-uploads-flow-complete-handler`
  - `tp-yt-paper-progress` (`#primaryProgress`, `#secondaryProgress`)

### The 4 steps after a file is chosen (stepper/footer ids observed live; Video elements/Checks/Visibility bodies still public knowledge, see upload-wizard-steps.md)
The stepper is `ytcp-stepper` with `#step-badge-0..3`. Each step reuses the same metadata editor components as the details page (section below).
1. **Details**: title (required, max 100 chars, no `<` or `>`), description (max 5000 bytes), thumbnail, playlists, audience (Made for kids yes/no, required), age restriction. "Show more" adds: paid promotion, altered/synthetic content disclosure, automatic chapters, featured places, tags (500 chars total), language and caption certification, recording date and location, license (Standard YouTube / Creative Commons), distribution (allow embedding, publish to subscriptions feed), Shorts remixing, category, comments and ratings.
2. **Video elements**: subtitles, end screen, cards. End screens and cards need the upload to finish processing first.
3. **Checks**: copyright and ad-suitability scan. Its status streams in while the video processes.
4. **Visibility**: Save or publish as Private, Unlisted or Public (with a Premiere option), or Schedule (date, time and timezone). The Done or Publish button (`#done-button`) commits the upload.

### Existing video details editor (observed, `/video/<VIDEO_ID>/edit`)
- Header (`ytcp-sticky-header` / `ytcp-entity-page-header`): `ytcp-button#discard` and `#save`, both disabled until the form is dirty; `ytcp-icon-button#overflow-menu-button` (`ytcp-video-overflow-menu`); `#close-button`.
- RSS-synced videos also have `#title-revert-to-rss-button`, `#description-revert-to-rss-button` and `#releaseDate-revert-to-rss-button` (`ytcp-rss-video-sync-state-dialog`).
- Main column: `ytcp-video-metadata-editor` > `ytcp-video-metadata-editor-basics#basics`, containing:
  - Title: `ytcp-video-title` > `ytcp-social-suggestions-textbox#title-textarea` (contenteditable `#textbox`). It has a title A/B test button `ytcp-button#ab-test-button` and AI suggestions (`ytcp-metadata-suggestions-container`).
  - Description: `ytcp-video-description#description-container` > `#description-textarea`.
  - Thumbnail: `ytcp-video-thumbnail-editor` (auto-generated stills, custom upload `ytcp-thumbnail-uploader`, AI-generated thumbnails, thumbnail A/B tests `ytcp-thumbnails-experiment-editor#thumbnail-experiment-editor`).
  - Playlists: `ytcp-video-metadata-playlists` (dropdown trigger).
  - Audience and age: `ytcp-age-restriction-select`.
  - Advanced settings in the collapsed area `tp-yt-iron-collapse#collapsible-container`, toggled by "Show more".
  - `ytcp-shorts-content-links-picker` (Shorts related video).
- Side panel: `ytcp-video-metadata-editor-sidepanel` containing:
  - `ytcp-video-info`: embedded player (`ytcp-video-player`), link, filename, quality
  - `ytcp-video-metadata-visibility`: visibility, opens a dialog
  - `ytcp-video-metadata-notices`: restrictions and copyright notices

## 3. Network

Base: `POST https://studio.youtube.com/youtubei/v1/<path>?alt=json`. The body is JSON with `context` (client `WEB_CREATOR`, version from `ytcfg`). Auth comes from the session cookies plus `Authorization: SAPISIDHASH ...` and `X-Goog-AuthUser`; redact all of these.

Observed when the upload dialog opens: `creator/get_creator_channels`, `ars/grst`. There were no upload-specific calls before a file was chosen.

Observed when the details editor loads:
| Endpoint | Role |
|---|---|
| `creator/get_creator_videos` | video metadata for the form (request carries `videoIds` and a field `mask`) |
| `creator/list_creator_playlists` | playlist picker |
| `get_creator_social_suggestions` | @mention / hashtag suggestions for title and description |
| `crowdsourcing/get_video_translations` | language metadata |
| `feature_eligibility/check_feature_rate_limit` | A/B test and AI feature limits |
| `post/list_creator_posts`, `promotions/get_account`, `get_survey`, `att/get`, `att/esr`, `security/get_web_reauth_url`, `notification/get_unseen_count`, `creator/get_creator_communications` | ancillary (attestation, reauth, UI) |
| `log_event` | telemetry (the user's blocker blocks it; harmless) |

Upload and save [public knowledge, unverified]:
- Bytes go to `https://upload.youtube.com/upload/studio` using the Google **resumable upload protocol**:
  1. `POST` with headers `X-Goog-Upload-Protocol: resumable`, `X-Goog-Upload-Command: start`, `X-Goog-Upload-Header-Content-Length`, and a JSON body containing `frontendUploadId`. The response header `X-Goog-Upload-URL` gives the session URL.
  2. `POST` the chunks to that URL with `X-Goog-Upload-Command: upload` (the last chunk uses `upload, finalize`) and `X-Goog-Upload-Offset`. `X-Goog-Upload-Command: query` resumes an interrupted upload. The final response returns a `scottyResourceId`.
- `youtubei/v1/upload/createvideo` takes `resourceId.scottyResourceId`, `frontendUploadId`, `initialMetadata` (title, description, privacy, draftState) and `channelId`, and returns the `videoId`.
- The stepper's edits and the details page Save go through `youtubei/v1/video_manager/metadata_update`. Its body has `externalVideoId` plus per-field objects, e.g. `title:{newTitle}`, `description:{newDescription}`, `privacy:{newPrivacy}`, `tags`, `category`, `madeForKids`, `scheduledPublishing`. The response has per-field `resultCode`.
- Processing and checks status are polled with `creator/get_creator_videos` (processing progress and checks masks).

## 4. Pagination and lazy loading
Nothing in this flow is paginated. Advanced fields render lazily inside `iron-collapse`. Stepper pages are in the DOM but hidden. The playlist dropdown loads its list on demand, and checks results stream in.

## 5. Automation notes
- Open the dialog with a click on "Create" then "Upload videos", or use `?d=ud`. Wait for `ytcp-uploads-dialog tp-yt-paper-dialog[opened]`.
- Feeding a file: set files on `input[name=Filedata]` (CDP `DOM.setFileInputFiles`). A native file chooser cannot be driven.
- Before clicking Next, wait for `#next-button` without `[disabled]`. Progress is shown in `ytcp-video-upload-progress`. Processing errors appear in `#error-block`.
- In the details editor, the `#save` disabled attribute is the "dirty" signal. Watch for a `metadata_update` response to confirm a save.
- The title and description are contenteditable `#textbox` elements, not `<input>`s. Set them by focusing and typing, or `execCommand('insertText')`, so the Polymer state updates.
- Tooltip ids look like `goog_<n>` and are generated, so never use them. Prefer custom tag names and semantic ids (`#select-files-button`, `#next-button`, `#save`, `#title-textarea`).
- Labels are localized (pt-BR here), so never match visible text.
- The page may ask for reauth (`security/get_web_reauth_url`) on sensitive actions.

## 6. DriveYT notes
- Replicate:
  - a native upload queue with a file picker and drag and drop
  - a compact form with title, description, thumbnail, playlists, Made for kids, and visibility/schedule
  - per-file progress
- Preferred path: run the resumable upload plus `createvideo` and `metadata_update` inside the page context, reusing the session. Falling back to DOM driving is fragile but closest to the real UI.
- Simplify: skip A/B tests, AI suggestions, Video elements (end screen and cards can be a later feature), and Checks (show only the status).
- Reuse the same form model for "Edit existing video" (`/video/<VIDEO_ID>/edit`) and the upload Details step.
