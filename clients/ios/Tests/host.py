"""Disposable HTTPS fixture for a single simulator. No request logging."""
from http.server import BaseHTTPRequestHandler
from socketserver import TCPServer
import json
from pathlib import Path
import secrets
import ssl
import uuid


class Host(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, status, payload):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Cache-Control", "private, no-store")
        self.end_headers()
        self.wfile.write(json.dumps(payload).encode())

    def do_POST(self):
        if self.path != "/v1/pair" or self.headers.get("Authorization"):
            return self.reply(400, {})
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if request == {"code": "redirect"}:
            self.send_response(307)
            self.send_header("Location", "/v1/pair-again")
            self.end_headers()
            return
        if request != {"code": "fixture"}:
            return self.reply(401, {})
        self.server.credential = "amp1." + secrets.token_hex(32)
        self.reply(200, dict(device_id=str(uuid.uuid4()), permissions=["playback"],
                             credential=self.server.credential))

    def do_GET(self):
        if (self.path != "/v1/devices" or
                self.headers.get_all("Authorization") != ["Bearer " + self.server.credential]):
            return self.reply(401, {})
        self.reply(200, {"items": []})


context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain("cert.pem", "key.pem")
with TCPServer(("127.0.0.1", 0), Host) as server:
    server.socket = context.wrap_socket(server.socket, server_side=True)
    Path("port").write_text(str(server.server_address[1]))
    server.serve_forever()
