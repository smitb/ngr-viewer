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
| j | jump to an object name or RA/Dec |
| g | toggle RA/Dec grid |
| c | toggle catalog objects (SIMBAD) |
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
label or object under it.

- **j** jumps to coordinates (`05:35:16.5 -05:23:23`, `5h35m16.5s -5d23m23s` or degrees `83.82 -5.39`)
  or to an object name (`M42`, `theta1 Ori C`, `NGC 3293`). Names are looked up online with CDS Sesame
  unless they are your own labels or already in the catalog.
- **c** shows the 5000 best-known SIMBAD objects in the image. More appear as you zoom in. The first time,
  they are fetched online, which takes seconds (or a few minutes for the dense Galactic Center), and then
  they are cached. When CDS in Strasbourg is unreachable, its official mirrors at CfA Harvard and IDIA are
  used.
- **a** and **d** add and delete your own labels, and **l** hides or shows them. They are stored by sky position.

Online lookups use the `curl` program, which is part of Windows 10 and later, macOS and practically every
Linux desktop. Each image has these small files next to its pack in `tiles/`:
`<name>.wcs` (coordinates), `<name>.notes` (your labels) and `<name>.simbad.tsv` (catalog cache; delete it
to fetch again). Packs converted before this feature get their `.wcs` from `raw/` on opening, or by pressing **p**.

## Notes

- Supported input: 8-bit gray/RGB/RGBA TIFF or BigTIFF in strips, uncompressed or deflate.
- macOS builds are unsigned. If macOS refuses to start the app, run `xattr -d com.apple.quarantine ngr-viewer`.
- Linux needs a desktop with an xdg-desktop-portal, which provides the file dialogs.

## Build

    cargo build --release

Pushing a tag `v*` makes GitHub Actions build Linux, Windows, and macOS (one universal binary for Intel and Apple Silicon) archives
and attach them to a release.
