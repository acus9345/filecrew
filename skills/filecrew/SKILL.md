---
name: filecrew
description: Read and edit Word, Excel, PowerPoint, OpenDocument (.docx .xlsx .pptx .odt .ods .odp) and PDF forms with the filecrew CLI or its MCP tools, keeping every untouched byte. Use instead of unzipping XML, python-docx, openpyxl, pypdf or LibreOffice scripts whenever a task reads or changes one of these files. Only load this skill for details beyond the see/do loop.
---

# filecrew

`filecrew see FILE` prints a compact tree with refs; `filecrew do FILE "op; op"` edits by ref in one batch and saves atomically. The MCP tools `filecrew_see` and `filecrew_do` take the same arguments. Run `filecrew see --help` / `filecrew do --help` for flags.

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
- pdf: `f1` or the field name. PDFs also list page text as `pg1`, `pg2` (read only).

## Ops
- Text (docx, odt, pptx, odp): `replace REF 'text'`, `set CELL 'text'`, `sub REF 'old' 'new'` (keeps run formatting; `sub * ...` = whole document), `insert [before] REF 'text'`, `delete REF`, `style p3 h2` (docx/odt).
- Sheets (xlsx, ods): `set s1.B3 42`, `=SUM(B1:B2)`, `'text'`, `TRUE`, `41%` or `2025-11-30` (only in a cell formatted for it, or below one in the same column); `clear s1.B3`. If `41%` is refused, set `0.41`, or `'41%'` for text.
- PDF forms: `set f1 'text'`, `set f3 on|off`, `set f5 Option`, `clear f1`. Page text is not editable.

## Not supported
`.doc/.xls/.ppt`, macro files (`.docm` …), templates, encrypted or signed files, XFA forms, iWork files, and creating new files. Say so rather than falling back to a script that rewrites the whole file, unless the person agrees.
