"""PDF form fixtures, built by LibreOffice (run by make-lo-fixtures.ps1).

    python.exe lo-pdf.py <pipe> <outdir> <png>

Builds a one-page Writer document with form controls and exports it as a
PDF with AcroForm fields:

  form.pdf         six fields: text "name" (Ada, max 20 chars), multiline
                   text "notes", check box "agree" (off), drop-down "country"
                   (Norway), radio group "plan" (basic | pro) and a
                   read-only text "id" (A-1)
  form-locked.pdf  the same file, encrypted with a document-open password

The password below is a test value for that one fixture. It is not used
anywhere else.
"""
import importlib
import os

import uno
from com.sun.star.awt import Size
from com.sun.star.text.TextContentAnchorType import AS_CHARACTER

lo = importlib.import_module("lo-common")

LOCKED_PASSWORD = "filecrew-fixture-only"


def build(doc):
    """Fill the Writer document: a label and one control per paragraph."""
    text = doc.Text
    cur = text.createTextCursor()
    forms = doc.DrawPage.Forms
    form = doc.createInstance("com.sun.star.form.component.Form")
    form.Name = "Form"
    forms.insertByName("Form", form)

    def row(label, model, width=6000, height=800):
        """`label` then a control (`model`) as a character in the same paragraph."""
        text.insertString(cur, label, False)
        form.insertByIndex(form.Count, model)
        shape = doc.createInstance("com.sun.star.drawing.ControlShape")
        shape.Size = Size(width, height)
        shape.Control = model
        shape.AnchorType = AS_CHARACTER
        text.insertTextContent(cur, shape, False)
        text.insertControlCharacter(cur, uno.getConstantByName("com.sun.star.text.ControlCharacter.PARAGRAPH_BREAK"), False)

    def new(kind, name):
        m = doc.createInstance("com.sun.star.form.component." + kind)
        m.Name = name
        return m

    f = new("TextField", "name")
    f.Text = "Ada"
    f.MaxTextLen = 20
    row("Name: ", f)

    f = new("TextField", "notes")
    f.MultiLine = True
    row("Notes: ", f, 6000, 2000)

    f = new("CheckBox", "agree")
    f.Label = "I agree"
    f.State = 0
    row("Terms: ", f, 3000)

    f = new("ListBox", "country")
    f.Dropdown = True
    f.StringItemList = ("Norway", "Sweden", "Denmark")
    f.SelectedItems = (0,)
    row("Country: ", f)

    for value, on in (("basic", 1), ("pro", 0)):
        # LibreOffice names the PDF field after the first button's Name, and
        # groups the buttons by GroupName, so both get the field's name.
        f = new("RadioButton", "plan")
        f.GroupName = "plan"
        f.RefValue = value
        f.Label = value
        f.State = on
        row("Plan: ", f, 3000)

    f = new("TextField", "id")
    f.Text = "A-1"
    f.ReadOnly = True
    row("Id: ", f)


def export(doc, path, **filter_data):
    data = [lo.pv("ExportFormFields", True)] + [lo.pv(k, v) for k, v in filter_data.items()]
    doc.storeToURL(
        lo.file_url(path),
        (
            lo.pv("FilterName", "writer_pdf_Export"),
            lo.pv("FilterData", uno.Any("[]com.sun.star.beans.PropertyValue", tuple(data))),
        ),
    )


def main():
    pipe, outdir, _png = lo.parse_args()
    desktop = lo.connect(pipe)
    doc = desktop.loadComponentFromURL("private:factory/swriter", "_blank", 0, (lo.pv("Hidden", True),))
    try:
        build(doc)
        export(doc, os.path.join(outdir, "form.pdf"))
        export(doc, os.path.join(outdir, "form-locked.pdf"), EncryptFile=True, DocumentOpenPassword=LOCKED_PASSWORD)
    finally:
        doc.close(True)


main()
