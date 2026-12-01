# filecrew

Lets AI agents edit Word and Excel files by ref and save them without breaking the formatting. A CLI and a stdio MCP server.

**Supported: `.docx` and `.xlsx`.** Nothing else yet. `.pptx`, PDF forms, OpenDocument and iWork are planned, and each gets added only once it has round-trip tests ([plan](docs/plan.md)).

```text
$ filecrew see report.docx
report.docx docx 11 paragraphs, 1 table, 1 image
p1 title "Annual report"
p2 h1 "Q3 results"
p3 "Revenue grew 12% in Q3, led by North."
t1 table 4x3
  r1 Region|Q2|Q3
  r2 North|35%|38%
...
$ filecrew do report.docx "set t1.r2.c3 '41%'; replace p2 'Q3 results (final)'; sub p3 '12%' '14%'"
~ t1.r2.c3 "41%"
~ p2 "Q3 results (final)"
~ p3 "Revenue grew 14% in Q3, led by North."
saved report.docx
```

## What stays intact

- Every part of the file that an edit doesn't touch is copied byte for byte, compressed bytes included: styles, images, charts, comments, macros, and parts filecrew can't read.
- In the part that changes, only the target element's bytes change. The rest of the XML isn't re-serialized.
- Text edits keep run formatting. `sub p3 '12%' '14%'` rewrites only the changed characters, so a bold number stays bold.
- Saves are atomic: the new file is checked, written to a temp file next to the original, then renamed over it. If any op in a batch fails, nothing is written.
- Saving keeps symlinks (the link stays; its target is updated), file permissions and, on Windows, hidden and system attributes. Read-only files are refused and left unchanged.

Tests edit files saved by real Word and Excel, reopen them, and check all of the above ([tests/roundtrip.rs](tests/roundtrip.rs)). `cargo test -- --ignored` also opens the results in Word and Excel and fails if either one has to repair them.

## Install

```bash
cargo install --path .
```

As an MCP server: `claude mcp add filecrew -- filecrew mcp`. It has two tools, `filecrew_see` and `filecrew_do`.

## Reading

`filecrew see FILE` prints a compact tree, up to 4,000 characters by default (`--budget N`, `--full`). `filecrew see FILE <ref>` zooms in on one ref.

| Ref | Means |
| --- | --- |
| `p3` | 3rd body paragraph. `see FILE p3` also lists its runs with formatting: `"12%"[b]` |
| `t1`, `t1.r2.c3`, `t1.r2.c3.p2` | table, cell, paragraph in a cell |
| `img1` | image: name, alt text, size (read only) |
| `s1`, `Sales` | sheet |
| `s1.B3`, `Sales!B3`, `s1.A1:D20` | cell or range. `see FILE s1.B3` shows the formula, raw value and number format |

Paragraph styles are short: `h1`, `title`, `li`. Sheets print as rows: `A2 North|1200|=SUM(B2:C2)→2500`. Dates and percentages show as Excel formats them (`2025-11-30`, `35.1%`).

## Editing

`filecrew do FILE "op; op; ..."` runs every op in one batch. Quote text with `'...'` or `"..."`. Refs always mean what the last `see` showed, even after an `insert` or `delete` earlier in the same batch. `--dry` previews, and `--out PATH` saves a copy.

**docx**

| Op | Does |
| --- | --- |
| `replace p3 'text'` | new paragraph text, keeping its style and the first run's formatting |
| `set t1.r2.c3 'text'` | new cell text |
| `sub p3 'old' 'new'` | replace inside a paragraph, cell or table, keeping run formatting. `sub * ...` does the whole body |
| `insert [before] p3 'text'` | new paragraph after (or before) p3, with p3's formatting |
| `delete p3` | delete a paragraph or table |
| `style p3 Heading2` | set the paragraph style (`h2` works too) |

**xlsx**

| Op | Does |
| --- | --- |
| `set s1.B3 42` | number. Also `=SUM(B1:B2)`, `'text'`, `41%`, `2025-11-30`, `TRUE` |
| `clear s1.B3` | clear the value, keep the cell's style |

New text goes in as an inline string, so `sharedStrings.xml` isn't touched. When a workbook has formulas, an edit sets Excel to recalculate on open, and overwriting a formula removes `calcChain.xml`, which Excel rebuilds.

## Not supported yet

filecrew refuses most of these with a message rather than risk the file:

- docx: headers, footers, footnotes and comments (kept, but not editable); images (read only); deleting a paragraph that holds a comment anchor or ends a section.
- xlsx: table header cells, cells inside a merged range other than its top-left cell, array formulas, and the cell holding a shared formula (other cells of a filled-down formula are fine); inserting rows or columns.
- Password-protected files, `.doc`/`.xls`, `.docm`/`.xlsm` and templates.
- Hardlinked files: a save writes a new file, so other hard links keep the old content.

## License

MIT
