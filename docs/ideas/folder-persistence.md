# Folder persistence (decided)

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

   First line is a header: format version and part number. Cost is about the name plus 3 characters per folder. Names are escaped for newlines. If zlib + base64 of the tree is shorter than the plain form, the compressed form is used (header `dyt1z`).

3. **Automatic spill.** When the tree exceeds the description limit (kept at 4900 characters for safety), it is split across chained private playlists "DriveYT index", "DriveYT index 2", and so on, each with its `dyt1 n/m` header. Extra parts are created on demand and deleted when the tree shrinks. In practice one playlist holds several hundred folders.

4. **Video membership lives in the video marker.** The identity marker becomes `dyt:<content id>.<folder id>` in the last description line and `dyt<content id>.<folder id>` as a tag (`.` with no folder id = unfiled). Moving videos between folders edits each moved video once (per-video saves in the background, rate limited; the UI updates immediately). Videos without a marker get one the first time they are put in a folder.

5. **Rebuild.** Sync reads the index playlist(s) and every video's marker and recreates the tree and memberships in the local database.

## Notes

- Renaming or moving a folder only rewrites the index playlist, never videos.
- A video can be in one folder at a time in the persisted model.
- Playlist create/edit and description shapes are unverified until a consented live test.
- The old "one playlist per folder" mirror stays hidden and is not used for persistence.
