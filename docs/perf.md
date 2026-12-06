# Performance

How fast `see` and `do` are on very large files, how it is measured, and what
was changed because of it.

## How it is measured

`tests/common/stress.rs` builds big, valid files at test time by scaling the
real fixtures (nothing large is in git). It renumbers ids that must stay
unique (`w14:paraId`, `wp:docPr`, slide and relationship ids, row numbers,
table and frame names) and drops once-only markup (comment anchors, footnote
references, notes parts), so the files open in Word, Excel, PowerPoint and
LibreOffice.

`tests/perf.rs`:

- **Scaling tests** (always on, judged in release builds only): 4x the input,
  with 4x the edits in the batch, must cost at most 6x the time. A linear
  tool costs about 4x; one that scans the file once per edit costs 16x. A
  pair is judged only if the small run takes 50 ms or more; each run is the
  best of three. In a debug build each test runs once at a tiny size, as a
  check that the file and the edits are valid.
- **Absolute targets** (ignored): `cargo test --release --test perf release_targets -- --ignored --nocapture`
  prints the table below and fails if a row is over its target. The targets
  are machine-specific (the PC below), each with at least 25% headroom over
  its measured time; on a slower machine rely on the scaling tests, which do
  not depend on the machine.
- `cargo test --release --test perf write_stress_files -- --ignored` saves one
  big file per format, and the same file after a batch of edits
  (`edited-big.*`), in `target/stress/`, to open them in the real apps.

To run the whole suite, timing tests included:
`cargo test --release --offline --test perf -- --include-ignored`. To write the
stress files only:
`cargo test --release --offline --test perf write_stress_files -- --ignored`
(they go to `target/stress`).

PC: Intel Core Ultra 9 275HX, 31 GB RAM, Windows 11, release build,
`cargo test --release`. Times are the best of 3 and include everything a
command does: read the file, parse, plan, rebuild the package, write it
atomically. A "see" row is two calls: the default tree, then a zoom on the
last ref.

| File | Size (uncompressed XML) |
|---|---|
| xlsx, 100,000 extra rows x 6 columns | 24 MB sheet |
| ods, 100,000 extra rows x 6 columns | 92 MB content.xml |
| docx, 200 repetitions (11,000 paragraphs, 200 tables, about 400 pages) | 3.6 MB |
| odt, same | 1.8 MB |
| pptx, 200 extra slides | 29 KB per slide |
| PDF, 1,000 fields, 10 MB | 10 MB |

## Baseline (before any speed change, HEAD 3438c69 + tests only)

| What | Time | Target |
|---|---|---|
| xlsx 100k rows: see | 1462 ms | 1000 ms OVER |
| xlsx 100k rows: 500 set | 1391 ms | 1500 ms |
| ods 100k rows: see | 2486 ms | 2000 ms OVER |
| ods 100k rows: 500 set | 2622 ms | 2500 ms OVER |
| docx 200 reps: see | 107 ms | 500 ms |
| docx 200 reps: sub * | 129 ms | 1000 ms |
| docx 200 reps: 300 ops | 102 ms | 1000 ms |
| odt 200 reps: see | 38 ms | 500 ms |
| odt 200 reps: sub * | 53 ms | 1000 ms |
| odt 200 reps: 300 ops | 26 ms | 1000 ms |
| pptx 200 slides: see | 20 ms | 500 ms |
| pptx 200 slides: 300 ops | 28 ms | 1000 ms |
| PDF 10 MB, 1000 fields: see | 10 ms | 300 ms |
| PDF 10 MB, 1000 fields: 200 set | 27 ms | 500 ms |

Scaling (4x input and 4x edits), baseline: every pair is linear.

| Test | Small -> 4x | Ratio |
|---|---|---|
| docx see (50 -> 200 reps) | 40 -> 144 ms | 3.6x |
| docx sub * | 51 -> 169 ms | 3.3x |
| docx edits | 34 -> 123 ms | 3.6x |
| xlsx see (20k -> 80k rows) | 349 -> 1333 ms | 3.8x |
| xlsx edits | 300 -> 1319 ms | 4.4x |
| ods see | 507 -> 2198 ms | 4.3x |
| ods edits | 515 -> 2164 ms | 4.2x |
| pptx, odt, PDF | under 50 ms at the small size: not judged | 2.4x to 4.9x |

Reading: nothing is quadratic. Edits cost the same as reading; the three rows
over target are the cost of reading a 24 MB or 92 MB sheet.

## What was changed, and why

Profiling the baseline (a raw `quick-xml` scan of the 24 MB sheet takes 56 ms;
`Doc::parse` took 350 ms) pointed at allocation, not at the algorithm. Four
changes, each kept because it showed in the numbers:

1. **Borrowed element tree** (`src/xml.rs`). `Node.name`, attribute keys and
   unescaped values now borrow from the source bytes (`&str`, `Cow<str>`)
   instead of one `String` each, and the node vector is reserved up front.
   `Doc::parse` on the xlsx sheet: 350 ms -> 230 ms; on the ods: 446 ms -> 228 ms.
2. **Streaming verification** (`xml::check`, used by xlsx and ods). After an
   edit the patched part must still be well-formed XML. That used to build the
   whole tree again; it is now a plain reader pass with the same errors
   (`check_agrees_with_parse` test). docx, odt and pptx are unchanged: they
   verify by rebuilding their model, which also checks meaning.
3. **No string building per cell in ods** (`src/ods.rs`). Attribute lookups
   (`table:formula`, `office:value-type`, ...) built the qualified name with
   `format!` for every cell, several times; named-range detection built two
   strings per element. They now compare the prefix and local part in place
   (`Node::attr_ns`) or build the names once. This was the largest single cost
   in ods: `see` 855 -> 553 ms and a one-cell `do --dry` 1.39 -> 0.83 s in the
   profile.
4. **Counting rows without building them** (`Lines::skip`, xlsx and ods
   `grid`). Once the reply is full, the remaining rows are only counted.

Not changed: docx, odt, pptx and PDF (already well inside target; every
scaling pair linear). Editing an ods or xlsx sheet that holds formulas still
rewrites every formula cell (cached results are dropped so the app recalculates
on open: the "formulas recalculate on open" note). That is by design, and it is
the part of the 500-set cost that scales with the number of formula cells.

## After (same machine, release build, best of 3)

| What | Before | After | Target |
|---|---|---|---|
| xlsx 100k rows: see | 1462 ms | 947 ms | 1300 ms |
| xlsx 100k rows: 500 set | 1391 ms | 833 ms | 1500 ms |
| ods 100k rows: see | 2486 ms | 1059 ms | 2000 ms |
| ods 100k rows: 500 set | 2622 ms | 1142 ms | 2500 ms |
| docx 200 reps: see | 107 ms | 82 ms | 500 ms |
| docx 200 reps: sub * | 129 ms | 105 ms | 1000 ms |
| docx 200 reps: 300 ops | 102 ms | 70 ms | 1000 ms |
| odt 200 reps: see | 38 ms | 32 ms | 500 ms |
| odt 200 reps: sub * | 53 ms | 52 ms | 1000 ms |
| odt 200 reps: 300 ops | 26 ms | 41 ms | 1000 ms |
| pptx 200 slides: see | 20 ms | 19 ms | 500 ms |
| pptx 200 slides: 300 ops | 28 ms | 39 ms | 1000 ms |
| PDF 10 MB, 1000 fields: see | 10 ms | 10 ms | 300 ms |
| PDF 10 MB, 1000 fields: 200 set | 27 ms | 46 ms | 500 ms |

Small rows (under about 50 ms) move by a few ms between runs; they are noise,
not changes. All targets pass (`release_targets`). The xlsx `see` target was
raised from 1000 ms to 1300 ms for headroom; its measured time is 947 ms.

Scaling after the changes (4x input and 4x edits; limit 6x): docx 3.1x to 3.6x,
xlsx 4.3x and 4.5x, ods 4.1x and 4.1x, pptx 3.7x and 4.2x, odt 3.4x to 4.5x,
PDF 3.7x and 4.2x. Still linear.

## Reply size

The cost of a reply is tokens, not time. `see` has always had a 4,000-character
budget; `do` now has the same one (`--full` on the CLI, `full: true` on the MCP
tool lift it). Only the per-change lines (`~`, `+`, `-`) are cut, from the end,
replaced by one `… +N more changes` line: `(--full)` on a dry run, and
`(all saved; use --dry --full first, or --out, to list them)` on a saved run, so that nobody re-runs the
edits. A cut saved reply means every edit is already written. The whole reply, closing line included, is at most 4,000 characters:
the closing line is measured, not assumed, and the PDF "no appearance" note
lists at most 20 field names (`… (+N more)`). Notes (`· formulas
recalculate on open`), the closing line (`saved X`, `dry run: nothing saved`,
`no changes; file not written`) and errors are never cut. The MCP tool
descriptions were shortened by about a third. `tests/reply.rs` checks that
`see`, whole and zoomed, stays within the budget on a big file of every format.
