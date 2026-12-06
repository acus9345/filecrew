"""Shared helpers for the LibreOffice fixture scripts (tests/fixtures/lo-*.py).

make-lo-fixtures.ps1 starts a headless soffice that listens on a named pipe
and runs each script with LibreOffice's own python:

    python.exe lo-<name>.py <pipe> <outdir> <png>

It kills soffice afterwards, so a script only has to connect, build its
documents, store them in <outdir> and close them. <png> is the shared
two-bar picture for fixtures that embed an image.

The file name has a hyphen, so `import lo-common` is a syntax error. Python
puts the script's own folder on sys.path, so this works as is:

    import importlib, os
    lo = importlib.import_module("lo-common")

    pipe, outdir, png = lo.parse_args()
    desktop = lo.connect(pipe)
    doc = desktop.loadComponentFromURL(
        "private:factory/swriter", "_blank", 0, (lo.pv("Hidden", True),))
    ...
    doc.storeToURL(lo.file_url(os.path.join(outdir, "form.odt")),
                   (lo.pv("FilterName", "writer8"),))
    doc.close(True)
"""
import os
import sys
import time

import uno
from com.sun.star.beans import PropertyValue


def pv(name, value):
    """A PropertyValue, the way UNO takes load/store options."""
    p = PropertyValue()
    p.Name = name
    p.Value = value
    return p


def file_url(path):
    """A file:// URL for a local path (relative paths resolve from the cwd)."""
    return uno.systemPathToFileUrl(os.path.abspath(path))


def parse_args(argv=None):
    """(pipe, outdir, png) from the command line, as make-lo-fixtures.ps1 passes them."""
    argv = sys.argv[1:] if argv is None else argv
    if len(argv) != 3:
        sys.exit("usage: lo-<name>.py <pipe> <outdir> <png>")
    return argv[0], argv[1], argv[2]


def connect_context(pipe, timeout=90.0, delay=0.5):
    """Connect to soffice on `pipe` and return its component context.

    soffice takes a few seconds to open the pipe (longer on a fresh profile),
    so connecting is retried until `timeout` seconds have passed. The context's
    ServiceManager makes services that no document makes (a shape collection).
    """
    local = uno.getComponentContext()
    resolver = local.ServiceManager.createInstanceWithContext(
        "com.sun.star.bridge.UnoUrlResolver", local)
    url = "uno:pipe,name=%s;urp;StarOffice.ComponentContext" % pipe
    deadline = time.monotonic() + timeout
    last = None
    while True:
        try:
            return resolver.resolve(url)
        except Exception as e:  # not listening yet
            last = e
        if time.monotonic() >= deadline:
            raise RuntimeError(
                "could not connect to LibreOffice on pipe %r within %ss: %s"
                % (pipe, timeout, last))
        time.sleep(delay)


def connect(pipe, timeout=90.0, delay=0.5):
    """Connect to soffice on `pipe` and return its Desktop (see connect_context)."""
    ctx = connect_context(pipe, timeout, delay)
    return ctx.ServiceManager.createInstanceWithContext(
        "com.sun.star.frame.Desktop", ctx)
