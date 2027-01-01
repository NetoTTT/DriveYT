# YouTube Studio: Content page, Videos tab

Studied read-only in the user's signed-in Chrome (UI locale pt-BR; labels below are given in English with the pt-BR text in parentheses where useful for selector matching).

## 1. Purpose and URL pattern

Lists every uploaded long-form video (including drafts) with status, restrictions, date and basic stats; entry point to per-video editing and bulk edits.

```
https://studio.youtube.com/channel/<CHANNEL_ID>/videos/upload?filter=<JSON>&sort=<JSON>
```

- `filter` is URL-encoded JSON array, `[]` when empty.
- `sort` is URL-encoded JSON, e.g. `{"columnType":"date","sortOrder":"DESCENDING"}`; clicking Views gives `{"columnType":"views","sortOrder":"DESCENDING"}`.
- The URL updates on sort/filter change (deep-linkable state). `/videos/upload` without params redirects to the default (`filter=[]`, date DESC).
- Sibling tabs use other paths: `/videos/short`, `/videos/live`, `/content/posts`, `/content/playlists`, `/content/podcasts`, etc.

## 2. Layout

- **Page header**: "Channel content" (Conteúdo do canal).
- **Tabs** (`[role=tab]` ids): `video-list-uploads-tab` (Videos), `video-list-shorts-tab`, `video-list-live-tab`, `content-list-post-tab`, `playlist-list-tab`, `podcast-list-tab`, `courses-list-tab`, `content-list-promotions-tab`, `video-list-collabs-tab`, `inspiration-tab` (Ideas). Availability varies per channel.
- **Optional banner** (e.g. auto-dubbing notice) with "Manage settings" / "Dismiss" above the table. Do not click Dismiss from automation (it changes account state).
- **Filter bar** (filter icon + "Filter" input, `ytcp-filter-bar`). Clicking opens a menu of filter types:
  - Brand access (Acesso de marca), Made for kids (Conteúdo para crianças), Description, Copyright claims (Reivindicações), Age restriction, Title, Visibility, Views.
  - Each opens a small popup. Example Visibility: checkboxes Public, Private, Unlisted, Scheduled, Draft + Apply button (disabled until a box is checked), X to close.
  - Title/Description: free-text contains; Views: numeric comparison (greater/less than); Made for kids / Age restriction: yes/no style choices.
  - Applied filters become chips in the bar and are serialized into the `filter` URL param.
- **Table header** (`ytcp-table-header`): select-all checkbox (`#selection-checkbox`), then columns:
  | Column | Header element | Sortable |
  |---|---|---|
  | Video (thumbnail + duration, title, description snippet or "Add description") | `h3#video-header-name` | no |
  | Restrictions / Notices (Avisos): "—", "Partially blocked", "Possible earnings limitation", copyright/age etc. | `h3#notices-header-name` | no |
  | Visibility (Public / Unlisted / Private / Scheduled / Draft) | `h3#visibility-header-name` | no |
  | Date (date + sub-status "Published" / "Uploaded" (Enviado)) | `button#date-header-name` | yes (default DESC) |
  | Views | `button#views-header-name` | yes |
  | Comments (link to comments page) | `h3#comments-header-name` | no |
  Header tooltips via `ytcp-paper-tooltip-placeholder`. Extra columns (likes %, etc.) may appear on channels with more data.
- **Rows**: `ytcp-video-row`, cells are `div.cell-body.tablecell-{selection|video|restrictions|visibility|date|views|comments}`; sorted column gets `.column-sorted`, sortable ones `.sortable`. Inside the video cell: `ytcp-thumbnail`, `a#thumbnail-anchor`, `a#video-title` (aria-label = title), `.cell-description`.
  - Draft rows show visibility "Draft" (Rascunho) and an "Edit draft" button instead of date/views.
- **Footer** (`ytcp-table-footer`): "Rows per page" dropdown (10 / 30 / 50; default 30), range text "1–30 of about N" (count is approximate), buttons `ytcp-icon-button#navigate-first`, `#navigate-before`, `#navigate-after` (there is also navigate-last on some versions).

## 3. Actions and network calls

| Action | Effect / call |
|---|---|
| Load, sort, filter, change page, rows per page | `POST /youtubei/v1/creator/list_creator_videos?alt=json` (observed on sort). Body: `context` (client/InnerTube), `filter` (e.g. privacy/type conditions), `order` (sort column + direction), `pageSize`, `pageToken` (next page), `mask` (field mask of requested video fields: title, thumbnails, privacy, status, metrics, restrictions, draft status...). Response: `videos[]` + `nextPageToken`. Auth via session cookies + `SAPISIDHASH` Authorization header (redact). |
| Row hover icons (appear on hover in the video cell) | `#video-details` Details (-> `/video/<VIDEO_ID>/edit`), `#analytics` Insights (-> `/video/<VIDEO_ID>/analytics`), `#comments` Comments (-> `/video/<VIDEO_ID>/comments`), `#watch-on-yt` View on YouTube (new tab), options "⋮" (aria "Options"): edit title/description, get shareable link, promote, download, delete forever (do not click). |
| Visibility cell click | inline dropdown to change privacy (writes: `youtubei/v1/video_manager/metadata_update`, not exercised). |
| Row checkbox / select-all | Shows bulk bar `ytcp-bulk-actions`: "N selected", **Edit** (`ytcp-text-dropdown-trigger#trigger`), **Add to playlist** (`#add-to-playlist-button` inside `ytcp-dialog-trigger#playlist-dialog-trigger`), **More actions** (`ytcp-select#additional-action-options`), close X (`#close-button`, clears selection). Select-all on a page offers "select all N" across pages. |
| Bulk Edit menu (`ytcp-text-menu`) | Title, Description, Tags, Visibility, AI use, Audience (made for kids), Automatic chapters, Caption certification, Category, Comments, Embedding, License, Recording date, Shorts remixing, Live chat, User ratings, Video language. Each opens an editor panel in `#editors` (find/replace/append for text fields) then "Update videos" with confirmation; executes as a background bulk job (not exercised). |
| More actions | Download, Delete forever. |

Note: an in-page fetch/XHR hook installed after load captured nothing (Studio keeps its own transport reference), so exact body keys above come from the observed endpoint plus known InnerTube shape; verify by intercepting at DevTools/CDP level (`Network.requestWillBeSent` with `postData`).

## 4. Pagination, filtering, sorting

- Classic pagination, not infinite scroll: page size 10/30/50, token-based next/previous; total shown is "about N".
- Sorting only on Date and Views; clicking toggles DESC/ASC; resets to page 1.
- Filters combine with AND; stored in URL; reset page.
- Thumbnails lazy-load (`img#img-with-fallback`); rows render all at once per page.

## 5. Automation notes

- Wait for `ytcp-video-row` count > 0 and absence of the table progress spinner; after sort/filter wait for `list_creator_videos` response then row re-render.
- Prefer ids over text (UI is localized): `#date-header-name`, `#views-header-name`, `#navigate-after`, `ytcp-bulk-actions`, `#additional-action-options`, `a#video-title`, hover `#video-details/#analytics/#comments/#watch-on-yt`.
- Hover icons only exist/are visible on hover; use a real pointer hover or navigate directly by URL built from `a#video-title` href (`/video/<VIDEO_ID>/edit`).
- Row checkbox: `ytcp-checkbox-lit` with aria-label "Select <title>".
- Dropdown menus render into overlays (`tp-yt-paper-listbox`, `ytcp-text-menu`) outside the row/bar; close with Escape.
- Element ids like `goog_NNNN` are generated, never use them.
- Pitfalls: banners shift layout; approximate totals; "Delete forever" sits next to Download in More actions; draft rows lack date/views.
- Best data source for the app: replay/observe `list_creator_videos` JSON instead of scraping DOM.

## 6. DriveYT notes

- Native table: columns Video (thumb, title, duration), Visibility, Restrictions, Date+status, Views, Comments; sortable Date/Views; page size 10/30/50 with next/prev tokens.
- Filter UI: simplify to visibility multi-select, title search, made-for-kids toggle; serialize to the same `filter` JSON.
- Row actions: open details editor, analytics, comments, open on YouTube, copy link.
- Bulk: multi-select + Edit menu (start with Title/Description/Tags/Visibility/Category/Comments) + Add to playlist; gate "Delete forever" behind strong confirmation or omit initially.
- Drive via the user's session: call `list_creator_videos` from the browser context (or read the page) so quotas are the user's own.
