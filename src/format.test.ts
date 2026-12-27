import { expect, test } from "vitest";
import type { Backup, ChangeView, Connection, TableView } from "./api";
import { ago, approveLabel, details, facts, isExposed, needsName, readLinks, redact, risk, sameValue, showStatement, showValue, steps, timeLeft, told, writeLinks } from "./format";

const table = (counts: Partial<TableView>): TableView => ({
  table: "t", linked: false, columns: [], key: [], setOnApply: [], inserted: 0, updated: 0, deleted: 0, size: null, rows: [], ...counts,
});

test("the approve button says exactly what will happen", () => {
  expect(approveLabel([table({ deleted: 25 }), table({ deleted: 12, linked: true })])).toBe("Approve and delete 37 rows");
  expect(approveLabel([table({ updated: 1 })])).toBe("Approve and change 1 row");
  expect(approveLabel([table({ deleted: 2 }), table({ updated: 3 })])).toBe("Approve and delete 2 rows, change 3 rows");
});

test("large numbers are not rounded and NULL differs from empty text", () => {
  expect(showValue({ type: "int", value: "9223372036854775807" })).toBe("9223372036854775807");
  expect(showValue({ type: "null" })).toBe("NULL");
  expect(showValue({ type: "real", value: "1.0000000000000001e-001" })).toBe("0.1");
  expect(showValue({ type: "real", value: "1234567890123456789.0123456789" })).toBe("1234567890123456789.0123456789");
  expect(sameValue({ type: "null" }, { type: "text", value: "" })).toBe(false);
});

test("the countdown never goes below zero", () => {
  expect(timeLeft(61_000, 0)).toBe("1:01");
  expect(timeLeft(0, 5000)).toBe("0:00");
});

test("links can be written and read back", () => {
  const links = readLinks("orders.customerId -> customers._id\n\n items.order.id = orders._id ");
  expect(links[1]).toEqual({ table: "items", column: "order.id", parent: "orders", parentColumn: "_id" });
  expect(readLinks(writeLinks(links))).toEqual(links);
  expect(() => readLinks("orders to customers")).toThrow("orders.customerId");
});

test("only JSON statements are laid out again", () => {
  expect(showStatement("DELETE FROM a")).toBe("DELETE FROM a");
  expect(showStatement('{"a":1}')).toBe('{\n  "a": 1\n}');
  expect(showStatement('{"tool":"prisma","migrations":[{"name":"1_a","sql":"DROP TABLE a;\\n"}]}')).toBe("-- 1_a\nDROP TABLE a;");
});

test("a decided change is not told as if it will still happen", () => {
  const text = "1 row will be deleted from customers. 1,200 rows will also be deleted from orders.";
  expect(told(text, "WAITING")).toBe(text);
  expect(told(text, "APPLIED")).toBe("1 row was deleted from customers. 1,200 rows were also deleted from orders.");
  expect(told(text, "REJECTED")).toBe("1 row would have been deleted from customers. 1,200 rows would also have been deleted from orders.");
  expect(told(text, "UNKNOWN")).toBe("1 row may have been deleted from customers. 1,200 rows may also have been deleted from orders.");
  expect(told("", "BLOCKED")).toBe("");
  expect(told("2 values will be deleted from users.trial. 1 table will be added.", "APPLIED")).toBe("2 values were deleted from users.trial. 1 table was added.");
});

const shop = { name: "Shop", kind: "postgres", environment: null, shownAs: "production", canBackUp: true, rules: { mustBackUp: false } } as Connection;
const local = { ...shop, shownAs: "local" } as Connection;
const change = (part: Partial<ChangeView>) => ({ id: "c", status: "WAITING", message: "", createdAt: 0, tables: [], impacts: [], migration: null, ...part }) as ChangeView;
const lossy = change({ migration: { changes: [{}], steps: [], lossy: true, undoable: false } as unknown as ChangeView["migration"] });
const removed = change({ tables: [table({ deleted: 25, size: 100 }), table({ deleted: 12, linked: true })] });

test("the facts say what matters before approving", () => {
  const rows = facts(removed, shop, [], false);
  expect(rows.map((f) => f.value)).toEqual(["Production", "37 rows", "Expected to work", "None"]);
  expect(rows[1]).toMatchObject({ more: "25% of t", tone: "change" });
  expect(facts(removed, shop, [], true)[3]!.value).toBe("Made first");
  expect(facts(lossy, shop, [], true).map((f) => f.value).slice(2)).toEqual(["Not possible", "Made first"]);
  expect(facts(lossy, { ...shop, canBackUp: false }, [], false)[3]!.value).toBe("Make your own");
  expect(facts(lossy, undefined, [], false)[0]!.value).toBe("Not known");
});

test("undo and backup are told as they are now", () => {
  const undo = (part: Partial<ChangeView>) => facts({ ...removed, ...part }, shop, [], false)[2]!.value;
  expect(undo({ status: "APPLIED", canUndo: true })).toBe("Available");
  expect(undo({ status: "APPLIED", canUndo: true, message: "The rows changed since." })).toBe("Refused last time");
  expect(undo({ status: "APPLIED", canUndo: false })).toBe("Not available");
  expect(undo({ status: "UNDONE" })).toBe("Already undone");
  expect(undo({ status: "UNKNOWN" })).toBe("Not available");
  expect(undo({ status: "REJECTED" })).toBe("Nothing to undo");
  const done = { ...lossy, status: "APPLIED" } as ChangeView;
  expect(facts(done, shop, [], true)[3]!.value).toBe("None by DBGuard");
  const made = (compared: boolean) => [{ changeId: "c", createdAt: 0, made: { compared } } as Backup];
  expect(facts(done, shop, made(true), false)[3]!.value).toBe("Made and compared");
  expect(facts(done, shop, made(false), false)[3]!.value).toBe("Made and counted");
});

test("the risk follows what was measured", () => {
  expect(risk(change({ tables: [table({ inserted: 1 })] }), local).label).toBe("Low risk");
  expect(risk(change({ tables: [table({ updated: 1, size: 100 })] }), shop).label).toBe("Medium risk");
  expect(risk(removed, local)).toMatchObject({ label: "Medium risk", why: ["it deletes data", "rows in linked tables go too"] });
  expect(risk(removed, shop).label).toBe("High risk");
  expect(risk(change({ tables: [table({ updated: 90, size: 100 })] }), shop).label).toBe("High risk");
  expect(risk(lossy, local).label).toBe("High risk");
  expect(risk(lossy, shop).label).toBe("Critical risk");
  expect(risk(lossy, undefined).label).toBe("Critical risk");
  expect([needsName(lossy, shop), needsName(lossy, local), needsName(removed, shop)]).toEqual([true, false, false]);
});

test("what can be sent to somebody holds nothing private", () => {
  const text = redact("Could not reach postgres://ann:pw@db.example.com/x from 10.0.0.12: \"users\" has 'Ann''s' for ann@example.com, Key (email)=(ann@x), /Users/ann/shop.db, 4929123456789012");
  for (const secret of ["ann", "Ann", "pw", "users", "10.0.0.12", "example", "4929"]) expect(text).not.toContain(secret);
  const report = details({ ...removed, statement: "DELETE FROM secret_table", connectionName: "Shop" } as ChangeView, shop, "0.1.0");
  expect(report).toContain("37 deleted");
  expect(report).toContain("postgres, production");
  expect(report).not.toMatch(/secret_table|Shop/);
});

test("every bad end says what to do", () => {
  for (const status of ["UNKNOWN", "PARTLY", "UNVERIFIED", "CONFLICT", "FAILED", "EXPIRED"] as const) expect(steps(change({ status })).length).toBeGreaterThan(1);
  expect(steps(change({ status: "APPLIED" }))).toEqual([]);
});

test("ages and open connections", () => {
  expect(ago(0, 30_000)).toBe("just now");
  expect(ago(0, 60_000)).toBe("1 minute ago");
  expect(ago(0, 3 * 86_400_000)).toBe("3 days ago");
  expect(isExposed({ host: "db.example.com" })).toBe(true);
  expect(isExposed({ host: "db.example.com", tls: true })).toBe(false);
  expect(isExposed({ host: "localhost" })).toBe(false);
  expect(isExposed({ path: "/a.db" })).toBe(false);
});
