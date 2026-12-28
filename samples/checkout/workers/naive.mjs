// Charges, then records the payment, then sends the receipt.
import { connect, orderId, post } from './common.mjs';
const db = await connect();
const { rows: [order] } = await db.query('SELECT status, total FROM orders WHERE id = $1', [orderId]);
if (order.status === 'pending') {
  await post('/charges', { orderId, amount: order.total });
  await db.query("UPDATE orders SET status = 'paid' WHERE id = $1", [orderId]);
  await post('/receipts', { orderId });
}
await db.end();
