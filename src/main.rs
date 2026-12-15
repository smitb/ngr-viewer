#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod pack;
mod pyramid;
mod tiff;
mod view;

use eframe::egui::{self, Align2, Color32, Key, RichText, Vec2, ViewportCommand};
use pyramid::SharedProgress;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const HELP: &[(&str, &str)] = &[
    ("o", "open image"),
    ("p", "process TIFF files into tiles"),
    ("h", "toggle this help"),
    ("f", "toggle fullscreen"),
    ("q", "quit"),
    ("drag / arrows", "pan"),
    ("wheel / + -", "zoom"),
    ("0", "fit to window"),
    ("esc", "leave fullscreen / cancel processing"),
];

/// Folder that holds `raw/` and `tiles/`: next to the executable, else the working directory.
fn base_dir() -> PathBuf {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    match exe_dir {
        Some(d) if d.join("raw").is_dir() || !cwd.join("raw").is_dir() => d,
        _ => cwd,
    }
}

/// A conversion running in a child process (`--worker`), so all of its memory goes back to the
/// system when it ends. Dropping the child's stdin tells it to stop.
struct Job {
    progress: SharedProgress,
    cancel: Arc<AtomicBool>,
    stdin: Option<ChildStdin>,
    done_at: Option<Instant>,
}

impl Job {
    fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.stdin = None;
    }
}

/// Start `ngr-viewer --worker <tiles> <files…>` and mirror its progress lines into a `Progress`.
fn spawn_worker(files: &[PathBuf], tiles: &Path, ctx: egui::Context) -> anyhow::Result<Job> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--worker")
        .arg(tiles)
        .args(files)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().expect("piped stdout");
    let progress: SharedProgress = Arc::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let (p, c) = (progress.clone(), cancel.clone());
    std::thread::spawn(move || {
        let mut finished = false;
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let f: Vec<&str> = line.splitn(7, '\t').collect();
            let mut p = p.lock().unwrap();
            match f.as_slice() {
                ["P", idx, n, done, total, skipped, file] => {
                    p.file_idx = idx.parse().unwrap_or(0);
                    p.n_files = n.parse().unwrap_or(0);
                    p.rows_done = done.parse().unwrap_or(0);
                    p.rows_total = total.parse().unwrap_or(0);
                    p.skipped = skipped.parse().unwrap_or(0);
                    p.file = file.to_string();
                }
                ["E", msg, ..] => p.errors.push(msg.to_string()),
                ["D"] => finished = true,
                _ => {}
            }
            drop(p);
            ctx.request_repaint();
        }
        let status = child.wait();
        let mut p = p.lock().unwrap();
        if !finished && !c.load(Ordering::Relaxed) {
            p.errors.push(format!("conversion stopped unexpectedly ({status:?})"));
        }
        p.done = true;
        ctx.request_repaint();
    });
    Ok(Job { progress, cancel, stdin, done_at: None })
}

/// Child side of `spawn_worker`: convert, report progress on stdout, stop when stdin closes.
fn worker(tiles: &Path, files: &[PathBuf]) -> anyhow::Result<()> {
    let progress: SharedProgress = Arc::default();
    let cancel = AtomicBool::new(false);
    std::thread::scope(|s| {
        // The parent closes our stdin to cancel, or by exiting.
        s.spawn(|| {
            let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
            cancel.store(true, Ordering::Relaxed);
        });
        let h = s.spawn(|| pyramid::process_files(files, tiles, &progress, &cancel));
        let mut out = std::io::stdout().lock();
        let mut last = String::new();
        loop {
            let done = h.is_finished();
            let p = progress.lock().unwrap().clone();
            let line = format!(
                "P\t{}\t{}\t{}\t{}\t{}\t{}\n",
                p.file_idx, p.n_files, p.rows_done, p.rows_total, p.skipped, p.file
            );
            if line != last {
                if out.write_all(line.as_bytes()).and_then(|_| out.flush()).is_err() {
                    cancel.store(true, Ordering::Relaxed);
                }
                last = line;
            }
            if done {
                for e in &p.errors {
                    let _ = writeln!(out, "E\t{}", e.replace(['\t', '\n'], " "));
                }
                let _ = writeln!(out, "D");
                let _ = out.flush();
                // Do not wait for the stdin watcher.
                std::process::exit(0);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    })
}

struct App {
    base: PathBuf,
    loader: view::Loader,
    viewer: Option<view::Viewer>,
    generation: u64,
    help: bool,
    fullscreen: bool,
    job: Option<Job>,
    toast: Option<(String, Instant)>,
}

impl App {
    fn say(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn open_dialog(&mut self) {
        let tiles = self.base.join("tiles");
        let dir = if tiles.is_dir() { tiles } else { self.base.clone() };
        let Some(path) = rfd::FileDialog::new()
            .set_title("Open image")
            .set_directory(&dir)
            .add_filter("Tile pack", &["ngt"])
            .add_filter("TIFF (processed)", &["tif", "tiff"])
            .pick_file()
        else {
            return;
        };
        self.open(&path);
    }

    fn open(&mut self, path: &Path) {
        let mut path = path.to_path_buf();
        if pyramid::is_tiff(&path) {
            // A raw TIFF was picked: look for its processed pack.
            let stem = path.file_stem().unwrap_or_default().to_owned();
            let ngt = path
                .parent()
                .and_then(Path::parent)
                .map(|p| p.join("tiles").join(&stem).with_extension("ngt"))
                .filter(|p| p.exists())
                .unwrap_or_else(|| self.base.join("tiles").join(&stem).with_extension("ngt"));
            if !ngt.exists() {
                return self.say(format!("{} is not processed yet: press p", stem.to_string_lossy()));
            }
            path = ngt;
        }
        match pack::Pack::open(&path) {
            Ok(p) => {
                self.generation += 1;
                let name = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
                self.say(format!("{name}  {}×{}", p.width, p.height));
                self.viewer = Some(view::Viewer::new(name, p, self.generation));
            }
            Err(e) => self.say(format!("cannot open: {e:#}")),
        }
    }

    fn process_dialog(&mut self, ctx: &egui::Context) {
        if self.job.as_ref().is_some_and(|j| !j.progress.lock().unwrap().done) {
            return self.say("already processing (esc cancels)");
        }
        let raw = self.base.join("raw");
        let start = if raw.is_dir() { raw } else { self.base.clone() };
        let Some(files) = rfd::FileDialog::new()
            .set_title("TIFF files to process (ctrl+a selects all)")
            .set_directory(&start)
            .add_filter("TIFF", &["tif", "tiff"])
            .pick_files()
        else {
            return;
        };
        let files: Vec<PathBuf> = files.into_iter().filter(|p| pyramid::is_tiff(p)).collect();
        let Some(dir) = files.first().and_then(|f| f.parent()) else {
            return self.say("no TIFF files selected");
        };
        // tiles/ sits next to the folder holding the TIFFs (raw/ -> tiles/).
        let tiles = dir.parent().unwrap_or(dir).join("tiles");
        match spawn_worker(&files, &tiles, ctx.clone()) {
            Ok(job) => self.job = Some(job),
            Err(e) => self.say(format!("cannot start processing: {e:#}")),
        }
    }

    fn hud(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame::NONE
            .fill(Color32::from_black_alpha(190))
            .corner_radius(6.0)
            .inner_margin(12.0);

        if self.help {
            egui::Area::new(egui::Id::unique("help")).anchor(Align2::LEFT_TOP, Vec2::splat(16.0)).show(ctx, |ui| {
                frame.show(ui, |ui| {
                    egui::Grid::new("keys").spacing([16.0, 4.0]).show(ui, |ui| {
                        for (k, f) in HELP {
                            ui.label(RichText::new(*k).monospace().color(Color32::WHITE));
                            ui.label(RichText::new(*f).color(Color32::LIGHT_GRAY));
                            ui.end_row();
                        }
                    });
                    if let Some(v) = &self.viewer {
                        ui.add_space(6.0);
                        ui.label(RichText::new(&v.name).small().color(Color32::GRAY));
                    }
                });
            });
        }

        if let Some(job) = &mut self.job {
            let p = job.progress.lock().unwrap().clone();
            let (text, frac) = if p.done {
                let mut s = if job.cancel.load(Ordering::Relaxed) {
                    "processing cancelled".to_string()
                } else {
                    format!("done: {} processed, {} already present  (o to open)", p.n_files - p.skipped - p.errors.len(), p.skipped)
                };
                for e in &p.errors {
                    s += &format!("\n{e}");
                }
                (s, 1.0)
            } else {
                let f = if p.rows_total > 0 { p.rows_done as f32 / p.rows_total as f32 } else { 0.0 };
                (
                    format!("processing {}/{}  {}  {:.0}%", p.file_idx + 1, p.n_files.max(1), p.file, f * 100.0),
                    f,
                )
            };
            egui::Area::new(egui::Id::unique("progress")).anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -16.0)).show(ctx, |ui| {
                frame.show(ui, |ui| {
                    ui.set_width(420.0);
                    ui.label(RichText::new(text).color(Color32::WHITE));
                    if !p.done {
                        ui.add(egui::ProgressBar::new(frac).desired_height(6.0));
                    }
                });
            });
            if p.done {
                // Leave the result on screen for a while after finishing.
                if job.done_at.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(8) {
                    self.job = None;
                } else {
                    ctx.request_repaint_after(Duration::from_millis(500));
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }

        if let Some((msg, t)) = &self.toast {
            if t.elapsed() < Duration::from_secs(4) {
                egui::Area::new(egui::Id::unique("toast")).anchor(Align2::RIGHT_TOP, Vec2::new(-16.0, 16.0)).show(ctx, |ui| {
                    frame.show(ui, |ui| ui.label(RichText::new(msg).color(Color32::WHITE)));
                });
                ctx.request_repaint_after(Duration::from_millis(500));
            } else {
                self.toast = None;
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let view = ui.max_rect();
        ui.painter().rect_filled(view, 0.0, Color32::BLACK);

        let (keys, scroll, zoom, pointer) = ctx.input(|i| {
            let k = |key| i.key_pressed(key);
            (
                [
                    k(Key::O), k(Key::P), k(Key::H), k(Key::F), k(Key::Q), k(Key::Escape),
                    k(Key::Num0), k(Key::Plus) || k(Key::Equals), k(Key::Minus),
                ],
                i.smooth_scroll_delta.y,
                i.zoom_delta(),
                i.pointer.hover_pos(),
            )
        });
        let [open, process, help, full, quit, esc, fit, zin, zout] = keys;
        if quit {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if help {
            self.help = !self.help;
        }
        if full || (esc && self.fullscreen) {
            self.fullscreen = !self.fullscreen;
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
        } else if esc && let Some(j) = &mut self.job {
            j.cancel();
        }
        if open {
            self.open_dialog();
        }
        if process {
            self.process_dialog(&ctx);
        }

        let response = ui.interact(view, egui::Id::unique("canvas"), egui::Sense::drag());
        if let Some(v) = &mut self.viewer {
            let anchor = pointer.unwrap_or(view.center());
            if fit {
                v.fit(view);
            }
            if zin {
                v.zoom(view, view.center(), 1.5);
            }
            if zout {
                v.zoom(view, view.center(), 1.0 / 1.5);
            }
            if scroll != 0.0 {
                v.zoom(view, anchor, (scroll * 0.0025).exp());
            }
            if zoom != 1.0 {
                v.zoom(view, anchor, zoom);
            }
            v.pan(response.drag_delta());
            let step = view.size().min_elem() * 0.1;
            ctx.input(|i| {
                for (key, d) in [
                    (Key::ArrowLeft, Vec2::new(step, 0.0)),
                    (Key::ArrowRight, Vec2::new(-step, 0.0)),
                    (Key::ArrowUp, Vec2::new(0.0, step)),
                    (Key::ArrowDown, Vec2::new(0.0, -step)),
                ] {
                    if i.key_down(key) {
                        v.pan(d * 0.25);
                    }
                }
            });
            if ctx.input(|i| [Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown].iter().any(|k| i.key_down(*k))) {
                ctx.request_repaint();
            }
            v.show(ui, view, &self.loader);
        }
        self.hud(&ctx);
    }
}

fn headless(raw: &Path, tiles: &Path) -> anyhow::Result<()> {
    let progress: SharedProgress = Arc::default();
    let cancel = AtomicBool::new(false);
    let t0 = Instant::now();
    std::thread::scope(|s| {
        let h = s.spawn(|| match pyramid::tiffs_in(raw) {
            Ok(files) => pyramid::process_files(&files, tiles, &progress, &cancel),
            Err(e) => {
                let mut p = progress.lock().unwrap();
                p.errors.push(format!("{e:#}"));
                p.done = true;
            }
        });
        let mut last = String::new();
        while !h.is_finished() {
            std::thread::sleep(Duration::from_millis(500));
            let p = progress.lock().unwrap().clone();
            let pct = (p.rows_done * 100).checked_div(p.rows_total).unwrap_or(0);
            let line = format!("[{}/{}] {} {pct}%", p.file_idx + 1, p.n_files, p.file);
            if line != last {
                eprintln!("{line}  ({:.0}s)", t0.elapsed().as_secs_f32());
                last = line;
            }
        }
    });
    let p = progress.lock().unwrap();
    for e in &p.errors {
        eprintln!("error: {e}");
    }
    eprintln!("done in {:.0}s, {} skipped", t0.elapsed().as_secs_f32(), p.skipped);
    anyhow::ensure!(p.errors.is_empty(), "{} file(s) failed", p.errors.len());
    Ok(())
}

/// Release builds on Windows have no console window, so `--process` output would vanish.
/// Attach to the console of the terminal that started us, if there is one.
#[cfg(windows)]
fn attach_parent_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    // Fails harmlessly when there is no parent console (e.g. started from Explorer).
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--worker") && args.len() > 2 {
        let files: Vec<PathBuf> = args[3..].iter().map(PathBuf::from).collect();
        return worker(Path::new(&args[2]), &files);
    }
    if args.get(1).map(String::as_str) == Some("--process") {
        #[cfg(windows)]
        attach_parent_console();
        let base = base_dir();
        let raw = args.get(2).map_or_else(|| base.join("raw"), PathBuf::from);
        let tiles = args.get(3).map_or_else(|| base.join("tiles"), PathBuf::from);
        return headless(&raw, &tiles);
    }
    let initial = args.get(1).map(PathBuf::from);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ngr-viewer")
            .with_inner_size([1280.0, 800.0]),
        ..Default::default()
    };
    eframe::run_native(
        "ngr-viewer",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            let mut app = App {
                base: base_dir(),
                loader: view::Loader::new(cc.egui_ctx.clone()),
                viewer: None,
                generation: 0,
                help: false,
                fullscreen: false,
                job: None,
                toast: None,
            };
            if let Some(p) = initial {
                app.open(&p);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}
