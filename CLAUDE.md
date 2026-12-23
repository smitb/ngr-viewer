# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

ngr-viewer is a single-binary, keyboard-driven viewer for the huge (up to ~55k×58k px, multi-GB) Nancy Grace Roman Space Telescope release TIFFs. Source TIFFs go in `raw/`. Pressing `p` converts them into one tile-pyramid pack per image in `tiles/<name>.ngt`, and `o` opens a pack. Both folders are git-ignored and sit next to the executable (`base_dir()` in `main.rs`).

## Commands

```sh
cargo build --release
cargo clippy --all-targets -- -D warnings      # CI runs this on Linux; must be clean
cargo clippy --target x86_64-pc-windows-msvc -- -D warnings   # check Windows-only code (cfg(windows)) from Linux
target/release/ngr-viewer                       # GUI, empty window
target/release/ngr-viewer tiles/M42.ngt         # GUI, open a pack directly
target/release/ngr-viewer --process [raw] [tiles]   # headless conversion (skips up-to-date packs)
cargo clippy -p ngr-viewer-vr --all-targets -- -D warnings   # the VR viewer is not a default member
cargo test -p ngr-viewer-vr                     # needs a Vulkan driver, no headset
/usr/bin/time -v target/release/ngr-viewer --process raw tiles   # check peak RSS
```

The desktop viewer and `core/` have no test suite. Changes are verified by running a conversion on the real files in `raw/` and checking the output and memory use, then viewing the result in the GUI. Check WCS changes against known stars: `j` to `05:35:16.46 -05:23:22.8` (theta1 Ori C) in M42 must land on the brightest Trapezium star. Converting all 5 files takes about 4.5 min, stays under 1 GB RSS, and produces about 20 GB of tiles.

## Architecture

The repository is a Cargo workspace. The root package is the viewer; `core/` (`ngr-core`) holds everything that does not depend on how images are displayed, and must stay free of GUI dependencies. `vr/` (`ngr-viewer-vr`) is the VR viewer.

In `core/src/`:

- **`tiff.rs`** is a minimal, home-grown streaming TIFF/BigTIFF reader. It is used instead of the `tiff` crate because that crate would allocate a single buffer for Abel 3128's one 1.95 GB uncompressed strip.
  - Supported input: compression none and deflate (8/32946), predictor 2, and 8-bit gray/RGB/RGBA, which is normalized to RGB.
  - Uncompressed files are read in synthetic 128-row chunks using positional reads (`read_at`: unix `FileExt`, windows `seek_read`).
- **`pyramid.rs`** builds the pyramid as a stream with bounded memory.
  - Strip batches are decoded in parallel with rayon and overlap with encoding.
  - Each level keeps a 256-row band. A full band is cut into tiles, then 2×2 box-downsampled into the next level.
  - Output goes to `<name>.ngt.part` and is renamed on success.
  - `process_files` skips files whose pack `is_current()`. It honours a cancel flag and removes `.part` when cancelled.
- **`pack.rs`** defines the `.ngt` format.
  - Layout: header (`MAGIC`, width, height, tile size, level count), then the tile bodies, then an index of `(offset u64, len u32)` per tile per level, then the index offset u64.
  - Level 0 is lossless: `'Z'`, then w u16, h u16, then zlib of horizontally-predicted rows. Coarser levels are JPEG q98 4:4:4.
  - **Bump `MAGIC` whenever the format or the encoding changes.** Old packs are then rejected with "press p to convert again" and reconverted by `p`.
- **`wcs.rs`** handles sky coordinates.
  - A TAN (gnomonic) WCS is built from the AVM `Spatial.*` fields in the TIFF's XMP (tag 700, kept by `tiff.rs`): CD comes from Scale and Rotation, and the solution is rescaled when `ReferenceDimension` differs from the image size (Galactic Center is half size).
  - AVM is FITS-style (1-based, y up). Image coordinates are top-left origin, with pixel `i` spanning `[i, i+1]`.
  - The WCS is stored as the sidecar `tiles/<name>.wcs`. `process_files` writes it after converting, and also when skipping a pack that has none. Opening a pack without one reads it from `raw/<name>.tif`.
  - The sidecars (`.wcs`, `.notes`) are not part of the pack, so changing them needs no `MAGIC` bump.
- **`notes.rs`** reads and writes own labels (`<name>.notes`, TSV `ra dec label`).
- **`grid.rs`** picks round RA/Dec grid steps and formats their labels.

In `src/`:

- **`view.rs`** handles camera and tile display.
  - The level is chosen as `round(log2(1/px_per_texel))`.
  - A worker pool decodes tiles through a job queue, with a busy set and a generation counter.
  - Up to `UPLOADS_PER_FRAME` textures are uploaded per frame.
  - The texture cache budget is `max(CACHE_FACTOR × visible, MIN_TEXTURES)`, and tiles wanted this frame are never evicted.
  - While a tile is missing, the nearest loaded ancestor is drawn using a UV sub-rect.
  - Level-0 textures use nearest magnification; others use linear.
- **`sky.rs`** draws the overlays and resolves go-to queries.
  - Draws own labels, the RA/Dec grid and the go-to pulse.
  - `j` accepts RA/Dec or the name of an own label. The viewer is deliberately offline: no network, no `curl`, no catalog overlay (a SIMBAD overlay was tried in 0.2 and removed in 0.3 as clutter).
- **`main.rs`** is the eframe app: key handling, the `HELP` table (the HUD shown by `h`), dialogs (rfd), progress bar, toast, the one-line prompt (`j` and `a`; global keys are ignored while it is open) and the RA/Dec status line.
  - Conversion runs in a **child process**, `ngr-viewer --worker <tiles> <files…>`, so its ~1 GB is returned to the OS afterwards.
  - The child reports on stdout with lines `P\t…` (progress), `E\t…` (error) and `D` (done).
  - The parent cancels by dropping the child's stdin; the child sees EOF, sets its cancel flag and removes `.part`.
  - The worker, `--process` and the GUI all share `pyramid::process_files`.

In `vr/` (Linux only, OpenXR and Vulkan; see `vr/README.md` for the modules):

- It is a separate program, so that the desktop viewer gets none of its dependencies. It is not in `default-members`: Windows and macOS never compile it.
- It reads the same packs and sidecars through `ngr-core`. Shared logic belongs in `core/`, never copied.
- `app.rs` must stay free of OpenXR session code, so that `tests.rs` can drive the whole viewer and check rendered pixels offscreen.
- It has its own `rustfmt.toml`; format with `cargo fmt -p ngr-viewer-vr`. The other crates are not rustfmt-formatted.

## Constraints

- Keep the UI minimal: single-letter keys, no menus or widgets beyond the HUD. Any new key must be added to `HELP` and to the README key table.
- Level-0 tiles must stay pixel-exact with the source TIFF. Only the zoomed-out levels may be lossy.
- Keep dependencies lean. egui/eframe is 0.38 with default features off: the API is `App::ui(&mut self, ui, frame)`, which differs from older egui examples. rfd uses `xdg-portal`, not GTK.
- Windows:
  - `.cargo/config.toml` links the CRT statically.
  - Release builds use `windows_subsystem = "windows"`, and `--process` calls `AttachConsole` so its output still shows in a terminal.

## CI / release

`.github/workflows/release.yml` builds Linux x86_64, Windows x86_64 (msvc) and a universal macOS binary (aarch64 and x86_64 joined with `lipo`). Each build is packaged as `ngr-viewer/` holding the exe, the README and `raw/.keep`. A separate Linux job lints, tests (on Mesa's software Vulkan driver) and packages the VR viewer as `ngr-viewer-vr/`.

Pushing a `v*` tag publishes a GitHub release. GitHub sometimes cancels the macOS job with "job was not acquired by Runner" because of runner capacity, not a code problem; re-run the job.
