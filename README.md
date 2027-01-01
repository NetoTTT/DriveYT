# DriveYT

A desktop app that treats your YouTube channel like a video drive.

DriveYT is a full wrapper around YouTube Studio, built with **Rust** and **Slint**. It focuses on the parts of Studio that are painful for people who upload a lot:

- **Batch upload queue**: drop many videos at once and let them upload automatically.
- **Local file management**: optionally delete a video from your disk once its upload is confirmed.
- **Folders**: organize your channel's videos in folders, like a file manager.
- **Studio features**: details editing, thumbnails, visibility, pagination and the rest of the Studio workflow, in a native UI.

## Status

Early planning. The YouTube Studio study lives in [`docs/studio`](docs/studio).

## Development

Requires stable Rust.

```sh
cargo build --workspace
cargo test --workspace
cargo run -p driveyt-app
```

Workspace layout: `crates/core` (domain, store, queue, `StudioDriver` trait), `crates/studio` (CDP driver), `crates/app` (Slint UI).

## License

[GPL-3.0](LICENSE)
