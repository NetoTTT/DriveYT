# Video identity marker (implemented; Studio field shapes unverified)

Goal: never upload the same video twice, even when the file is renamed, moved to another folder, or DriveYT is reinstalled on another machine.

## Identity

- Content ID = first 160 bits of BLAKE3 over the full file, encoded as lowercase base32 (32 characters). Collision odds are negligible at any realistic library size.
- The full hash is computed while the file is streamed for upload, so it costs no extra read.
- A fast pre-check fingerprint (size + BLAKE3 of the first, middle and last 4 MiB) finds candidates before uploading. A candidate match is confirmed with the full hash before skipping.

## Where it is stored on YouTube

Both places, so the index survives either one being edited:

- **Tags:** one tag `dyt<id>`.
- **Description:** a single last line `dyt:<id>`. No project name, max 64 characters, never more of the user's description budget.
- Folder membership extends both to `dyt:<id>.<folder ids>` / `dyt<id>.<folder ids>` (comma-separated, `-` for videos without an id); see `folder-persistence.md`.
- Not a `#hashtag`: YouTube hashtags stop at `:` and the first hashtags in a description are shown above the video title, which would be visible to every viewer.

## Behavior

- Before enqueueing, compute the fingerprint and look it up in the local index. A confirmed match links the local file to the existing video instead of uploading.
- Sync rebuilds the index from tags and the description line of every channel video.
- Editing a description in DriveYT keeps the marker line; if the user removes it in Studio, the tag still identifies the video and the line is restored on the next DriveYT save.
- Videos uploaded before the marker existed (or outside DriveYT) have no ID: DriveYT may warn about a likely duplicate (same title and duration) but never blocks on it.
- The exact tags/description fields in Studio's metadata_update are unverified until a consented live test.
