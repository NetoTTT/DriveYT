# YouTube Studio: Playlist detail / edit page

Studied read-only in the user's own Chrome session (UI locale pt-BR; labels below are given in English with the pt-BR text in parentheses, because the automation layer will see the localized text). Nothing was saved, created or removed.

## 1. Purpose and URL pattern

Studio page for a single playlist. It has its own left nav (the channel nav is replaced) with the sections Details, Videos, Insights, Languages, Comments.

| Section | URL |
|---|---|
| Details (Detalhes) | `https://studio.youtube.com/playlist/<PLAYLIST_ID>/edit` |
| Videos (Vídeos) | `https://studio.youtube.com/playlist/<PLAYLIST_ID>/videos` |
| Insights, Languages, Comments | sibling routes under `/playlist/<PLAYLIST_ID>/...` (not opened) |

Entry point: Content > Playlists, `https://studio.youtube.com/channel/<CHANNEL_ID>/content/playlists?filter=[]&sort={"columnType":"lastTimeUpdated","sortOrder":"DESCENDING"}`. Clicking a row's thumbnail or title opens `/playlist/<PLAYLIST_ID>/edit`. The URL has no channel id, so deep links work directly. The back arrow at the top left ("Channel content") goes back to the list.

Playlist list columns (for reference): Playlist (thumb, title, description or "Add description"), Type (Playlist / Podcast / Course), Visibility, Last updated, Video count, Views.

## 2. Layout

### Left nav (`ytcp-navigation-drawer`)
Back link, playlist thumbnail collage, "Your playlist" plus the title, then the Details / Videos / Insights / Languages / Comments items.

### Details page (`ytcp-playlist-details-section`)
Header: page title "Playlist details", plus buttons **Undo changes** (`#discard`) and **Save** (`#save`). Both are disabled until a field changes. Then the overflow button (`ytcp-playlist-overflow-menu#playlist-overflow-menu`, button `#overflow-menu-button`).

Main column (`ytcp-playlist-metadata-editor`):
- **Title (required)**: `#title-textarea` (a `ytcp-social-suggestions-textbox`). Limit is 150 chars (YouTube playlist limit, not measured here).
- **Description**: `#description-textarea` inside `#description-container`. Limit is 5000 chars.
- **Language** section: "Title and description" dropdown, default "Select" (`#language-container`). This sets the original language, and it also drives the Languages tab.

Side panel (`ytcp-playlist-metadata-editor-sidepanel`):
- **Visibility** (`ytcp-playlist-metadata-visibility`, `#metadata-visibility-menu` / `#visibility-menu`, a `ytcp-text-menu`): Public (Pública), Private (Particular), Unlisted (Não listada).
- **Default video order** (Ordem padrão dos vídeos; `ytcp-playlist-metadata-sorting`, `#metadata-sorting-menu` / `#sorting-menu`), with a help icon. Values:
  1. Date published (newest)
  2. Date published (oldest)
  3. Most popular (Favoritos do público)
  4. Date added (newest)
  5. Date added (oldest)
  6. Manual (Organizado manualmente no YouTube)

Overflow menu items: Get shareable link (Gerar link compartilhável), Edit on YouTube (opens the youtube.com playlist editor), Set as podcast, Mark as course, **Delete** (Excluir, destructive, not clicked).

### Videos page (`ytcp-playlist-video-section` > `ytcp-playlist-video-section-content`)
- Header "Playlist videos", with the button **EDIT ON YOUTUBE** at the top right.
- Table (`ytcp-table-header`, rows are `ytcp-video-row`), columns: checkbox (`ytcp-checkbox-lit`), Video (thumb + duration, title, description snippet, channel chip: **the playlist can contain other channels' videos**), Restrictions (Avisos), Visibility, Date (+ status "Published"), Views, Comments.
- Unavailable or private items show "[Private video]" with a grey thumbnail and an inline **Remove** button (`ytcp-video-list-cell-actions`).
- **No drag handles / reorder in Studio.** Manual reorder only happens through "Edit on YouTube" (youtube.com/playlist?list=<PLAYLIST_ID>), or by setting the default order. DriveYT must do reordering through the youtube.com editor (or its `browse/edit_playlist` call, not captured here).
- Footer (`ytcp-table-footer`): "Rows per page: 30" dropdown, range text "1–6 of many", first/prev/next/last buttons.

### Bulk actions bar (`ytcp-video-bulk-actions` / `ytcp-bulk-actions`)
Appears once at least one row is checked. It holds "N selected", then **Edit** ▾, **Add to playlist** ▾, **More actions** ▾, and X to clear the selection.
- Edit ▾ fields: Title, Description, Tags, Visibility, AI usage, Audience, Automatic chapters, Caption certification, Category, Comments, Embedding, License, Recording date, Shorts remixing, Live chat, User ratings, Video language (same as the Content > Videos bulk edit).
- More actions ▾: Download, **Delete forever** (Excluir para sempre, destructive), **Remove from playlist** (Remover da playlist).

### "Add to playlist" dialog (`ytcp-bulk-add-playlists` > `ytcp-text-dropdown-trigger#add-to-playlist-button` -> `ytcp-playlist-dialog`)
The same `ytcp-playlist-dialog` component is used in the video details page's Playlists field.
- `tp-yt-paper-dialog#dialog` aria-label "Choose playlists" (Escolher playlists).
- Search: `ytcp-search-bar#search-input` > `input#search-input`, placeholder "Search playlist". It filters client-side.
- List: `ytcp-checkbox-group#playlists-list` with `tp-yt-iron-list` (virtualized, scrolls). Items are `label#checkbox-item-N`, `ytcp-checkbox-lit#checkbox-N`, `span#checkbox-label-N` (N = index, **not** the playlist id). Playlists that already contain the selection come pre-checked and are listed first.
- Footer: **New playlist** ▾ (`ytcp-text-menu#action-menu`) with New playlist / New podcast / New course, and **Save** (disabled until something changes).

## 3. Network calls (all `POST https://studio.youtube.com/youtubei/v1/...?alt=json`, with the auth headers and cookies of the session; redacted)

| Trigger | Endpoint |
|---|---|
| Open detail page | `creator/get_creator_playlists` (playlist metadata by id; fired twice), `creator/get_creator_channels`, `creator/get_supported_content_languages`, `get_creator_social_suggestions` (title/description textbox) |
| Open Videos tab | `creator/list_creator_playlist_videos` (paged list of playlist items), `creator/check_creator_bulk_action`, `creator/check_creator_bulk_delete`, `creator/list_creator_playlists` |
| Check a row | `creator/check_creator_bulk_action` (eligibility of the selection) |
| Open Add to playlist | `creator/list_creator_playlists` (all channel playlists for the dialog) |
| Save metadata / remove / add (not triggered) | expected `playlist/edit` or `creator/...` edit calls; capture them in a later session with an explicit test playlist |
| Noise | `log_event` (blocked by the ad blocker), `get_survey` |

Request bodies were not captured (the tool shows only URL, method and status). Bodies follow the usual `{context:{client:{clientName:62, ...}}, ...}` shape. Capture them later with a fetch/XHR hook in page JS.

## 4. Pagination / filtering / sorting
- The Videos table pages server-side through `list_creator_playlist_videos` (page size from the "Rows per page" setting, 30 by default). The footer says "of many" (no exact total), so use the playlist's video count from the list/metadata.
- No filter bar and no column sorting on the playlist Videos table. The order is the playlist order.
- The add-to-playlist list is virtualized (iron-list), so scroll it or use search to reach items.

## 5. Automation notes
- Stable selectors: `ytcp-playlist-metadata-editor #title-textarea`, `#description-textarea`, `#visibility-menu`, `#sorting-menu`, `#save`, `#discard`, `#overflow-menu-button`, `ytcp-video-row`, `ytcp-video-bulk-actions`, `#add-to-playlist-button`, `ytcp-playlist-dialog #search-input`, `#playlists-list`.
- State signal: `#save` becomes enabled (no `disabled` attribute) once the form is dirty. After a save, wait for it to become disabled again or for the toast.
- Labels are localized, so match on ids/tags, never on text.
- Checkbox ids are index-based and the list is virtualized, so map to playlist ids by reading the label text (or use `list_creator_playlists` data), not by `#checkbox-N`.
- Reading a URL with query strings through the tooling can be blocked (it protects cookie/query data). Read `location.pathname` instead.
- Dropdown popups render in overlay containers outside the trigger element. Query them globally (`tp-yt-paper-item`, `[role=option]`) and close them with Escape.

## 6. DriveYT notes
- Playlist = folder. Details map to folder properties (name = title, description, visibility, sort mode). The Videos list is the folder contents.
- Add to playlist dialog = a "Move/Copy to folder" picker, multi-select with checkboxes plus create new folder. A video can be in many playlists (tags, not exclusive folders), so the UI should show it as "labels/folders".
- Remove from playlist: bulk action, and per-item for unavailable items.
- Reorder: not in Studio. Either drive youtube.com's playlist editor or offer only the sort mode. The default-order dropdown is the simple replacement.
- Simplify: skip Insights/Comments, and treat Languages as advanced. Podcast/course conversion is out of scope.
- Show foreign (other channel) and private/deleted entries distinctly, since playlists are not restricted to the user's own uploads.
