# Content > Videos: filter bar, search and sorting

Read-only study of the filter bar (`ytcp-filter-bar`), column sorting and pagination on
Content > Videos, captured in the user's signed-in Chrome (UI was pt-BR; labels below are
given in English with the pt-BR label in brackets where useful). Complements
`content-videos.md`.

## 1. Purpose and URL pattern

```
https://studio.youtube.com/channel/<CHANNEL_ID>/videos/upload?filter=<JSON>&sort=<JSON>
```

- `filter`: URL-encoded JSON array of chips. Empty = `[]`.
- `sort`: URL-encoded JSON `{"columnType":"date"|"views","sortOrder":"DESCENDING"|"ASCENDING"}`.
- Every filter/sort change rewrites the URL (history replace/push, no reload), so any state
  is deep-linkable: navigating straight to a crafted URL reproduces the filtered view.
- Opening a video's editor overlay adds `&d=ud&udvid=<VIDEO_ID>` (seen in another tab).

Observed `filter` chip encodings:

| Chip | URL `filter` entry |
|---|---|
| Visibility (multi) | `{"name":"VISIBILITY","value":["PUBLIC","UNLISTED"]}` (also `PRIVATE`, `HAS_SCHEDULE`, `DRAFT`) |
| Copyright claims | `{"name":"HAS_COPYRIGHT_CLAIM","value":"VIDEO_HAS_COPYRIGHT_CLAIM"}` |
| Title / Description / Views | `{"name":"TITLE"|"DESCRIPTION"|"VIEWS", ...}` (value shape not captured: applying requires typing, which this study did not do; expect a string for text, operator + number for views) |

## 2. Layout

- Filter bar `ytcp-filter-bar`: filter icon + input; click opens a `ytcp-text-menu`
  (`tp-yt-paper-listbox` of `tp-yt-paper-item`). Each item has
  `test-id='{"filterName":"<NAME>"}'`. Items (alphabetical in pt-BR):
  - `VIDEO_LINKING_STATUS` (Brand access)
  - `MFK_RESTRICTIONS` (Made for kids)
  - `DESCRIPTION` (Description contains)
  - `HAS_COPYRIGHT_CLAIM` (Claims) - applied immediately as a chip, no dialog
  - `AGE_RESTRICTION`
  - `TITLE` (Title contains)
  - `VISIBILITY`
  - `VIEWS`
- **No Playlist filter exists** on the Videos tab filter menu (checked this account). Playlist
  membership must come from the Playlists tab / playlist detail (see `playlist-detail.md`).
- Filter dialog: `ytcp-filter-dialog` (inside `tp-yt-paper-dialog`), Apply button
  `#apply-button` (`ytcp-button`), close via `ytcp-icon-button`.
  - Visibility: `ytcp-filter-multiselection-dialog-content`, checkboxes with
    `test-id` = `PUBLIC`, `PRIVATE`, `UNLISTED`, `HAS_SCHEDULE`, `DRAFT`.
  - Title / Description: `ytcp-filter-text-dialog-content`, one `tp-yt-paper-input`
    ("contains" value), no maxlength.
  - Views: `ytcp-filter-number-dialog-content`, operator dropdown (`>=`, `<=`) + number input.
- Applied filters render as chips in `ytcp-chip-bar` inside the filter bar; each chip has
  a delete (x) icon. Multiple chips combine with AND.
- Table header `ytcp-table-header`, cells `.cell-header.tablecell-<col>`:
  selection, video, restrictions, visibility, date (`sortable`), views (`sortable`), comments.
  Only **Date** and **Views** are sortable. Sort buttons: `button#date-header-name`
  (aria "Sort by Date") and `button#views-header-name` (aria "Sort by Views").
  Active column gets class `column-sorted`.
- Footer `ytcp-table-footer`: "Rows per page" `ytcp-select` (options **10 / 30 / 50**,
  default 30), range text "N-N of about N", prev/next `ytcp-icon-button`s
  (`#navigate-before`, `#navigate-after`).

## 3. Network

All list changes call:

`POST https://studio.youtube.com/youtubei/v1/creator/list_creator_videos?alt=json`

Auth: session cookies + `Authorization: SAPISIDHASH ...` (redacted). Request body keys:
`context`, `filter`, `order`, `pageSize`, `pageToken` (only on next pages), `mask`
(about 61 top-level field groups requested).

`filter` is a boolean expression tree, not the URL chips:

```json
{"and":{"operands":[
  {"channelIdIs":{"value":"<CHANNEL_ID>"}},
  {"and":{"operands":[
    <chip predicates...>,
    {"and":{"operands":[
      {"videoOriginIs":{"value":"VIDEO_ORIGIN_UPLOAD"}},
      {"not":{"operand":{"contentTypeIs":{"value":"CREATOR_CONTENT_TYPE_SHORTS"}}}}]}},
    {"not":{"operand":{"tvfilmTypeIs":{"value":"VIDEO_TVFILM_TYPE_MOVIE"}}}},
    {"not":{"operand":{"tvfilmTypeIs":{"value":"VIDEO_TVFILM_TYPE_EPISODE"}}}},
    {"not":{"operand":{"tvfilmTypeIs":{"value":"VIDEO_TVFILM_TYPE_EVENT"}}}}
  ]}}
]}}
```

The tab-specific part (uploads, not Shorts, not TV/film) is always present on the Videos tab.
Chip predicates observed:

- Copyright: `{"hasCopyrightClaim":{}}`
- Visibility PUBLIC + UNLISTED:
  ```json
  {"or":{"operands":[
    {"and":{"operands":[{"privacyIs":{"value":"VIDEO_PRIVACY_PUBLIC"}},
      {"not":{"operand":{"isSponsorsOnly":{}}}},{"not":{"operand":{"isSuperfansOnly":{}}}}]}},
    {"and":{"operands":[{"privacyIs":{"value":"VIDEO_PRIVACY_UNLISTED"}},
      {"not":{"operand":{"isSponsorsOnly":{}}}},{"not":{"operand":{"isSuperfansOnly":{}}}}]}}]}}
  ```
  (Expected analogues: `VIDEO_PRIVACY_PRIVATE`; schedule/draft predicates not captured.)
- Title / description / views predicates: not captured (would need typing). Likely names
  to verify: `titleContains`-style text predicate, views numeric comparison.

`order` enum observed:

| UI | `order` |
|---|---|
| Date desc (default) | `VIDEO_ORDER_DISPLAY_TIME_DESC` |
| Date asc | `VIDEO_ORDER_DISPLAY_TIME_ASC` |
| Views desc | `VIDEO_ORDER_VIEW_COUNT_DESC` |
| Views asc | `VIDEO_ORDER_VIEW_COUNT_ASC` |

Response keys: `responseContext`, `videos[]`, `nextPageToken` (opaque, ~116 chars),
`videosTotalSize`. Per-video keys include `videoId`, `title`, `description`, `privacy`,
`channelId`, `timePublishedSeconds`, `timeCreatedSeconds`, `thumbnailDetails`, `draftStatus`,
`permissions`, `lengthSeconds`, `status`, `statusDetails`, `features`, `watchUrl`,
`monetization`, `visibility`, `origin`, `inlineEditProcessingStatus`, `videoDurationMs`,
`audienceRestriction`, `allRestrictions`, `videoResolutions`, `videoPrechecks`,
`mfkSettings`, ... (field set driven by `mask`).

## 4. Pagination / filtering / sorting

- Page size = rows-per-page selector (10/30/50); sent as `pageSize`.
- Next page: same body + `pageToken` = previous `nextPageToken`. Forward-only cursor; the
  UI "previous" re-fetches. Any filter/sort change resets to page 1 (no token).
- `videosTotalSize` feeds "of about N" (approximate).
- Sorting: first click on a new column = DESC, second click toggles ASC. Switching column
  may briefly issue the request with the old order; wait for the final response.
- No infinite scroll; table replaces rows per page.

## 5. Automation notes

- Stable hooks: `ytcp-filter-bar`, `ytcp-chip-bar`, menu items by
  `test-id='{"filterName":"..."}'`, `ytcp-filter-dialog`, `#apply-button`, checkbox
  `test-id`s, `#date-header-name`, `#views-header-name`, `ytcp-table-footer ytcp-select`,
  `#navigate-after`. Avoid text labels (localized).
- Clicking `.tablecell-views` div does nothing; click the inner `button#views-header-name`.
- Wait signal: a new `list_creator_videos` response then `ytcp-video-row` re-render.
- Fastest path for state: navigate to a crafted `?filter=...&sort=...` URL instead of
  clicking through dialogs.
- Network capture: page uses XHR; patching `XMLHttpRequest.prototype.open/send` after load
  captures bodies (DevTools-style `read_network_requests` shows URL/status only).
- Be careful not to leak `channelIdIs` / `pageToken` in logs.

## 6. DriveYT notes

- Lookup of a just-uploaded video by title: call `list_creator_videos` from the page context
  with the default Videos filter + title predicate (or no predicate, `order`
  `VIDEO_ORDER_DISPLAY_TIME_DESC`, `pageSize` 10) and match `title` client-side; a
  just-uploaded item is on page 1 by date desc, which avoids needing the title-search
  predicate shape. Better still: capture `videoId` from the upload flow itself
  (`upload-completion-signals.md`).
- Folder (playlist) views: not available through this filter bar; use playlist endpoints
  / Playlists tab instead, then optionally intersect with `list_creator_videos` results.
- Replicate in native UI: visibility multi-select, title search, views range, date/views
  sort, page size 10/30/50, cursor-based "Load more". Simplify: drop brand access / age /
  MFK chips initially.
- Open questions: exact predicate names for TITLE/DESCRIPTION/VIEWS/DRAFT/HAS_SCHEDULE
  (capture by applying one filter with a harmless value in a future pass, with user OK).
