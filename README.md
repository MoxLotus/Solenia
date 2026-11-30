# Solenia

Solenia is a native Rust GUI for remuxing multiple Matroska (`.mkv`) files with
the same general track-selection workflow.

## Prerequisites

- Rust 1.90 or newer
- [MKVToolNix](https://mkvtoolnix.download/) with `mkvmerge`

Solenia searches `PATH` and the usual Windows MKVToolNix installation folders.
If it cannot find `mkvmerge`, use the **mkvmerge…** button to select the
executable manually.

## Build and run

```powershell
cargo run
```

For an optimized executable:

```powershell
cargo build --release
```

The release executable is written to `target\release\Solenia.exe`.

## Batch workflow

1. Select a folder containing MKV files.
2. Select the output folder.
3. Choose video, audio, and subtitle tracks by their order within each type.
4. Enable or disable files and edit each **Filename** field.
5. Start the batch.

For example, selecting **Audio 2** selects the second audio track in every file
that has at least two audio tracks. A missing second audio track is skipped
without affecting subtitle or video selections. Files are processed
sequentially, and each result is reported in the log. Chapters present in each
source file are retained automatically.
