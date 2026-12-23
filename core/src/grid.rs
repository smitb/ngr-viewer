//! Step sizes and texts for an RA/Dec grid.

/// Dec steps in arcseconds.
const DEC_STEPS: &[f64] = &[
    0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0, 7200.0,
    18000.0, 36000.0,
];
/// RA steps in seconds of time.
const RA_STEPS: &[f64] = &[
    0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0,
    3600.0, 7200.0,
];

fn nice(steps: &[f64], target: f64) -> f64 {
    steps.iter().copied().find(|&s| s >= target).unwrap_or(steps[steps.len() - 1])
}

/// The smallest round Dec step of at least `target` arcseconds.
pub fn dec_step(target: f64) -> f64 {
    nice(DEC_STEPS, target)
}

/// The smallest round RA step of at least `target` seconds of time.
pub fn ra_step(target: f64) -> f64 {
    nice(RA_STEPS, target)
}

/// Grid label for `v` (hours or degrees) with only the fields that `step` (in seconds) needs.
pub fn label(v: f64, step: f64, hours: bool) -> String {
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
