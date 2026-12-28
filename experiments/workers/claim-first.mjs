// Claims the order before charging, so that two workers never charge it together.
import { connect, orderId, post } from './common.mjs';
const db = await connect();
const { rows: [order] } = await db.query(
  "UPDATE orders SET status = 'charging' WHERE id = $1 AND status = 'pending' RETURNING total", [orderId]);
if (order) {
  await post('/charges', { orderId, amount: order.total }, `charge-${orderId}`);
  await db.query("UPDATE orders SET status = 'paid' WHERE id = $1", [orderId]);
  await post('/receipts', { orderId }, `receipt-${orderId}`);
}
await db.end();
