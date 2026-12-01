# Changelog

## Unreleased

### Fixed

- Upgraded quick-xml from 0.38 to 0.42, fixing RUSTSEC-2026-0194 and RUSTSEC-2026-0195. No user-visible change.
- Upgraded zip to 9.0.5 (RUSTSEC-2026-0367, -0368, -0369, -0429, -0545, -0548).
- When several `sub` ops change the same paragraph in one `do`, the reply shows one `~ pN` line with the paragraph's final text. (A `replace` on that paragraph still conflicts with them; run it in its own `do`.)
- A UTF-8 BOM at the start of an XML part no longer shifts every edit by 3 bytes.

### Changed

- Saving in place keeps symlinks (the link stays; its target is updated), file permissions and, on Windows, hidden and system attributes. Read-only files are refused and left unchanged.

## 0.1.0 — 2026-11-30

First release: `see` and `do` for .docx and .xlsx.
