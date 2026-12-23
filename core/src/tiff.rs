//! Minimal streaming TIFF / BigTIFF reader.
//!
//! Supports exactly what large astronomy release images use: 8-bit gray/RGB/RGBA,
//! interleaved samples, strips, no compression or deflate, optional horizontal predictor.
//! Rows are read in "chunks" so even a single multi-gigabyte strip never has to be
//! held in memory at once.

use anyhow::{Context, Result, bail, ensure};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Rows per chunk for uncompressed images (compressed images use their strip size).
const RAW_CHUNK_ROWS: u32 = 128;

pub struct Tiff {
    file: File,
    pub width: u32,
    pub height: u32,
    spp: usize,
    compression: u16,
    predictor: u16,
    rows_per_strip: u32,
    offsets: Vec<u64>,
    counts: Vec<u64>,
    /// Raw XMP packet (tag 700), which may hold AVM sky coordinates.
    pub xmp: Option<Vec<u8>>,
}

#[derive(Clone, Copy)]
struct Endian(bool); // true = little endian

impl Endian {
    fn u16(self, b: &[u8]) -> u16 {
        let a = [b[0], b[1]];
        if self.0 { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) }
    }
    fn u32(self, b: &[u8]) -> u32 {
        let a = [b[0], b[1], b[2], b[3]];
        if self.0 { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
    }
    fn u64(self, b: &[u8]) -> u64 {
        let a: [u8; 8] = b[..8].try_into().unwrap();
        if self.0 { u64::from_le_bytes(a) } else { u64::from_be_bytes(a) }
    }
}

/// Positional read that works from several threads at once on a shared `File`.
pub fn read_at(file: &File, buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    let mut done = 0;
    while done < buf.len() {
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, &mut buf[done..], offset)?;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, &mut buf[done..], offset)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        done += n;
        offset += n as u64;
    }
    Ok(())
}

impl Tiff {
    pub fn open(path: &Path) -> Result<Tiff> {
        let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let mut hdr = [0u8; 16];
        file.read_exact(&mut hdr).context("read TIFF header")?;
        let e = match &hdr[0..2] {
            b"II" => Endian(true),
            b"MM" => Endian(false),
            _ => bail!("not a TIFF file"),
        };
        let big = match e.u16(&hdr[2..]) {
            42 => false,
            43 => true,
            v => bail!("unknown TIFF version {v}"),
        };
        let ifd = if big { e.u64(&hdr[8..]) } else { e.u32(&hdr[4..]) as u64 };

        // Read IFD entry count + entries.
        let (count, entry_size, count_size) = if big {
            let mut b = [0u8; 8];
            read_at(&file, &mut b, ifd)?;
            (e.u64(&b), 20usize, 8u64)
        } else {
            let mut b = [0u8; 2];
            read_at(&file, &mut b, ifd)?;
            (e.u16(&b) as u64, 12usize, 2u64)
        };
        ensure!(count < 10_000, "implausible IFD entry count {count}");
        let mut entries = vec![0u8; count as usize * entry_size];
        read_at(&file, &mut entries, ifd + count_size)?;

        let mut t = Tiff {
            file,
            width: 0,
            height: 0,
            spp: 1,
            compression: 1,
            predictor: 1,
            rows_per_strip: u32::MAX,
            offsets: vec![],
            counts: vec![],
            xmp: None,
        };
        let mut bits: Vec<u64> = vec![1];
        let mut planar = 1;

        for ent in entries.chunks_exact(entry_size) {
            let tag = e.u16(&ent[0..]);
            let typ = e.u16(&ent[2..]);
            let (n, val) = if big {
                (e.u64(&ent[4..]), &ent[12..20])
            } else {
                (e.u32(&ent[4..]) as u64, &ent[8..12])
            };
            let read_vals = |t: &Tiff| -> Result<Vec<u64>> {
                let sz = match typ {
                    1 | 2 | 6 | 7 => 1,
                    3 | 8 => 2,
                    4 | 9 | 13 => 4,
                    16..=18 => 8,
                    _ => bail!("unsupported TIFF field type {typ} for tag {tag}"),
                };
                let total = sz * n as usize;
                let data = if total <= val.len() {
                    val[..total].to_vec()
                } else {
                    let off = if big { e.u64(val) } else { e.u32(val) as u64 };
                    let mut d = vec![0u8; total];
                    read_at(&t.file, &mut d, off)?;
                    d
                };
                Ok(data
                    .chunks_exact(sz)
                    .map(|c| match sz {
                        1 => c[0] as u64,
                        2 => e.u16(c) as u64,
                        4 => e.u32(c) as u64,
                        _ => e.u64(c),
                    })
                    .collect())
            };
            match tag {
                256 => t.width = read_vals(&t)?[0] as u32,
                257 => t.height = read_vals(&t)?[0] as u32,
                258 => bits = read_vals(&t)?,
                259 => t.compression = read_vals(&t)?[0] as u16,
                273 => t.offsets = read_vals(&t)?,
                277 => t.spp = read_vals(&t)?[0] as usize,
                278 => t.rows_per_strip = read_vals(&t)?[0].min(u32::MAX as u64) as u32,
                279 => t.counts = read_vals(&t)?,
                284 => planar = read_vals(&t)?[0],
                317 => t.predictor = read_vals(&t)?[0] as u16,
                700 if matches!(typ, 1 | 7) && n <= 16 << 20 => {
                    let mut d = vec![0u8; n as usize];
                    let len = d.len();
                    if len <= val.len() {
                        d.copy_from_slice(&val[..len]);
                    } else {
                        let off = if big { e.u64(val) } else { e.u32(val) as u64 };
                        read_at(&t.file, &mut d, off)?;
                    }
                    t.xmp = Some(d);
                }
                322 | 323 => bail!("tiled TIFFs are not supported"),
                _ => {}
            }
        }

        ensure!(t.width > 0 && t.height > 0, "missing image dimensions");
        ensure!(bits.iter().all(|&b| b == 8), "only 8-bit images are supported (got {bits:?})");
        ensure!(matches!(t.spp, 1 | 3 | 4), "unsupported samples per pixel {}", t.spp);
        ensure!(planar == 1 || t.spp == 1, "planar (separate) TIFFs are not supported");
        ensure!(
            matches!(t.compression, 1 | 8 | 32946),
            "unsupported compression {} (only none and deflate)",
            t.compression
        );
        ensure!(matches!(t.predictor, 1 | 2), "unsupported predictor {}", t.predictor);
        t.rows_per_strip = t.rows_per_strip.min(t.height);
        let strips = t.height.div_ceil(t.rows_per_strip) as usize;
        ensure!(
            t.offsets.len() >= strips && t.counts.len() >= strips,
            "strip table too short"
        );
        Ok(t)
    }

    fn row_bytes(&self) -> usize {
        self.width as usize * self.spp
    }

    pub fn chunk_rows(&self) -> u32 {
        if self.compression == 1 {
            RAW_CHUNK_ROWS
        } else {
            self.rows_per_strip
        }
    }

    pub fn chunk_count(&self) -> usize {
        self.height.div_ceil(self.chunk_rows()) as usize
    }

    /// Decode chunk `i` into packed RGB rows. Safe to call from several threads.
    pub fn read_chunk(&self, i: usize) -> Result<Vec<u8>> {
        let cr = self.chunk_rows();
        let y0 = i as u32 * cr;
        let rows = cr.min(self.height - y0) as usize;
        let rb = self.row_bytes();
        let mut raw = vec![0u8; rows * rb];

        if self.compression == 1 {
            // Rows may span strips: read per strip segment.
            let mut y = y0;
            let mut filled = 0;
            while filled < raw.len() {
                let s = (y / self.rows_per_strip) as usize;
                let in_strip = y % self.rows_per_strip;
                let n = ((self.rows_per_strip - in_strip) as usize).min(rows - filled / rb);
                let off = self.offsets[s] + in_strip as u64 * rb as u64;
                read_at(&self.file, &mut raw[filled..filled + n * rb], off)?;
                filled += n * rb;
                y += n as u32;
            }
        } else {
            let mut comp = vec![0u8; self.counts[i] as usize];
            read_at(&self.file, &mut comp, self.offsets[i])?;
            let mut dec = flate2::read::ZlibDecoder::new(&comp[..]);
            dec.read_exact(&mut raw)
                .with_context(|| format!("inflate strip {i}"))?;
        }

        if self.predictor == 2 {
            for row in raw.chunks_exact_mut(rb) {
                for x in self.spp..rb {
                    row[x] = row[x].wrapping_add(row[x - self.spp]);
                }
            }
        }

        Ok(match self.spp {
            3 => raw,
            4 => raw.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect(),
            _ => raw.iter().flat_map(|&g| [g, g, g]).collect(),
        })
    }
}
