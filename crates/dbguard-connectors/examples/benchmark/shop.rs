//! The made-up shop that every speed test uses. It is the same in each
//! database: of all rows, 10% are customers, 40% orders, 40% items, and 10%
//! reviews. Orders and items are deleted with their customer. Reviews stay and
//! lose their link.

use bson::{Document, doc};
use dbguard_core::model::DatabaseKind;

use crate::databases::{Database, Res};

pub const TABLES: [&str; 4] = ["customers", "orders", "items", "reviews"];

/// Rows of each table, in the order of `TABLES`.
pub fn parts(rows: u64) -> [u64; 4] {
    [rows / 10, rows * 4 / 10, rows * 4 / 10, rows / 10]
}

/// Deletes customers, which touches ten rows for each: itself, four orders,
/// four items and one review. Only MongoDB leaves the others alone.
pub fn delete(db: &Database, customers: u64) -> String {
    if db.is_mongo() {
        format!(
            r#"{{"collection":"customers","operation":"deleteMany","filter":{{"_id":{{"$lte":{customers}}}}}}}"#
        )
    } else {
        format!("DELETE FROM customers WHERE id <= {customers}")
    }
}

fn numbers(up_to: u64) -> String {
    let digits = up_to.to_string().len();
    let (mut sum, mut from) = ("1".to_owned(), Vec::new());
    for i in 0..digits {
        sum += &format!(" + d{i}.d * {}", 10_u64.pow(i as u32));
        from.push(format!("digits d{i}"));
    }
    format!(
        "(SELECT {sum} AS n FROM {}) numbers WHERE n <= {up_to} ORDER BY numbers.n",
        from.join(" CROSS JOIN ")
    )
}

pub async fn fill(db: &mut Database, rows: u64) -> Res<()> {
    let [customers, orders, items, reviews] = parts(rows);
    if db.is_mongo() {
        return fill_mongo(db, rows).await;
    }
    db.run(
        "CREATE TABLE digits (d bigint NOT NULL);
         INSERT INTO digits VALUES (0), (1), (2), (3), (4), (5), (6), (7), (8), (9);
         CREATE TABLE customers (id int PRIMARY KEY, name varchar(60) NOT NULL,
           email varchar(80) NOT NULL, active int NOT NULL);
         CREATE TABLE orders (id int PRIMARY KEY, customer_id int NOT NULL, total int NOT NULL,
           state varchar(20) NOT NULL,
           FOREIGN KEY (customer_id) REFERENCES customers (id) ON DELETE CASCADE);
         CREATE TABLE items (id int PRIMARY KEY, order_id int NOT NULL, product varchar(40) NOT NULL,
           amount int NOT NULL,
           FOREIGN KEY (order_id) REFERENCES orders (id) ON DELETE CASCADE);
         CREATE TABLE reviews (id int PRIMARY KEY, customer_id int, stars int NOT NULL,
           words varchar(120) NOT NULL,
           FOREIGN KEY (customer_id) REFERENCES customers (id) ON DELETE SET NULL)",
    )
    .await?;
    for sql in [
        format!(
            "INSERT INTO customers SELECT n, CONCAT('Customer ', n),
               CONCAT('customer', n, '@example.com'), CASE WHEN n % 4 = 0 THEN 0 ELSE 1 END
             FROM {}",
            numbers(customers)
        ),
        format!(
            "INSERT INTO orders SELECT n, (n - 1) % {customers} + 1, n * 7919 % 100000,
               CASE WHEN n % 3 = 0 THEN 'open' ELSE 'delivered' END FROM {}",
            numbers(orders)
        ),
        format!(
            "INSERT INTO items SELECT n, (n - 1) % {orders} + 1, CONCAT('Product ', n % 5000),
               n % 5 + 1 FROM {}",
            numbers(items)
        ),
        format!(
            "INSERT INTO reviews SELECT n, n, n % 5 + 1,
               CONCAT('This is what customer ', n, ' wrote about the order.') FROM {}",
            numbers(reviews)
        ),
    ] {
        db.run(&sql).await?;
    }
    db.run("DROP TABLE digits").await?;
    // MySQL and MariaDB index their links by themselves.
    if !matches!(db.kind, DatabaseKind::Mysql | DatabaseKind::Mariadb) {
        for (table, column) in [
            ("orders", "customer_id"),
            ("items", "order_id"),
            ("reviews", "customer_id"),
        ] {
            db.run(&format!("CREATE INDEX {table}_link ON {table} ({column})"))
                .await?;
        }
    }
    db.run(match db.kind {
        DatabaseKind::Sqlite => "ANALYZE; PRAGMA wal_checkpoint(TRUNCATE)",
        DatabaseKind::Postgres => "VACUUM ANALYZE",
        DatabaseKind::Sqlserver => "EXEC sp_updatestats",
        _ => "ANALYZE TABLE customers, orders, items, reviews",
    })
    .await
}

async fn fill_mongo(db: &Database, rows: u64) -> Res<()> {
    let [customers, orders, ..] = parts(rows).map(|n| n as i32);
    for (table, count) in TABLES.iter().zip(parts(rows)) {
        let one = |n: i32| match *table {
            "customers" => doc! { "_id": n, "name": format!("Customer {n}"),
            "email": format!("customer{n}@example.com"), "active": i32::from(n % 4 != 0) },
            "orders" => doc! { "_id": n, "customer_id": (n - 1) % customers + 1,
            "total": (i64::from(n) * 7919 % 100_000) as i32,
            "state": if n % 3 == 0 { "open" } else { "delivered" } },
            "items" => doc! { "_id": n, "order_id": (n - 1) % orders + 1,
            "product": format!("Product {}", n % 5000), "amount": n % 5 + 1 },
            _ => doc! { "_id": n, "customer_id": n, "stars": n % 5 + 1,
            "words": format!("This is what customer {n} wrote about the order.") },
        };
        let collection = db.mongo().collection::<Document>(table);
        let all: Vec<i32> = (1..=count as i32).collect();
        for some in all.chunks(20_000) {
            collection.insert_many(some.iter().map(|&n| one(n))).await?;
        }
        let link = match *table {
            "customers" => continue,
            "items" => doc! { "order_id": 1 },
            _ => doc! { "customer_id": 1 },
        };
        collection
            .create_index(mongodb::IndexModel::builder().keys(link).build())
            .await?;
    }
    Ok(())
}
