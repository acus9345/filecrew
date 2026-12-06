"""Builds the OpenDocument presentation fixture natively in LibreOffice.

Run by make-lo-fixtures.ps1 (`-Only odp`) as
    python.exe lo-odp.py <pipe> <outdir> <png>
and writes deck.odp to <outdir>. The deck mirrors deck.pptx (same text, same
table, same shapes) so the tests can read them side by side.

Slide 1: title and subtitle. Slide 2: title and a bulleted body whose first
paragraph holds a bold "12%" and a page-number field and whose second is one
level in, a fade-in animation on the body, and speaker notes. Slide 3: title,
a 4x3 table, a picture with alt text, a text box and a group of two shapes.
Slide 4: a hidden slide.
"""
import importlib
import os

import uno
from com.sun.star.awt import Point, Size
from com.sun.star.beans import NamedValue

lo = importlib.import_module("lo-common")

BOLD = 150.0
PARAGRAPH_BREAK = 0
LAYOUT_TITLE, LAYOUT_CONTENT, LAYOUT_TITLE_ONLY = 0, 1, 19

CTX = None
# EffectNodeType, EffectPresetClass and AnimationFill values (com.sun.star.presentation / animations).
ON_CLICK, MAIN_SEQUENCE = 1, 4
ENTRANCE = 1
FILL_HOLD = 3

TABLE = [
    ["Region", "Q2", "Q3"],
    ["North", "35%", "38%"],
    ["South", "30%", "29%"],
    ["East", "22%", "24%"],
]


def service(name):
    """A service made by the running LibreOffice (a shape collection can't come from the document)."""
    return CTX.ServiceManager.createInstanceWithContext(name, CTX)


def add_fade_in(page, shape):
    """A click-triggered fade-in of `shape` on its page (the main sequence of its animation tree)."""
    root = page.AnimationNode
    seq = service("com.sun.star.animations.SequenceTimeContainer")
    seq.UserData = (NamedValue("node-type", MAIN_SEQUENCE),)
    root.appendChild(seq)
    outer = service("com.sun.star.animations.ParallelTimeContainer")
    mid = service("com.sun.star.animations.ParallelTimeContainer")
    effect = service("com.sun.star.animations.ParallelTimeContainer")
    effect.Begin = 0.0
    effect.Fill = FILL_HOLD
    effect.UserData = (
        NamedValue("node-type", ON_CLICK),
        NamedValue("preset-class", ENTRANCE),
        NamedValue("preset-id", "ooo-entrance-fade-in"),
    )
    show = service("com.sun.star.animations.AnimateSet")
    show.Target = shape
    show.AttributeName = "visibility"
    show.To = "visible"
    show.Duration = 0.001
    effect.appendChild(show)
    mid.appendChild(effect)
    outer.appendChild(mid)
    seq.appendChild(outer)


def load(desktop):
    return desktop.loadComponentFromURL(
        "private:factory/simpress", "_blank", 0, (lo.pv("Hidden", True),))


def placeholders(page):
    """The page's shapes by the kind of placeholder they are."""
    out = {}
    for i in range(page.Count):
        s = page.getByIndex(i)
        out.setdefault(s.ShapeType.rsplit(".", 1)[-1], []).append(s)
    return out


def shape(doc, page, kind, x, y, w, h):
    s = doc.createInstance("com.sun.star.drawing." + kind)
    s.setPosition(Point(x, y))
    s.setSize(Size(w, h))
    page.add(s)
    return s


def build(desktop, outdir, png):
    doc = load(desktop)
    pages = doc.DrawPages
    while pages.Count < 4:
        pages.insertNewByIndex(pages.Count)

    # ---- slide 1: title and subtitle ----
    p1 = pages.getByIndex(0)
    p1.Layout = LAYOUT_TITLE
    ph = placeholders(p1)
    ph["TitleTextShape"][0].String = "Q3 review"
    ph["SubtitleShape"][0].String = "Acme Corp"

    # ---- slide 2: results, a field, an animation and notes ----
    p2 = pages.getByIndex(1)
    p2.Layout = LAYOUT_CONTENT
    ph = placeholders(p2)
    ph["TitleTextShape"][0].String = "Results"
    body = ph["OutlinerShape"][0]
    text = body.Text
    cur = text.createTextCursor()
    text.insertString(cur, "Revenue grew 12% in Q3 ", False)
    field = doc.createInstance("com.sun.star.text.TextField.PageNumber")
    text.insertTextContent(cur, field, False)
    text.insertControlCharacter(cur, PARAGRAPH_BREAK, False)
    text.insertString(cur, "North led", False)
    # "12%" bold: select it from the start of the text.
    cur.gotoStart(False)
    cur.goRight(len("Revenue grew "), False)
    cur.goRight(len("12%"), True)
    cur.CharWeight = BOLD
    # The second paragraph is one level in.
    paras = text.createEnumeration()
    paras.nextElement()
    paras.nextElement().NumberingLevel = 1
    add_fade_in(p2, body)
    notes = p2.NotesPage
    for i in range(notes.Count):
        if notes.getByIndex(i).ShapeType.endswith("NotesShape"):
            notes.getByIndex(i).String = "Mention the North figure"

    # ---- slide 3: table, picture, text box, group ----
    p3 = pages.getByIndex(2)
    p3.Layout = LAYOUT_TITLE_ONLY
    placeholders(p3)["TitleTextShape"][0].String = "Regional numbers"
    tbl = doc.createInstance("com.sun.star.drawing.TableShape")
    tbl.setPosition(Point(1000, 4000))
    tbl.setSize(Size(12000, 4000))
    p3.add(tbl)
    model = tbl.Model
    model.Columns.insertByIndex(1, 2)
    model.Rows.insertByIndex(1, 3)
    for r, row in enumerate(TABLE):
        for c, val in enumerate(row):
            model.getCellByPosition(c, r).String = val
    pic = shape(doc, p3, "GraphicObjectShape", 14000, 4000, 3175, 1587)
    pic.GraphicURL = lo.file_url(png)
    pic.Name = "Picture 4"
    pic.Description = "Bar chart of Q3"
    box = shape(doc, p3, "TextShape", 1000, 9000, 8000, 800)
    box.String = "Figures are unaudited"
    g1 = shape(doc, p3, "RectangleShape", 1000, 11000, 3400, 1100)
    g1.String = "Legend"
    g2 = shape(doc, p3, "EllipseShape", 5000, 11000, 1100, 1100)
    coll = service("com.sun.star.drawing.ShapeCollection")
    coll.add(g1)
    coll.add(g2)
    p3.group(coll)

    # ---- slide 4: hidden ----
    p4 = pages.getByIndex(3)
    p4.Layout = LAYOUT_TITLE_ONLY
    placeholders(p4)["TitleTextShape"][0].String = "Backup"
    p4.Visible = False

    path = os.path.join(outdir, "deck.odp")
    if os.path.exists(path):
        os.remove(path)
    doc.storeToURL(lo.file_url(path), (lo.pv("FilterName", "impress8"),))
    doc.close(True)
    print("wrote", path)


def main():
    global CTX
    pipe, outdir, png = lo.parse_args()
    CTX = lo.connect_context(pipe)
    desktop = CTX.ServiceManager.createInstanceWithContext("com.sun.star.frame.Desktop", CTX)
    build(desktop, outdir, png)


main()
