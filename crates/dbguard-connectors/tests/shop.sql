-- Fake shop: 100 customers (25 inactive), 12 orders that all belong to
-- inactive customers.
PRAGMA foreign_keys = ON;
CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT, active INTEGER);
CREATE TABLE orders (
  id INTEGER PRIMARY KEY,
  total REAL,
  customer_id INTEGER REFERENCES customers(id) ON DELETE CASCADE
);
WITH RECURSIVE n(id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM n WHERE id < 100)
INSERT INTO customers SELECT id, 'Customer ' || id, id % 4 != 0 FROM n;
INSERT INTO orders (total, customer_id) SELECT 50.0, id FROM customers WHERE id % 8 = 0;
