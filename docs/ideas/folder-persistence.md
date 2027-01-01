# Folder persistence (open question)

Goal: a user's folders must survive uninstalling DriveYT or moving to another machine. Today folders live only in the local SQLite database. The playlist mirror UI is hidden in the sidebar until this is decided; the core logic is still there.

## Options

1. **Playlist = folder**
   - Survives everything and YouTube already understands it.
   - Playlists have no nesting. Subfolders would need a naming scheme such as `Courses / Rust`.
   - Every folder becomes a playlist on the channel unless it is private.

2. **Tag in each video's description**, for example `driveyt:path=Courses/Rust`
   - Supports nesting. The whole tree can be rebuilt by listing the channel.
   - Touches the description of every video.

3. **Index stored on the channel**, for example the description of a private playlist named "DriveYT index" holding the tree as text
   - Does not touch the videos.
   - Size limit, and a single item the user could delete by accident.

## Current recommendation

Option 1 for top-level folders (private playlists by default) plus option 3 to store the subfolder hierarchy. To be decided before the playlist UI comes back.
