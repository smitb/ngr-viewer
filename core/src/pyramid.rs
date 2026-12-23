//! Streaming tile-pyramid builder: TIFF rows in, `.ngt` pack out, with bounded memory.

use crate::pack::{PackWriter, TILE, encode_tile, is_current, level_dims};
use crate::tiff::Tiff;
use anyhow::{Context, Result};
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Default, Clone)]
pub struct Progress {
    pub file: String,
    pub file_idx: usize,
    pub n_files: usize,
    pub rows_done: u64,
    pub rows_total: u64,
    pub skipped: usize,
    pub done: bool,
    pub errors: Vec<String>,
}

pub type SharedProgress = Arc<Mutex<Progress>>;

/// One pyramid level: a band of up to TILE rows waiting to be cut into tiles.
struct Band {
    width: u32,
    height: u32,
    buf: Vec<u8>,
    rows: u32,
    rows_seen: u32,
}

struct Builder {
    levels: Vec<Band>,
    out: PackWriter,
}

impl Builder {
    fn new(out: PackWriter, width: u32, height: u32) -> Builder {
        let levels = level_dims(width, height)
            .into_iter()
            .map(|(w, h)| Band {
                width: w,
                height: h,
                buf: Vec::with_capacity(w as usize * 3 * TILE as usize),
                rows: 0,
                rows_seen: 0,
            })
            .collect();
        Builder { levels, out }
    }

    /// Append packed RGB rows to level `l`.
    fn push(&mut self, l: usize, mut data: &[u8]) -> Result<()> {
        let rb = self.levels[l].width as usize * 3;
        while !data.is_empty() {
            let band = &mut self.levels[l];
            let take = ((TILE - band.rows) as usize).min(data.len() / rb);
            band.buf.extend_from_slice(&data[..take * rb]);
            band.rows += take as u32;
            band.rows_seen += take as u32;
            data = &data[take * rb..];
            if band.rows == TILE || band.rows_seen == band.height {
                self.emit(l)?;
            }
        }
        Ok(())
    }

    /// Cut the current band of level `l` into tiles, then feed its 2× downsample upward.
    fn emit(&mut self, l: usize) -> Result<()> {
        let band = &mut self.levels[l];
        let (w, rows) = (band.width as usize, band.rows as usize);
        let buf = std::mem::take(&mut band.buf);
        band.rows = 0;
        if rows == 0 {
            band.buf = buf;
            return Ok(());
        }
        let tiles_x = w.div_ceil(TILE as usize);
        let tiles: Vec<Vec<u8>> = (0..tiles_x)
            .into_par_iter()
            .map(|tx| {
                let x0 = tx * TILE as usize;
                let tw = (TILE as usize).min(w - x0);
                let mut px = Vec::with_capacity(tw * rows * 3);
                for y in 0..rows {
                    let s = (y * w + x0) * 3;
                    px.extend_from_slice(&buf[s..s + tw * 3]);
                }
                encode_tile(&px, tw, rows, l == 0)
            })
            .collect::<Result<_>>()?;
        for j in &tiles {
            self.out.add(l, j)?;
        }

        if l + 1 < self.levels.len() {
            let nw = self.levels[l + 1].width as usize;
            let nh = rows.div_ceil(2);
            let mut half = vec![0u8; nw * nh * 3];
            half.par_chunks_mut(nw * 3).enumerate().for_each(|(y, out)| {
                let r0 = &buf[(2 * y) * w * 3..][..w * 3];
                let r1 = &buf[(2 * y + 1).min(rows - 1) * w * 3..][..w * 3];
                for x in 0..nw {
                    let a = 2 * x * 3;
                    let b = (2 * x + 1).min(w - 1) * 3;
                    for c in 0..3 {
                        let s = r0[a + c] as u16 + r0[b + c] as u16 + r1[a + c] as u16 + r1[b + c] as u16;
                        out[x * 3 + c] = ((s + 2) / 4) as u8;
                    }
                }
            });
            self.push(l + 1, &half)?;
        }
        let band = &mut self.levels[l];
        band.buf = buf;
        band.buf.clear();
        Ok(())
    }
}

/// Convert one TIFF to a `.ngt` pack. `on_rows` is called with the number of source rows done.
pub fn process_file(
    src: &Path,
    dst: &Path,
    cancel: &AtomicBool,
    mut on_rows: impl FnMut(u64, u64),
) -> Result<()> {
    let tiff = Tiff::open(src)?;
    let part = dst.with_extension("ngt.part");
    let mut b = Builder::new(PackWriter::create(&part, tiff.width, tiff.height)?, tiff.width, tiff.height);
    let chunks = tiff.chunk_count();
    let batch = rayon::current_num_threads().max(2);
    let total = tiff.height as u64;
    let mut done = 0u64;

    let decode = |start: usize| -> Result<Vec<Vec<u8>>> {
        (start..(start + batch).min(chunks))
            .into_par_iter()
            .map(|i| tiff.read_chunk(i))
            .collect()
    };

    // Decode the next batch while the current one is being tiled.
    let mut current = decode(0)?;
    let mut next_start = batch;
    while !current.is_empty() {
        if cancel.load(Ordering::Relaxed) {
            drop(b);
            let _ = std::fs::remove_file(&part);
            anyhow::bail!("cancelled");
        }
        let (next, pushed) = rayon::join(
            || if next_start < chunks { decode(next_start) } else { Ok(vec![]) },
            || -> Result<u64> {
                let mut rows = 0;
                for c in &current {
                    b.push(0, c)?;
                    rows += (c.len() / (tiff.width as usize * 3)) as u64;
                }
                Ok(rows)
            },
        );
        done += pushed?;
        on_rows(done, total);
        current = next?;
        next_start += batch;
    }
    b.out.finish()?;
    std::fs::rename(&part, dst).context("rename finished pack")?;
    Ok(())
}

pub fn is_tiff(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"))
}

/// All TIFF files in `dir`, sorted by name.
pub fn tiffs_in(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("read {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| is_tiff(p))
        .collect();
    files.sort();
    Ok(files)
}

/// Convert the given TIFFs into packs in `tiles`, skipping those already converted.
pub fn process_files(files: &[PathBuf], tiles: &Path, progress: &SharedProgress, cancel: &AtomicBool) {
    let report = |f: &dyn Fn(&mut Progress)| f(&mut progress.lock().unwrap());
    let result = (|| -> Result<()> {
        std::fs::create_dir_all(tiles).with_context(|| format!("create {}", tiles.display()))?;
        report(&|p| p.n_files = files.len());
        for (i, src) in files.iter().enumerate() {
            let name = src.file_stem().unwrap().to_string_lossy().to_string();
            let dst = tiles.join(format!("{name}.ngt"));
            report(&|p| {
                p.file = name.clone();
                p.file_idx = i;
                p.rows_done = 0;
                p.rows_total = 0;
            });
            if is_current(&dst) {
                report(&|p| p.skipped += 1);
                // Packs made before sky coordinates existed get their sidecar now.
                if !crate::wcs::sidecar(&dst).exists() {
                    let _ = crate::wcs::write_sidecar_from_tiff(src, &dst);
                }
                continue;
            }
            match process_file(src, &dst, cancel, |d, t| {
                report(&|p| {
                    p.rows_done = d;
                    p.rows_total = t;
                })
            }) {
                // Images without sky coordinates are fine: the sidecar is simply absent.
                Ok(()) => _ = crate::wcs::write_sidecar_from_tiff(src, &dst),
                Err(_) if cancel.load(Ordering::Relaxed) => break,
                Err(e) => report(&|p| p.errors.push(format!("{name}: {e:#}"))),
            }
        }
        Ok(())
    })();
    report(&|p| {
        if let Err(e) = &result {
            p.errors.push(format!("{e:#}"));
        }
        p.done = true;
    });
}
