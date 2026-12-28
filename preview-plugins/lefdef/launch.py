"""Serve the installed static viewer and only the selected workspace inputs."""
import functools
import json
import os
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import sys


def command(inputs, origin, port):
    os.environ["VIEWER_INPUTS"] = json.dumps(inputs)
    return [sys.executable, "-I", __file__, str(port)]


class Viewer(SimpleHTTPRequestHandler):
    def send_data(self, data, mime):
        self.send_response(200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path in ("/", "/index.html"):
            page = Path("/assets/index.html").read_bytes()
            return self.send_data(page + b'<script src="/__load.js"></script>', "text/html")
        if self.path == "/__load.js":
            return self.send_data(Path("/plugin/load.js").read_bytes(), "text/javascript")
        if self.path == "/__inputs":
            entries = [{"name": f.name, "mtime": str(f.stat().st_mtime_ns)} for f in files]
            return self.send_data(json.dumps(dict(files=entries, watch=inputs["watch"])).encode(), "application/json")
        if self.path.startswith("/__file/"):
            index = self.path.removeprefix("/__file/")
            if not index.isdecimal() or len(index) > 4 or int(index) >= len(files):
                return self.send_error(404)
            with files[int(index)].open("rb") as stream:
                self.send_response(200)
                self.send_header("Content-Type", "application/octet-stream")
                self.end_headers()
                self.copyfile(stream, self.wfile)
            return
        super().do_GET()


if __name__ == "__main__":
    inputs = json.loads(os.environ.pop("VIEWER_INPUTS"))
    files = [Path(path) for path in inputs.get("files", [])]
    handler = functools.partial(Viewer, directory="/assets")
    ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), handler).serve_forever()
