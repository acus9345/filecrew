---
name: filecrew
description: Read, edit and create Word, Excel, PowerPoint and OpenDocument files (.docx .xlsx .pptx .odt .ods .odp, also .docm .xlsm .pptm), and read and edit PDFs (form fields, page text in place), with the filecrew CLI or its MCP tools, keeping every untouched byte. Use instead of unzipping XML, python-docx, openpyxl, pypdf or LibreOffice scripts whenever a task reads or changes one of these files. Only load this skill for details beyond the see/do loop.
---

# filecrew

`filecrew see FILE` prints a compact tree with refs; `filecrew do FILE "op; op"` edits by ref in one batch and saves atomically. `filecrew new FILE ["op; op"]` creates a blank file and fills it. The MCP tools `filecrew_see`, `filecrew_do` and `filecrew_new` take the same arguments. Run `filecrew see --help` / `filecrew do --help` for flags.

## Core loop (lowest tokens & turns)
- Read once (`filecrew see report.docx`), then batch every edit in one `do`: `filecrew do report.docx "set t1.r2.c3 '41%'; replace p2 'Q3 results (final)'; sub p3 '12%' '14%'"`.
- The reply lists every change, so never `see` again just to verify. Refs mean what the last `see` showed, even after an `insert`/`delete` earlier in the batch.
- `see` is capped at 4,000 characters (`--budget N`, `--full`). Zoom into one ref instead of printing everything: `see FILE t2`, `see FILE s1.A1:D20`, `see FILE sl3`, `see FILE f4`.
- `--dry` previews without saving; `--out PATH` writes a copy. If any op fails, nothing is saved; fix that op and re-run the whole batch.
- A saved reply cut at `… +N more changes (all saved; …)` is already written: do not re-run it.

## Refs
- docx/odt: `p3`, `t1`, `t1.r2.c3`, `t1.r2.c3.p2`, `img1` (read only). `see FILE p3` lists runs with formatting.
- xlsx/ods: `s1` or `Sales`, `s1.B3` or `Sales!B3`, `s1.A1:D20`. `see FILE s1.B3` shows formula, raw value and format. `→2500?` means a cached result from before the last edit.
- pptx/odp: `sl2`, `sl2.sh3`, `sl2.sh5.sh1` (group), `sl2.sh3.p1`, `sl3.sh2.r2.c3`, `sl2.notes`.
- pdf: `f1` or the field name; page text as `pg1`, `pg2`, a line of it as `pg2.l14`.

## Ops
- Text (docx, odt, pptx, odp): `replace REF 'text'`, `set CELL 'text'`, `sub REF 'old' 'new'` (keeps run formatting; `sub * ...` = whole document), `insert [before] REF 'text' [Style]` (docx/odt take a style: `Title`, `h1`), `delete REF`, `style p3 h2` (docx/odt).
- Sheets (xlsx, ods): `set s1.B3 42`, `=SUM(B1:B2)`, `'text'`, `TRUE`, `41%` or `2025-11-30` (only in a cell formatted for it, or below one in the same column); `clear s1.B3`. If `41%` is refused, set `0.41`, or `'41%'` for text.
- PDF forms: `set f1 'text'`, `set f3 on|off`, `set f5 Option`, `clear f1`.
- PDF page text: `sub pg1 'old' 'new'` (or `sub pg1.l4 ...` for one line) changes text in place. `old` must sit in one drawn piece (the error lists the pieces when it doesn't; change them one by one), the new characters must exist in that font (embedded fonts hold only what the page already shows), and nothing is re-flowed: the reply gives the width change. Text can't be added, removed or restyled.

## New files
- `filecrew new report.docx "insert before p1 'Title text' Title; insert before p1 'Summary' h1; replace p1 'Body text.'"`. Refs are frozen within a batch, so build a document by inserting before `p1` in reading order and `replace p1` for the last paragraph.
- A new docx/odt has one empty paragraph `p1`; xlsx/ods one sheet `s1` (`set s1.A1 ...` makes cells as needed); pptx/odp one slide with title `sl1.sh1` and subtitle `sl1.sh2` (slides can't be added).
- `new` never overwrites; it makes `.docx .xlsx .pptx .odt .ods .odp` only.

## Good to know
- `.docm/.xlsm/.pptm` work like their plain formats; macros are kept untouched and never run. `--out` must keep the extension.
- An encrypted PDF that opens without a password is read but not edited; one that needs a password is refused.
- Old CJK PDFs without Unicode maps are read through Adobe's character collections.

## Not supported
`.doc/.xls/.ppt`, templates, password-protected Office files, editing encrypted or signed PDFs, XFA forms, Apple iWork files, new PDFs, adding slides, and adding or removing PDF page text. Say so rather than falling back to a script that rewrites the whole file, unless the person agrees.
