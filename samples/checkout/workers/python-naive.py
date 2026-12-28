# The same mistake as naive.mjs, in Python with a different database driver.
import json
import os
import urllib.request

import psycopg

order_id = int(os.environ["ORDER_ID"])


def post(path, body):
    request = urllib.request.Request(
        os.environ["PROVIDER_URL"] + path, json.dumps(body).encode(), {"content-type": "application/json"})
    urllib.request.urlopen(request).read()


with psycopg.connect(os.environ["DATABASE_URL"], autocommit=True) as db:
    status, total = db.execute("SELECT status, total FROM orders WHERE id = %s", [order_id]).fetchone()
    if status == "pending":
        post("/charges", {"orderId": order_id, "amount": total})
        db.execute("UPDATE orders SET status = 'paid' WHERE id = %s", [order_id])
        post("/receipts", {"orderId": order_id})
