-- The SSP's externally created leaves: its leaves in trees that it did not
-- create. With the deposit-root gate on, the operators refuse to transfer the
-- leaf of a wallet's deposit to anyone but an allowlisted SSP and do not report
-- which leaves are deposit leaves, so the SSP sends no externally created leaf
-- to its users. brz_ssp_spark_leaves has the leaves of the pool.
CREATE TABLE brz_ssp_spark_externally_created_leaves (
    refund_tx_id TEXT PRIMARY KEY REFERENCES brz_ssp_spark_txs (tx_id),
    node_id      UUID NOT NULL UNIQUE REFERENCES brz_ssp_spark_nodes (node_id),
    value        BIGINT NOT NULL
);
