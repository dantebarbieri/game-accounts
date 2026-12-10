"""Two isolated dev game servers exercising the internal credential boundary."""
import json
import sys
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer

game = sys.argv[1]
with open(f"/secrets/{game}.credential", encoding="utf-8") as file:
    credential = file.read().strip()


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/health":
            self.send_error(404)
            return
        try:
            request = urllib.request.Request(
                "http://172.30.239.2:8081/internal/v1/health",
                headers={"Authorization": f"Bearer {credential}"},
            )
            with urllib.request.urlopen(request, timeout=5) as response:
                body = response.read(4096)
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(body)
        except Exception as error:
            self.log_error("accounts health failed: %s", error)
            self.send_error(503)


HTTPServer(("0.0.0.0", 8090), Handler).serve_forever()
