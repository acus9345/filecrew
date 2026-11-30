# Existing round-trip OOXML tools

Checked on 2026-11-30 against each project's docs and README. Quotes are from those pages.

| Tool | Lang | Edits existing files? | What goes wrong for formatting |
| --- | --- | --- | --- |
| rust_xlsxwriter | Rust | No | Write-only: "It cannot be used to modify an existing file." |
| calamine | Rust | No | Read-only. |
| umya-spreadsheet | Rust | Yes | Reads the whole workbook into its own model and writes it back from that model. Drawings and OLE objects are "still might be inconvenient"; no round-trip guarantee. Parts it doesn't model are rebuilt or dropped, and every part is re-serialized. |
| docx-rs | Rust | Reads, but built for writing | `read_docx` parses into the same model the writer uses; the README says support "is not exhaustive". Writing back regenerates `document.xml` from the model, so anything it doesn't model is lost. |
| openpyxl | Python | Yes | "openpyxl does currently not read all possible items in an Excel file so shapes will be lost". VBA is dropped unless `keep_vba`. Charts and images aren't kept on copy. Every sheet is rewritten. |
| python-docx | Python | Yes | Keeps unknown XML, since it edits the lxml tree, but re-serializes every part it loads. `Paragraph.text = …` replaces all runs with one: "All run-level formatting, such as bold or italic, is removed." `Run.text` keeps that run's formatting but drops anything else in it, such as an image. |
| Office-Word-MCP-Server | Python | Yes | Built on python-docx, so it inherits the above. `search_and_replace` doesn't say how it treats text split across runs. The repo has been archived since 2026-03-03. |
| excel-mcp-server | Python | Yes | Built on openpyxl. Its README says shapes, form controls and threaded comments "stay as Excel saved them", which conflicts with openpyxl's own warning, and says signatures "are removed". The mechanism isn't documented. |

## What filecrew does differently

All of the above either can't edit, or load a file into an object model and write it back from the model. That loses whatever the model doesn't cover, and it rewrites bytes the user never asked to change. filecrew never re-serializes: it splices the original bytes of the one element an op targets and copies every other ZIP entry raw. Formatting can't be lost in parts filecrew doesn't touch, because it never reads them.

Text edits keep formatting at run level. `sub p3 'grew 12%' 'grew 14%'` rewrites only the `2`, which sits in a bold run, so the bold survives. With python-docx, `paragraph.text` would make the whole paragraph plain.

## Why Rust

The approach needs a streaming XML reader that reports byte offsets (quick-xml) and a ZIP writer that can copy entries raw (zip's `raw_copy_file`). Both are mature in Rust. Python's lxml offers no byte spans, and its serializer normalizes namespaces and quoting, so python-docx's approach couldn't keep bytes identical. Rust also matches deskcrew, appsnap and sysundo: one static binary, and the same CLI and stdio MCP shape.
