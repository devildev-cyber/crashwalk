-- One made-up order that waits for payment.
CREATE TABLE orders (id int PRIMARY KEY, status text NOT NULL, total int NOT NULL);
CREATE TABLE outbox (order_id int PRIMARY KEY REFERENCES orders, sent boolean NOT NULL DEFAULT false);
INSERT INTO orders VALUES (1, 'pending', 4200);
