# Changelog

## Unreleased

### Added

- `.pptx` (PowerPoint): slides, shapes, tables and speaker notes as refs (`sl2.sh3`, `sl3.sh2.r2.c3`, `sl2.notes`). Text edits with `replace`, `set`, `sub`, `insert` and `delete`.
- `.odt` and `.ods` (OpenDocument text and spreadsheets): the docx and xlsx refs and ops. In odt, `style` changes heading levels only. In ods, formula results that an edit can change are recalculated on open.
- PDF forms (`.pdf`): fields are listed as `f1` (or by name) and filled with `set` and `clear`: text, check boxes, radio buttons and choices. The change is an incremental update, so the original bytes are kept as a prefix. Page text is not editable. Encrypted, XFA, signed and compressed-xref PDFs are refused.

### Changed

- Files over 1 GiB are refused for every format. Before, only ZIP parts over 1 GiB were refused.
- XML nested more than 256 levels is refused.
- The xlsx reply line reads `· formulas recalculate on open` (was `recalc`), matching ods.
- Saving in place keeps symlinks (the link stays; its target is updated), file permissions and, on Windows, hidden and system attributes. Read-only files are refused and left unchanged.

### Fixed

- Upgraded quick-xml from 0.38 to 0.42, fixing RUSTSEC-2026-0194 and RUSTSEC-2026-0195. No user-visible change.
- Upgraded zip to 9.0.5 (RUSTSEC-2026-0367, -0368, -0369, -0429, -0545, -0548).
- When several `sub` ops change the same paragraph in one `do`, the reply shows one `~ pN` line with the paragraph's final text. (A `replace` on that paragraph still conflicts with them; run it in its own `do`.)
- A UTF-8 BOM at the start of an XML part no longer shifts every edit by 3 bytes.

## 0.1.0 — 2026-11-30

First release: `see` and `do` for .docx and .xlsx.
