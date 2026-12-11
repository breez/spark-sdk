# Refuse a recovery quote the chain has moved past

## Why

`prepare_recover_funds` reads what the chain has already done to an exit and
returns it as `exit_chain_state`. `recover_funds` builds the unilateral exit
over that state and reads only the funding from the chain. When a step of the
exit confirms between the two calls, the build still prices and funds that
step, while the funding it follows has already paid the step's fee at the old
rate. So:

- A build that is short asks for more than the exit needs, and asks again for
  more after each top-up, as long as earlier steps keep confirming.
- A build that is funded signs a CPFP child for a parent that is already in a
  block, and spends funding on it.

A wallet app hit the first case while raising the fee of an exit under way on
regtest: every top-up was followed by a higher "need at least" figure, and the
build never went through. On mainnet a fee is raised because steps are not
confirming, so the window is smaller, but a step broadcast at the old rate can
still confirm while the user funds the new one.

## Goals

- `recover_funds` reads the exit's chain state again before it builds the
  unilateral part. When the chain shows a step done that the quote does not, it
  refuses with a new error, `SdkError::StaleRecoveryQuote`, and builds nothing.
- The caller prepares again and builds from the new quote. A quote the chain
  has not moved past builds as it does today.

## Non-goals

- Building over the fresh read instead of refusing. The quote's figures are what
  the caller showed and funded, so quote and build must agree.
- Reporting what the funding resolved to in `InsufficientCpfpFunds`.
- Catching a reorg, where the chain shows less than the quote. A diverged exit
  is `check_recover_funds`'s `Redo`.
- Cooperative recoveries. Their outputs are already read when they are built.
- The wallet app's handling of the new error. It lives in the app's repository.

## Anti-goals

- A chain read that fails at build time must not refuse a quote. A caller that
  prepares again would get the same quote and loop.

## Constraints

- The check costs one more chain scan per build of a unilateral exit: the
  lookups `prepare_recover_funds` makes, through the build's `ChainQueries`.
- A new `SdkError` variant follows `docs/dev/sdk-interface.md`: a `docs_url`
  field, an errors-page section, and an entry in `linked_errors()`.

## Approaches

1. **Refuse a stale quote** (picked by the developer). One more chain read per build, and
   the caller prepares again. Quote and build always describe the same chain.
2. **Build over a fresh read.** No extra round trip for the caller, but the
   build's fees and funding drift from the quote the caller showed and funded.
3. **Report the resolved funding in the shortfall error.** The caller could ask
   for the exact gap, but the build would still fund steps already confirmed.

## Design

**What counts as moved.** The fresh read shows any of these and the quote does
not:

- a node in `nodes`;
- a refund for a leaf whose refund the quote does not list, a refund `Swept`
  that the quote lists `OnChain`, or an `OnChain` refund at another outpoint;
- a leaf in `stopped_leaves`.

Block heights, `unverified_nodes` and `unverifiable_confirmed_nodes` are not
compared. Something the quote shows that the fresh read lacks never counts: a
failed lookup drops a node from the read, and a leaf with a stored sweep is
listed `Swept` in the quote without being read.

**Where.** In `build_unilateral_exit`, once the exit context is loaded and before
the funding is resolved, so a stale quote reports staleness rather than a
shortfall. The read is `resolve_exit_chain_state` over the context's tree nodes
and leaf ids, with the leaves' refund addresses. Sweeps it finds are not stored:
preparing again stores them.

**The error.** `SdkError::StaleRecoveryQuote { docs_url }`, message "The chain
has moved since this recovery was prepared", errors-page section
`stale-recovery-quote`. The section says to prepare again and build from the new
quote.

**Docs.** The section on `errors.md`. In `recover_funds.md`: the paragraph on
what the build reads says it reads the chain again and refuses a quote the chain
has moved past; "Funding a second attempt" says a build again from the same
quote fails this way once a step confirmed; "Starting over" lists the error as a
reason to prepare again; the troubleshooting table gets a row.

**For JavaScript callers.** The wasm binding throws an `Error` whose `docsUrl`
ends in `#stale-recovery-quote`. The section id is permanent, so that is what a
caller matches, not the message.

## Left to the builder

- Names of the helper and of the tests.
- The order of the steps in `build_unilateral_exit`, as long as the check comes
  before the funding is resolved.

## Calls made while designing

- The name `StaleRecoveryQuote`.
- The comparison runs one way only, so a failed lookup never refuses a quote.
- The check comes before funding resolution.
