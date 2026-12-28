"""The shop of the example in docs/guide.md.

Run it as `python3 shop.py <version> <port> <address of prices>`. It answers
`POST /order` with a body like `item=pen&count=2`: it asks the price service
for the price, and answers with the total. Version 2 also says thank you.
"""

import sys
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, quote

CATALOG = ["pen", "book", "lamp"]

version, port, prices = sys.argv[1], int(sys.argv[2]), sys.argv[3]


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        length = int(self.headers.get("content-length", 0))
        form = parse_qs(self.rfile.read(length).decode())
        item = form.get("item", [""])[0]
        count = int(form.get("count", ["1"])[0])
        if self.path != "/order" or item not in CATALOG:
            return self.answer(404, "we do not sell that\n")
        host, _, price_port = prices.rpartition(":")
        try:
            connection = HTTPConnection(host, int(price_port), timeout=5)
            connection.request("GET", f"/price?item={quote(item)}")
            reply = connection.getresponse()
            text = reply.read().decode()
        except OSError as error:
            return self.answer(502, f"could not reach prices: {error}\n")
        if reply.status != 200:
            # Every item in the catalog must have a price.
            return self.answer(500, f"no price for {item}\n")
        total = int(text) * count
        message = f"{count} x {item} = {total} cents\n"
        if version == "2":
            message += "Thank you!\n"
        self.answer(200, message)

    def answer(self, status, text):
        body = text.encode()
        self.send_response(status)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass  # Keep the output short.


ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
