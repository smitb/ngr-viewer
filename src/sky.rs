//! Sky overlay for an image with known coordinates: own labels (`<name>.notes`), SIMBAD catalog
//! objects (cached in `<name>.simbad.tsv`), an RA/Dec grid, and name lookup through CDS Sesame.
//! Network requests run on their own thread; results arrive through `poll`.

use crate::view::Viewer;
use crate::wcs::{self, Wcs};
use eframe::egui::{self, Align2, Color32, FontId, Painter, Pos2, Rect, Stroke, Vec2};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// SIMBAD TAP and Sesame at CDS, then the official mirrors (CfA Harvard, IDIA), tried in order.
const SIMBAD_TAP: &[&str] = &[
    "https://simbad.cds.unistra.fr/simbad/sim-tap",
    "https://simbad.cfa.harvard.edu/simbad/sim-tap",
    "https://simbad.idia.ac.za/simbad/sim-tap",
];
/// How long an asynchronous catalog query may take.
const ASYNC_LIMIT: Duration = Duration::from_secs(600);
const SESAME: &[&str] = &[
    "https://cds.unistra.fr/cgi-bin/nph-sesame/-oI/SNV?",
    "https://vizier.cfa.harvard.edu/viz-bin/nph-sesame/-oI/SNV?",
    "https://vizier.idia.ac.za/viz-bin/nph-sesame/-oI/SNV?",
];
/// Catalog objects fetched per image, best known (most cited) first.
const CATALOG_ROWS: usize = 5000;
/// Catalog objects drawn at most per frame.
const MAX_DRAWN: usize = 400;
/// Screen points within which the cursor picks a label or object.
const PICK_RADIUS: f32 = 12.0;
const LABEL_COLOR: Color32 = Color32::from_rgb(255, 210, 60);
const CATALOG_COLOR: Color32 = Color32::from_rgb(110, 205, 255);
const PULSE: Duration = Duration::from_secs(2);

/// Grid steps: Dec in arcseconds, RA in seconds of time.
const DEC_STEPS: &[f64] = &[
    0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0, 7200.0,
    18000.0, 36000.0,
];
const RA_STEPS: &[f64] = &[
    0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0,
    3600.0, 7200.0,
];

pub struct Obj {
    pub name: String,
    /// SIMBAD object type; empty for own labels.
    pub kind: String,
    pub ra: f64,
    pub dec: f64,
    /// Position in image pixels.
    pos: Vec2,
    /// Radius in image pixels, 0 if unknown.
    radius: f32,
}

#[derive(Clone, Copy)]
enum Src {
    Label(usize),
    Catalog(usize),
}

enum Msg {
    Catalog(Result<String, String>),
    Resolved(String, Result<(f64, f64), String>),
}

pub enum Event {
    Say(String),
    Goto(String, f64, f64),
}

pub struct Sky {
    pub wcs: Wcs,
    notes_path: PathBuf,
    cache_path: PathBuf,
    labels: Vec<Obj>,
    catalog: Option<Vec<Obj>>,
    fetching: bool,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
    /// What was drawn last frame, for picking with the cursor.
    drawn: Vec<(Pos2, Src)>,
    pulse: Option<(Vec2, Instant)>,
}

fn make_obj(w: &Wcs, name: String, kind: String, ra: f64, dec: f64, size_arcmin: f64) -> Option<Obj> {
    let (x, y) = w.sky_to_pix(ra, dec)?;
    let radius = (size_arcmin * 30.0 / w.pixel_scale_arcsec()) as f32;
    Some(Obj { name, kind, ra, dec, pos: Vec2::new(x as f32, y as f32), radius })
}

/// Parse a SIMBAD TAP answer (TSV: main_id, ra, dec, otype, galdim_majaxis) into objects in the image.
fn parse_catalog(text: &str, w: &Wcs) -> Result<Vec<Obj>, String> {
    let mut lines = text.lines();
    let header = lines.next().unwrap_or("");
    if !header.contains("main_id") {
        return Err(format!("unexpected answer from SIMBAD: {}", header.chars().take(120).collect::<String>()));
    }
    // SIMBAD pads names ("NGC  3293"); keep single spaces.
    let unquote = |s: &str| s.trim().trim_matches('"').replace("\"\"", "\"").split_whitespace().collect::<Vec<_>>().join(" ");
    // "NAME Sgr A*" and "* tet01 Ori C" read better without SIMBAD's identifier prefixes.
    let display = |s: &str| {
        let n = unquote(s);
        n.strip_prefix("NAME ").or_else(|| n.strip_prefix("* ")).map(str::to_string).unwrap_or(n)
    };
    Ok(lines
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let [name, ra, dec, kind, size, ..] = f.as_slice() else { return None };
            let (ra, dec) = (ra.trim().parse().ok()?, dec.trim().parse().ok()?);
            let size = size.trim().parse().unwrap_or(0.0);
            make_obj(w, display(name), unquote(kind), ra, dec, size)
        })
        .filter(|o| w.contains(o.pos.x as f64, o.pos.y as f64))
        .collect())
}

/// Fetch a URL with the system `curl` (part of Windows 10+, macOS and Linux desktops), which keeps
/// TLS out of this program. `args` are extra curl arguments, e.g. form fields.
fn curl(url: &str, args: &[&str]) -> Result<String, String> {
    let mut cmd = std::process::Command::new("curl");
    cmd.args(["-sS", "-L", "--fail", "--connect-timeout", "10", "--max-time", "120", "-A", "ngr-viewer"])
        .args(args)
        .arg(url)
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "curl not found: it is needed for online lookups".to_string(),
        _ => format!("cannot run curl: {e}"),
    })?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.trim().trim_start_matches("curl: ").to_string());
    }
    String::from_utf8(out.stdout).map_err(|_| "answer is not text".to_string())
}

fn fetch_catalog(polygon: String) -> Result<String, String> {
    let query = format!(
        "QUERY=SELECT TOP {CATALOG_ROWS} main_id, ra, dec, otype, galdim_majaxis FROM basic \
         WHERE CONTAINS(POINT('ICRS', ra, dec), POLYGON('ICRS', {polygon})) = 1 ORDER BY nbref DESC"
    );
    let form = ["REQUEST=doQuery", "LANG=ADQL", "FORMAT=tsv", query.as_str()];
    let args: Vec<&str> = form.iter().flat_map(|f| ["--data-urlencode", f]).collect();
    // Quick synchronous queries first; mirrors are sometimes briefly too busy, so go round twice.
    let mut errs = vec![];
    for round in 0..2 {
        if round > 0 {
            std::thread::sleep(Duration::from_secs(3));
        }
        errs.clear();
        for base in SIMBAD_TAP {
            match curl(&format!("{base}/sync"), &args) {
                Ok(text) if text.starts_with("main_id") => return Ok(text),
                Ok(text) => errs.push(format!("{}: {}", host(base), text.lines().next().unwrap_or("empty answer"))),
                Err(e) => errs.push(format!("{}: {e}", host(base))),
            }
        }
    }
    // Dense fields (the Galactic Center) take longer than a synchronous query may: run a job.
    errs.clear();
    for base in SIMBAD_TAP {
        match tap_async(base, &args) {
            Ok(text) if text.starts_with("main_id") => return Ok(text),
            Ok(text) => errs.push(format!("{}: {}", host(base), text.lines().next().unwrap_or("empty answer"))),
            Err(e) => errs.push(format!("{}: {e}", host(base))),
        }
    }
    Err(format!("SIMBAD unavailable\n{}", errs.join("\n")))
}

/// Run a TAP query as an asynchronous (UWS) job and return its result.
fn tap_async(base: &str, form: &[&str]) -> Result<String, String> {
    let mut args = form.to_vec();
    args.extend(["--data-urlencode", "PHASE=RUN", "-w", "\n%{url_effective}"]);
    let out = curl(&format!("{base}/async"), &args)?;
    let job = out.lines().last().unwrap_or("").trim().replacen("http://", "https://", 1);
    if !job.contains("/async/") {
        return Err("could not start a query job".into());
    }
    let start = Instant::now();
    let result = loop {
        std::thread::sleep(Duration::from_secs(5));
        // A failed poll (busy server) is retried until the time limit.
        match curl(&format!("{job}/phase"), &[]).as_deref().map(str::trim) {
            Ok("COMPLETED") => break curl(&format!("{job}/results/result"), &[]),
            Ok(p @ ("ERROR" | "ABORTED")) => break Err(format!("query {}", p.to_lowercase())),
            _ if start.elapsed() > ASYNC_LIMIT => break Err("query took too long".into()),
            _ => {}
        }
    };
    let _ = curl(&job, &["--data", "ACTION=DELETE"]);
    result
}

fn host(url: &str) -> &str {
    url.split('/').nth(2).unwrap_or(url)
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Resolve an object name to RA, Dec with CDS Sesame (SIMBAD, NED, VizieR).
fn resolve(name: &str) -> Result<(f64, f64), String> {
    let mut text = Err(String::new());
    for url in SESAME {
        text = curl(&format!("{url}{}", percent_encode(name)), &[]);
        if text.is_ok() {
            break;
        }
    }
    let text = text.map_err(|e| format!("name lookup: {e}"))?;
    text.lines()
        .find_map(|l| {
            let mut it = l.strip_prefix("%J ")?.split_whitespace();
            Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
        })
        .ok_or_else(|| format!("{name}: not found"))
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

impl Sky {
    pub fn new(pack: &Path, wcs: Wcs, ctx: egui::Context) -> Sky {
        let (tx, rx) = channel();
        let mut sky = Sky {
            notes_path: pack.with_extension("notes"),
            cache_path: pack.with_extension("simbad.tsv"),
            labels: vec![],
            catalog: None,
            fetching: false,
            tx,
            rx,
            ctx,
            drawn: vec![],
            pulse: None,
            wcs,
        };
        if let Ok(s) = std::fs::read_to_string(&sky.notes_path) {
            sky.labels = s
                .lines()
                .filter_map(|l| {
                    let mut f = l.splitn(3, '\t');
                    let (ra, dec) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
                    make_obj(&sky.wcs, f.next()?.to_string(), String::new(), ra, dec, 0.0)
                })
                .collect();
        }
        if let Ok(s) = std::fs::read_to_string(&sky.cache_path) {
            sky.catalog = parse_catalog(&s, &sky.wcs).ok();
        }
        sky
    }

    fn save_labels(&self) -> Option<String> {
        let text: String = self.labels.iter().map(|o| format!("{:.8}\t{:.8}\t{}\n", o.ra, o.dec, o.name)).collect();
        std::fs::write(&self.notes_path, text).err().map(|e| format!("cannot save labels: {e}"))
    }

    /// Make sure the catalog is loaded, fetching it from SIMBAD the first time.
    pub fn want_catalog(&mut self) -> Option<String> {
        if self.catalog.is_some() || self.fetching {
            return None;
        }
        self.fetching = true;
        let (w, h) = (self.wcs.width as f64, self.wcs.height as f64);
        let polygon = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)]
            .iter()
            .map(|&(x, y)| {
                let (ra, dec) = self.wcs.pix_to_sky(x, y);
                format!("{ra:.6}, {dec:.6}")
            })
            .collect::<Vec<_>>()
            .join(", ");
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Catalog(fetch_catalog(polygon)));
            ctx.request_repaint();
        });
        Some("fetching catalog from SIMBAD…".into())
    }

    /// Handle a go-to query: coordinates or a name. Known names are answered at once,
    /// others are looked up online and answered later through `poll`.
    pub fn goto(&mut self, query: &str) -> Option<Event> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        if let Some((ra, dec)) = wcs::parse_coords(q) {
            return Some(Event::Goto(q.to_string(), ra, dec));
        }
        let n = norm(q);
        let known = self.labels.iter().chain(self.catalog.iter().flatten()).find(|o| norm(&o.name) == n);
        if let Some(o) = known {
            return Some(Event::Goto(o.name.clone(), o.ra, o.dec));
        }
        let (tx, ctx, name) = (self.tx.clone(), self.ctx.clone(), q.to_string());
        std::thread::spawn(move || {
            let r = resolve(&name);
            let _ = tx.send(Msg::Resolved(name, r));
            ctx.request_repaint();
        });
        Some(Event::Say(format!("looking up {q}…")))
    }

    /// Results of background requests.
    pub fn poll(&mut self) -> Vec<Event> {
        let mut out = vec![];
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Catalog(r) => {
                    self.fetching = false;
                    match r.and_then(|text| parse_catalog(&text, &self.wcs).map(|c| (text, c))) {
                        Ok((text, cat)) => {
                            let _ = std::fs::write(&self.cache_path, text);
                            out.push(Event::Say(format!("{} catalog objects", cat.len())));
                            self.catalog = Some(cat);
                        }
                        Err(e) => out.push(Event::Say(e)),
                    }
                }
                Msg::Resolved(name, Ok((ra, dec))) => out.push(Event::Goto(name, ra, dec)),
                Msg::Resolved(_, Err(e)) => out.push(Event::Say(e)),
            }
        }
        out
    }

    pub fn add_label(&mut self, img: Vec2, text: &str) -> Option<String> {
        let (ra, dec) = self.wcs.pix_to_sky(img.x as f64, img.y as f64);
        self.labels.push(Obj { name: text.trim().to_string(), kind: String::new(), ra, dec, pos: img, radius: 0.0 });
        self.save_labels()
    }

    fn pick(&self, at: Pos2, labels_only: bool) -> Option<Src> {
        self.drawn
            .iter()
            .filter(|(_, s)| !labels_only || matches!(s, Src::Label(_)))
            .map(|&(p, s)| (p.distance(at), s))
            .filter(|(d, _)| *d <= PICK_RADIUS)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, s)| s)
    }

    /// Delete the own label under the cursor; returns a message.
    pub fn delete_label_at(&mut self, at: Pos2) -> String {
        let Some(Src::Label(i)) = self.pick(at, true) else { return "no label under the cursor".into() };
        let o = self.labels.remove(i);
        self.drawn.clear();
        self.save_labels().unwrap_or(format!("deleted {}", o.name))
    }

    /// Name and type of the label or catalog object under the cursor.
    pub fn hover(&self, at: Pos2) -> Option<(&str, &str)> {
        let o = match self.pick(at, false)? {
            Src::Label(i) => self.labels.get(i)?,
            Src::Catalog(i) => self.catalog.as_ref()?.get(i)?,
        };
        Some((&o.name, &o.kind))
    }

    pub fn pulse_at(&mut self, img: Vec2) {
        self.pulse = Some((img, Instant::now()));
    }

    pub fn draw(&mut self, painter: &Painter, view: Rect, viewer: &Viewer, labels: bool, catalog: bool, grid: bool) {
        self.drawn.clear();
        if grid {
            self.draw_grid(painter, view, viewer);
        }
        let font = FontId::proportional(13.0);
        let mut occupied: Vec<Rect> = vec![];
        let label = |text: &str, color: Color32, anchor: Pos2, align: Align2| -> (Rect, std::sync::Arc<egui::Galley>) {
            let g = painter.layout_no_wrap(text.to_string(), font.clone(), color);
            (align.anchor_size(anchor, g.size()).expand(2.0), g)
        };
        let show = |r: Rect, g: std::sync::Arc<egui::Galley>| {
            painter.rect_filled(r, 3.0, Color32::from_black_alpha(150));
            painter.galley(r.min + Vec2::splat(2.0), g, Color32::WHITE);
        };

        for (i, o) in self.labels.iter().enumerate().filter(|_| labels) {
            let s = viewer.to_screen(view, o.pos);
            if !view.expand(300.0).contains(s) {
                continue;
            }
            painter.circle_stroke(s, 5.0, Stroke::new(1.5, LABEL_COLOR));
            let (r, g) = label(&o.name, LABEL_COLOR, s + Vec2::new(9.0, 0.0), Align2::LEFT_CENTER);
            show(r, g);
            occupied.push(r);
            self.drawn.push((s, Src::Label(i)));
        }

        if catalog && let Some(cat) = &self.catalog {
            let stroke = Stroke::new(1.2, CATALOG_COLOR.gamma_multiply(0.85));
            let mut n = 0;
            for (i, o) in cat.iter().enumerate() {
                let s = viewer.to_screen(view, o.pos);
                if !view.contains(s) {
                    continue;
                }
                let r = (o.radius * viewer.scale()).max(6.0);
                let mark = Rect::from_center_size(s, Vec2::splat(12.0));
                if occupied.iter().any(|o| o.intersects(mark)) {
                    continue;
                }
                let (rect, g) = if r < 14.0 {
                    label(&o.name, CATALOG_COLOR, s + Vec2::new(r + 3.0, 0.0), Align2::LEFT_CENTER)
                } else {
                    label(&o.name, CATALOG_COLOR, s - Vec2::new(0.0, r + 2.0), Align2::CENTER_BOTTOM)
                };
                if occupied.iter().any(|o| o.intersects(rect)) {
                    continue;
                }
                painter.circle_stroke(s, r, stroke);
                show(rect, g);
                occupied.extend([rect, mark]);
                self.drawn.push((s, Src::Catalog(i)));
                n += 1;
                if n == MAX_DRAWN {
                    break;
                }
            }
        }

        if let Some((p, t)) = self.pulse {
            let f = t.elapsed().as_secs_f32() / PULSE.as_secs_f32();
            if f < 1.0 {
                let s = viewer.to_screen(view, p);
                let c = Color32::WHITE.gamma_multiply(1.0 - f);
                painter.circle_stroke(s, 8.0 + 40.0 * f, Stroke::new(2.0, c));
                painter.ctx().request_repaint();
            } else {
                self.pulse = None;
            }
        }
    }

    fn draw_grid(&self, painter: &Painter, view: Rect, viewer: &Viewer) {
        let w = &self.wcs;
        let sky_at = |p: Pos2| {
            let i = viewer.screen_to_image(view, p);
            w.pix_to_sky(i.x as f64, i.y as f64)
        };
        let wrap = |d: f64| (d + 180.0).rem_euclid(360.0) - 180.0;
        let (ra0, dec0) = sky_at(view.center());
        let (mut ra_lo, mut ra_hi, mut dec_lo, mut dec_hi) = (0.0f64, 0.0f64, dec0, dec0);
        for k in 0..=16 {
            let t = k as f32 / 16.0;
            for p in [
                view.lerp_inside(Vec2::new(t, 0.0)),
                view.lerp_inside(Vec2::new(t, 1.0)),
                view.lerp_inside(Vec2::new(0.0, t)),
                view.lerp_inside(Vec2::new(1.0, t)),
            ] {
                let (ra, dec) = sky_at(p);
                let d = wrap(ra - ra0);
                (ra_lo, ra_hi) = (ra_lo.min(d), ra_hi.max(d));
                (dec_lo, dec_hi) = (dec_lo.min(dec), dec_hi.max(dec));
            }
        }
        // Close to a pole, or zoomed out too far for a TAN grid to make sense.
        if dec_hi - dec_lo > 30.0 || dec0.abs() > 85.0 {
            return;
        }
        let nice = |steps: &[f64], target: f64| steps.iter().copied().find(|&s| s >= target).unwrap_or(steps[steps.len() - 1]);
        let cos = dec0.to_radians().cos();
        let dec_step = nice(DEC_STEPS, (dec_hi - dec_lo) * 3600.0 / 5.0);
        let ra_step = nice(RA_STEPS, (ra_hi - ra_lo) * cos * 3600.0 / 5.0 / 15.0);
        let stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(170, 200, 255, 90));
        let text_color = Color32::from_rgb(170, 200, 255);
        let font = FontId::proportional(12.0);
        let inner = view.shrink(4.0);
        let to_screen = |ra: f64, dec: f64| w.sky_to_pix(ra, dec).map(|(x, y)| viewer.to_screen(view, Vec2::new(x as f32, y as f32)));

        let samples = |a: f64, b: f64| (0..=64).map(move |k| a + (b - a) * k as f64 / 64.0);
        // Lines of constant Dec, labelled where they meet the left edge.
        let step = dec_step / 3600.0;
        let mut d = (dec_lo / step).ceil() * step;
        while d <= dec_hi {
            let pts: Vec<Pos2> = samples(ra0 + ra_lo, ra0 + ra_hi).filter_map(|ra| to_screen(ra, d)).collect();
            if let Some(&p) = pts.iter().filter(|p| inner.contains(**p)).min_by(|a, b| a.x.total_cmp(&b.x)) {
                painter.text(p + Vec2::new(2.0, -2.0), Align2::LEFT_BOTTOM, grid_label(d, dec_step, false), font.clone(), text_color);
            }
            painter.line(pts, stroke);
            d += step;
        }
        // Lines of constant RA, labelled where they meet the bottom edge.
        let step = ra_step * 15.0 / 3600.0;
        let mut r = ((ra0 + ra_lo) / step).ceil() * step;
        while r <= ra0 + ra_hi {
            let pts: Vec<Pos2> = samples(dec_lo, dec_hi).filter_map(|dec| to_screen(r, dec)).collect();
            if let Some(&p) = pts.iter().filter(|p| inner.contains(**p)).max_by(|a, b| a.y.total_cmp(&b.y)) {
                let text = grid_label(r.rem_euclid(360.0) / 15.0, ra_step, true);
                painter.text(p + Vec2::new(2.0, -2.0), Align2::LEFT_BOTTOM, text, font.clone(), text_color);
            }
            painter.line(pts, stroke);
            r += step;
        }
    }
}

/// Grid label for `v` (hours or degrees) with only the fields that `step` (in seconds) needs.
fn grid_label(v: f64, step: f64, hours: bool) -> String {
    let decimals = if step < 0.1 { 2 } else if step < 1.0 { 1 } else { 0 };
    let f = 10f64.powi(decimals);
    let t = (v.abs() * 3600.0 * f).round() / f;
    let a = (t / 3600.0).floor();
    let m = ((t / 60.0).floor()) % 60.0;
    let s = t - a * 3600.0 - m * 60.0;
    let sign = if hours { "" } else if v < 0.0 { "−" } else { "+" };
    let (u1, u2, u3) = if hours { ("h", "m", "s") } else { ("°", "'", "\"") };
    if step >= 3600.0 {
        format!("{sign}{a:.0}{u1}")
    } else if step >= 60.0 {
        format!("{sign}{a:.0}{u1}{m:02.0}{u2}")
    } else {
        let width = if decimals > 0 { decimals as usize + 3 } else { 2 };
        format!("{sign}{a:.0}{u1}{m:02.0}{u2}{s:0width$.prec$}{u3}", prec = decimals as usize)
    }
}
