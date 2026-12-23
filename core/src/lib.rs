//! Everything about Roman images that does not depend on how they are displayed: reading the TIFFs,
//! the tile packs, sky coordinates, own labels and the RA/Dec grid.

pub mod grid;
pub mod notes;
pub mod pack;
pub mod pyramid;
pub mod tiff;
pub mod wcs;
