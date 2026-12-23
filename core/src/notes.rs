//! Own labels, kept next to the pack as `<name>.notes`: lines of `ra dec label`, separated by tabs.

use std::path::{Path, PathBuf};

pub struct Note {
    pub name: String,
    /// Degrees.
    pub ra: f64,
    pub dec: f64,
}

/// The file holding the labels of a pack.
pub fn sidecar(pack: &Path) -> PathBuf {
    pack.with_extension("notes")
}

/// Read a `.notes` file. A missing file means no labels, and malformed lines are skipped.
pub fn load(path: &Path) -> Vec<Note> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            let (ra, dec) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
            Some(Note { name: f.next()?.to_string(), ra, dec })
        })
        .collect()
}

pub fn save<'a>(path: &Path, notes: impl Iterator<Item = &'a Note>) -> std::io::Result<()> {
    let text: String = notes.map(|n| format!("{:.8}\t{:.8}\t{}\n", n.ra, n.dec, n.name)).collect();
    std::fs::write(path, text)
}
