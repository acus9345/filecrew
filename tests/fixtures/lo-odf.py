"""Builds the OpenDocument fixtures natively in LibreOffice.

Run by make-lo-fixtures.ps1 (`-Only odf`) as
    python.exe lo-odf.py <pipe> <outdir> <png>
and writes report.odt and book.ods to <outdir>. The documents mirror
report.docx and book.xlsx (same text, same table, same sheet data) so the
tests can read them side by side.

report.odt: Title, Heading 1, a paragraph with bold "12%" and italic "North"
(with a comment on "North"), a hyperlink, a bulleted list, a paragraph with
runs of spaces, a 4x3 table, a picture with a title, Heading 2, a footnote,
and a page header and footer.

book.ods: Sales (the xlsx data, SUM and share formulas, percent and date
formats, merged A8:C8, a cell comment, a named range, a chart, and rows that
LibreOffice stores as repeated cells and rows), Data (a database range) and
a hidden sheet.
"""
import importlib
import os

import uno
from com.sun.star.awt import Rectangle
from com.sun.star.lang import Locale
from com.sun.star.table import CellAddress
from com.sun.star.text.TextContentAnchorType import AS_CHARACTER

lo = importlib.import_module("lo-common")

PARAGRAPH_BREAK = 0
BOLD = 150.0
ITALIC = uno.Enum("com.sun.star.awt.FontSlant", "ITALIC")

TABLE = [
    ["Region", "Q2", "Q3"],
    ["North", "35%", "38%"],
    ["South", "30%", "29%"],
    ["East", "22%", "24%"],
]


def load(desktop, factory):
    return desktop.loadComponentFromURL(
        "private:factory/" + factory, "_blank", 0, (lo.pv("Hidden", True),))


def store(doc, outdir, name, filt):
    path = os.path.join(outdir, name)
    if os.path.exists(path):
        os.remove(path)
    doc.storeToURL(lo.file_url(path), (lo.pv("FilterName", filt),))
    doc.close(True)
    print("wrote", path)


def build_odt(desktop, outdir, png):
    doc = load(desktop, "swriter")
    text = doc.Text
    cur = text.createTextCursor()

    def run(s, bold=False, italic=False, url=None):
        """Insert s at the end of the paragraph with the given character look."""
        text.insertString(cur, s, False)
        cur.goLeft(len(s), True)
        for prop in ("CharWeight", "CharPosture", "HyperLinkURL", "HyperLinkName", "HyperLinkTarget"):
            cur.setPropertyToDefault(prop)
        if bold:
            cur.CharWeight = BOLD
        if italic:
            cur.CharPosture = ITALIC
        if url:
            cur.HyperLinkURL = url
        cur.gotoEnd(False)

    def para(style, *runs, first=False, bullet=False):
        if not first:
            text.insertControlCharacter(cur, PARAGRAPH_BREAK, False)
        cur.ParaStyleName = style
        cur.NumberingStyleName = "List 1" if bullet else ""
        for r in runs:
            if isinstance(r, str):
                run(r)
            else:
                run(r[0], **r[1])

    para("Title", "Annual report", first=True)
    para("Heading 1", "Q3 results")
    para("Standard", "Revenue grew ", ("12%", {"bold": True}), " in Q3, led by ", ("North", {"italic": True}), ".")
    para("Standard", "See the ", ("full report", {"url": "https://example.com/report"}), " for details.")
    para("List 1", "First point", bullet=True)
    para("List 1", "Second point", bullet=True)
    para("Standard", "Note with   spaces")
    para("Standard", "Regional numbers:")

    # A table goes in front of the empty paragraph made by the next break.
    text.insertControlCharacter(cur, PARAGRAPH_BREAK, False)
    cur.ParaStyleName = "Standard"
    cur.NumberingStyleName = ""
    table = doc.createInstance("com.sun.star.text.TextTable")
    table.initialize(4, 3)
    text.insertTextContent(cur, table, False)
    for r, row in enumerate(TABLE):
        for c, val in enumerate(row):
            table.getCellByName("%s%d" % ("ABC"[c], r + 1)).String = val
    cur.gotoEnd(False)

    run("Chart below.")
    pic = doc.createInstance("com.sun.star.text.GraphicObject")
    pic.GraphicURL = lo.file_url(png)
    pic.AnchorType = AS_CHARACTER
    pic.Width = 3175
    pic.Height = 1587
    pic.Name = "Chart"
    pic.Title = "Bar chart of Q3"
    text.insertTextContent(cur, pic, False)
    cur.gotoEnd(False)

    para("Heading 2", "Outlook")
    para("Standard", "We expect steady growth next year.")
    note = doc.createInstance("com.sun.star.text.Footnote")
    text.insertTextContent(cur, note, False)
    note.setString("Based on current orders.")

    # A comment on "North" in the third paragraph.
    sd = doc.createSearchDescriptor()
    sd.setSearchString("North")
    found = doc.findFirst(sd)
    ann = doc.createInstance("com.sun.star.text.textfield.Annotation")
    ann.Author = "Reviewer"
    ann.Content = "Check the North figure"
    text.insertTextContent(found, ann, True)

    page = doc.StyleFamilies.getByName("PageStyles").getByName(text.createTextCursor().PageStyleName)
    page.HeaderIsOn = True
    page.HeaderText.String = "Acme Corp - confidential"
    page.FooterIsOn = True
    page.FooterText.String = "Page footer text"

    store(doc, outdir, "report.odt", "writer8")


def number_format(doc, code):
    formats = doc.NumberFormats
    loc = Locale()
    key = formats.queryKey(code, loc, False)
    return key if key != -1 else formats.addNew(code, loc)


def build_ods(desktop, outdir):
    doc = load(desktop, "scalc")
    sheets = doc.Sheets
    sheets.insertNewByName("Data", 1)
    sheets.insertNewByName("Hidden", 2)
    sales = sheets.getByIndex(0)
    sales.Name = "Sales"

    def put(sheet, addr, v):
        c = sheet.getCellRangeByName(addr)
        if isinstance(v, str) and v.startswith("="):
            c.setFormula(v)
        elif isinstance(v, str):
            c.setString(v)
        else:
            c.setValue(v)

    rows = [["Region", "Q1", "Q2"], ["North", 1200, 1300], ["South", 900, 950], ["East", 700, 820], ["West", 640, 610]]
    for r, row in enumerate(rows):
        for c, v in enumerate(row):
            put(sales, "%s%d" % ("ABC"[c], r + 1), v)
    put(sales, "D1", "Total")
    put(sales, "E1", "Share")
    put(sales, "F1", "Updated")
    for r in range(2, 6):
        put(sales, "D%d" % r, "=SUM(B%d:C%d)" % (r, r))
        put(sales, "E%d" % r, "=D%d/SUM($D$2:$D$5)" % r)
    put(sales, "F2", "=DATE(2025;11;30)")
    put(sales, "F3", 45992)
    sales.getCellRangeByName("E2:E5").NumberFormat = number_format(doc, "0.0%")
    sales.getCellRangeByName("F2:F3").NumberFormat = number_format(doc, "YYYY-MM-DD")
    sales.getCellRangeByName("A1:F1").CharWeight = BOLD

    put(sales, "A8", "Figures are unaudited")
    sales.getCellRangeByName("A8:C8").merge(True)

    # Identical neighbours: LibreOffice stores these as repeated cells and rows.
    put(sales, "A10", "Flat")
    for col in "BCDE":
        put(sales, col + "10", 5)
    for r in (11, 12):
        put(sales, "A%d" % r, "Spare")
        put(sales, "B%d" % r, 0)

    sales.Annotations.insertNew(CellAddress(0, 1, 1), "From the CRM export")
    doc.NamedRanges.addNewByName("Totals", "$Sales.$D$2:$D$5", CellAddress(0, 0, 0), 0)
    area = sales.getCellRangeByName("A1:C5").RangeAddress
    sales.Charts.addNewByName("Chart1", Rectangle(9000, 500, 8000, 5000), (area,), True, True)

    data = sheets.getByName("Data")
    for r, row in enumerate([["Item", "Qty", "Price"], ["Bolt", 10, 0.25], ["Nut", 25, 0.1], ["Washer", 40, 0.05]]):
        for c, v in enumerate(row):
            put(data, "%s%d" % ("ABC"[c], r + 1), v)
    put(data, "E1", "Note with   spaces")
    doc.DatabaseRanges.addNewByName("Parts", data.getCellRangeByName("A1:C4").RangeAddress)

    hidden = sheets.getByName("Hidden")
    put(hidden, "A1", "secret")
    hidden.IsVisible = False

    store(doc, outdir, "book.ods", "calc8")


def main():
    pipe, outdir, png = lo.parse_args()
    desktop = lo.connect(pipe)
    build_odt(desktop, outdir, png)
    build_ods(desktop, outdir)


main()
