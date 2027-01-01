# Session and account detection

Read-only study of how DriveYT can confirm, from inside the user's own Chrome, that it is signed in and pointed at the right channel before it queues uploads or deletes. Observed on a signed-in owner session, client `WEB_CREATOR` version `1.2026122x`. Personal values are left out.

## 1. Purpose and URL pattern

- Entry URL: `https://studio.youtube.com/`. When signed in, it redirects client-side to `/channel/<CHANNEL_ID>` (the dashboard).
- Every Studio route carries the channel id: `/channel/<CHANNEL_ID>/videos/upload?...`, `/channel/<CHANNEL_ID>/editing/...`, `/video/<VIDEO_ID>/edit`.
- `<CHANNEL_ID>` is 24 characters and starts with `UC`.

## 2. Signals on the page

### ytcfg (`window.ytcfg.get(key)`, backed by `ytcfg.data_`)

| Key | Observed shape | Use |
|---|---|---|
| `LOGGED_IN` | `true` | Main logged-in flag |
| `CHANNEL_ID` | `UC…` (24 chars) | Channel Studio is acting for |
| `DELEGATION_CONTEXT` | `{externalChannelId, roleType:{channelRoleType}}` | `externalChannelId === CHANNEL_ID`. The role was `CREATOR_CHANNEL_ROLE_TYPE_OWNER` |
| `INNERTUBE_CONTEXT_SERIALIZED_DELEGATION_CONTEXT` | base64 string | Sent in `context.request` / headers on youtubei calls |
| `SESSION_INDEX` | `"0"` | Google multi-login index (`authuser`). Send it as the `X-Goog-AuthUser` header |
| `DATASYNC_ID` | `<obfuscated_gaia>\|\|<delegated?>` (23 chars when not delegated) | Identifies the Google account. The part after `\|\|` is filled in for brand-account or delegated sessions |
| `DELEGATED_SESSION_ID` | undefined on a personal-channel session | Set (pageId) when acting as a brand account. Send it as `X-Goog-PageId` |
| `USER_SESSION_ID` | string | Per-session id |
| `IS_MADISON_ACCOUNT` | `false` | Internal account-type flag |
| `ACCOUNT_FLAGS` | `{has_unacknowledged_copyright_takedown, has_unacknowledged_tou_strike, has_artist_roster}` | Good pre-flight check: if a strike is unacknowledged, block bulk actions |
| `INNERTUBE_API_KEY`, `INNERTUBE_CLIENT_NAME` (`WEB_CREATOR`), `INNERTUBE_CLIENT_VERSION`, `INNERTUBE_CONTEXT_CLIENT_NAME` (62), `VISITOR_DATA`, `XSRF_TOKEN`, `HL`, `GL` | | Needed to replay youtubei calls. Treat them as secrets and never log them |
| `CHANNEL_HANDLE`, `USER_ACCOUNT_NAME` | not present | Get the handle and name from the account menu or the API instead (see below) |

`INNERTUBE_CONTEXT.user` holds only `lockedSafetyMode`. There is no identity in it.

### DOM

- Header: `ytcp-header`. Avatar button: `#avatar-btn` (aria-label holds the account name). Clicking it opens the account menu, which has the channel name, handle, "Switch account" and "Your channel".
- `ytcp-account-linking-dialog-trigger` is present in the shell.
- The URL path segment `location.pathname.split('/')[2]` matched `CHANNEL_ID`.

## 3. Network calls seen on load

All are POST `https://studio.youtube.com/youtubei/v1/<path>?key=<API_KEY>&alt=json`, with the body `{context:{client:{clientName:62,clientVersion,hl,gl,...}, request:{...delegation...}, user:{...}}}`:
`creator/get_channel_dashboard`, `creator/list_creator_videos`, `creator/get_creator_videos`, `creator/get_creator_communications`, `notification/get_unseen_count`, `att/get`, `att/esr`, `security/get_web_reauth_url`, `log_event`, `upload/feedback`, `get_survey`.

- `security/get_web_reauth_url` matters: Studio asks for a fresh sign-in (reauth) before sensitive actions. DriveYT must hand that step to the user and never automate it.
- The auth headers the page adds come from cookies and SAPISID: `Authorization: SAPISIDHASH …`, `X-Goog-AuthUser`, `X-Origin`. Redact them.

## 4. Signed-out / no-access behavior

Not tested live, because the study had to stay read-only. Expected behavior, to confirm later:
- Signed out: `studio.youtube.com` redirects to `accounts.google.com/ServiceLogin?service=youtube&continue=https://studio.youtube.com/...`. DriveYT should detect the host change and show "sign in in your browser".
- Google account with no channel: Studio shows a create-channel prompt or redirects to `youtube.com/create_channel`.
- `/channel/<OTHER_ID>` without a role on that channel: an error or permission page, or a redirect back to the user's own channel. So always re-read `CHANNEL_ID` after navigating. Do not trust the URL on its own.

## 5. Automation notes

Pre-flight check to run in the tab before any write job:
```js
const ok = ytcfg.get('LOGGED_IN') === true
  && ytcfg.get('CHANNEL_ID') === EXPECTED
  && ytcfg.get('DELEGATION_CONTEXT')?.externalChannelId === EXPECTED
  && location.pathname.includes(EXPECTED);
const role = ytcfg.get('DELEGATION_CONTEXT')?.roleType?.channelRoleType; // OWNER / MANAGER / EDITOR / VIEWER...
```
- Wait for `window.ytcfg?.get('CHANNEL_ID')` and `ytcp-header` before reading. ytcfg is filled in during boot.
- Pin to the account by using `?authuser=<SESSION_INDEX>`, or by checking `DATASYNC_ID` against the stored value. A different signed-in Google account can switch the default.
- Repeat the check right before each destructive step. The user can switch channels in another tab, and cookies are shared across tabs.
- Only allow deletes when the role is OWNER. Lower roles may be refused.

## 6. DriveYT notes

- On first run, show "Connected as <channel name> (<handle>)", taken from the avatar menu, and save `CHANNEL_ID` plus the `DATASYNC_ID` prefix as the profile key.
- Block the job queue whenever the pre-flight check fails. Show a banner asking the user to open Studio in their browser and pick the channel.
- Show the role badge, and warn on `ACCOUNT_FLAGS` strikes.
- Simplify: there is no in-app account switcher. Switching stays in the browser's own "Switch account" menu.
