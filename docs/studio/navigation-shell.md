# YouTube Studio: global navigation shell

Studied read-only in the user's signed-in Chrome, with the UI in pt-BR. Labels are given in English, with the pt-BR text in parentheses where automation might match on text. Prefer ids and attributes, because the visible text depends on the account's UI language.

## 1. Purpose and URLs

The shell wraps every Studio page: the left navigation drawer, the top header and global dialogs such as Settings.

- Entry point: `https://studio.youtube.com/` redirects to `/channel/<CHANNEL_ID>` (Dashboard). Read `<CHANNEL_ID>` from `location.pathname` after the redirect.
- Per-video pages leave the channel prefix out: `/video/<VIDEO_ID>/edit`, `/video/<VIDEO_ID>/editor`, `/video/<VIDEO_ID>/translations`, ...
- The Settings dialog does **not** change the URL. It is a modal opened from the drawer.
- Client identity (from `ytcfg`): `INNERTUBE_CLIENT_NAME=WEB_CREATOR`, `INNERTUBE_CONTEXT_CLIENT_NAME=62`, `INNERTUBE_CLIENT_VERSION=1.YYYYMMDD.xx.xx`. The version changes often, so read it at runtime from `ytcfg.get(...)`.

## 2. Layout

### Left drawer: `ytcp-navigation-drawer`
- Top: the channel avatar, linking to the public channel (`a#overlay-link-to-youtube` -> `https://www.youtube.com/channel/<CHANNEL_ID>/`), with the channel name underneath.
- Main items are `a#menu-item-N` (with an inner `tp-yt-paper-icon-item#menu-paper-icon-item-N`):

| id | Label (pt-BR) | href |
|---|---|---|
| menu-item-0 | Dashboard (Painel) | `/channel/<CHANNEL_ID>` |
| menu-item-1 | Content (Conteúdo) | `/channel/<CHANNEL_ID>/videos/upload` (tabs: `/videos/short`, `/videos/live`, `/content/posts`, `/content/playlists`, `/content/podcasts`) |
| menu-item-2 | Analytics (Insights) | `/channel/<CHANNEL_ID>/analytics/hub_overview` |
| menu-item-3 | Community (Comunidade) | `/channel/<CHANNEL_ID>/comments/inbox` |
| menu-item-4 | Subtitles/Languages (Idiomas) | `/channel/<CHANNEL_ID>/translations` |
| menu-item-5 | Content detection (Detecção de conteúdo) | `/channel/<CHANNEL_ID>/copyright` |
| menu-item-6 | Earn (Ganhos) | `/channel/<CHANNEL_ID>/monetization/overview` |
| menu-item-7 | Customization (Personalização) | `/channel/<CHANNEL_ID>/editing/profile` |
| menu-item-8 | Audio library (Biblioteca de áudio) | `/channel/<CHANNEL_ID>/creator_music` |

The item indices depend on channel eligibility (for example, Earn can be missing), so match on the href suffix, not on N.
- Footer: `tp-yt-paper-icon-item#settings-item` (Settings, which opens the dialog) and `#send-feedback-item` (Send feedback).
- Content list URLs carry state in the query string: `?filter=[]&sort={"columnType":"date","sortOrder":"DESCENDING"}` (URL-encoded JSON).

### Top bar: `ytcp-header`
- Collapse menu: `ytcp-icon-button[aria-label]` (the hamburger icon). Studio logo: `a#home-button`.
- Search: `input#query-input` inside `div#search-layer`, plus clear `#clear-icon` and results `div#results`. It searches the user's own channel content.
- Help (`aria-label` Ajuda) and Notifications (`aria-label` Notificações, with an unseen count from `notification/get_unseen_count`).
- A new "Ask Studio" AI button (Pergunte ao Studio).
- **Create** button: `button[aria-label="Criar"]`. It opens a `ytcp-text-menu` whose items are `tp-yt-paper-item` with a stable `test-id`:
  - `upload`: Upload videos (opens the upload dialog)
  - `live`: Go live
  - `create-post`: Create post
  - `new-playlist`: New playlist
  - `new-podcast-show-selector`: New podcast
  - `new-course`: New course
- Account: `button#avatar-btn` (aria-label "Account"). It opens `ytd-multi-page-menu-renderer` with `ytd-active-account-header-renderer` and `ytd-compact-link-renderer` items: Your channel, YouTube, **Switch account (Mudar de conta)**, Sign out, Send feedback, and a theme toggle (`ytd-toggle-theme-compact-link-renderer`).

### Channel switcher
There is no separate switcher in the header. "Switch account" in the avatar menu opens a submenu page with the accounts and brand channels. Switching reloads Studio on the new `/channel/<CHANNEL_ID>`. The submenu was not opened in this study. DriveYT should detect the active channel from the URL after every navigation.

### Settings dialog: `ytcp-settings-dialog` > `ytcp-dialog#settings-dialog`
- Left `ytcp-navigation` with `li` ids: `studio` (General), `channel`, `uploads` (Upload defaults), `permissions`, `community` (Community moderation), `channel_demographics`, `contracts`.
- Footer buttons: `ytcp-button#cancel-button` (Close/Fechar) and `ytcp-button#submit-button` (Save/Salvar). Save stays disabled until something changes.
- General: default currency select (`Unidades padrão`).
- Permissions: `ytcp-permissions-settings`, with a user table and `#add-user-button` (Invite). Do not touch.

#### Upload defaults (`ytcp-upload-defaults-settings`)
Two `tp-yt-paper-tab`s: `#basicInfo` and `#advancedSettings`.

Basic info:
- Title: `ytcp-form-textarea#title-textarea` (default title, same 100-char limit as the video title)
- Description: `ytcp-form-textarea#description-textarea` (5000 chars)
- Visibility: `ytcp-form-select#privacy-select` (trigger `#trigger`). The options' `test-id` values are `VIDEO_PRIVACY_PUBLIC`, `VIDEO_PRIVACY_PRIVATE` and `VIDEO_PRIVACY_UNLISTED`, and the default is unset ("Selecionar").
- Tags: `ytcp-form-input-container#tags-container` with `ytcp-chip-bar#chip-bar` and `input#text-input` (comma separated), plus `#tags-count` (500-char total limit).

Advanced settings:
- Automatic chapters: `ytcp-form-checkbox#auto-chapter-select`
- License: `ytcp-form-select#license-select` (Standard YouTube License / Creative Commons)
- Category: `ytcp-form-select#category-select` (default None)
- Video language: `ytcp-form-language-input#audio-language`
- Caption certification: `ytcp-form-select#uncaptioned-reason-select` (default None)
- Title and description language: `ytcp-form-language-input#metadata-language`
- Comments: `ytcp-select#enablement-state-select` (On / Off / ...) and moderation `ytcp-select#moderation-type-select` (None / Basic / Strict / Hold all)
- Show likes count: `ytcp-form-checkbox#allow-ratings-checkbox`

## 3. Network

All calls are `POST https://studio.youtube.com/youtubei/v1/<path>?alt=json` with a JSON body that holds `context.client{clientName:62, clientVersion}`. Auth uses the browser cookies plus a SAPISIDHASH `Authorization` header (redacted here).

Seen on shell/dashboard load:
- `creator/get_channel_dashboard`, `creator/list_creator_videos`, `creator/get_creator_videos`
- `creator/get_creator_communications`, `creator/get_creator_google_hats_trigger_ids`
- `notification/get_unseen_count` (header bell)
- `att/get`, `att/esr` (attestation/botguard), `security/get_web_reauth_url`
- `feedback`, `upload/feedback`, `log_event`, `get_survey` (telemetry, ignore)

Opening Settings > Upload defaults made **no** network call except `creator/list_creator_delegates` (Permissions). So the upload-default values are already in memory, preloaded with the channel data (probably from `get_creator_channels`/initial data). Save was not exercised: the expected endpoint (unconfirmed) is a `creator/update_creator_channels`-style call.

## 4. Pagination / lazy loading
None in the shell itself. Dialog sections are rendered on demand (the DOM for a section exists only after its `li` is selected). The Create and account menus are built lazily inside `ytcp-popup-container` the first time they open.

## 5. Automation notes
- Stable hooks: `ytcp-navigation-drawer a[href$="/videos/upload"]`, `#settings-item`, `button#avatar-btn`, the Create menu `tp-yt-paper-item[test-id="upload"]`, the settings `li#uploads`, and the form-control ids listed above. Avoid text matching because the UI language varies.
- Readiness: wait for `ytcp-header` and `ytcp-navigation-drawer` to exist and for `#loading-bar` (`tp-yt-paper-progress`) to go idle. After clicking a settings `li`, wait for the section component (for example `ytcp-upload-defaults-settings`) to exist.
- Pitfall: coordinate clicks inside the settings dialog landed on the wrong `li` once. Use element clicks (`li#uploads`).
- Pitfall: Escape does not always close `ytcp-text-menu` or the account popup. Clicking elsewhere or toggling the button again works.
- Close the settings dialog with `#cancel-button`. Never use `#submit-button` unless the user explicitly saves.
- `att/get` means botguard runs. Replaying youtubei calls outside the page may need the attestation token, so calling them in-page (page fetch with the page's headers) is safer.

## 6. DriveYT mapping
- Replicate the drawer as the native sidebar, but only for the DriveYT scope: Content (videos/shorts/live/playlists), Comments, Subtitles, and maybe Analytics. Link out for the rest.
- Create menu -> native "Upload" and "New playlist" actions first. Skip live, posts, podcasts and courses.
- Account/channel: show the active channel from the URL and offer a "Switch channel" that drives the avatar menu -> Switch account, then re-reads the channel id.
- Upload defaults: read them once (from the dialog or the preloaded data) and prefill the native upload form with them, so DriveYT behaves like Studio. Editing the defaults can be a later feature that drives this dialog and saves through `#submit-button`.
- The notification bell count (`notification/get_unseen_count`) is cheap to show as a badge.
