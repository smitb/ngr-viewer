//! `.ngt` tile pack: one file holding a whole JPEG tile pyramid.
//!
//! Layout (little endian):
//!   header  : b"NGRT0001", width u32, height u32, tile u32, levels u32
//!   body    : concatenated tiles: level 0 lossless (see `encode_tile`), other levels JPEG
//!   index   : per level: tiles_x u32, tiles_y u32, then tiles_x*tiles_y × (offset u64, len u32)
//!   trailer : index offset u64

use crate::tiff::read_at;
use anyhow::{Context, Result, ensure};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

pub const MAGIC: &[u8; 8] = b"NGRT0002";
const JPEG_QUALITY: u8 = 98;
/// First byte of a lossless tile (JPEG tiles start with 0xFF).
const LOSSLESS: u8 = b'Z';

/// Encode a packed RGB tile. Lossless tiles are: b'Z', width u16, height u16,
/// zlib(rows with a horizontal byte predictor), the same scheme as the source TIFFs.
pub fn encode_tile(px: &[u8], w: usize, h: usize, lossless: bool) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(w * h);
    if lossless {
        out.push(LOSSLESS);
        out.extend_from_slice(&(w as u16).to_le_bytes());
        out.extend_from_slice(&(h as u16).to_le_bytes());
        let mut z = flate2::write::ZlibEncoder::new(out, flate2::Compression::new(6));
        let mut row = vec![0u8; w * 3];
        for src in px.chunks_exact(w * 3) {
            row[..3].copy_from_slice(&src[..3]);
            for x in 3..w * 3 {
                row[x] = src[x].wrapping_sub(src[x - 3]);
            }
            z.write_all(&row)?;
        }
        return Ok(z.finish()?);
    }
    let mut enc = jpeg_encoder::Encoder::new(&mut out, JPEG_QUALITY);
    // 4:4:4 keeps the colour of tiny stars intact.
    enc.set_sampling_factor(jpeg_encoder::SamplingFactor::F_1_1);
    enc.encode(px, w as u16, h as u16, jpeg_encoder::ColorType::Rgb)?;
    Ok(out)
}

/// Decode a tile into (width, height, packed RGB).
pub fn decode_tile(b: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    if b.first() == Some(&LOSSLESS) {
        use std::io::Read;
        if b.len() < 5 {
            return None;
        }
        let w = u16::from_le_bytes([b[1], b[2]]) as usize;
        let h = u16::from_le_bytes([b[3], b[4]]) as usize;
        let mut px = vec![0u8; w * h * 3];
        flate2::read::ZlibDecoder::new(&b[5..]).read_exact(&mut px).ok()?;
        for row in px.chunks_exact_mut(w * 3) {
            for x in 3..w * 3 {
                row[x] = row[x].wrapping_add(row[x - 3]);
            }
        }
        return Some((w, h, px));
    }
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(b), opts);
    let rgb = dec.decode().ok()?;
    let (w, h) = dec.dimensions()?;
    Some((w, h, rgb))
}

/// True if `path` is a complete pack in the current format.
pub fn is_current(path: &Path) -> bool {
    let Ok(f) = File::open(path) else { return false };
    let mut m = [0u8; 8];
    read_at(&f, &mut m, 0).is_ok() && &m == MAGIC
}
pub const TILE: u32 = 256;

/// Dimensions of every pyramid level, level 0 = full resolution.
pub fn level_dims(width: u32, height: u32) -> Vec<(u32, u32)> {
    let (mut w, mut h) = (width, height);
    let mut v = vec![(w, h)];
    while w > TILE || h > TILE {
        w = w.div_ceil(2);
        h = h.div_ceil(2);
        v.push((w, h));
    }
    v
}

pub struct PackWriter {
    out: BufWriter<File>,
    pos: u64,
    index: Vec<Vec<(u64, u32)>>,
    dims: Vec<(u32, u32)>,
}

impl PackWriter {
    pub fn create(path: &Path, width: u32, height: u32) -> Result<PackWriter> {
        let f = File::create(path).with_context(|| format!("create {}", path.display()))?;
        let mut out = BufWriter::with_capacity(4 << 20, f);
        let dims = level_dims(width, height);
        out.write_all(MAGIC)?;
        for v in [width, height, TILE, dims.len() as u32] {
            out.write_all(&v.to_le_bytes())?;
        }
        Ok(PackWriter { out, pos: 24, index: vec![vec![]; dims.len()], dims })
    }

    /// Tiles of a level must be added in row-major order.
    pub fn add(&mut self, level: usize, tile: &[u8]) -> Result<()> {
        self.out.write_all(tile)?;
        self.index[level].push((self.pos, tile.len() as u32));
        self.pos += tile.len() as u64;
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        let index_pos = self.pos;
        for (l, &(w, h)) in self.dims.iter().enumerate() {
            let (tx, ty) = (w.div_ceil(TILE), h.div_ceil(TILE));
            ensure!(
                self.index[l].len() == (tx * ty) as usize,
                "level {l}: wrote {} tiles, expected {}",
                self.index[l].len(),
                tx * ty
            );
            self.out.write_all(&tx.to_le_bytes())?;
            self.out.write_all(&ty.to_le_bytes())?;
            for &(o, n) in &self.index[l] {
                self.out.write_all(&o.to_le_bytes())?;
                self.out.write_all(&n.to_le_bytes())?;
            }
        }
        self.out.write_all(&index_pos.to_le_bytes())?;
        self.out.flush()?;
        Ok(())
    }
}

pub struct Level {
    pub width: u32,
    pub height: u32,
    pub tiles_x: u32,
    pub tiles_y: u32,
    entries: Vec<(u64, u32)>,
}

pub struct Pack {
    file: File,
    pub width: u32,
    pub height: u32,
    pub tile: u32,
    pub levels: Vec<Level>,
}

impl Pack {
    pub fn open(path: &Path) -> Result<Pack> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let len = file.metadata()?.len();
        ensure!(len >= 32, "file too small to be a tile pack");
        let mut hdr = [0u8; 24];
        read_at(&file, &mut hdr, 0)?;
        ensure!(&hdr[..4] == b"NGRT", "not an ngr-viewer tile pack");
        ensure!(&hdr[..8] == MAGIC, "tile pack from an older version: press p to convert again");
        let u = |b: &[u8]| u32::from_le_bytes(b[..4].try_into().unwrap());
        let (width, height, tile, nlev) = (u(&hdr[8..]), u(&hdr[12..]), u(&hdr[16..]), u(&hdr[20..]));
        let mut t = [0u8; 8];
        read_at(&file, &mut t, len - 8)?;
        let index_pos = u64::from_le_bytes(t);
        ensure!(index_pos < len - 8, "corrupt index offset");
        let mut idx = vec![0u8; (len - 8 - index_pos) as usize];
        read_at(&file, &mut idx, index_pos)?;

        let dims = level_dims(width, height);
        ensure!(dims.len() == nlev as usize && tile == TILE, "unexpected pyramid layout");
        let mut p = 0;
        let mut levels = vec![];
        for (w, h) in dims {
            ensure!(idx.len() >= p + 8, "truncated index");
            let (tx, ty) = (u(&idx[p..]), u(&idx[p + 4..]));
            p += 8;
            let n = (tx * ty) as usize;
            ensure!(idx.len() >= p + n * 12, "truncated index");
            let entries = idx[p..p + n * 12]
                .as_chunks::<12>().0.iter()
                .map(|c| (u64::from_le_bytes(c[..8].try_into().unwrap()), u(&c[8..])))
                .collect();
            p += n * 12;
            levels.push(Level { width: w, height: h, tiles_x: tx, tiles_y: ty, entries });
        }
        Ok(Pack { file, width, height, tile, levels })
    }

    pub fn read_tile(&self, level: usize, tx: u32, ty: u32) -> Result<Vec<u8>> {
        let l = &self.levels[level];
        let (off, n) = l.entries[(ty * l.tiles_x + tx) as usize];
        let mut buf = vec![0u8; n as usize];
        read_at(&self.file, &mut buf, off)?;
        Ok(buf)
    }
}
