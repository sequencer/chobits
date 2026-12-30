#!/usr/bin/env python3
"""Minimal local development reverse auth proxy for Chobits.

Listens on TCP (default 127.0.0.1:8080):
- Routes `/api` and `/api/*` to the authenticated gateway Unix domain socket
  (`CHOBITS_AUTH_GATEWAY_SOCKET`), stripping client-supplied `x-chobits-*` /
  `x-auth-*` headers and injecting `X-Auth-Issuer` and `X-Auth-Subject`.
- Routes all other paths (Studio SPA static files) to the unauthenticated
  static Unix domain socket (`CHOBITS_STUDIO_STATIC_SOCKET`), stripping
  `x-chobits-*`, `x-auth-*`, and `cookie`.
"""

from __future__ import annotations

import http.client
import http.server
import os
import socket
import sys

HOP_BY_HOP_HEADERS = {
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
}


class UnixHTTPConnection(http.client.HTTPConnection):
    def __init__(self, socket_path: str, timeout: float = 300.0) -> None:
        super().__init__("localhost", timeout=timeout)
        self._socket_path = socket_path

    def connect(self) -> None:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(self.timeout)
        sock.connect(self._socket_path)
        self.sock = sock


def parse_listen(raw: str) -> tuple[str, int]:
    host, port_str = raw.rsplit(":", 1)
    return host.strip("[]") or "127.0.0.1", int(port_str)


class DevAuthProxyHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    proxy_socket: str = ".chobits/run/proxy/http.sock"
    studio_static_socket: str = ".chobits/run/studio/http.sock"
    issuer: str = "https://dev.local"
    subject: str = "dev-user"

    def log_message(self, format: str, *args: object) -> None:
        sys.stderr.write(f"[dev-auth-proxy] {self.address_string()} - {format % args}\n")

    def _read_request_body(self) -> bytes | None:
        te = self.headers.get("Transfer-Encoding", "").lower()
        if "chunked" in te:
            chunks: list[bytes] = []
            while True:
                line = self.rfile.readline()
                if not line:
                    break
                size = int(line.split(b";", 1)[0].strip(), 16)
                if size == 0:
                    while self.rfile.readline() not in (b"\r\n", b"\n", b""):
                        pass
                    break
                chunks.append(self.rfile.read(size))
                self.rfile.read(2)  # trailing CRLF
            return b"".join(chunks)

        raw_len = self.headers.get("Content-Length")
        if raw_len is None:
            return None
        length = int(raw_len)
        return self.rfile.read(length) if length > 0 else b""

    def _forward(self) -> None:
        body = self._read_request_body()
        raw_path = self.path.split("?", 1)[0]
        is_api = raw_path == "/api" or raw_path.startswith("/api/")
        target_socket = self.proxy_socket if is_api else self.studio_static_socket

        out_headers: dict[str, str] = {}
        for k, v in self.headers.items():
            lk = k.lower()
            if lk in HOP_BY_HOP_HEADERS:
                continue
            if lk.startswith("x-chobits-") or lk.startswith("x-auth-"):
                continue
            if not is_api and lk in ("cookie", "authorization"):
                continue
            out_headers[k] = v
        if is_api:
            out_headers["X-Auth-Issuer"] = self.issuer
            out_headers["X-Auth-Subject"] = self.subject
        if body is not None:
            out_headers["Content-Length"] = str(len(body))

        conn = UnixHTTPConnection(target_socket)
        try:
            conn.request(self.command, self.path, body=body, headers=out_headers)
            resp = conn.getresponse()
        except OSError as exc:
            err = f"Upstream socket unavailable ({target_socket}): {exc}\n".encode()
            self.send_response(502)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Content-Length", str(len(err)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(err)
            self.close_connection = True
            return

        try:
            self.send_response(resp.status, resp.reason)
            use_chunked = resp.chunked
            for k, v in resp.getheaders():
                lk = k.lower()
                if lk in HOP_BY_HOP_HEADERS:
                    continue
                self.send_header(k, v)
            if use_chunked:
                self.send_header("Transfer-Encoding", "chunked")
            elif resp.getheader("Content-Length") is None:
                self.send_header("Connection", "close")
                self.close_connection = True
            self.end_headers()

            if self.command == "HEAD":
                return

            while True:
                chunk = resp.read1(8192)
                if not chunk:
                    break
                if use_chunked:
                    self.wfile.write(f"{len(chunk):x}\r\n".encode("ascii"))
                    self.wfile.write(chunk)
                    self.wfile.write(b"\r\n")
                else:
                    self.wfile.write(chunk)
                self.wfile.flush()

            if use_chunked:
                self.wfile.write(b"0\r\n\r\n")
                self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True
        finally:
            conn.close()

    def do_GET(self) -> None:
        self._forward()

    def do_HEAD(self) -> None:
        self._forward()

    def do_POST(self) -> None:
        self._forward()

    def do_PUT(self) -> None:
        self._forward()

    def do_PATCH(self) -> None:
        self._forward()

    def do_DELETE(self) -> None:
        self._forward()

    def do_OPTIONS(self) -> None:
        self._forward()


def main() -> int:
    listen = os.environ.get("CHOBITS_DEV_PROXY_LISTEN", "127.0.0.1:8080")
    host, port = parse_listen(listen)
    DevAuthProxyHandler.proxy_socket = os.environ.get(
        "CHOBITS_AUTH_GATEWAY_SOCKET", ".chobits/run/proxy/http.sock"
    )
    DevAuthProxyHandler.studio_static_socket = os.environ.get(
        "CHOBITS_STUDIO_STATIC_SOCKET", ".chobits/run/studio/http.sock"
    )
    DevAuthProxyHandler.issuer = os.environ.get("CHOBITS_DEV_ISSUER", "https://dev.local")
    DevAuthProxyHandler.subject = os.environ.get("CHOBITS_DEV_SUBJECT", "dev-user")

    server = http.server.ThreadingHTTPServer((host, port), DevAuthProxyHandler)
    sys.stderr.write(
        f"[dev-auth-proxy] http://{host}:{port} -> api=unix://{DevAuthProxyHandler.proxy_socket} "
        f"static=unix://{DevAuthProxyHandler.studio_static_socket} "
        f"(issuer={DevAuthProxyHandler.issuer}, subject={DevAuthProxyHandler.subject})\n"
    )
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
