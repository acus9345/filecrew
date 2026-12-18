# filecrew plan

filecrew lets an agent read and edit document files by ref, the way deskcrew does for desktop apps. It saves the original file intact: untouched ZIP entries are copied byte for byte, and inside an edited part only the target element's bytes change.

```
filecrew see report.docx              → p2 h1 "Q3 results" … t1 table 4x3 …
filecrew do report.docx "set t1.r2.c3 '41%'; replace p2 'Q3 results (final)'"
  ~ t1.r2.c3 "41%"
  ~ p2 "Q3 results (final)"
  saved report.docx
```

## How it works

1. **Package.** The file is read into memory as a ZIP (`pkg.rs`). On save, every entry not in the change set is copied with `raw_copy_file`, so its compressed bytes, CRC and timestamp stay the same. Entry order is kept.
2. **Span tree.** Each XML part that filecrew reads is parsed into a tree that records every element's byte span (`xml.rs`). Nothing is re-serialized.
3. **Patches.** An op becomes one or more splices on the original bytes (`Patch`). Overlapping splices from different ops are refused ("edit the same element"), so a batch never silently clobbers itself.
4. **Atomic save.** The new ZIP is built in memory, checked (every entry decompresses), written to a temp file in the same folder, flushed, then renamed over the original. If any op fails, nothing is written.
5. **Replies.** `do` prints one line per change (`~` changed, `+` added, `-` removed, `·` side effect), then `saved` or `dry run`.

## Token budget

Like deskcrew, output is compact. `see` defaults to 4,000 characters (`--budget`, `--full`, or `see FILE <ref>` to zoom in). Tables and sheets print as `|`-separated rows without quotes. On the fixtures, `see` is 451 characters for a docx whose `document.xml` is 11.5 KB, and 572 characters for an xlsx with 40 KB of XML.

`do` replies have the same 4,000-character cap. Only change lines are cut, from the end, into one `… +N more changes` line; notes, the closing line and errors are never cut. Performance numbers are in [perf.md](perf.md).

## Format order

| Stage | Formats | Gate |
| --- | --- | --- |
| 1 | `.docx`, `.xlsx` (done: v0.1) | round-trip tests on Word/Excel files |
| 1 | `.pptx` (done) | round-trip tests, PowerPoint opens the result |
| 2 | PDF forms: AcroForm fields, text/check/radio/choice via incremental update (done); page text read, and changed in place with `sub` (done) | round-trip tests: original bytes are a prefix of the output |
| 3 | `.odt`, `.ods`, `.odp` (done); iWork (`.pages`, `.numbers`, `.key`) (dropped: see below) | round-trip tests, LibreOffice opens the result |
| 4 | `.svg`, `.psd` layers' text; SQLite, `.ics`, `.vcf` | same |

A format is listed in `filecrew formats` and the README only after its round-trip tests pass.

## Round-trip test contract

Each test edits a copy of a file saved by the real app, saves it, reopens it and checks:

- every ZIP entry that wasn't meant to change has identical compressed bytes, in the same order;
- in an edited part, the differing bytes lie inside the one element the op targeted;
- `see --full` of the result differs from the original only on the expected lines;
- a failed batch leaves the file byte-identical and no temp file behind.

`cargo test -- --ignored` also opens the edited files in Word and Excel through COM and fails if Office can't open them or opens them in repair mode.

## v0.1 scope (this session)

docx ops: `replace`/`set`, `sub` (keeps run formatting by rewriting only the differing characters), `insert [before|after]`, `delete`, `style`. Read-only: images (`img1`), run formatting in `see FILE p3`.

xlsx ops: `set` (numbers, `'text'`, `=formulas`, `41%`, `2025-11-30`, `TRUE`), `clear`. New text goes in as inline strings, so `sharedStrings.xml` is untouched. Cell styles are kept. Editing a formula cell drops `calcChain.xml` (Excel rebuilds it); any edit in a workbook with formulas sets `fullCalcOnLoad` so Excel recalculates on open.

Refused for now, with a message: table header cells, cells inside a merged range (other than its top-left), array formulas, and the cell that holds a shared formula.

## Next

1. docx: headers, footers, footnotes and comments as refs (`h1`, `f1`, `fn1`, `c1`); tracked-changes mode (`--track` writes `w:ins`/`w:del`); table row insert/delete.
2. xlsx: range set (`set s1.B2:B5 1 2 3 4`), row insert with formula ref shifting, table header renames (update `tableN.xml` too), writing out shared formulas when their master cell is edited.
3. PDF: `sub` across the pieces a line is drawn in; editing encrypted files.
4. iWork (`.pages`, `.numbers`, `.key`) is dropped. The files are ZIP packages of `.iwa` parts: Snappy-compressed protobuf messages whose schemas Apple does not publish and changes between versions. Reading them means relying on reverse-engineered schemas, and there is no Pages, Numbers or Keynote on the machines filecrew is tested on to check that an edited file still opens, which is the gate every other format passed. The apps export `.docx`, `.xlsx` and `.pptx`, which filecrew edits.
5. `see` diffs: a second `see` of the same file returns only what changed since the last read, as deskcrew does.
6. CI runs on Windows, Linux and macOS (the timing tests on Windows and Linux only); the Office and LibreOffice checks stay local, opt-in tests.
