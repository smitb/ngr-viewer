# ngr-viewer

A minimal viewer for the huge Nancy Grace Roman Space Telescope release images (multi-gigabyte TIFFs).

## Use

1. Download the full-resolution TIFF images from the
   [Roman Space Telescope image gallery](https://science.nasa.gov/mission/roman-space-telescope/images/)
   and put the `.tif` files in the `raw/` folder next to the executable.
2. Start `ngr-viewer`, press **p**, and select one or more TIFFs in `raw/` (ctrl+a selects all). Each is
   converted once into a tile pyramid in `tiles/` (one `.ngt` file per image). Images that are already
   converted are skipped.
3. Press **o** and pick an image.

| key | function |
|---|---|
| o | open image |
| p | process TIFF files into tiles |
| h | toggle help |
| f | toggle fullscreen |
| q | quit |
| drag / arrows | pan |
| wheel / + − | zoom |
| 0 | fit to window |
| esc | leave fullscreen / cancel processing |

To process from a terminal, run `ngr-viewer --process [raw-dir] [tiles-dir]`.
To open an image directly, run `ngr-viewer tiles/M42.ngt`.

Full-resolution tiles are stored losslessly (pixel-identical to the TIFF); the zoomed-out levels are
high-quality JPEG (quality 98), where the difference is invisible. Processing the five sample images
(18 GB) takes about 4.5 minutes on 12 cores and under 1 GB of RAM, and the tiles need about 20 GB on disk.

## Notes

- Supported input: 8-bit gray/RGB/RGBA TIFF or BigTIFF in strips, uncompressed or deflate.
- macOS builds are unsigned. If macOS refuses to start the app, run `xattr -d com.apple.quarantine ngr-viewer`.
- Linux needs a desktop with an xdg-desktop-portal, which provides the file dialogs.

## Build

    cargo build --release

Pushing a tag `v*` makes GitHub Actions build Linux, Windows, and macOS (one universal binary for Intel and Apple Silicon) archives
and attach them to a release.
