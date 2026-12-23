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
| j | jump to one of your labels or to RA/Dec |
| g | toggle RA/Dec grid |
| l | toggle own labels |
| a | add a label at the cursor |
| d | delete the label at the cursor |
| esc | leave fullscreen / cancel processing |

To process from a terminal, run `ngr-viewer --process [raw-dir] [tiles-dir]`.
To open an image directly, run `ngr-viewer tiles/M42.ngt`.

Full-resolution tiles are stored losslessly (pixel-identical to the TIFF); the zoomed-out levels are
high-quality JPEG (quality 98), where the difference is invisible. Processing the five sample images
(18 GB) takes about 4.5 minutes on 12 cores and under 1 GB of RAM, and the tiles need about 20 GB on disk.

## Sky coordinates

The release TIFFs carry their sky position as AVM metadata, so the viewer knows the RA/Dec of every
pixel. The status line at the bottom left shows the coordinates under the cursor and the name of the
label under it.

- **j** jumps to coordinates (`05:35:16.5 -05:23:23`, `5h35m16.5s -5d23m23s` or degrees `83.82 -5.39`)
  or to the name of one of your own labels.
- **g** shows an RA/Dec grid.
- **a** and **d** add and delete your own labels, and **l** hides or shows them. They are stored by sky
  position, so you can prepare a tour of an image and jump from label to label with **j**.

The viewer works fully offline. Each image has these small files next to its pack in `tiles/`:
`<name>.wcs` (coordinates) and `<name>.notes` (your labels). Packs converted before this feature get their
`.wcs` from `raw/` on opening, or by pressing **p**. A `<name>.simbad.tsv` left by version 0.2 is no longer
used and can be deleted.

## VR

`ngr-viewer-vr` shows the same tile packs on a dome around you, in a headset that streams from a Linux PC.
It is a separate program: see [vr/README.md](vr/README.md).

## Notes

- Supported input: 8-bit gray/RGB/RGBA TIFF or BigTIFF in strips, uncompressed or deflate.
- macOS builds are unsigned. If macOS refuses to start the app, run `xattr -d com.apple.quarantine ngr-viewer`.
- Linux needs a desktop with an xdg-desktop-portal, which provides the file dialogs.

## Build

    cargo build --release                     # desktop viewer
    cargo build --release -p ngr-viewer-vr    # VR viewer, Linux only

Pushing a tag `v*` makes GitHub Actions build Linux, Windows, and macOS (one universal binary for Intel and Apple Silicon) archives,
plus the VR viewer for Linux, and attach them to a release.
