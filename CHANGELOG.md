# Changelog

## 0.3.1 — 2026-12-27

### Fixed

- xlsx, ods: `set s1.B1 =IF(A1="x", 1, 2)` writes that formula. Quotes inside a formula were dropped and the result was stored as text (`=IF(A1=x,1,2)`), and a space ended it. The formula now runs to the end of the op, as written. A formula Excel can't read (unbalanced parentheses, text in single quotes) is refused, since one such cell stops Excel from opening the file.
- xlsx, ods: `s2` in a ref is always the sheet `see` prints as `s2`. When another sheet was named "S2", an edit went to that one. `S2!A1` still means the sheet with that name.
- xlsx: clearing a cell in a row whose cells have no `r` attribute no longer moves the cells after it one column left.
- xlsx: cells of a what-if data table are refused, like those of an array formula; an edit used to replace the whole table with fixed numbers.
- xlsx: text such as `_x0041_` is written escaped (Excel read it as `A`), and `see` shows stored escapes such as `_x000D_` as the characters they stand for.
- xlsx: a part whose name in the ZIP differs in case from its relationship can be saved; the save failed with "specified file not found in archive".
- xlsx `see`: a filled-right formula shows whole-column and whole-row ranges shifted (`SUM(B:B)`), and table column names such as `T[Q1]` unshifted.
- docx, pptx: a batch that deletes every paragraph of a table cell or a text shape is refused. Each delete was checked on its own, and Word and PowerPoint can't open the result.
- docx, pptx, xlsx: comments and CDATA sections inside a text element are read as XML means them, not as visible text.
- A Windows line end inside quotes is one line break in every format.

## 0.3.0 — 2026-12-18

### Added

- `filecrew new FILE ["op; op"]` (MCP tool `filecrew_new`): creates a blank `.docx`, `.xlsx`, `.pptx`, `.odt`, `.ods` or `.odp` and runs ops on it in the same call. It never overwrites a file. The blank files were saved by Word, Excel, PowerPoint and LibreOffice and carry no author, company, dates or machine paths; the creation time is set when the file is made.
- docx, odt: `insert [before] REF 'text' [Style]` takes an optional paragraph style (`Title`, `h1`, `Heading2`).
- Macro-enabled Office files (`.docm`, `.xlsm`, `.pptm`) are read and edited like their plain formats. Macros are copied byte for byte and never read, run or changed. `--out` must keep the file's extension.
- PDF page text can be changed in place: `sub pg1 'old' 'new'`, or `sub pg1.l4 ...` for one line. `old` must be text one drawing operator shows; the new characters must exist in that text's font (for an embedded font, the characters the page already shows in it); nothing is laid out again, and the reply gives the change in width. The page gets one new content stream by incremental update. Text is not added, removed or restyled.
- Encrypted PDFs that open without a password are read (RC4 40 to 128-bit, AES-128, AES-256; revisions 2 to 6). They are not edited. A file that needs a password is refused with a message that says so.
- PDF text in Chinese, Japanese and Korean fonts that have no ToUnicode map is read through Adobe's character collections (CNS1, GB1, Japan1, Korea1, KR) and 22 predefined CMaps (Big5, GBK, Shift-JIS, EUC, UHC and others). The tables are built from Adobe's CMap resources (BSD 3-Clause; see `LICENSE-ADOBE-CMAP`), so the crate's license is now `MIT AND BSD-3-Clause`.

### Changed

- Apple iWork files (`.pages`, `.numbers`, `.key`) are refused as not supported, with the reason (the format is not published). The message used to say they were planned.
- New dependencies: `md-5`, `sha2` and `aes`, for reading encrypted PDFs.
- CI: the macOS job runs on GitHub's Intel runner.

## 0.2.1 — 2026-12-16

- PDF page text in `see`: each page prints as `pg1` with its lines, after the form fields. Zoom with `pg2`, `pg2:pg5` or `pg2.l30:pg5`. Reads ToUnicode maps, standard encodings, `/Differences` glyph names and UCS-2 CMaps; follows form XObjects; joins rotated text into lines. Read only.
- Content streams may use LZW, ASCIIHex, ASCII85 and RunLength filters, and chains of them.
- PDF forms saved by Microsoft Edge can be read and filled. Edge writes some keys twice in one dictionary (`/FT/Btn ... /FT/Btn`); a key repeated with the same value is now accepted, and the extra copy is removed when that key is edited. A key repeated with different values is still refused.
- Hostile-input limits for page text: at most 256 MiB of content streams and font maps are decoded per file, and an unreadable page is skipped instead of hiding every page's text.
- A `filecrew` agent skill ([skills/filecrew/SKILL.md](skills/filecrew/SKILL.md)).

## 0.2.0 — 2026-12-07

### Added

- PDF forms: files whose cross-reference is a stream (PDF 1.5 and later), with fields and objects inside object streams (`/Type /ObjStm`), and hybrid files (`/XRefStm`, as Word writes) can be read and filled. Before, they were refused or, for hybrid files, could only be read. An update to a file whose newest cross-reference section is a stream ends in a cross-reference stream (not compressed, with `/Prev`, `/Size`, `/Root`, `/Info` and `/ID`); an object that was inside an object stream is written out again as a plain object. A hybrid or classic file still gets a classic table. Streams must be unfiltered or FlateDecode with a PNG predictor; other filters are refused, as are encryption and streams that inflate to more than 32 MiB (96 MiB in all).
- `.odp` (OpenDocument presentations): the pptx refs and ops (`sl2`, `sl2.sh3`, `sl3.sh2.r2.c3`, `sl2.notes`; `replace`, `set`, `sub`, `insert`, `delete`). Read from decks saved by LibreOffice Impress and PowerPoint. Only `content.xml` changes. Hidden slides are flagged, a field prints as `‹#›`, and charts, objects, pictures and groups are read only. An empty placeholder (text frame, table cell, LibreOffice's empty notes frame) can be filled. Covered and repeated table cells, text shapes that an animation targets, and paragraphs holding a field are refused as in pptx. Flat `.fodp` and template `.otp` files are refused.
- `.pptx` (PowerPoint): slides, shapes, tables and speaker notes as refs (`sl2.sh3`, `sl3.sh2.r2.c3`, `sl2.notes`). Text edits with `replace`, `set`, `sub`, `insert` and `delete`.
- `.odt` and `.ods` (OpenDocument text and spreadsheets): the docx and xlsx refs and ops. In odt, `style` changes heading levels only. In ods, formula results that an edit can change are recalculated on open.
- PDF forms (`.pdf`): fields are listed as `f1` (or by name) and filled with `set` and `clear`: text, check boxes, radio buttons and choices. The change is an incremental update, so the original bytes are kept as a prefix. Page text is not editable. Encrypted, XFA and signed PDFs are refused. A choice or radio value matches an option's display text or export value: an exact match wins, then the match ignores case and surrounding spaces, and the option's own spelling is stored. An editable combo box stores typed text as typed.
- `docs/perf.md`: how `see` and `do` perform on large files (a 100,000-row xlsx `see` takes about 0.95 s), how it is measured, and how to run the timing tests.

### Changed

- xlsx, ods: a date (`2025-12-05`) or percentage (`41%`) set in a cell with no style of its own (and no row or column style) is accepted when the nearest cell above it in the same column, within the next 20 non-empty rows, is formatted as a date or a percentage, like Excel's "extend list formats". The cell takes that cell's style (`s`, or `table:style-name` in ods; no style is added or edited) and the reply says `· s1.F4 took the date format of s1.F3`. With no such cell above, the value is refused as before. In ods the target must show as General.
- xlsx `see`: in a workbook set to recalculate on open (every workbook after a `do`), formula results are marked `?` (`=SUM(B2:C2)→2500?`) and a line under the header explains that `?` is a result from before the last edit. Before, `see` printed the old cached number as if it were current. The saved bytes are unchanged. ods already drops cached results on edit, so it shows none.
- Files over 1 GiB are refused for every format. Before, only ZIP parts over 1 GiB were refused.
- XML nested more than 256 levels is refused.
- The xlsx reply line reads `· formulas recalculate on open` (was `recalc`), matching ods.
- Saving in place keeps symlinks (the link stays; its target is updated), file permissions and, on Windows, hidden and system attributes. Read-only files are refused and left unchanged.
- **Breaking for scripts:** in xlsx, `set` with `41%` or a date (`2025-11-30`) is refused unless the cell is formatted as a percentage or date (for a new cell, its column or row counts). Before, these were stored silently as plain numbers (`0.41`, `45991`). Set the fraction or date serial, quote the value to store text (`'41%'`), or format the cell first. ods already did this.
- `do` replies are kept within 4,000 characters, like `see`. Change lines (`~`, `+`, `-`) are cut from the end and replaced by one `… +N more changes` line; notes, the closing line and errors are never cut. `--full` on the CLI and `full: true` on MCP lift the cap. A cut saved reply means every edit is already written, so do not re-run the batch.
- Parse errors name the position once: `XML error near byte N: …`.
- Library API: `xml::Node` has a lifetime, since it borrows from the source bytes; `odf::affixes` is removed; `run_do_full` is added (the whole reply, no cap).

### Fixed

- Upgraded quick-xml from 0.38 to 0.42, fixing RUSTSEC-2026-0194 and RUSTSEC-2026-0195. No user-visible change.
- Upgraded zip to 9.0.5 (RUSTSEC-2026-0367, -0368, -0369, -0429, -0545, -0548).
- When several `sub` ops change the same paragraph in one `do`, the reply shows one `~ pN` line with the paragraph's final text. (A `replace` on that paragraph still conflicts with them; run it in its own `do`.)
- A UTF-8 BOM at the start of an XML part no longer shifts every edit by 3 bytes.

## 0.1.0 — 2026-11-30

First release: `see` and `do` for .docx and .xlsx.
