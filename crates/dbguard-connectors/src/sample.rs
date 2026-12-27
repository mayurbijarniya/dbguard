//! A made-up shop, so that new users can try everything without risk.

use std::path::Path;

use dbguard_core::{Error, Result};

pub const CHANGE: &str = "DELETE FROM customers WHERE last_order < '2024-01-01'";
pub const REASON: &str = "Remove customers who have not ordered since 2023.";

const SHOP: &str = "
CREATE TABLE customers (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, city TEXT NOT NULL, last_order TEXT NOT NULL
);
CREATE TABLE orders (
  id INTEGER PRIMARY KEY,
  customer_id INTEGER NOT NULL REFERENCES customers(id) ON DELETE CASCADE,
  item TEXT NOT NULL, price REAL NOT NULL
);
CREATE TABLE reviews (
  id INTEGER PRIMARY KEY,
  customer_id INTEGER REFERENCES customers(id) ON DELETE SET NULL,
  stars INTEGER NOT NULL, words TEXT NOT NULL
);
INSERT INTO customers VALUES
  (1, 'Ada Park', 'Lisbon', '2026-10-02'), (2, 'Ben Okoye', 'Lagos', '2023-05-11'),
  (3, 'Carla Ruiz', 'Madrid', '2026-11-20'), (4, 'Dev Mehta', 'Pune', '2022-12-30'),
  (5, 'Elin Berg', 'Oslo', '2026-08-14'), (6, 'Farid Aziz', 'Cairo', '2026-09-09'),
  (7, 'Grace Liu', 'Taipei', '2023-01-19'), (8, 'Hugo Blanc', 'Lyon', '2026-12-01');
INSERT INTO orders VALUES
  (1, 1, 'Desk lamp', 39.5), (2, 1, 'Notebook', 6.25), (3, 2, 'Backpack', 74), (4, 2, 'Bottle', 18.9),
  (5, 3, 'Headphones', 129), (6, 4, 'Keyboard', 89.99), (7, 4, 'Mouse', 24.5), (8, 4, 'Mouse mat', 9),
  (9, 5, 'Scarf', 32), (10, 6, 'Teapot', 45), (11, 7, 'Umbrella', 21.75), (12, 8, 'Clock', 58);
INSERT INTO reviews VALUES
  (1, 1, 5, 'Warm light, very happy.'), (2, 2, 4, 'Strong straps.'), (3, 4, 5, 'Best keyboard I own.'),
  (4, 6, 3, 'Drips a little.'), (5, 7, 4, 'Survived a storm.');
";

/// Makes the shop again from the start, whatever happened to an older one.
pub fn create(path: &Path) -> Result<()> {
    let problem = |e: rusqlite::Error| Error::Storage(e.to_string());
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    remove(path)?;
    let db = rusqlite::Connection::open(path).map_err(problem)?;
    db.execute_batch(SHOP).map_err(problem)
}

pub fn remove(path: &Path) -> Result<()> {
    for end in ["", "-wal", "-shm", "-journal"] {
        let mut file = path.as_os_str().to_owned();
        file.push(end);
        match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}
