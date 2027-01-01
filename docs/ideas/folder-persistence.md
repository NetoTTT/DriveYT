# Folder persistence (implemented; Studio shapes unverified)

Goal: folders and their contents survive uninstalling DriveYT or moving to another machine, without one playlist per folder.

## Design

1. **Stable folder IDs.** Each folder gets a permanent base62 ID (0-9, a-z, A-Z) from a monotonic counter: 1 char up to 62 folders, 2 chars up to 3844. IDs are never reused, so renaming, moving or deleting a folder never changes another folder's ID.

2. **One private index playlist** ("DriveYT index") stores only the folder tree in its description, in DFS order, one folder per line: depth as leading dots, then ID, a space, and the folder's own name.

   ```
   dyt1 1/1
   0 Deadlock
   .1 Clips
   ..2 Best
   3 Roblox
   ```

   First line is a header: format version and part number. Cost is about the name plus 3 characters per folder. Names escape `\` as `\`, newline as `
`, carriage return as ``, and `<`/`>` (not allowed in YouTube descriptions) as `\l`/`\g`. Siblings are written sorted by name. If zlib + base64 (standard alphabet, padded) of the folder lines is shorter than the plain form, the compressed form is used: header `dyt1z n/m`, the base64 text split across parts in order. The decoder skips lines it does not understand and needs parts 1..m of one write (same `m` and form).

3. **Automatic spill.** When the tree exceeds the description limit (kept at 4900 characters for safety), it is split across chained private playlists "DriveYT index", "DriveYT index 2", and so on, each with its `dyt1 n/m` header. Extra parts are created on demand and deleted when the tree shrinks. In practice one playlist holds several hundred folders.

4. **Video membership lives in the video marker.** The identity marker becomes `dyt:<content id>.<folder ids>` in the last description line and `dyt<content id>.<folder ids>` as a tag. A video can be in several folders (Ctrl-drag adds): folder ids are comma-separated, sorted, e.g. `dyt:<content id>.3,aZ`; nothing after the dot = unfiled. Videos uploaded outside DriveYT have no content id and use `-` instead: `dyt:-.3` / `dyt-.3`; when such a video leaves its last folder the marker is removed. Old markers without a dot still parse (content id only, membership unknown). Moving videos between folders edits each moved video once (per-video saves in the background, rate limited, repeated changes to one video coalesced; the UI updates immediately).

5. **Rebuild.** Sync reads the index playlist(s) and every video's marker and recreates the tree and memberships in the local database.

## Sync rule

- Fresh database (no folders): the tree and memberships come entirely from the channel.
- Both exist: if the local tree has unsaved changes, the local tree wins and overwrites the index on the next save; otherwise folders from the index whose ids the database does not know are added (under their parent when known).
- Memberships follow each video's channel marker, except for videos with a pending local save (local wins). Legacy markers without a folder part leave memberships untouched.
- An install that already had folders and finds no index playlist uploads its tree and queues marker saves for every video in a folder.
- Two machines creating folders at the same time can hand out the same id; the later index write wins.

## Writing

- Tree changes (create, rename, move, delete) mark the index dirty; it is rewritten 10 s after the last change, in the background. Parts whose text did not change are not edited; missing parts are created (private playlist, then description), extra parts deleted. Deleting a folder also queues marker saves for the videos that were in it.
- Membership changes queue one marker save per video (metadata_update with the description line and all tags). The video is fetched first when its cached tags are empty so user tags are kept.
- Failures back off 60 s and show in the status bar; rate-limit denials just wait for the next tick. Nothing blocks the UI.

## Notes

- Renaming or moving a folder only rewrites the index playlist, never videos.
- Playlist create/edit and description shapes are unverified until a consented live test.
- The old "one playlist per folder" mirror stays hidden and is not used for persistence.
