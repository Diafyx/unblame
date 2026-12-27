"""The price service of the example in docs/guide.md.

Run it as `python3 prices.py <version> <port>`. It answers
`GET /price?item=<name>` with the price in cents, or with 404 for an item it
does not know. Version 2 has a new price list, and the pen got lost in it.
"""

import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

PRICES = {
    "1": {"pen": 150, "book": 1200, "lamp": 2500},
    "2": {"book": 1200, "lamp": 2500, "mug": 800},
}

version, port = sys.argv[1], int(sys.argv[2])


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        url = urlsplit(self.path)
        item = parse_qs(url.query).get("item", [""])[0]
        price = PRICES[version].get(item)
        if url.path != "/price" or price is None:
            self.answer(404, "unknown item\n")
        else:
            self.answer(200, f"{price}\n")

    def answer(self, status, text):
        body = text.encode()
        self.send_response(status)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass  # Keep the output short.


ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
