//! Sky coordinates: a gnomonic (TAN) world coordinate system read from the AVM metadata
//! that the release TIFFs carry in their XMP packet, kept next to the pack as `<name>.wcs`.
//!
//! Image coordinates here are level-0 pixels with the origin at the top-left corner of the image,
//! pixel `i` spanning `[i, i+1]`. AVM uses FITS conventions (1-based, y up), converted below.

use anyhow::{Context, Result, bail, ensure};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Wcs {
    pub width: u32,
    pub height: u32,
    /// Reference pixel, FITS convention.
    crpix: [f64; 2],
    /// RA, Dec of the reference pixel in degrees.
    crval: [f64; 2],
    /// Degrees per FITS pixel.
    cd: [[f64; 2]; 2],
}

/// Text of the first `<avm:key>…</avm:key>` element, if any.
fn avm_field<'a>(xmp: &'a str, key: &str) -> Option<&'a str> {
    let open = format!("<avm:{key}>");
    let close = format!("</avm:{key}>");
    let start = xmp.find(&open)? + open.len();
    let len = xmp[start..].find(&close)?;
    Some(&xmp[start..start + len])
}

/// The numbers in an AVM field: either a plain value or an `rdf:Seq` of `<rdf:li>` items.
fn avm_numbers(xmp: &str, key: &str) -> Option<Vec<f64>> {
    let f = avm_field(xmp, key)?;
    let mut out = vec![];
    if f.contains("<rdf:li") {
        for item in f.split("<rdf:li").skip(1) {
            let v = item.split_once('>')?.1.split('<').next()?;
            out.push(v.trim().parse().ok()?);
        }
    } else {
        out.push(f.trim().parse().ok()?);
    }
    Some(out)
}

impl Wcs {
    /// Build the WCS from an XMP packet with AVM `Spatial.*` fields for an image of `width`×`height`.
    pub fn from_avm(xmp: &[u8], width: u32, height: u32) -> Result<Wcs> {
        let x = String::from_utf8_lossy(xmp);
        let text = |k| avm_field(&x, k).map(str::trim);
        if let Some(p) = text("Spatial.CoordsystemProjection") {
            ensure!(p == "TAN", "unsupported sky projection {p}");
        }
        if let Some(f) = text("Spatial.CoordinateFrame") {
            ensure!(matches!(f, "ICRS" | "FK5"), "unsupported coordinate frame {f}");
        }
        let two = |k| -> Result<[f64; 2]> {
            match avm_numbers(&x, k).as_deref() {
                Some(&[a, b, ..]) => Ok([a, b]),
                _ => bail!("no sky coordinates in this image (AVM {k} missing)"),
            }
        };
        let crpix = two("Spatial.ReferencePixel")?;
        let crval = two("Spatial.ReferenceValue")?;
        let scale = two("Spatial.Scale")?;
        let rot = avm_numbers(&x, "Spatial.Rotation").and_then(|v| v.first().copied()).unwrap_or(0.0);
        let refdim = two("Spatial.ReferenceDimension").unwrap_or([width as f64, height as f64]);

        let (s, c) = rot.to_radians().sin_cos();
        let mut cd = [[scale[0] * c, -scale[1] * s], [scale[0] * s, scale[1] * c]];
        // The solution may be given for a differently sized version of the image.
        let k = [width as f64 / refdim[0], height as f64 / refdim[1]];
        let crpix = [(crpix[0] - 0.5) * k[0] + 0.5, (crpix[1] - 0.5) * k[1] + 0.5];
        for row in &mut cd {
            row[0] /= k[0];
            row[1] /= k[1];
        }
        let w = Wcs { width, height, crpix, crval, cd };
        ensure!(w.det() != 0.0 && w.det().is_finite(), "degenerate sky coordinates");
        Ok(w)
    }

    fn det(&self) -> f64 {
        self.cd[0][0] * self.cd[1][1] - self.cd[0][1] * self.cd[1][0]
    }

    /// RA, Dec in degrees of an image point.
    pub fn pix_to_sky(&self, x: f64, y: f64) -> (f64, f64) {
        let dx = x + 0.5 - self.crpix[0];
        let dy = self.height as f64 - y + 0.5 - self.crpix[1];
        let xi = (self.cd[0][0] * dx + self.cd[0][1] * dy).to_radians();
        let eta = (self.cd[1][0] * dx + self.cd[1][1] * dy).to_radians();
        let (a0, d0) = (self.crval[0].to_radians(), self.crval[1].to_radians());
        let den = d0.cos() - eta * d0.sin();
        let ra = a0 + xi.atan2(den);
        let dec = (eta * d0.cos() + d0.sin()).atan2((xi * xi + den * den).sqrt());
        (ra.to_degrees().rem_euclid(360.0), dec.to_degrees())
    }

    /// Image point of a sky position, or None if it lies on the far side of the projection.
    pub fn sky_to_pix(&self, ra: f64, dec: f64) -> Option<(f64, f64)> {
        let (a, d) = (ra.to_radians(), dec.to_radians());
        let (a0, d0) = (self.crval[0].to_radians(), self.crval[1].to_radians());
        let cosc = d0.sin() * d.sin() + d0.cos() * d.cos() * (a - a0).cos();
        if cosc <= 1e-6 {
            return None;
        }
        let xi = (d.cos() * (a - a0).sin() / cosc).to_degrees();
        let eta = ((d0.cos() * d.sin() - d0.sin() * d.cos() * (a - a0).cos()) / cosc).to_degrees();
        let det = self.det();
        let dx = (self.cd[1][1] * xi - self.cd[0][1] * eta) / det;
        let dy = (-self.cd[1][0] * xi + self.cd[0][0] * eta) / det;
        Some((dx + self.crpix[0] - 0.5, self.height as f64 - (dy + self.crpix[1] - 0.5)))
    }

    /// Size of one image pixel in arcseconds.
    pub fn pixel_scale_arcsec(&self) -> f64 {
        self.det().abs().sqrt() * 3600.0
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        (0.0..=self.width as f64).contains(&x) && (0.0..=self.height as f64).contains(&y)
    }

    fn to_text(&self) -> String {
        format!(
            "ngr-wcs 1\nsize {} {}\ncrpix {} {}\ncrval {} {}\ncd {} {} {} {}\n",
            self.width,
            self.height,
            self.crpix[0],
            self.crpix[1],
            self.crval[0],
            self.crval[1],
            self.cd[0][0],
            self.cd[0][1],
            self.cd[1][0],
            self.cd[1][1]
        )
    }

    fn from_text(s: &str) -> Result<Wcs> {
        let mut lines = s.lines();
        ensure!(lines.next() == Some("ngr-wcs 1"), "unknown .wcs format");
        let mut w = Wcs { width: 0, height: 0, crpix: [0.0; 2], crval: [0.0; 2], cd: [[0.0; 2]; 2] };
        for l in lines {
            let mut it = l.split_whitespace();
            let key = it.next().unwrap_or("");
            let v: Vec<f64> = it.map(str::parse).collect::<Result<_, _>>().context("bad number in .wcs")?;
            match (key, v.as_slice()) {
                ("size", &[a, b]) => (w.width, w.height) = (a as u32, b as u32),
                ("crpix", &[a, b]) => w.crpix = [a, b],
                ("crval", &[a, b]) => w.crval = [a, b],
                ("cd", &[a, b, c, d]) => w.cd = [[a, b], [c, d]],
                _ => {}
            }
        }
        ensure!(w.width > 0 && w.det() != 0.0, "incomplete .wcs file");
        Ok(w)
    }
}

/// The sidecar file holding the sky coordinates of a pack.
pub fn sidecar(pack: &Path) -> PathBuf {
    pack.with_extension("wcs")
}

/// Read the sky coordinates of `tiff` and store them next to `pack`.
pub fn write_sidecar_from_tiff(tiff: &Path, pack: &Path) -> Result<Wcs> {
    let t = crate::tiff::Tiff::open(tiff)?;
    let xmp = t.xmp.as_deref().context("no sky coordinates in this image (no XMP metadata)")?;
    let w = Wcs::from_avm(xmp, t.width, t.height)?;
    std::fs::write(sidecar(pack), w.to_text()).context("write .wcs")?;
    Ok(w)
}

/// Sky coordinates of a pack: from its sidecar, else from the source TIFF in one of `raw_dirs`.
pub fn load_for(pack: &Path, raw_dirs: &[PathBuf]) -> Result<Wcs> {
    if let Ok(s) = std::fs::read_to_string(sidecar(pack)) {
        return Wcs::from_text(&s);
    }
    let stem = pack.file_stem().context("pack has no name")?;
    for dir in raw_dirs {
        for ext in ["tif", "tiff", "TIF", "TIFF"] {
            let src = dir.join(stem).with_extension(ext);
            if src.is_file() {
                return write_sidecar_from_tiff(&src, pack);
            }
        }
    }
    bail!("no sky coordinates: source TIFF not found")
}

/// Sexagesimal text of `v` (hours or degrees) to `decimals` places of the last field.
fn sexa(v: f64, decimals: usize, sign: bool) -> String {
    let neg = v < 0.0;
    let f = 10f64.powi(decimals as i32);
    let total = (v.abs() * 3600.0 * f).round();
    let (s, m) = ((total / f) % 60.0, ((total / f / 60.0).floor()) % 60.0);
    let d = (total / f / 3600.0).floor();
    let sg = if neg { "-" } else if sign { "+" } else { "" };
    format!("{sg}{d:02.0}:{m:02.0}:{s:0w$.p$}", w = if decimals > 0 { decimals + 3 } else { 2 }, p = decimals)
}

pub fn fmt_ra(ra: f64) -> String {
    sexa(ra.rem_euclid(360.0) / 15.0, 2, false)
}

pub fn fmt_dec(dec: f64) -> String {
    sexa(dec, 1, true)
}

/// Parse "05:35:16.5 -05:23:23", "5h35m16.5s -5d23m23s", "05 35 16.5 -05 23 23" or decimal
/// degrees "83.82 -5.39". Returns None for anything else (e.g. object names).
pub fn parse_coords(s: &str) -> Option<(f64, f64)> {
    if !s.chars().all(|c| c.is_ascii_digit() || " \t:.,+-hmsd°'\"′″".contains(c)) {
        return None;
    }
    let cleaned: String = s.chars().map(|c| if "hmsd:,°'\"′″".contains(c) { ' ' } else { c }).collect();
    let toks: Vec<&str> = cleaned.split_whitespace().collect();
    let num = |t: &str| t.parse::<f64>().ok();
    let (ra, dec) = match toks.as_slice() {
        [a, b] => (num(a)?, num(b)?),
        [h, m, s, d, dm, ds] => {
            let ra = (num(h)? + num(m)? / 60.0 + num(s)? / 3600.0) * 15.0;
            let dd = num(d)?.abs() + num(dm)? / 60.0 + num(ds)? / 3600.0;
            (ra, if d.starts_with('-') { -dd } else { dd })
        }
        _ => return None,
    };
    ((0.0..360.0).contains(&ra) && (-90.0..=90.0).contains(&dec)).then_some((ra, dec))
}
