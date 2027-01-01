# Unverified endpoints and bodies

Everything below is built from partial observation or inference and still needs a
captured request/response from a real Studio session (with the user's consent) before
it is trusted. Source of truth for the shapes: `crates/studio/src/payloads.rs` and
`crates/studio/src/bridge.js`. Tests only cover these against hand-written fixtures.

## Endpoints and request bodies

| Endpoint | Builder | What is guessed |
|---|---|---|
| `POST upload.youtube.com/upload/studio` (resumable start/query/upload) | `bridge.js` `uploadStart`/`uploadQuery`/`uploadChunk` | start body `{"frontendUploadId"}`, header set, that the final chunk response carries `scottyResourceId` |
| `upload/createvideo` | `create_video` | whole body: `resourceId.scottyResourceId.id`, `initialMetadata` keys, `privacy.newPrivacy: "PRIVATE"` (not the `VIDEO_PRIVACY_*` form), `presumedShort`; response `videoId` location (top level vs `contents.uploadFeedbackItemRenderer...`) |
| `video_manager/metadata_update` | `metadata_update` | `privacy.newPrivacy` enum form, response `resultCode` values besides `UPDATE_SUCCESS` |
| `video_manager/metadata_update` (audience) | `made_for_kids_value` | `madeForKids.newMfk` key and the `VIDEO_MADE_FOR_KIDS_MFK`/`_NOT_MFK` values (taken from the editor radio names); also sent in `upload/createvideo` `initialMetadata` |
| `video_manager/metadata_update` (folder marker) | `metadata_update` via `save_marker` | description line `dyt:<id>.<keys>` / `dyt:-.<keys>` and tag `dyt<id>.<keys>`: whether a tag may contain `,` and `.`, tag length limit with several folders |
| `video_manager/metadata_update` (tags) | `tags_value` | `tags.newTags: [..]` key and that it replaces all tags; also sent in `upload/createvideo` `initialMetadata.tags` with the `dyt:<id>` description line when the content id is known before upload |
| `video_manager/metadata_update` (thumbnail) | `metadata_update_thumbnail` | `videoStill.operation` and `image.dataUri` shape |
| `video/delete` | `video_delete` | body `{"videoId"}`; Studio may use `creator/enqueue_creator_bulk_delete` instead |
| `playlist/create` | `playlist_create` | `privacyStatus` enum form (`PRIVATE` vs `PLAYLIST_PRIVACY_*`), response `playlistId` key |
| `playlist/delete` | `playlist_delete` | endpoint path and body entirely guessed, mirrors `playlist/create` |
| `browse/edit_playlist` | `playlist_add_videos`/`playlist_remove_videos` | action enum names, `removedVideoId` vs `setVideoId` |
| `browse/edit_playlist` (description) | `playlist_set_description` | `ACTION_SET_PLAYLIST_DESCRIPTION` action and `playlistDescription` key; description limit (index parts kept at 4900 chars); whether newlines survive |
| `creator/list_creator_playlists` | `list_creator_playlists` | filter/order/mask names, `videoCount` type, `description` mask field and its response shape (string or `{simpleText}`/`{runs}`); a rejected mask field is dropped and retried |
| `creator/list_creator_playlist_videos` | `list_creator_playlist_videos` | endpoint path, body, and which array key holds items (`videos`/`items`/`playlistVideos`) |
| `creator/get_creator_videos` | `get_creator_videos` | body `{"videoIds", "mask"}` |
| `creator/list_creator_videos` | `list_creator_videos` | order enum names other than date desc, the mask fields `tags`, `statusDetails`, `uploadErrorMessage`, `processingFailureReason` |

## Response fields

- `processingProgress`: only expected while `VIDEO_STATUS_UPLOADED`. Fields
  `processingStatus`, `partsProcessed`, `partsTotal`, `timeLeftMs` and the terminal
  status names (`*_SUCCEEDED`/`*_COMPLETED` treated as done) are unverified.
- Failure text: `statusDetails.failureReason`/`rejectionReason`/`uploadStatusReason`,
  `processingFailureReason`, `uploadErrorMessage` (string or `{simpleText|runs|message}`).
- `videoPrechecks.copyrightPrechecksDone: false` mapped to checks in progress.
- In-flight enums: `VIDEO_STATUS_FAILED`, `VIDEO_STATUS_REJECTED`, `DRAFT_STATUS_DRAFT`.

- `tags` in video responses: parsed leniently as a string array, `{tags|newTags|values|items: [...]}`, an array of `{tag|value|text|name}` objects, or a comma-separated string. Whether list results carry tags/description at all is unknown; missing ones are fetched with `get_creator_videos`.

## Error shapes

- youtubei `{"error":{"code","message","status","errors[].reason","details[].reason"}}`
  classified by status/reason/message: `UNAUTHENTICATED` -> `AuthRequired`,
  `RESOURCE_EXHAUSTED`/quota/limit -> `UploadLimit`, `PERMISSION_DENIED` -> `AuthRequired`,
  `NOT_FOUND`, `INVALID_ARGUMENT`/`FAILED_PRECONDITION` -> `Invalid`, `UNAVAILABLE`/`INTERNAL` -> `Transient`.
- createvideo limit/verification errors as `errorMessage` + reason enum with HTTP 200
  (field names `errorMessage`, `errorReason` guessed).
- Signed-out: HTML login redirect body, or `responseContext.mainAppWebResponseContext.loggedOut: true`.
- Daily limit / unverified account (15 min cap) exact enum values.
