# Studio: Content page, other tabs (focus: Playlists)

Studied read-only in the user's signed-in Chrome (UI locale pt-BR; labels below translated). No changes were made.

## 1. Purpose and URL patterns

Content page tabs (`tp-yt-paper-tab` ids, stable across locales):

| Tab | id | Path under `/channel/<CHANNEL_ID>/` | Row element |
|---|---|---|---|
| Videos | `video-list-uploads-tab` | `videos/upload` | `ytcp-video-row` |
| Shorts | `video-list-shorts-tab` | `videos/short` | `ytcp-video-row` |
| Live | `video-list-live-tab` | `videos/live` | `ytcp-video-row` |
| Posts | `content-list-post-tab` | `content/posts` | `ytcp-post-section` (no rows when empty) |
| Playlists | `playlist-list-tab` | `content/playlists` | `ytcp-playlist-row` |
| Podcasts | `podcast-list-tab` | `content/podcasts` | reuses `ytcp-playlist-section` + `ytcp-playlist-filter` |
| Courses | `courses-list-tab` | (not visited) | |
| Promotions | `content-list-promotions-tab` | (not visited) | |
| Collaborations | `video-list-collabs-tab` | (not visited) | |
| Ideas | `inspiration-tab` | (not visited) | |

The tab set is per-channel/feature-flag dependent; enumerate `tp-yt-paper-tab[id]` instead of hardcoding.

State is in the query string (URL-encoded JSON), e.g. playlists:
`?filter=[]&sort={"columnType":"lastTimeUpdated","sortOrder":"DESCENDING"}`
(videos tabs default to `columnType":"date"`). Navigating to the bare path redirects to add the defaults.

Shorts and Live are the same video table component (`ytcp-video-section`, `ytcp-bulk-add-playlists`) as Videos; see the videos doc. Posts and Podcasts were empty on this channel.

## 2. Playlists tab layout

- Filter bar: `ytcp-filter-bar#filter-bar` (filter icon + "Filter" text input, chips).
- Table columns (header tooltips in parentheses): Playlist (thumbnail + title + description or "Add description"), Type ("Playlist"/podcast etc.), Visibility (Public / Unlisted / Private, with icon), Last updated (date), Video count, Views (views while watched as part of the playlist).
- Row `ytcp-playlist-row`: `ytcp-playlist-thumbnail` (with video count overlay), hover action icons:
  - `#edit-button` "Details" (opens playlist editor on youtube.com/studio playlist page)
  - `#videos-button` "Videos"
  - `#analytics-button` "Insights"
  - (no id) "Watch on YouTube"
  - `#overflow-menu-button` "Options" -> `ytcp-playlist-overflow-menu` (not opened; likely delete/share)
- Footer `ytcp-table-footer`: "Rows per page: N", "A-B of N", prev/next.

### Create playlist dialog (look only)

Opened via header Create (`#create-icon`) -> menu items: Upload videos, Go live, Create post, New playlist, New podcast, New course.

Element: `ytcp-playlist-creation-dialog` > `ytcp-dialog#dialog` > `tp-yt-paper-dialog`. Title "Create a new playlist".

| Field | Selector | Values |
|---|---|---|
| Title (required) | `ytcp-social-suggestions-textbox#title-textarea` (inner `#input`, error `ytcp-form-error-tip`) | free text; YouTube limit 150 chars (counter appears on focus) |
| Description | `ytcp-social-suggestions-textbox#description-textarea` | free text; limit 5000 chars |
| Visibility | `ytcp-playlist-metadata-visibility#visibility-selector` -> `ytcp-text-menu#visibility-menu` | Public (default), Unlisted, Private |
| Default video order | `ytcp-playlist-metadata-sorting#metadata-sorting-menu` -> `#sorting-menu` | Date published (newest) [default], Date published (oldest), Most popular ("audience favorites"), Date added (newest), Date added (oldest), Manual |
| Language of title & description | dropdown "Select" | from `get_supported_content_languages` |
| Videos | "Add videos" button -> `ytcp-playlist-video-picker` | picker over channel videos |
| Close | `ytcp-icon-button#close-button` | |
| Create | `ytcp-button#create-button` | disabled until title non-empty. NOT clicked. |

Menu items are lazily rendered: `tp-yt-paper-item`s do not exist until the dropdown opens. Escape closes a dropdown without changing the value.

## 3. Network calls (all `POST https://studio.youtube.com/youtubei/v1/<x>?alt=json`, JSON body with `context` incl. client/user/delegation info; auth via SAPISIDHASH Authorization header + cookies, redacted)

| Trigger | Endpoint |
|---|---|
| Playlists list load / sort / page | `creator/list_creator_playlists` (list + pagination) |
| Playlists details hydrate | `creator/get_creator_playlists` |
| Any table load | `creator/check_creator_bulk_action`, `creator/check_creator_bulk_delete` (eligibility of bulk actions) |
| Shorts/Live tabs | `creator/list_creator_videos` (same as Videos with a type filter) |
| Opening Create playlist dialog | `creator/get_supported_content_languages` |
| Global | `notification/get_unseen_count`, `creator/get_creator_communications`, `promotions/get_account`, `get_survey`; `log_event` (blocked by adblock, harmless) |

Create was not triggered; expected endpoint is `playlist/create` (youtubei) with title, description, privacyStatus, videoIds; verify before implementing. Request bodies were not captured (the tool only lists URLs/methods); next pass should hook `fetch` via JS to log body keys (e.g. `pageSize`, `pageToken`, `filter`, `order`, `mask`).

## 4. Pagination / filtering / sorting

- Server-side paging via `list_creator_playlists` with page size from "Rows per page" (10 default; 30/50 options).
- Sort reflected in URL `sort` JSON; column headers clickable (Last updated default DESC).
- Filter reflected in URL `filter` JSON array.
- Thumbnails lazy-load (`ytcp-img-with-fallback`).

## 5. Automation notes

- Use ids, not text: tab ids above, `#edit-button`, `#videos-button`, `#analytics-button`, `#overflow-menu-button`, `#create-button`, `#close-button`, `#visibility-selector`, `#metadata-sorting-menu`.
- Locale: labels follow user UI language (pt-BR here); never match text.
- Wait signals: rows `ytcp-playlist-row` count > 0, or response of `list_creator_playlists`; dialog ready when `ytcp-playlist-creation-dialog tp-yt-paper-dialog` is visible (a hidden `ytcp-dialog` for operational errors always exists; filter by `offsetParent`).
- Row hover icons exist in DOM without hover (can be clicked via JS).
- Many hidden dialogs/ids are reused (`#dialog`, `#menu-button`); scope queries under the component tag.
- Tab clicks are SPA (no reload); read URL after ~2s.

## 6. DriveYT notes

- Native app: one "Content" view with a segmented control for Videos/Shorts/Live (same table model) plus Playlists; hide Posts/Podcasts/Courses/Promotions/Collabs/Ideas initially.
- Playlist list model: thumbnail, title, description, type, visibility, updated, count, views. Fetch by calling `list_creator_playlists` from inside the page session (`fetch` with page's `ytcfg` context) rather than scraping DOM.
- Create playlist form: title (150), description (5000), visibility enum, default order enum (6), language, optional videos. Replicate natively; submit through the browser session.
- Details/Videos actions open the youtube.com playlist editor; DriveYT can simplify to a native editor later.
