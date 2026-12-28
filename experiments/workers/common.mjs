// Shared by the sample workers. They are ordinary programs: nothing here knows about fault injection.
import pg from 'pg';

export const orderId = Number(process.env.ORDER_ID);

export async function connect() {
  const db = new pg.Client({ connectionString: process.env.DATABASE_URL });
  db.on('error', () => process.exit(1));
  await db.connect();
  return db;
}

export async function post(path, body, key) {
  const headers = { 'content-type': 'application/json' };
  if (key) headers['idempotency-key'] = key;
  const response = await fetch(process.env.PROVIDER_URL + path, {
    method: 'POST', headers, body: JSON.stringify(body),
  });
  if (!response.ok) throw new Error(`${path} returned ${response.status}`);
}
