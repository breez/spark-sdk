// Regression test for idle connection closing in createMysqlPool. mysql2
// starts its idle check only while maxIdle is below connectionLimit, so
// without it a pool keeps its peak connections open until it ends. No
// database connection is made here: the assertions read the pool's config.

const { test } = require("node:test");
const assert = require("node:assert/strict");

const { createMysqlPool } = require("../index.cjs");

test("createMysqlPool turns idle closing on", async () => {
  const pool = createMysqlPool({
    connectionString: "mysql://u:p@h:3306/db",
    maxPoolSize: 10,
  });
  const { maxIdle, connectionLimit } = pool.pool.config;
  await pool.end();
  assert.equal(connectionLimit, 10);
  assert.ok(
    maxIdle >= 1 && maxIdle < connectionLimit,
    `maxIdle ${maxIdle} must be at least 1 and below ${connectionLimit}`
  );
});
