"""Rewrites the blank files without the details Office and LibreOffice add:
author, company, timestamps, thumbnails. `filecrew new` writes fresh document
properties itself (see src/new.rs), so these parts only need to be valid.

    python scrub.py <folder>
"""
import re
import sys
import zipfile
import os

folder = sys.argv[1]

# Office writes the machine's language, fonts, window position and even the
# folder path into a new file. These parts are replaced with neutral ones.
BODY = ('<w:body><w:p/><w:sectPr><w:pgSz w:w="11906" w:h="16838"/>'
        '<w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="708" w:footer="708" w:gutter="0"/>'
        '<w:cols w:space="708"/></w:sectPr></w:body>')
MAIN = "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
XLSX = {
    "xl/workbook.xml": '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
    '<workbook xmlns="%s" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
    '<bookViews><workbookView/></bookViews><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>' % MAIN,
    "xl/worksheets/sheet1.xml": '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
    '<worksheet xmlns="%s"><sheetViews><sheetView tabSelected="1" workbookViewId="0"/></sheetViews>'
    '<sheetFormatPr defaultRowHeight="15"/><sheetData/>'
    '<pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/></worksheet>' % MAIN,
    "xl/styles.xml": '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
    '<styleSheet xmlns="%s"><fonts count="1"><font><sz val="11"/><color theme="1"/><name val="Aptos Narrow"/>'
    '<family val="2"/><scheme val="minor"/></font></fonts>'
    '<fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>'
    '<borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>'
    '<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>'
    '<cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs>'
    '<cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles><dxfs count="0"/>'
    '<tableStyles count="0" defaultTableStyle="TableStyleMedium2" defaultPivotStyle="PivotStyleLight16"/></styleSheet>' % MAIN,
}
FIXED = (1980, 1, 1, 0, 0, 0)


def scrub(name, data):
    if name in ("docProps/core.xml", "docProps/app.xml", "meta.xml"):
        text = data.decode("utf-8")
        for tag in ("dc:creator", "cp:lastModifiedBy", "Company", "Manager", "meta:initial-creator", "dc:date",
                    "meta:creation-date", "dcterms:created", "dcterms:modified", "meta:editing-duration",
                    "meta:editing-cycles", "TotalTime", "cp:revision", "meta:generator"):
            text = re.sub(r"<%s\b[^>]*>[^<]*</%s>" % (tag, tag), "", text)
        text = re.sub(r"<Application>[^<]*</Application>", "<Application>filecrew</Application>", text)
        return text.encode("utf-8")
    if name in XLSX:
        return XLSX[name].encode("utf-8")
    if name.startswith("word/"):
        text = data.decode("utf-8")
        if name == "word/document.xml":
            text = re.sub(r"<w:body>.*</w:body>", BODY, text, flags=re.S)
        text = text.replace("zh-TW", "en-US")
        text = re.sub(r"<w:rsids>.*?</w:rsids>", "", text, flags=re.S)
        text = re.sub(r"<w:(spaceForUL|balanceSingleByteDoubleByteWidth|doNotLeaveBackslashAlone|ulTrailSpace|doNotExpandShiftReturn|adjustLineHeightInTable|useFELayout)/>", "", text)
        text = text.replace('<w:defaultTabStop w:val="480"/>', '<w:defaultTabStop w:val="720"/>')
        text = text.replace('<w:characterSpacingControl w:val="compressPunctuation"/>', '<w:characterSpacingControl w:val="doNotCompress"/>')
        return text.encode("utf-8")
    if name.startswith("ppt/"):
        return data.replace(b"zh-HK", b"en-US")
    if name == "_rels/.rels":
        # The thumbnail is dropped, so its relationship goes too.
        return re.sub(rb'<Relationship [^>]*relationships/metadata/thumbnail"[^>]*/>', b"", data)
    if name == "META-INF/manifest.xml":
        return re.sub(rb'\s*<manifest:file-entry [^>]*Thumbnails/[^>]*/>', b"", data)
    return data


for f in sorted(os.listdir(folder)):
    if not f.startswith("blank."):
        continue
    path = os.path.join(folder, f)
    src = zipfile.ZipFile(path)
    items = [(i, src.read(i.filename)) for i in src.infolist()]
    src.close()
    with zipfile.ZipFile(path, "w") as out:
        for info, data in items:
            if info.filename.lower().startswith(("thumbnails/", "docprops/thumbnail")) or info.is_dir():
                continue
            zi = zipfile.ZipInfo(info.filename, FIXED)
            # ODF: the mimetype entry is first and stored.
            zi.compress_type = zipfile.ZIP_STORED if info.filename == "mimetype" else zipfile.ZIP_DEFLATED
            out.writestr(zi, scrub(info.filename, data), compresslevel=9)
    print(f, os.path.getsize(path))
