# Delete forever and bulk jobs (Content > Videos)

Studied read-only in the user's signed-in Chrome on 2027-01-01, with the Studio UI in pt-BR. Nothing was confirmed: every dialog was closed with Cancel. Labels are given in English with the pt-BR text in quotes, because automation should match on `test-id`/`id`, not on text.

## 1. Purpose and URL

- Screen: `https://studio.youtube.com/channel/<CHANNEL_ID>/videos/upload?filter=[]&sort={"columnType":"date","sortOrder":"DESCENDING"}` (both params are URL-encoded JSON).
- Delete and bulk edits are dialogs and inline panels on the content list. The URL does not change when you open them.

## 2. Layout and components

### 2.1 Row Options menu -> Delete forever
- Row element: `ytcp-video-row`. The hover items live in `#hover-items`: `ytcp-icon-button#video-details`, `#analytics`, `#comments`, `#watch-on-yt`, plus an unnamed `ytcp-icon-button[aria-label="Options"]` ("Opções"). That button has no id, so select it by aria-label (which is localized) or by its position as the last icon button in `#hover-items`.
- Menu items are `tp-yt-paper-item` with a locale-independent `test-id`: `edit`, `share`, `promote`, `download`, `brainstorm`, `delete` ("Excluir para sempre"). Their ids (`text-item-N`) are positional, so do not rely on them.
- The dialog is a `ytcp-video-delete-dialog` wrapping `ytcp-confirmation-dialog#delete-dialog` > `ytcp-dialog#dialog` > `tp-yt-paper-dialog#dialog`.
  - Title: "Delete this video forever?" ("Excluir este vídeo para sempre?")
  - Preview: thumbnail `img#img-with-fallback` with duration, title, `#date-info` ("Published on <date>"), `#views-info`.
  - `#error-block` with `#error-message` and `ytcp-button#error-retry-button` (hidden unless an error occurs).
  - `#dialog-content-confirm-checkboxes` > `ytcp-checkbox-lit#confirm-checkbox`. Its state is on the inner `div#checkbox[aria-checked=false|true]`. Text: "I understand that deleting this video cannot be undone and that I will lose access to its analytics...".
  - Buttons: `ytcp-button#download-button` ("Download video"), `#cancel-button`, `#confirm-button` ("Delete forever"). **`#confirm-button` carries `disabled` and `aria-disabled="true"` until the checkbox is checked.**

### 2.2 Bulk actions toolbar
- Checking a row (`ytcp-video-row #checkbox`, aria-label "Select <title>") shows `ytcp-bulk-actions`, which sits inside `ytcp-video-bulk-actions`. The toolbar shows "N selected", then:
  - Edit: the first `ytcp-text-dropdown-trigger#trigger` in `#header`.
  - Add to playlist: `ytcp-dialog-trigger#playlist-dialog-trigger` > `#add-to-playlist-button`, which opens `ytcp-bulk-add-playlists`.
  - More actions: `ytcp-select#additional-action-options #trigger`.
  - Close/deselect: `ytcp-icon-button#close-button`.
  - `div#editors` holds the inline editor panels you add.
- The header checkbox above the list selects the page. The usual "select all N" link appears after that (not exercised here).

### 2.3 More actions menu (test-id is UPPERCASE here)
- `DOWNLOAD` ("Download"), `DELETE` ("Delete forever").
- Bulk delete dialog: `ytcp-confirmation-dialog` > `tp-yt-paper-dialog`. Title "Delete forever". Body "N video(s) will be deleted." Checkbox `ytcp-checkbox-lit#confirm-checkbox` with the text "I understand that deletion is permanent and cannot be undone." Buttons `#cancel-button` and `#confirm-button` (disabled until the box is checked). It has no preview and no download button.

### 2.4 Edit menu (bulk editors), test-ids
`TITLE, DESCRIPTION, TAGS, VISIBILITY, SEPARATOR, ALTERED_CONTENT (AI use), AUDIENCE_RESTRICTION (audience), AUTO_CHAPTER, CAPTIONS_CERTIFICATE, CATEGORY_OLD, COMMENTS_SETTING, EMBEDDING, VIDEO_LICENSE, RECORDING_DATE, SHORTS_REMIXING, LIVE_VIDEO_REACTION, USER_RATINGS, LANGUAGE`.

- Choosing an item adds a panel to `#editors`. Each panel has `#header` (`#title`, `#description`), `ytcp-icon-button#delete-button` (removes the panel, not the videos) and `#form-container`.
  - The Visibility panel's form is a single `ytcp-text-dropdown-trigger#trigger` that defaults to "Private" ("Privado").
- You can stack several editors ("Add edit" / "Adicionar edição" dropdown below the panel).
- In edit mode the toolbar changes to `ytcp-button#cancel-button` ("Cancel") and `ytcp-button#submit-button` ("Update videos" / "Atualizar vídeos").
- Submit opens the confirmation `ytcp-dialog` > `tp-yt-paper-dialog`:
  - Title "Are you sure?" ("Tem certeza?"). Body "You are about to update the selected videos. Once started, the update cannot be interrupted."
  - Checkbox `ytcp-checkbox-lit#confirm-checkbox` ("I understand the consequences of this action").
  - `#cancel-button`, `#confirm-button` ("Update videos"), which stays disabled until the box is checked.

## 3. Network calls

- Opening menus, editors and all three confirmation dialogs sent **no** `youtubei` requests. This was checked with read_network_requests filtered on `youtubei`. The dialogs are built entirely from list data the page already holds.
- The mutating calls were deliberately not triggered, so none were observed. Expected calls, to verify in a controlled test on a throwaway video:
  - Single delete: `POST /youtubei/v1/video/delete` (or the creator equivalent) with `videoId`.
  - Bulk confirm: `POST /youtubei/v1/creator/enqueue_creator_bulk_action` (or similar), carrying the video selection (ids or a filter) and the update payload. It returns a bulk action/job id.
  - Progress polling: `POST /youtubei/v1/creator/check_creator_bulk_action_status` (or `get_creator_bulk_action`) until the job completes.
  - The list then refreshes through `creator/list_creator_videos`.
- None of this was observed; treat these names as hypotheses. Redact `Authorization`/SAPISIDHASH and cookies if you capture them.

## 4. Progress and lazy behavior

- Progress UI components present in the DOM: `ytcp-toast-manager` / `tp-yt-paper-toast` (snackbar, `snackbar-container`), `ytcp-top-banner` / `ytcp-banner` (a banner over the list, which is where bulk job progress like "Updating N videos..." is expected to appear), and `tp-yt-paper-progress` (progress bars inside dialogs and banners).
- Not observed running, because no job was started.
- The bulk toolbar acts on the current selection. Selection is lost on navigation or filter change.

## 5. Automation notes

- Prefer the `test-id` on `tp-yt-paper-item`. Row menu ids are lowercase (`delete`); bulk menu ids are uppercase (`DELETE`, `VISIBILITY`).
- Several dialogs share the ids `#confirm-checkbox`, `#cancel-button` and `#confirm-button`. Scope them to the visible `tp-yt-paper-dialog` (`getBoundingClientRect().height>0`). There are also persistent hidden `ytcp-dialog#dialog` instances, such as the operational-error dialog.
- Confirming is always two steps: check `#confirm-checkbox`, wait for `#confirm-button` to lose `disabled`, then click it.
- Signals: the dialog closes, a toast or banner appears, and the row disappears (delete) or its value changes after the list refresh.
- Pitfall: the row Options button has no id and its aria-label is localized. Pitfall: Escape closes menus but is unreliable for dialogs; use `#cancel-button`.
- Pitfall: the bulk update says it "cannot be interrupted" once started.

## 6. DriveYT notes

- Native app: use one "Danger" confirmation component that mirrors Studio. It shows a preview (for a single video), an acknowledgment checkbox, and a destructive button that stays disabled until the box is checked. Then drive Studio's dialog by checking the box and confirming.
- Bulk editing: a native multi-select list plus an editor stack (Visibility first). Send the job through Studio's bulk flow. Show progress in a DriveYT job tray by watching the Studio banner or toast, or by polling the bulk status call once it is confirmed.
- Simplify: skip Download inside the delete dialog; offer it separately.
- To do: capture the real mutate and progress endpoints in a controlled test on a throwaway video, with the user's explicit approval.
