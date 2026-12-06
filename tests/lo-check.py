"""Loads files in a headless LibreOffice (UNO) and prints what it read.

Run by lo-check.ps1 with LibreOffice's own python:
    python.exe lo-check.py <pipe> <file> [<file> ...]

Each file is opened hidden with RepairPackage=False, so a broken package or
XML part is an error rather than something LibreOffice quietly repairs. A
file that fails to load makes the script exit with 1. Output:

    OK <file> paragraphs=N tables=N
      1 [Title] Annual report
    OK <file> sheets=N
      [Sales] used=A1:F12
        D2 =SUM(B2:C2) = 2550
    OK <file> slides=N
      sl2 hidden=False
        [OutlinerShape] Revenue grew 14% in Q3 <number> / North led
        [notes] Mention the North figure
"""
import importlib
import os
import sys

sys.path.append(os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixtures"))
lo = importlib.import_module("lo-common")


def col_name(c):
    s = ""
    c += 1
    while c > 0:
        s = chr(ord("A") + (c - 1) % 26) + s
        c = (c - 1) // 26
    return s


def check_text(doc, path):
    enum = doc.Text.createEnumeration()
    paras, tables = [], 0
    while enum.hasMoreElements():
        el = enum.nextElement()
        if el.supportsService("com.sun.star.text.TextTable"):
            tables += 1
        elif el.supportsService("com.sun.star.text.Paragraph"):
            paras.append((el.ParaStyleName, el.String))
    print("OK %s paragraphs=%d tables=%d" % (os.path.basename(path), len(paras), tables))
    for i, (style, text) in enumerate(paras, 1):
        print("  %d [%s] %s" % (i, style, text))


def check_sheets(doc, path):
    sheets = doc.Sheets
    print("OK %s sheets=%d" % (os.path.basename(path), sheets.Count))
    for i in range(sheets.Count):
        sh = sheets.getByIndex(i)
        cur = sh.createCursor()
        cur.gotoEndOfUsedArea(False)
        rows, cols = cur.RangeAddress.EndRow + 1, cur.RangeAddress.EndColumn + 1
        print("  [%s] used=A1:%s%d" % (sh.Name, col_name(cols - 1), rows))
        rng = sh.getCellRangeByPosition(0, 0, cols - 1, rows - 1)
        formulas = rng.getFormulaArray()
        for r, row in enumerate(formulas):
            for c, f in enumerate(row):
                if f.startswith("="):
                    cell = sh.getCellByPosition(c, r)
                    print("    %s%d %s = %s" % (col_name(c), r + 1, f, cell.String))


def one_line(s):
    return " / ".join(s.replace(chr(13), "").split(chr(10)))


def slide_shapes(shapes, indent):
    """The text LibreOffice reads from a page's shapes: groups and tables are opened."""
    for i in range(shapes.Count):
        sh = shapes.getByIndex(i)
        kind = sh.ShapeType.rsplit(".", 1)[-1]
        if kind == "GroupShape":
            print("%s[group] %d shapes" % (indent, sh.Count))
            slide_shapes(sh, indent + "  ")
        elif kind == "TableShape":
            model = sh.Model
            for r in range(model.Rows.Count):
                cells = [one_line(model.getCellByPosition(c, r).String) for c in range(model.Columns.Count)]
                print("%s[table] r%d %s" % (indent, r + 1, "|".join(cells)))
        elif kind == "GraphicObjectShape":
            print("%s[%s] %s" % (indent, kind, one_line(sh.Description or sh.Title or "")))
        elif hasattr(sh, "String") and sh.String != "":
            print("%s[%s] %s" % (indent, kind, one_line(sh.String)))


def check_slides(doc, path):
    pages = doc.DrawPages
    print("OK %s slides=%d" % (os.path.basename(path), pages.Count))
    for i in range(pages.Count):
        page = pages.getByIndex(i)
        print("  sl%d hidden=%s" % (i + 1, not page.Visible))
        slide_shapes(page, "    ")
        notes = page.NotesPage
        for k in range(notes.Count):
            sh = notes.getByIndex(k)
            if sh.ShapeType.endswith("NotesShape") and sh.String != "":
                print("    [notes] %s" % one_line(sh.String))


def main():
    pipe, files = sys.argv[1], sys.argv[2:]
    desktop = lo.connect(pipe)
    failed = 0
    for f in files:
        path = os.path.abspath(f)
        try:
            doc = desktop.loadComponentFromURL(
                lo.file_url(path), "_blank", 0,
                (lo.pv("Hidden", True), lo.pv("ReadOnly", True), lo.pv("RepairPackage", False)))
            if doc is None:
                raise RuntimeError("LibreOffice returned no document")
            try:
                if doc.supportsService("com.sun.star.sheet.SpreadsheetDocument"):
                    check_sheets(doc, path)
                elif doc.supportsService("com.sun.star.text.TextDocument"):
                    check_text(doc, path)
                elif doc.supportsService("com.sun.star.presentation.PresentationDocument"):
                    check_slides(doc, path)
                else:
                    raise RuntimeError("opened as something else")
            finally:
                doc.close(True)
        except Exception as e:
            print("FAIL %s %s" % (f, e))
            failed += 1
    sys.exit(1 if failed else 0)


main()
