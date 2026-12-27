"""Sends the orders of the example in docs/guide.md to the shop.

`unblame record` puts the address of the shop in UNBLAME_ENTRY.
"""

import os
from http.client import HTTPConnection

ORDERS = [("pen", 2), ("book", 1), ("lamp", 1), ("pen", 5), ("book", 3)]

host, _, port = os.environ["UNBLAME_ENTRY"].rpartition(":")
for item, count in ORDERS:
    connection = HTTPConnection(host, int(port), timeout=10)
    connection.request(
        "POST",
        "/order",
        body=f"item={item}&count={count}",
        headers={"content-type": "application/x-www-form-urlencoded"},
    )
    reply = connection.getresponse()
    answer = reply.read().decode().splitlines()[0]
    print(f"{count} x {item}: {reply.status} {answer}")
