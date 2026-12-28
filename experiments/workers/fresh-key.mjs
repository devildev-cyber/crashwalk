// Sends an idempotency key, but makes a new one on every attempt.
import { randomUUID } from 'node:crypto';
import { connect, orderId, post } from './common.mjs';
const db = await connect();
const { rows: [order] } = await db.query('SELECT status, total FROM orders WHERE id = $1', [orderId]);
if (order.status === 'pending') {
  await post('/charges', { orderId, amount: order.total }, randomUUID());
  await db.query('BEGIN');
  await db.query("UPDATE orders SET status = 'paid' WHERE id = $1", [orderId]);
  await db.query('INSERT INTO outbox (order_id) VALUES ($1)', [orderId]);
  await db.query('COMMIT');
}
const { rows } = await db.query('SELECT order_id FROM outbox WHERE NOT sent');
for (const row of rows) {
  await post('/receipts', { orderId: row.order_id }, `receipt-${row.order_id}`);
  await db.query('UPDATE outbox SET sent = true WHERE order_id = $1', [row.order_id]);
}
await db.end();
