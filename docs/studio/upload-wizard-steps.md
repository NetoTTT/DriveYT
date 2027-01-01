# Upload wizard: dialog and 4 steps (observed live)

Observed read-only in the user's Studio (PT-BR UI, 2027-01-01). No file picked, nothing saved.
Labels below are given in English with the PT-BR text seen in parentheses. Markers:
**[observed]** = seen in the DOM; **[not reached]** = could not be reached read-only (see Limits).

## 1. Purpose and URLs

- Create menu: `ytcp-button` in the top bar opens a `ytcp-text-menu` with `tp-yt-paper-item` entries, with stable `test-id`s **[observed]**:
  `upload` (Upload videos), `live`, `create-post`, `new-playlist`, `new-podcast-show-selector`, `new-course`. Item ids `text-item-0..5` depend on order, so use `test-id`.
- Opening Upload from the Create menu leaves the URL unchanged: the dialog is a modal over the current page **[observed]**.
- "Edit draft" on a draft row in Content > Videos navigates to
  `/channel/<CHANNEL_ID>/videos/upload?d=ud&filter=...&sort=...&udvid=<VIDEO_ID>` **[observed]**. `d=ud` opens the upload dialog and `udvid` picks the draft. Closing the dialog removes `d` and `udvid` from the URL.

## 2. Empty upload dialog (before a file is picked) [observed]

Root: `ytcp-uploads-dialog` > `tp-yt-paper-dialog#dialog` (it has the `opened` attribute while visible).

| Element | Selector | Notes |
|---|---|---|
| Title | `div#title` | "Upload videos" (Enviar vídeos) |
| Feedback | `ytcp-send-feedback-button` | |
| Close | `ytcp-button#ytcp-uploads-dialog-close-button` | X |
| Global progress | `tp-yt-paper-progress` (`#primaryProgress`, `#secondaryProgress`) | at the top of the dialog |
| File picker | `ytcp-uploads-file-picker#ytcp-uploads-dialog-file-picker` | drag-and-drop zone with `ytcp-uploads-file-picker-animation#animation` |
| Select files button | `ytcp-button#select-files-button` | DO NOT click during study |
| Hidden file input | `input[type=file][name=Filedata][multiple]`, no `accept` filter | the automation entry point: set files through CDP `DOM.setFileInputFiles` |
| Error section | `ytcp-error-section` + `ytcp-button#error-retry-button` | |
| Footer | `ytcp-video-upload-progress`, `ytcp-button#back-button`, `#next-button`, `#done-button` | already in the DOM, hidden until a file is picked |
| Helpers | `ytcp-uploads-file-analyzer#file-analyzer`, `ytcp-latency-measurement`, `ytcp-uploads-flow-complete-handler` | client-side file analysis, and the handler that runs when the flow completes |

The dialog shows the legal text (ToS and community guidelines) under the picker.

## 3. Wizard (opened through "Edit draft")

### Header [observed]
- Title = the draft's title; a save-state badge `ytcp-badge` with the text "Saved as private" (Salvo como privado), which is how a draft is stored.
- Stepper: `ytcp-stepper#ytcp-uploads-dialog-stepper` with `button#step-badge-0..3`:
  0 Details (Detalhes), 1 Video elements (Elementos do vídeo), 2 Checks (Verificações), 3 Visibility (Visibilidade).
  - `aria-selected="true"` marks the current step.
  - The `state` attribute per badge: `default` / `completed` (seen: Checks=`completed`). An error icon appears on Details while a required field is unset.
  - A programmatic `.click()` on an unvisited badge does nothing. Unvisited steps are not reachable until the current step is valid.

### Step 1: Details [observed]
`ytcp-video-metadata-editor#details` > `ytcp-video-metadata-editor-basics#basics`:
- `ytcp-button#reuse-details-button` (Reuse details)
- Title: `ytcp-social-suggestions-textbox#title-textarea` > `ytcp-form-input-container#container` > `ytcp-social-suggestion-input#input` (contenteditable, 100 chars, see video-details.md); `ytcp-button#ab-test-button` (title A/B test)
- Description: `ytcp-video-description#description-container` > `ytcp-social-suggestions-textbox#description-textarea`
- Thumbnail: `ytcp-thumbnails-experiment-editor#thumbnail-experiment-editor` > `ytcp-thumbnail-editor#thumbnail-editor`
- Playlists dropdown: "Select" (Selecionar)
- Audience (REQUIRED): `tp-yt-paper-radio-button[name=VIDEO_MADE_FOR_KIDS_MFK]` / `[name=VIDEO_MADE_FOR_KIDS_NOT_MFK]`. When neither is set, a red box shows "You need to answer this question" and **`#next-button` is disabled**.
- Age restriction (collapsible): `[name=VIDEO_AGE_RESTRICTION_SELF]` / `[name=VIDEO_AGE_RESTRICTION_NONE]`
- "Show more" (`ytcp-button#toggle-button`) expands paid promotion, tags, language, and so on (see video-details.md).
- Right column: preview `ytcp-video-player#video-player` (timeline, `tp-yt-paper-slider#volume-slider`, `ytcp-text-menu#settings-dropdown`), video link `https://youtu.be/<VIDEO_ID>` with a copy button, and the file name.

### Footer (all steps) [observed]
- `ytcp-video-upload-progress`: status icons `yt-icon#uploading-badge`, `#processing-badge`, `#checks-badge`, each with its own `ytcp-paper-tooltip` (`#uploading-tooltip`, `#processing-tooltip`, `#checks-tooltip`). The status text is the element's innerText, for example "Checks complete. No issues found." (Verificações concluídas. Nenhum problema foi encontrado.).
  - The attribute `checks-summary-status-v2="UPLOAD_CHECKS_DATA_S..."` (an enum, truncated when read) and the flags `checks-can-start`, `has-icon-to-display` are machine-readable state signals. Prefer them over text because the text is localized.
- `ytcp-button#back-button` (Back, hidden on step 0), `#next-button` (Next), `#done-button` (Save, hidden until Visibility; its label becomes Publish/Schedule depending on the radio **[not reached]**).
- Disabled state: the `disabled` attribute on `ytcp-button#next-button`.

### Step 2: Video elements [not reached]
The public structure (unverified here): `ytcp-uploads-video-elements` with rows for subtitles, end screen (`#endscreens-button`), and cards (`#cards-button`). Each opens its own editor; see thumbnails-and-elements.md.

### Step 3: Checks [not reached as a page]
The observed state came through the footer: the Checks badge was `completed`, with the footer text as above. Public structure: `ytcp-uploads-checks` with copyright and ad-suitability results.

### Step 4: Visibility [not reached]
Public structure (confirm before relying on it): `ytcp-uploads-review` > `#privacy-radios` with `tp-yt-paper-radio-button[name=PRIVATE|UNLISTED|PUBLIC]`, the checkbox "Set as instant Premiere", `#schedule-radio-button` and then `ytcp-datetime-picker` (`#datepicker-trigger`, the time input inside `#time-of-day-container`) with a time zone. `#done-button` then reads Save/Publish/Schedule.

### Multi-file queue [not reached]
Only visible after several files are picked, which is not allowed in read-only mode. Publicly the collapsed per-file rows appear in `ytcp-multi-progress-monitor` (the bottom-right "Uploads" panel), each with a progress bar and an "Edit" link that reopens the wizard for that file.

## 4. Network calls observed
While opening "Edit draft" (all `POST https://studio.youtube.com/youtubei/v1/...?alt=json`, auth by cookies plus SAPISIDHASH, redacted):
- `creator/get_creator_videos` (loads the draft's metadata), `creator/get_creator_channels`
- `creator/list_creator_info_cards`, `creator/get_creator_endscreens` (prefetched for Video elements)
- `crowdsourcing/get_video_translations`, `creator/list_creator_playlists`, `post/list_creator_posts`
- `get_creator_social_suggestions` (x2, for the title/description @-mention suggestions)
- `feature_eligibility/check_feature_rate_limit` (x3)
- `log_event` (telemetry; blocked by the user's ad blocker, which Studio tolerates)

No write call was made: closing without changes sends nothing. The save/publish call (`metadata_update`) and the upload itself (`upload.youtube.com` resumable, `scotty`) were not observed; see upload-flow.md.

## 5. Automation notes
- Use `test-id`, element ids, and radio `name` values; never match labels (the UI is localized).
- A synthetic `.click()` on `ytcp-button#next-button` was ignored while it was disabled. A synthetic click on `#step-badge-N` was also ignored for unvisited steps. Use real input events (CDP `Input.dispatchMouseEvent`) and check for the `disabled` attribute first.
- Drafts always need the made-for-kids answer before Next. DriveYT must always send an audience value.
- The deep link `?d=ud&udvid=<VIDEO_ID>` is a reliable way to reopen a specific draft in the wizard.
- Dialog open/closed signal: `ytcp-uploads-dialog tp-yt-paper-dialog[opened]`.
- The file input accepts `multiple`, so several files can be set in one call.

## 6. DriveYT notes
- Native flow: pick file(s), then set them on `input[name=Filedata]` through CDP. Show our own progress by polling the `ytcp-video-upload-progress` attributes and the multi-progress monitor.
- Collapse the 4 steps into one native form (title, description, thumbnail, playlists, audience [required], age restriction, visibility and schedule). Then drive the wizard: fill Details, then Next x3, then set the radio, then Save.
- Video elements and Checks can be skipped by default (show the checks status only as a badge).

## Limits of this pass
The draft available had no audience answer, so Next stayed disabled. Setting the radio counts as changing the channel, so steps 2-4 and the multi-file queue were not opened. To finish this, use a draft that already has an audience answer, or have the user allow toggling that radio (without saving).

## Second pass (2027-01-01): Next/Back stepping attempt

Goal was to step through Video elements, Checks and Visibility using only Next/Back. Result: still blocked at Details.

- Draft list deep link: `/channel/<CHANNEL_ID>/videos/upload?filter=[{"name":"VISIBILITY","value":["DRAFT"]}]` (URL-encoded) lists only drafts; each `ytcp-video-row` has an "Edit draft" `ytcp-button`. Clicking it sets `?d=ud&udvid=<VIDEO_ID>` **[observed]**. The first page had 30 draft rows.
- None of the ~10 drafts sampled had an audience answer (`VIDEO_MADE_FOR_KIDS_*` both `aria-checked="false"`). So no channel-level default audience is set on this channel.
- **New detail [observed]:** on open, `#next-button` is *not* disabled. The validation runs only when Next is pressed with a real click: the click then
  - sets `#step-badge-0` `state="error"` (states seen so far: `default`, `completed`, `error`),
  - shows the inline error "You need to answer this question" (Você precisa responder a esta pergunta),
  - adds `disabled` to `#next-button`,
  - sends no network request (validation is client-side only; `read_network_requests` stayed empty).
- **Lazy rendering [observed]:** while on Details, none of `ytcp-uploads-video-elements`, `ytcp-uploads-checks`, `ytcp-uploads-review`, `ytcp-datetime-picker` exist in the DOM, and the only radios present are the 4 audience/age ones. The Visibility radios and schedule picker are only created when their step is first entered, so selectors for them cannot be confirmed by pre-reading the DOM.
- No `ytcp-multi-progress-monitor` was in the DOM (no uploads in progress).
- Pitfall: a JS loop that opens/closes several drafts back to back froze the page's renderer past the 45 s CDP timeout. Wait for `tp-yt-paper-dialog[opened]` between each open/close, and do one draft per evaluate call.

Automation implication: DriveYT must click the audience radio (and wait for the draft autosave) before the first Next. Do not rely on `#next-button` being enabled as a "ready" signal; check the audience radios' `aria-checked` and, after Next, `#step-badge-0[state=error]`.

Still pending (needs user OK to toggle the audience radio on a throwaway draft, or a draft that already has it): ids for the Visibility radios (`PRIVATE`/`UNLISTED`/`PUBLIC`), the schedule radio and date/time picker, the Checks page text, the `#done-button` label changes, and the multi-file queue.
