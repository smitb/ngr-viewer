# ngr-viewer-vr

The huge Nancy Grace Roman Space Telescope release images on a dome around you: the VR companion of
[ngr-viewer](https://github.com/smitb/ngr-viewer). It uses OpenXR and Vulkan on Linux, and is made for
headsets that stream from the PC with [WiVRn](https://github.com/WiVRn/WiVRn).

## Use

1. Get tile packs. The VR viewer uses the same `tiles/` folder as the desktop viewer, with its `.wcs` and
   `.notes` files for coordinates and labels. To convert without the desktop viewer, put TIFFs from the
   [Roman image gallery](https://science.nasa.gov/mission/roman-space-telescope/images/) in `raw/` and run
   `ngr-viewer-vr --process`.
2. Start the WiVRn server and connect the headset.
3. Run `ngr-viewer-vr`, or `ngr-viewer-vr tiles/M42.ngt` to start with a certain image. `raw/` and `tiles/` are
   looked for in the working directory, or else next to the executable.

From source, run `cargo run --release -p ngr-viewer-vr` in the root of the repository, with any arguments after `--`.
At runtime it needs the OpenXR loader (`libopenxr-loader1` on Ubuntu) and a Vulkan driver.

| control | function |
|---|---|
| trigger or grip | grab and drag the image |
| grab with both hands | stretch to zoom |
| right stick up / down | zoom where you point |
| left stick | pan |
| A | go to the next label |
| B | show the whole image |
| X | toggle RA/Dec grid |
| Y | toggle labels |
| right stick click | next image |
| left stick click | centre the dome where you look |
| menu | toggle help |

Stop with ctrl+c in the terminal.

Labels are made in the desktop viewer (`a`). Prepare a tour there, and walk through it here with A.

TIFF support is the same as in the desktop viewer: 8 bit, uncompressed or deflate. LZW is not supported.

## How it works

- `ngr-core` (`../core`), shared with the desktop viewer: tile packs, TIFF conversion, coordinates, label files and
  grid steps.
- `dome.rs`: the image is bent around you with a stereographic projection, which keeps stars round everywhere.
- `tiles.rs`: walks the tile pyramid for what you are looking at, down to the headset's own resolution.
  Decoding happens on background threads; coarser tiles stand in until the sharp ones arrive.
- `renderer.rs`: Vulkan. All tiles live in one texture with 1024 layers (256 MB of GPU memory).
- `overlay.rs`, `sky.rs`: text and lines, labels and the RA/Dec grid.
- `app.rs`: what the controls do. It knows nothing of OpenXR, so the tests can drive it.
- `main.rs`, `xr_input.rs`: OpenXR session, frame loop and controllers.

## Test

`cargo test -p ngr-viewer-vr` needs a Vulkan driver but no headset. To see pictures of a real image:

    NGR_PACK=$PWD/tiles/M42.ngt NGR_SHOTS=/tmp cargo test --release -p ngr-viewer-vr tour -- --ignored

`NGR_STATS=1` prints the frame rate and tile counts while viewing.
