"""Build and run the native WebKit checks in a disposable profile on macOS."""
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
from pathlib import Path
import os
import subprocess
import sys
import tempfile
import threading
import zipfile


def pdf():
    stream = b"BT /F1 18 Tf 30 60 Td (Search Agent fixture) Tj ET"
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>",
               b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
               b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 140] /Contents 4 0 R "
               b"/Resources << /Font << /F1 5 0 R >> >> >>",
               b"<< /Length %d >>\nstream\n%s\nendstream" % (len(stream), stream),
               b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    data = bytearray(b"%PDF-1.4\n")
    offsets = []
    for index, obj in enumerate(objects, 1):
        offsets.append(len(data))
        data.extend(b"%d 0 obj\n%s\nendobj\n" % (index, obj))
    xref = len(data)
    data.extend(b"xref\n0 6\n0000000000 65535 f \n")
    for offset in offsets:
        data.extend(b"%010d 00000 n \n" % offset)
    data.extend(b"trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % xref)
    return bytes(data)


OFFICE = {
    "docx": ("word/document.xml", "wordprocessingml.document",
             '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
             '<w:body><w:p><w:r><w:t>Test</w:t></w:r></w:p></w:body></w:document>'),
    "xlsx": ("xl/workbook.xml", "spreadsheetml.sheet",
             '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" '
             'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
             '<sheets><sheet name="Test" sheetId="1" r:id="rId1"/></sheets></workbook>'),
    "pptx": ("ppt/presentation.xml", "presentationml.presentation",
             '<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">'
             '<p:notesSz cx="6858000" cy="9144000"/></p:presentation>'),
}


def office(ext):
    part, kind, xml = OFFICE[ext]
    mime = "application/vnd.openxmlformats-officedocument."
    types = ('<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
             '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
             '<Default Extension="xml" ContentType="application/xml"/>'
             f'<Override PartName="/{part}" ContentType="{mime}{kind}.main+xml"/>')
    rels = ('<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/')
    buf = BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as archive:
        if ext == "xlsx":
            types += (f'<Override PartName="/xl/worksheets/sheet1.xml" ContentType="{mime}spreadsheetml.worksheet+xml"/>')
            archive.writestr("xl/worksheets/sheet1.xml",
                             '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">'
                             '<sheetData/></worksheet>')
            archive.writestr("xl/_rels/workbook.xml.rels",
                             rels + 'worksheet" Target="worksheets/sheet1.xml"/></Relationships>')
        archive.writestr("[Content_Types].xml", types + "</Types>")
        archive.writestr("_rels/.rels", rels + f'officeDocument" Target="{part}"/></Relationships>')
        archive.writestr(part, xml)
    return buf.getvalue()


PAGE = b"""<!doctype html><meta charset="utf-8"><title>Export test</title>
<p>Print source</p>
<a id="inline" href="/inline">PDF</a>
<a id="menu" href="/menu.pdf">Menu</a>
<a id="redirect" href="/redirect">Redirect</a>
<a id="popup" target="_blank" href="/popup">Popup</a>
<form action="/post" method="post" target="_blank">
<input type=hidden name=field value=once><button id="post">Post</button></form>
<a id="blob">Blob</a>
<a id="fake" href="/fake">Fake PDF</a>
<a id="error" target="_blank" href="/error">Denied</a>
<a id="slow" href="/slow">Slow</a>
<a id="docx" href="/docx">Word</a>
<a id="xlsx" href="/xlsx">Excel</a>
<a id="pptx" href="/pptx">Slides</a>"""


def handler(payloads, stop, calls):
    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def reply(self, data, mime="text/html", code=200, **headers):
            self.send_response(code)
            self.send_header("Content-Type", mime)
            self.send_header("Content-Length", str(len(data)))
            for name, value in headers.items():
                self.send_header(name.replace("_", "-"), value)
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            path = self.path
            if path == "/":
                return self.reply(PAGE, Set_Cookie="qa=fixture; HttpOnly; Path=/; SameSite=Lax")
            if path == "/favicon.ico":
                return self.reply(b"", code=204)
            body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
            referrer = f"http://127.0.0.1:{self.server.server_port}/"
            passed = ("qa=fixture" in self.headers.get("Cookie", "") and self.headers.get("Referer") == referrer
                      and (self.command == "POST" and body == b"field=once" if path == "/post" else self.command == "GET"))
            calls.append((path, passed))
            if not passed or path == "/error":
                return self.reply(b"Access denied", code=403)
            if path == "/redirect":
                return self.reply(b"", code=302, Location="/after")
            if path == "/fake":
                return self.reply(b"<html>Sign in</html>", "application/pdf")
            if path == "/slow":
                self.send_response(200)
                self.send_header("Content-Type", "application/pdf")
                self.send_header("Content-Length", "1000000")
                self.end_headers()
                self.wfile.write(b"%PDF-1.4\n" + b"X" * 65536)
                self.wfile.flush()
                stop.wait(35)
                return
            if path[1:] in OFFICE:
                ext = path[1:]
                return self.reply(payloads[ext], "application/vnd.openxmlformats-officedocument." + OFFICE[ext][1],
                                  Content_Disposition=f'attachment; filename="sample.{ext}"')
            if path not in ("/post", "/menu.pdf", "/inline", "/after", "/reader", "/popup"):
                return self.reply(b"Unknown path", code=404)
            self.reply(payloads["pdf"], "application/pdf", Content_Disposition='inline; filename="paper.pdf"')

        do_POST = do_GET
    return Fixture


def main():
    if sys.platform != "darwin":
        raise SystemExit("This test requires macOS, Xcode and an Aqua session.")
    repo = Path(__file__).resolve().parents[2]
    with tempfile.TemporaryDirectory(prefix="search-agent-files-") as folder:
        root = Path(folder).resolve()
        payloads = {ext: office(ext) for ext in OFFICE}
        payloads["pdf"] = pdf()
        for ext, data in payloads.items():
            (root / f"fixture.{ext}").write_bytes(data)
        binary = root / "download-tests"
        subprocess.run(["xcrun", "swiftc", "-swift-version", "5", "-parse-as-library",
                        repo / "macos/Downloads.swift", repo / "tests/macos/DownloadTests.swift",
                        "-o", binary], check=True, timeout=120)
        stop = threading.Event()
        calls = []
        with ThreadingHTTPServer(("127.0.0.1", 0), handler(payloads, stop, calls)) as site:
            thread = threading.Thread(target=site.serve_forever, daemon=True)
            thread.start()
            try:
                subprocess.run([binary, root, str(site.server_port)], cwd=root, check=True, timeout=120,
                               env={**os.environ, "TMPDIR": str(root.parent) + "/"})
            finally:
                stop.set()
                site.shutdown()
                thread.join()
        expected = Counter("/" + s for s in "inline menu.pdf redirect after popup post reader fake error docx xlsx pptx slow slow".split())
        assert Counter(path for path, _ in calls) == expected, calls
        assert all(ok for _, ok in calls), calls
        assert not list(root.rglob(".sa-*"))
        print("PASS downloads: authenticated original requests, Referer, POST once, redirects, cancellation and cleanup")


if __name__ == "__main__":
    main()
