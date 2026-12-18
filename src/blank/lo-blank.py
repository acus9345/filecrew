"""Builds blank.odt, blank.ods and blank.odp in LibreOffice for `filecrew new`.

Run by make-blank.ps1 through tests/fixtures/make-lo-fixtures.ps1:
    python.exe lo-blank.py <pipe> <outdir> <png>
"""
import importlib
import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "tests", "fixtures"))
lo = importlib.import_module("lo-common")

pipe, outdir, _png = lo.parse_args()
desktop = lo.connect(pipe)


def make(factory, flt, name, setup=None):
    doc = desktop.loadComponentFromURL("private:factory/" + factory, "_blank", 0, (lo.pv("Hidden", True),))
    if setup:
        setup(doc)
    doc.storeToURL(lo.file_url(os.path.join(outdir, name)), (lo.pv("FilterName", flt),))
    doc.close(True)


def heading_styles(doc):
    # LibreOffice only writes a built-in style that is in use or was touched,
    # so touch the ones a new document is likely to want.
    styles = doc.StyleFamilies.getByName("ParagraphStyles")
    for name in ("Title", "Subtitle", "Heading 1", "Heading 2", "Heading 3"):
        st = styles.getByName(name)
        st.ParaKeepTogether = st.ParaKeepTogether


def one_sheet(doc):
    sheets = doc.Sheets
    sheets.getByIndex(0).Name = "Sheet1"
    while sheets.Count > 1:
        sheets.removeByName(sheets.getByIndex(sheets.Count - 1).Name)


def title_slide(doc):
    doc.DrawPages.getByIndex(0).Layout = 0  # title and subtitle


make("swriter", "writer8", "blank.odt", heading_styles)
make("scalc", "calc8", "blank.ods", one_sheet)
make("simpress", "impress8", "blank.odp", title_slide)
