//! Speed of `see` and `do` on very large files, built by `tests/common/stress.rs`.
//!
//! Two kinds of test:
//! - Scaling tests (always on, asserted only in a release build): 4x the
//!   input, and 4x the edits in a batch, must cost at most 6x the time. A
//!   linear tool costs about 4x; a tool that scans the whole file once per
//!   edit costs 16x. A pair is judged only when the small run takes at least
//!   50 ms, because below that the timer is noise. Each run is the best of
//!   three, and a pair that misses is measured up to three times. In a debug build they run once at a small size, as a check that
//!   the generators and edits work.
//! - Absolute targets (ignored): `cargo test --release --test perf -- --ignored --nocapture`
//!   prints a table of times on very large files and fails if one is over its
//!   target. The targets are for the PC this was written on.
//!
//! `write_stress_files` (ignored) saves one big file per format under
//! `target/stress/` so it can be opened in Office, LibreOffice or a PDF viewer.

mod common;

use common::stress;
use filecrew::{DoOpts, SeeOpts};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A big file in its own temp folder, and where edits are saved.
struct Big {
    _dir: tempfile::TempDir,
    path: PathBuf,
    out: PathBuf,
}

impl Big {
    fn new(ext: &str, bytes: Vec<u8>) -> Big {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("big.{ext}"));
        let out = dir.path().join(format!("out.{ext}"));
        std::fs::write(&path, bytes).unwrap();
        Big { _dir: dir, path, out }
    }
    fn see(&self, focus: Option<&str>) -> String {
        let opts = SeeOpts { focus: focus.map(str::to_string), ..Default::default() };
        filecrew::see(&self.path, &opts).unwrap()
    }
    /// Run a batch, saving to `out` (so the input is the same for every run).
    fn edit(&self, ops: &str) -> String {
        filecrew::run_do(&self.path, ops, &DoOpts { dry: false, out: Some(self.out.clone()) }).unwrap()
    }
    /// `see` of the saved result.
    fn see_out(&self, focus: &str) -> String {
        filecrew::see(&self.out, &SeeOpts { focus: Some(focus.into()), ..Default::default() }).unwrap()
    }
}

fn best_of(n: usize, mut f: impl FnMut()) -> Duration {
    (0..n)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed()
        })
        .min()
        .unwrap()
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

type Run = Box<dyn Fn(&Big) -> String>;
type Check = Box<dyn Fn(&Big, &str)>;

/// A workload at one size: the big file, plus what to time.
struct Load {
    big: Big,
    run: Run,
    check: Check,
}

/// 4x the size must cost at most 6x the time (release builds only).
fn scaling(name: &str, base: usize, make: impl Fn(usize) -> Load) {
    if cfg!(debug_assertions) {
        // Debug builds are too slow to judge, but the workload must still work.
        let l = make((base / 40).max(2));
        let reply = (l.run)(&l.big);
        (l.check)(&l.big, &reply);
        return;
    }
    // A shared machine can stall one run, so a pair that misses is measured
    // again: a cost that really is not linear misses every time.
    let mut last = String::new();
    for attempt in 1..=3 {
        let mut times = Vec::new();
        for n in [base, base * 4] {
            let l = make(n);
            let reply = (l.run)(&l.big);
            (l.check)(&l.big, &reply);
            times.push(best_of(3, || {
                (l.run)(&l.big);
            }));
        }
        let (t1, t4) = (times[0], times[1]);
        eprintln!(
            "{name}: {} -> {}: {:.0} ms -> {:.0} ms ({:.1}x), attempt {attempt}",
            base,
            base * 4,
            ms(t1),
            ms(t4),
            ms(t4) / ms(t1).max(0.001)
        );
        if t1 < Duration::from_millis(50) || t4 <= t1 * 6 {
            return;
        }
        last = format!(
            "{name}: 4x the size took {:.1}x the time ({:.0} ms -> {:.0} ms); more than 6x means the cost is not linear",
            ms(t4) / ms(t1),
            ms(t1),
            ms(t4)
        );
    }
    panic!("{last}");
}

fn saved(reply: &str) {
    assert!(reply.ends_with("saved out.docx") || reply.contains("saved out."), "{reply}");
}

// ---------- the workloads ----------
//
// Each takes the size `n` (in the generator's own unit) and returns the file,
// the timed action and a check of its result. Edits scale with `n`.

/// docx: `n` repetitions = 55 paragraphs and a table each.
mod docx {
    use super::*;
    pub fn see(n: usize) -> Load {
        let last = n * 50;
        Load {
            big: Big::new("docx", stress::docx(n)),
            run: Box::new(move |b| {
                b.see(None);
                b.see(Some(&format!("p{last}")))
            }),
            check: Box::new(|_, r| assert!(r.starts_with("p"), "{r}")),
        }
    }
    /// `sub *` over every paragraph and cell.
    pub fn sub_all(n: usize) -> Load {
        Load {
            big: Big::new("docx", stress::docx(n)),
            run: Box::new(|b| b.edit("sub * 'brown fox' 'red fox'")),
            check: Box::new(|b, r| {
                saved(r);
                assert!(b.see_out("p20").contains("red fox"), "{r}");
            }),
        }
    }
    /// One `set` per table and one `replace` or `sub` per few paragraphs.
    pub fn ops(n: usize) -> Load {
        let mut ops = Vec::new();
        for k in 1..=n {
            ops.push(format!("set t{k}.r2.c3 '{}%'", k % 100));
        }
        for k in 0..n / 2 {
            ops.push(format!("replace p{} 'edited {k}'", 20 + k * 51));
            ops.push(format!("sub p{} 'lazy dog' 'sleepy dog'", 21 + k * 51));
        }
        let ops = ops.join("; ");
        Load {
            big: Big::new("docx", stress::docx(n)),
            run: Box::new(move |b| b.edit(&ops)),
            check: Box::new(|b, r| {
                saved(r);
                assert!(b.see_out("p20").contains("edited 0"), "{r}");
                assert!(b.see_out("t1.r2.c3").contains("1%"), "{r}");
            }),
        }
    }
}

mod xlsx {
    use super::*;
    pub fn see(n: usize) -> Load {
        Load {
            big: Big::new("xlsx", stress::xlsx(n)),
            run: Box::new(move |b| {
                b.see(None);
                b.see(Some(&format!("s1.A{}:F{}", n - 5, n + 8)))
            }),
            check: Box::new(|_, r| assert!(r.contains('|') || r.contains("A"), "{r}")),
        }
    }
    /// One edit per 200 rows: numbers, text, a formula, a percentage, a date.
    pub fn ops(n: usize) -> Load {
        let ops = (0..(n / 200).max(1))
            .map(|k| {
                let r = 9 + k * 200;
                match k % 5 {
                    0 => format!("set s1.B{r} {k}"),
                    1 => format!("set s1.A{r} 'row {k}'"),
                    2 => format!("set s1.C{r} =B{r}*2"),
                    3 => format!("set s1.E{r} {}%", k % 100),
                    _ => format!("set s1.F{r} 2025-12-{:02}", 1 + k % 28),
                }
            })
            .collect::<Vec<_>>()
            .join("; ");
        Load {
            big: Big::new("xlsx", stress::xlsx(n)),
            run: Box::new(move |b| b.edit(&ops)),
            check: Box::new(|b, r| {
                saved(r);
                assert!(b.see_out("s1.B9").contains('0'), "{r}");
                assert!(b.see_out("s1.A209").contains("row 1"), "{r}");
            }),
        }
    }
}

mod pptx {
    use super::*;
    pub fn see(n: usize) -> Load {
        let last = n + 4;
        Load {
            big: Big::new("pptx", stress::pptx(n)),
            run: Box::new(move |b| {
                b.see(None);
                b.see(Some(&format!("sl{last}")))
            }),
            check: Box::new(|_, r| assert!(r.starts_with("sl"), "{r}")),
        }
    }
    /// A `set` on the title of every slide, a `sub` on every third.
    pub fn ops(n: usize) -> Load {
        let mut ops = Vec::new();
        for k in 0..n {
            let sl = 5 + k;
            // Slides cycle 2, 3, 4: shape 1 is a title on each.
            ops.push(format!("set sl{sl}.sh1 'Slide {k}'"));
            if k % 3 == 0 {
                // Only the copies of slide 2 have the word.
                ops.push(format!("sub sl{sl} 'Revenue' 'Sales'"));
            }
        }
        let ops = ops.join("; ");
        Load {
            big: Big::new("pptx", stress::pptx(n)),
            run: Box::new(move |b| b.edit(&ops)),
            check: Box::new(|b, r| {
                saved(r);
                assert!(b.see_out("sl5.sh1").contains("Slide 0"), "{r}");
            }),
        }
    }
}

mod odt {
    use super::*;
    pub fn see(n: usize) -> Load {
        let last = n * 50;
        Load {
            big: Big::new("odt", stress::odt(n)),
            run: Box::new(move |b| {
                b.see(None);
                b.see(Some(&format!("p{last}")))
            }),
            check: Box::new(|_, r| assert!(r.starts_with("p"), "{r}")),
        }
    }
    pub fn sub_all(n: usize) -> Load {
        Load {
            big: Big::new("odt", stress::odt(n)),
            run: Box::new(|b| b.edit("sub * 'brown fox' 'red fox'")),
            check: Box::new(|b, r| {
                saved(r);
                assert!(b.see_out("p20").contains("red fox"), "{r}");
            }),
        }
    }
    pub fn ops(n: usize) -> Load {
        let mut ops = Vec::new();
        for k in 1..=n {
            ops.push(format!("set t{k}.r2.c3 '{}%'", k % 100));
        }
        for k in 0..n / 2 {
            ops.push(format!("replace p{} 'edited {k}'", 20 + k * 51));
            ops.push(format!("sub p{} 'lazy dog' 'sleepy dog'", 21 + k * 51));
        }
        let ops = ops.join("; ");
        Load {
            big: Big::new("odt", stress::odt(n)),
            run: Box::new(move |b| b.edit(&ops)),
            check: Box::new(|b, r| {
                saved(r);
                assert!(b.see_out("p20").contains("edited 0"), "{r}");
            }),
        }
    }
}

mod ods {
    use super::*;
    pub fn see(n: usize) -> Load {
        Load {
            big: Big::new("ods", stress::ods(n)),
            run: Box::new(move |b| {
                b.see(None);
                b.see(Some(&format!("s1.A{}:F{}", n - 5, n + 10)))
            }),
            check: Box::new(|_, r| assert!(r.contains('|') || r.contains("A"), "{r}")),
        }
    }
    pub fn ops(n: usize) -> Load {
        let ops = (0..(n / 200).max(1))
            .map(|k| {
                let r = 25 + k * 200;
                match k % 5 {
                    0 => format!("set s1.B{r} {k}"),
                    1 => format!("set s1.A{r} 'row {k}'"),
                    2 => format!("set s1.C{r} =B{r}*2"),
                    3 => format!("set s1.E{r} {}%", k % 100),
                    _ => format!("set s1.F{r} 2025-12-{:02}", 1 + k % 28),
                }
            })
            .collect::<Vec<_>>()
            .join("; ");
        Load {
            big: Big::new("ods", stress::ods(n)),
            run: Box::new(move |b| b.edit(&ops)),
            check: Box::new(|b, r| {
                saved(r);
                assert!(b.see_out("s1.B25").contains('0'), "{r}");
            }),
        }
    }
}

mod pdf {
    use super::*;
    /// `n` fields and 10 KB of page content per field.
    fn big(n: usize) -> Big {
        Big::new("pdf", stress::pdf(n, n * 10_000))
    }
    pub fn see(n: usize) -> Load {
        Load {
            big: big(n),
            run: Box::new(move |b| {
                b.see(None);
                b.see(Some(&format!("f{n}")))
            }),
            check: Box::new(|_, r| assert!(r.starts_with("f"), "{r}")),
        }
    }
    /// A `set` on one field in five: text, check boxes and drop-downs.
    pub fn ops(n: usize) -> Load {
        let ops = (1..=n)
            .step_by(5)
            .map(|k| match (k - 1) % 4 {
                2 => format!("set f{k} on"),
                3 => format!("set f{k} green"),
                _ => format!("set f{k} 'new {k}'"),
            })
            .collect::<Vec<_>>()
            .join("; ");
        Load {
            big: big(n),
            run: Box::new(move |b| b.edit(&ops)),
            check: Box::new(|b, r| {
                saved(r);
                assert!(b.see_out("f1").contains("new 1"), "{r}");
            }),
        }
    }
}

// ---------- scaling tests: always on ----------

#[test]
fn docx_see_scales() {
    scaling("docx see", 50, docx::see);
}
#[test]
fn docx_sub_everywhere_scales() {
    scaling("docx sub *", 50, docx::sub_all);
}
#[test]
fn docx_many_edits_scale() {
    scaling("docx edits", 50, docx::ops);
}
#[test]
fn xlsx_see_scales() {
    scaling("xlsx see", 20_000, xlsx::see);
}
#[test]
fn xlsx_many_edits_scale() {
    scaling("xlsx edits", 20_000, xlsx::ops);
}
#[test]
fn pptx_see_scales() {
    scaling("pptx see", 50, pptx::see);
}
#[test]
fn pptx_many_edits_scale() {
    scaling("pptx edits", 50, pptx::ops);
}
#[test]
fn odt_see_scales() {
    scaling("odt see", 50, odt::see);
}
#[test]
fn odt_sub_everywhere_scales() {
    scaling("odt sub *", 50, odt::sub_all);
}
#[test]
fn odt_many_edits_scale() {
    scaling("odt edits", 50, odt::ops);
}
#[test]
fn ods_see_scales() {
    scaling("ods see", 20_000, ods::see);
}
#[test]
fn ods_many_edits_scale() {
    scaling("ods edits", 20_000, ods::ops);
}
#[test]
fn pdf_see_scales() {
    scaling("pdf see", 250, pdf::see);
}
#[test]
fn pdf_many_edits_scale() {
    scaling("pdf edits", 250, pdf::ops);
}

// ---------- absolute targets: ignored ----------

/// (what, load, target in seconds). Targets are for the machine named in
/// docs/perf.md, with at least 25% headroom over the measured time; on a slower
/// machine, compare the scaling tests instead.
fn targets() -> Vec<(&'static str, Load, f64)> {
    vec![
        ("xlsx 100k rows: see", xlsx::see(100_000), 1.3),
        ("xlsx 100k rows: 500 set", xlsx::ops(100_000), 1.5),
        ("ods 100k rows: see", ods::see(100_000), 2.0),
        ("ods 100k rows: 500 set", ods::ops(100_000), 2.5),
        ("docx 200 reps (11k paras, 200 tables): see", docx::see(200), 0.5),
        ("docx 200 reps: sub *", docx::sub_all(200), 1.0),
        ("docx 200 reps: 300 ops", docx::ops(200), 1.0),
        ("odt 200 reps: see", odt::see(200), 0.5),
        ("odt 200 reps: sub *", odt::sub_all(200), 1.0),
        ("odt 200 reps: 300 ops", odt::ops(200), 1.0),
        ("pptx 200 slides: see", pptx::see(200), 0.5),
        ("pptx 200 slides: 300 ops", pptx::ops(200), 1.0),
        ("pdf 10 MB, 1000 fields: see", pdf::see(1000), 0.3),
        ("pdf 10 MB, 1000 fields: 200 set", pdf::ops(1000), 0.5),
    ]
}

#[test]
#[ignore = "release build only: cargo test --release --test perf -- --ignored --nocapture"]
fn release_targets() {
    let mut over = Vec::new();
    eprintln!("\n| what | best of 3 | target |\n|---|---|---|");
    for (what, l, target) in targets() {
        let reply = (l.run)(&l.big);
        (l.check)(&l.big, &reply);
        let t = best_of(3, || {
            (l.run)(&l.big);
        });
        let flag = if t.as_secs_f64() > target { " OVER" } else { "" };
        eprintln!("| {what} | {:.0} ms | {:.0} ms |{flag}", ms(t), target * 1000.0);
        if !flag.is_empty() {
            over.push(what);
        }
    }
    assert!(over.is_empty(), "over target: {over:?}");
}

#[test]
#[ignore = "writes target/stress/*: cargo test --release --test perf write_stress_files -- --ignored"]
fn write_stress_files() {
    let dir = std::path::Path::new("target/stress");
    std::fs::create_dir_all(dir).unwrap();
    for (name, bytes) in [
        ("big.docx", stress::docx(200)),
        ("big.xlsx", stress::xlsx(100_000)),
        ("big.pptx", stress::pptx(200)),
        ("big.odt", stress::odt(200)),
        ("big.ods", stress::ods(100_000)),
        ("big.pdf", stress::pdf(1000, 10_000_000)),
    ] {
        std::fs::write(dir.join(name), &bytes).unwrap();
        // The same files after a batch of edits, saved by filecrew.
        let path = dir.join(name);
        let ext = name.rsplit('.').next().unwrap();
        let ops = match ext {
            "docx" | "odt" => "set t1.r2.c3 '41%'; replace p20 'edited'; sub p21 'lazy dog' 'sleepy dog'; set t150.r2.c3 '7%'",
            "xlsx" | "ods" => "set s1.B9 1; set s1.A99000 'edited'; set s1.E50000 41%; set s1.F70000 2025-12-31",
            "pptx" => "set sl5.sh1 'edited'; set sl150.sh1 'edited too'; sub sl200 'Revenue' 'Sales'",
            _ => "set f1 'edited'; set f501 'edited too'; set f3 on",
        };
        let out = dir.join(format!("edited-{name}"));
        filecrew::run_do(&path, ops, &DoOpts { dry: false, out: Some(out) }).unwrap();
    }
    eprintln!("wrote big and edited-big files in {}", dir.display());
}
