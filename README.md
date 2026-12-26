# filecrew

Lets AI agents read Word, Excel, PowerPoint, OpenDocument and PDF files, edit them by ref (in a PDF: form fields, and page text in place) and create new ones, without breaking the formatting. A CLI and a stdio MCP server.

**Supported: `.docx`, `.xlsx`, `.pptx`, `.odt`, `.ods`, `.odp`, the macro-enabled `.docm`, `.xlsm`, `.pptm`, and `.pdf` (form fields, and page text in place).** Nothing else: a format is added only once it has round-trip tests ([plan](docs/plan.md)). Apple's iWork files (`.pages`, `.numbers`, `.key`) are not supported, because their format is not published and an edit couldn't be checked.

```text
$ filecrew see report.docx
report.docx docx 11 paragraphs, 1 table, 1 image
p1 title "Annual report"
p2 h1 "Q3 results"
p3 "Revenue grew 12% in Q3, led by North."
t1 table 4x3
  r1 Region|Q2|Q3
  r2 North|35%|38%
  r3 South|30%|29%
  r4 East|22%|24%
...
$ filecrew do report.docx "set t1.r2.c3 '41%'; replace p2 'Q3 results (final)'; sub p3 '12%' '14%'"
~ t1.r2.c3 "41%"
~ p2 "Q3 results (final)"
~ p3 "Revenue grew 14% in Q3, led by North."
saved report.docx
```

## What stays intact

- Every part of the file that an edit doesn't touch is copied byte for byte, compressed bytes included: styles, images, charts, comments, macros, and parts filecrew can't read.
- In the part that changes, only the target element's bytes change. The rest of the XML isn't re-serialized. One exception: an `.ods` edit also clears the cached results of formula cells that can depend on it (see below).
- Text edits keep run formatting. `sub p3 '12%' '14%'` rewrites only the changed characters, so a bold number stays bold.
- Saves are atomic: the new file is checked, written to a temp file next to the original, then renamed over it. If any op in a batch fails, nothing is written.
- Saving keeps symlinks (the link stays; its target is updated), file permissions and, on Windows, hidden and system attributes. Read-only files are refused and left unchanged.
- A macro-enabled file (`.docm`, `.xlsm`, `.pptm`) is read and edited like its plain format. Its macros are copied byte for byte: filecrew never reads, runs or changes them.
- PDFs are changed by an incremental update: the new file starts with the original bytes, unchanged, and the edits are appended after them.

Tests edit files saved by real Word, Excel, PowerPoint and LibreOffice (the PDF forms come from LibreOffice only), reopen them, and check all of the above ([tests/roundtrip.rs](tests/roundtrip.rs), [tests/pptx.rs](tests/pptx.rs), [tests/odf.rs](tests/odf.rs), [tests/odp.rs](tests/odp.rs), [tests/pdf.rs](tests/pdf.rs)). `cargo test -- --ignored` also opens the results in Word, Excel and PowerPoint (PowerPoint also opens the .odp results), and fails if one of them has to repair a file; loads the OpenDocument results in LibreOffice; and renders the PDF results with Windows' own PDF reader. Those checks need Office, LibreOffice and Windows installed.

## Install

```bash
cargo install filecrew
```

Needs Rust 1.89 or later. Tested on Windows, Linux and macOS.

As an MCP server: `claude mcp add filecrew -- filecrew mcp`. It has three tools: `filecrew_see`, `filecrew_do` and `filecrew_new`.

## Reading

`filecrew see FILE` prints a compact tree, up to 4,000 characters by default (`--budget N`, `--full`). `filecrew see FILE <ref>` zooms in on one ref.

| Ref | Means |
| --- | --- |
| `p3` | 3rd body paragraph (docx, odt). `see FILE p3` also lists its runs with formatting: `"12%"[b]` |
| `t1`, `t1.r2.c3`, `t1.r2.c3.p2` | table, cell, paragraph in a cell (docx, odt) |
| `img1` | image: name, alt text, size (read only) (docx, odt) |
| `s1`, `Sales` | sheet (xlsx, ods). `s2` is the second sheet; for a sheet named "S2" write `S2!B3` |
| `s1.B3`, `Sales!B3`, `s1.A1:D20` | cell or range (xlsx, ods). `see FILE s1.B3` shows the formula, raw value and number format |
| `sl2` | slide, in presentation order (pptx, odp) |
| `sl2.sh3`, `sl2.sh5.sh1` | shape, or a shape inside a group (pptx, odp) |
| `sl2.sh3.p2`, `sl3.sh2.r2.c3`, `sl3.sh2.r2.c3.p1` | paragraph, table cell, paragraph in a cell (pptx, odp) |
| `sl2.notes`, `sl2.notes.p1` | speaker notes (pptx, odp) |
| `f1`, or the field's name | form field (pdf). `see FILE f1` shows its type, value, options and max length |
| `pg2`, `pg2:pg5`, `pg2.l30:pg5` | page text (pdf): a page, a range of pages, or from line 30 of page 2 on. `sub` takes a page or one line of it (`pg2`, `pg2.l30`) |

Paragraph styles are short: `h1`, `title`, `li`. Sheets print as rows: `A2 North|1200|=SUM(B2:C2)→2500`. Dates and percentages show as Excel formats them (`2025-11-30`, `35.1%`). Shapes print by placeholder type (`title`, `body`), `box` for a text box, `pic "alt text"`, `table 4x3` and `group 2`. PDF fields print one line each: `f4 choice country "Norway" [Norway|Sweden|Denmark]`, then each page's text as `pg1` and its lines indented (see below).

## Editing

`filecrew do FILE "op; op; ..."` runs every op in one batch. Quote text with `'...'` or `"..."`. Refs always mean what the last `see` showed, even after an `insert` or `delete` earlier in the same batch. `--dry` previews, and `--out PATH` saves a copy.

A `do` reply is kept within 4,000 characters, like `see`. Change lines (`~`, `+`, `-`) are cut from the end and replaced by one line: `… +N more changes (--full)` on a dry run, or `… +N more changes (all saved; …)` on a saved run. Notes, the closing line and errors are never cut. A cut saved reply means every edit is already written, so don't re-run the batch. To list the rest, run `--dry --full` on the unedited file before the real run, or save with `--out` and then run `--dry --full` on the original. `--full` (MCP: `full: true`) lifts the cap.

**docx**

| Op | Does |
| --- | --- |
| `replace p3 'text'` | new paragraph text, keeping its style and the first run's formatting |
| `set t1.r2.c3 'text'` | new cell text |
| `sub p3 'old' 'new'` | replace inside a paragraph, cell or table, keeping run formatting. `sub * ...` does the whole body |
| `insert [before] p3 'text' [Style]` | new paragraph after (or before) p3, with p3's formatting, or in the style named (`Title`, `h1`, `Heading2`) |
| `delete p3` | delete a paragraph or table |
| `style p3 Heading2` | set the paragraph style (`h2` works too) |

**xlsx**

| Op | Does |
| --- | --- |
| `set s1.B3 42` | number. Also a formula as you would type it (`=IF(A1="x", 1, 2)`; it runs to the end of the op, with `,` between arguments), `'text'`, `TRUE`, and `41%` or `2025-11-30` in a cell formatted for them (see below) |
| `clear s1.B3` | clear the value, keep the cell's style |
 
New text goes in as an inline string, so `sharedStrings.xml` isn't touched. When a workbook has formulas, an edit sets Excel to recalculate on open, and overwriting a formula removes `calcChain.xml`, which Excel rebuilds. Until it is opened, the formula results `see` shows are the ones cached before the edit, so in a workbook set to recalculate on open each is marked `?` (`=SUM(B2:C2)→2500?`) and a line under the header says `? = result from before the last edit; recalculated when opened`.

In xlsx and ods, `set` with `41%` or a date like `2025-11-30` is refused unless the cell is already formatted as a percentage or a date. A new cell takes the format of its column or row. A time-only format doesn't count as a date format. A cell with no style of its own (and no row or column style) takes the style of the nearest cell above it in the same column, looking through the next 20 non-empty rows up, whose format is a date (for a date) or a percentage (for a percentage), like Excel's "extend list formats". The reply says `· s1.F4 took the date format of s1.F3`. Only the cell's style reference is set; the styles part is never changed. With no such cell above, the value is refused as before. Ways out: set the fraction or date serial (`0.41`, `45991`), quote the value to store it as text (`'41%'`), or format the cell first.

**pptx**

| Op | Does |
| --- | --- |
| `replace sl2.sh2 'text'` | new text for a shape, a paragraph or a cell. One line per paragraph in a shape; a new line inside one paragraph is a line break. Keeps the first paragraph's formatting |
| `set sl3.sh2.r2.c3 'text'` | `set` is the same as `replace`, and the natural word for a table cell |
| `sub sl2.sh2.p1 'old' 'new'` | replace inside a paragraph, shape, slide or notes, keeping run formatting. `sub sl2 ...` covers a slide, `sub sl2.notes ...` its notes, and `sub * ...` every slide (not the notes) |
| `insert [before] sl2.sh2.p1 'text'` | new paragraph after (or before) a paragraph, with its formatting |
| `delete sl2.sh2.p2` | delete a paragraph (not the only one in its text), or a text box or text shape that no animation uses |

Speaker notes are edited with `replace` and `sub` on `sl2.notes`.

**odp**

The same refs and ops as pptx. A slide is a `draw:page`, a shape any `draw:frame`, `draw:custom-shape`, `draw:g` ... on it, a table the `table:table` inside a frame, and the notes the notes frame of the page. Shapes print by `presentation:class` (`title`, `subtitle`, `body`, others as written), `box` for a text box or autoshape, `pic "alt text"`, `table 4x3`, `chart` or `object` (read only) and `group 2`; a hidden slide prints `sl4 hidden`. A bullet prints `li` (`li2` one level in). A slide-number or date field prints as `‹#›` or `‹date›`. Differences from pptx:

- An empty placeholder (an empty text frame, an empty table cell, the empty notes frame LibreOffice keeps on a slide) can be filled with `replace`; it stops being a placeholder. A slide with no notes frame at all has no notes to edit.
- A table cell that is covered by a merge, or that the file stores as a repeated run of cells, is refused: one edit would change every copy.
- A shape is "animated" when an `anim:*` node targets it (`smil:targetElement`), by its `xml:id` or `draw:id`, or the old `presentation:animations` names it; text is animated by paragraph when a node targets a paragraph's `text:id` or `xml:id`.
- Paragraphs with tracked changes are refused until the changes are accepted or rejected in the editor.

**odt**

The same ops and refs as docx; `insert` with a heading style (`h1`) makes a heading. `style` only changes between heading levels (`style p2 h2`): a plain paragraph can't become a heading, and a heading can't become plain text. Paragraphs with tracked changes are refused until the changes are accepted or rejected in the editor.

**ods**

The same ops and refs as xlsx, with these differences:

- `set` on a percentage or date follows the xlsx rule above: `set s1.B3 41%` is refused on a plain cell, but `set s1.B3 '41%'` stores the text. A cell that shows as General (no number format, or a number style with no decimals set) takes the style name of the nearest suitable cell above it, within 20 non-empty rows, with the same `· ... took the date format of ...` note.
- `set` takes one cell at a time. A merged cell is set through its top-left cell.
- An edit drops the cached results of formulas that can depend on it, so the saved file has no stale numbers. The reply says `· formulas recalculate on open`. An opt-in test in [tests/odf.rs](tests/odf.rs) (`cargo test -- --ignored`) checks that LibreOffice recalculates them on open.

**pdf**

| Op | Does |
| --- | --- |
| `set f1 'text'` | fill a text field. Line breaks need a multiline field |
| `set f3 on` / `off` | check box |
| `set f5 pro` | radio button, or a choice: one of the options (`off` clears a radio) |
| `clear f1` | empty a text field, or turn a check box or radio off |
| `sub pg1 'old' 'new'` | change page text in place. `sub pg1.l4 ...` looks in line 4 only |

A value matches an option's display text or export value (for a radio button, its state name). An exact match wins. Failing that, the match ignores ASCII case and surrounding spaces, so `yes` picks `Yes`, and the field stores the option's own spelling. If a choice fits two or more options that differ only by case, the set is refused: use the exact spelling. An editable combo box stores typed text as typed.

The value and the on/off state change, and the field's appearance is rebuilt from the field's own font when the text can be drawn with it. Otherwise the stored appearance is dropped and the file asks the viewer to redraw the fields. Page text is not editable: `replace`, `sub`, `insert`, `delete` and `style` on a PDF are refused.

**PDF page text.** `see` prints the fields, then each page as `pg1` with its lines indented, in the order the page draws them; when the budget runs out the hint names the next line to read (`see FILE pg3.l12:pg9`). Lines are rebuilt from where each glyph lands, so rotated text joins up too. Text comes from each font's ToUnicode map, its encoding and glyph names, or a UCS-2 CMap. A Chinese, Japanese or Korean font with none of these is read through Adobe's character collections and the predefined CMaps (Big5, GBK, Shift-JIS, EUC, UHC and others). A glyph with no text from any of these is left out and counted (`pg2 (14 characters without a Unicode map left out)`). A page with no text, such as a scan without an OCR layer, prints `pg3 no text`. Content streams may use FlateDecode, LZW, ASCIIHex, ASCII85 and RunLength filters; a page whose content can't be decoded prints `pg4 text not read: ...` and the rest still read.

**Changing PDF page text.** A PDF holds no paragraphs, only instructions that draw strings at fixed places, so `sub` changes text where it stands and lays nothing out again:

- `old` must be text that one drawing instruction shows. Most files draw whole words or lines at once. When a line is drawn in several pieces, the error lists them (`"Year 2025" is on pg1 line 3, but the file draws that line as 2 pieces ("Year", " 2025")`), and each piece can be changed by itself.
- The new characters must exist in that text's font. An embedded font usually holds only the characters the document uses, so `sub` allows the ones the page already shows in that font and refuses others by name. A font that is not embedded (Helvetica, Times and the like) takes any character of its encoding.
- Text after the change in the same piece moves along; nothing else on the page does. The reply gives the change in width (`~ pg1.l5 "12%" -> "140%" (6.7 pt wider)`), and longer text can run into what follows it.
- Text is not added, removed, moved or restyled, and text inside artwork that a page places (a form XObject) is not changed.

**Encrypted PDFs.** A file that is encrypted but opens without a password (the owner has only restricted printing or copying) is read: RC4, AES-128 and AES-256. `see` says so on its second line. It is not edited. A file that needs a password to open is refused.

## New files

`filecrew new FILE` creates a blank `.docx`, `.xlsx`, `.pptx`, `.odt`, `.ods` or `.odp` and prints its tree. `filecrew new FILE "op; op"` fills it in the same call. It never overwrites a file.

```text
$ filecrew new notes.docx "insert before p1 'Trip notes' Title; insert before p1 'Day one' h1; replace p1 'Arrived at noon.'"
+ p1 "Trip notes"
+ p2 "Day one"
~ p1 "Arrived at noon."
· refs after p1 shifted
created notes.docx
$ filecrew see notes.docx
notes.docx docx 3 paragraphs, 0 tables, 0 images
p1 title "Trip notes"
p2 h1 "Day one"
p3 "Arrived at noon."
```

Refs are fixed for the whole batch, so a document is built by inserting before `p1` in reading order and replacing `p1` last.

A new document has one empty paragraph (`p1`), a new workbook one sheet (`s1`), and a new deck one slide with an empty title (`sl1.sh1`) and subtitle (`sl1.sh2`). The blank files were saved by Word, Excel, PowerPoint and LibreOffice, so they carry those apps' own default styles; the author, company and dates were removed, and the creation time is set when the file is made. Rows and columns come into being as cells are set. Slides can't be added yet, so a new deck has one.

## Performance

On a 100,000-row xlsx, `see` takes about 0.95 s and 500 `set`s about 0.83 s. On ods, `see` takes about 1.06 s and 500 `set`s about 1.14 s. The docx, odt, pptx and PDF cases each take under 120 ms, and time grows linearly with file size. The numbers are from one machine; how they are measured, and how to run the timing tests, is in [docs/perf.md](docs/perf.md).

## Not supported yet

filecrew refuses most of these with a message rather than risk the file:

- docx: headers, footers, footnotes and comments (kept, but not editable); images (read only); deleting a paragraph that holds a comment anchor or ends a section.
- xlsx: table header cells, cells inside a merged range other than its top-left cell, array formulas and data tables, and the cell holding a shared formula (other cells of a filled-down formula are fine); inserting rows or columns.
- odt: headers, footers, notes and comments (kept, but not editable); images (read only); deleting a paragraph that holds a note or an annotation anchor; table cells that are repeated in the file (one edit would change every copy).
- ods: merged cells other than their top-left cell, matrix formulas, and whole-column or whole-row references.
- odp: the same as pptx (slides can't be added, deleted, reordered or duplicated; masters and layouts, pictures, charts, objects and groups themselves are read only; a text shape that an animation targets isn't deleted; a paragraph holding a field isn't replaced; `style`), plus covered and repeated table cells, and `.fodp` (flat) and `.otp` (template) files.
- pptx: adding, deleting, reordering or duplicating slides; masters and layouts; pictures, charts, SmartArt, embedded objects and groups themselves (read only; a group's shapes are editable); deleting an animated shape; replacing a paragraph that holds a slide-number field (use `sub` around the field); `style`.
- pdf: adding, removing, moving or restyling page text (`sub` changes it in place, within the limits above); reading text in fonts with no Unicode map, known encoding or CJK character collection; editing encrypted files, and reading ones that need a password; streams with a filter other than FlateDecode in the cross-reference or object streams (xref streams and object streams are otherwise read and updated); signed or certified files; XFA forms; read-only fields; push buttons, signature, password, file-select, comb and rich text fields; values longer than the field's maximum length.
- Password-protected Office files, `.doc`/`.xls`/`.ppt`, templates (`.dotx`, `.xltx`, `.potx`), slideshows (`.ppsx`), Apple iWork files. Editing or adding macros (they are kept as they are).
- Creating a PDF or a macro-enabled file.
- Hardlinked files: a save writes a new file, so other hard links keep the old content.

## License

MIT. The CJK tables in `src/pdf/cjk.bin` are built from Adobe's CMap resources, which are under the BSD 3-Clause license ([LICENSE-ADOBE-CMAP](LICENSE-ADOBE-CMAP)).
