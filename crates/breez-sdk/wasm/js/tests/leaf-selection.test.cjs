// Each JavaScript tree store carries its own copy of the leaf selection in
// crates/spark/src/tree/select_helper.rs. This runs every copy on the cases that
// file's tests record, and on random cases against each other.

const { describe, test, before } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const Module = require("node:module");
const path = require("node:path");

const VECTORS = path.join(
  __dirname,
  "../../../../spark/src/tree/select_helper/vectors.json"
);

// The stores load their database driver when they load. Selection never
// touches it, so a stand-in keeps this test free of the drivers.
const DRIVERS = new Set(["better-sqlite3", "pg", "mysql2/promise"]);
const originalRequire = Module.prototype.require;
Module.prototype.require = function (id) {
  return DRIVERS.has(id) ? {} : originalRequire.apply(this, arguments);
};

const STORES = {
  "node-tree-store": () =>
    require("../node-tree-store/index.cjs").NodeTreeStore,
  "postgres-tree-store": () =>
    require("../postgres-tree-store/index.cjs").PostgresTreeStore,
  "mysql-tree-store": () =>
    require("../mysql-tree-store/index.cjs").MysqlTreeStore,
  "web-tree-store": async () =>
    (await import("../web-tree-store/index.js")).WebTreeStore,
};

const leavesOf = (values) => values.map((value, i) => ({ id: `l${i}`, value }));
const indexesOf = (selected) =>
  selected === null ? null : selected.map((l) => Number(l.id.slice(1)));

/** Both selections the stores make, as leaf indexes. */
function select(store, values, target) {
  const leaves = leavesOf(values);
  const minimumTarget =
    target === null
      ? 0
      : target.type === "amountAndFee"
        ? target.amountSats + (target.feeSats ?? 0)
        : target.denominations.reduce((sum, d) => sum + d, 0);
  return {
    exact: indexesOf(store._selectLeavesByTargetAmounts(leaves, target)),
    minimum: indexesOf(store._selectLeavesByMinimumAmount(leaves, minimumTarget)),
  };
}

const stores = {};
before(async () => {
  for (const [name, load] of Object.entries(STORES)) {
    // Selection reads no instance state, so no database is opened.
    stores[name] = Object.create((await load()).prototype);
  }
});

describe("leaf selection matches the Rust selection", () => {
  const { cases } = JSON.parse(fs.readFileSync(VECTORS, "utf8"));
  test("the vectors file has cases", () => assert.ok(cases.length > 0));
  for (const name of Object.keys(STORES)) {
    test(name, () => {
      for (const c of cases) {
        assert.deepEqual(
          select(stores[name], c.leaves, c.target),
          { exact: c.exact, minimum: c.minimum },
          `case "${c.name}"`
        );
      }
    });
  }
});

/** Deterministic PRNG (mulberry32), so a failure reproduces. */
function random(seed) {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

test("every store selects the same leaves as the others", () => {
  const rand = random(0x1eaf);
  const int = (n) => Math.floor(rand() * n);
  const names = Object.keys(STORES);
  for (let i = 0; i < 5000; i++) {
    const values = Array.from({ length: int(20) }, () =>
      rand() < 0.75
        ? 2 ** int(40)
        : rand() < 0.5
          ? 1 + int(2 ** 40)
          : // Some are powers of two in their low 32 bits only.
            2 ** int(45) + 2 ** int(45)
    );
    const total = values.reduce((sum, v) => sum + v, 0);
    const subsetSum = () =>
      values.filter(() => rand() < 0.4).reduce((sum, v) => sum + v, 0);
    const target =
      rand() < 0.2
        ? { type: "exactDenominations", denominations: values.filter(() => rand() < 0.3) }
        : {
            type: "amountAndFee",
            amountSats: Math.max(1, rand() < 0.7 ? subsetSum() : int(total + 1)),
            feeSats: rand() < 0.5 ? (rand() < 0.7 ? subsetSum() : int(total / 4 + 1)) : null,
          };
    const expected = select(stores[names[0]], values, target);
    for (const name of names.slice(1)) {
      assert.deepEqual(
        select(stores[name], values, target),
        expected,
        `${name} and ${names[0]} differ on ${JSON.stringify({ values, target })}`
      );
    }
  }
});
