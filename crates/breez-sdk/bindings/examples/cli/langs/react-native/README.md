# Breez SDK CLI - React Native

A terminal/REPL-like React Native app that mirrors the same command structure as the Rust CLI.

Since React Native requires a mobile runtime (iOS/Android), this CLI is implemented as an app
with a text input at the bottom for typing commands and a scrollable log output area showing results.

## Prerequisites

- Node.js >= 22
- React Native development environment ([setup guide](https://reactnative.dev/docs/set-up-your-environment))
- For iOS: Xcode and CocoaPods
- For Android: Android Studio and Android SDK

## Setup

```bash
make setup
```

## Usage

```bash
# Run on iOS simulator
make run-ios

# Run on Android emulator
make run-android
```

## Environment Variables

| Variable | Description |
|----------|-------------|
| `BREEZ_API_KEY` | Breez API key (required for mainnet) |

The API key can be set within the app settings or hardcoded in the config.

## Passkey Support

The CLI supports passkey-based seed derivation, matching the Rust CLI's `--passkey` flag.
Three PRF providers are available:

| Provider | Description |
|----------|-------------|
| `platform` | Platform-native passkey (iOS AuthenticationServices / Android CredentialManager) |
| `file` | File-based HMAC-SHA256 provider (for development/testing) |
| `yubikey` | YubiKey hardware key (stub, not yet implemented) |
| `fido2` | FIDO2/WebAuthn PRF (stub, not yet implemented) |

### Configuration

To enable passkey support, edit the `PASSKEY_CONFIG` constant in `src/App.tsx`:

```typescript
const PASSKEY_CONFIG: PasskeyConfig = {
  provider: PasskeyProvider.File,
  label: 'personal',             // Optional label
  listLabels: false,             // Query Nostr for labels
  storeLabel: false,             // Publish label to Nostr
}
```

When `PASSKEY_CONFIG` is `undefined` (the default), the CLI uses a mnemonic-based seed
stored in the app's data directory, matching the default behavior of the Rust CLI.

### Label Management

When using passkey with Nostr relay support:

- **Store**: Set `storeLabel: true` and `label: '<name>'` to publish a label to Nostr
- **List**: Set `listLabels: true` to query Nostr for labels associated with the passkey
- **Select**: When listing, the available labels are displayed in the log output

## Available Commands

Once the app is running, type commands in the text input at the bottom:

**Wallet**: `get-info`, `sync`, `get-payment`, `list-payments`, `recommended-fees`

**Payments**: `receive`, `pay`, `lnurl-pay`, `lnurl-withdraw`, `lnurl-auth`, `claim-htlc-payment`

**On-chain**: `claim-deposit`, `fetch-claim-deposit-quote`, `refund-deposit`, `list-unclaimed-deposits`, `buy-bitcoin`

**Lightning address**: `get-lightning-address`, `register-lightning-address`, `authorize-lightning-address-transfer`, `claim-lightning-address-transfer`, `delete-lightning-address`, `check-lightning-address-available`

**Tokens**: `get-tokens-metadata`, `fetch-conversion-limits`, `issuer <subcommand>`, `token-allowances <subcommand>`, `pull-payment`

**Bridging**: `bridging create`, `bridging quote`, `bridging from-cash-app`, `bridging to-cash-app`, `bridging status`

**Stable balance**: `stable-balance get`, `stable-balance set`, `stable-balance unset`

**Contacts**: `contacts <subcommand>`

**Webhooks**: `webhooks <subcommand>`

**Advanced**: `advanced recover-funds`, `advanced check-recover-funds`, `advanced export-unilateral-exit-state`, `advanced import-unilateral-exit-state`

**Other**: `parse`, `list-fiat-currencies`, `list-fiat-rates`, `get-user-settings`, `set-user-settings`, `get-spark-status`

Type `help` for a full list of commands. Each command mirrors the Rust CLI behavior.

### Server Mode

The setup screen includes a Client/Server mode toggle. Server mode uses `defaultServerConfig`
which disables background tasks (periodic sync, real-time sync client, optimizers).
Run `sync` manually between operations.

### Signet Support

The setup screen offers Regtest, Signet, and Mainnet network options.

When Signet is selected, two additional fields appear:

| Field | Description |
|-------|-------------|
| **Spark config path** | Path to a JSON file containing Spark operators and SSP configuration. Relative paths resolve against the app's documents directory. |
| **Chain API URL** | Base URL for the REST chain service (e.g. `https://mempool.space/signet/api`). |

When a Chain API URL is provided, a picker appears to choose between `esplora` (default) and
`mempool-space` API types.

### Lightning Address Transfers

Transfer a lightning address to another user:

```
# Current owner authorizes the transfer
authorize-lightning-address-transfer <transferee_pubkey>

# New owner claims the transfer
claim-lightning-address-transfer <username> [<description>] --from-pubkey <pubkey> --from-signature <signature> --from-domain <domain> --from-timestamp <secs>
```

### HODL Invoices

Create a HODL (hold) invoice using the `--hodl` flag with bolt11:

```
receive -m bolt11 -a 1000 --hodl
```

This generates a preimage and payment hash. Use `claim-htlc-payment <preimage>` to settle.

### HTLC Transfers

Send a payment as an HTLC transfer (Spark address, Bitcoin only):

```
pay -r <spark_address> -a 1000 --htlc-payment-hash <hex> --htlc-expiry-secs 3600
```

### Buy Bitcoin

Buy Bitcoin via an external provider:

```
buy-bitcoin --provider moonpay --amount-sat 100000 --redirect-url https://example.com
buy-bitcoin --provider cashapp --amount-sat 50000
buy-bitcoin --provider mtpelerin --amount-sat 100000
buy-bitcoin --provider mtpelerin --source-amount 100 --source-currency EUR
```

Supported providers: `moonpay` (default), `cashapp`, `mtpelerin`.

Mt Pelerin accepts either `--amount-sat` (destination sats) or `--source-amount` with
`--source-currency` (fiat to spend in whole units, e.g. EUR).

### Bridging

Create bridge orders where a payer on another chain or on Lightning pays a recipient,
with no funds moving through the SDK wallet:

```
# Create a bridge to any recipient (Spark address, Lightning address, EVM/Solana/Tron address)
bridging create <recipient> [--amount 1000000] [--refund-address <addr>] [--fees-included] [--max-slippage-bps 50] [--route 1]

# Price a bridge without creating it
bridging quote <recipient> [--amount 1000000] [--refund-address <addr>] [--fees-included] [--max-slippage-bps 50] [--route 1]

# Bridge from Cash App to USDC/USDT on an external chain
bridging from-cash-app <recipient> [--amount 1000000] [--fees-included] [--max-slippage-bps 50] [--route 1]

# Bridge USDC/USDT from an external chain to a Cash App user
bridging to-cash-app <recipient> --amount 1000000 --refund-address <addr> [--fees-included] [--max-slippage-bps 50] [--route 1]

# Check bridge status
bridging status <bridge_id> [--status-token <token>]
```

Amounts are in stablecoin base units (6 decimals for USDC/USDT, so `1000000` = $1).
Omit `--amount` on `create` and `from-cash-app` to pay the amount the recipient's URI requests.
Use `--route <n>` to select a specific route when multiple are available.

### Webhooks

Register, unregister, and list webhooks for payment notifications:

```
webhooks register https://example.com/hook my-secret lightning-receive lightning-send
webhooks list
webhooks unregister <webhook_id>
```

Event types: `lightning-receive`, `lightning-send`, `coop-exit`, `static-deposit`.

### Token Allowances

Grant, revoke, and list token allowances:

```
token-allowances create <spender_address> <token_identifier> <expiry_time> --max-per-payment <amount|unlimited> --max-total <amount|unlimited> [-r <recipient> ...]
token-allowances revoke <allowance_id>
token-allowances list [owner|spender] [--counterparty-address <addr>] [--token-identifier <id>] [--include-inactive] [--offset <n>] [--limit <n>]
```

### Pull Payment

Pull a payment from a wallet that granted this wallet a token allowance:

```
pull-payment <payer_address> <token_identifier> -r <[address:]amount> [-r ...]
```

Receivers are given as `amount` (pulls to this wallet) or `address:amount`. The command retries pending pulls until they settle or expire.

### Payment Filtering

The `list-payments` command supports rich filtering:

```
list-payments --type-filter send,receive --status-filter completed --limit 20
list-payments --asset-filter bitcoin
list-payments --spark-htlc-status-filter pending
list-payments --tx-hash <hash>
list-payments --tx-type mint
list-payments --from-timestamp 1700000000 --to-timestamp 1710000000
list-payments --sort-ascending true
```

### Advanced Commands

Expert-only commands that build raw transactions for you to broadcast yourself.
Misuse can strand or lose funds.

```
# Quote the recovery of the funds that left the balance, without signing it.
# Without --utxo, a recovery that needs funding covers only its cooperative
# leaves.
advanced recover-funds --fee-rate 2 --destination bc1q...

# Also sign it, and write it to a file for check-recover-funds to read back
advanced recover-funds --fee-rate 2 --destination bc1q... --output-file recovery.json --sign

# Fund one UTXO per fee-bumped transaction instead of per branch
advanced recover-funds --fee-rate 2 --destination bc1q... --funding-strategy per-node

# Fund the unilateral exit (for P2TR, pubkey is the internal key)
advanced recover-funds --fee-rate 2 --destination bc1q... --utxo txid:vout:value:pubkey --secret-key <hex> --output-file recovery.json --sign

# Quote the recovery of specific leaves
advanced recover-funds --fee-rate 2 --destination bc1q... --leaf id1 --leaf id2

# Quote the recovery of every leaf worth it, including the ones still in the
# balance. Only for when the operators are unreachable or refuse to serve the
# wallet.
advanced recover-funds --fee-rate 2 --destination bc1q... --all

# Check a recovery against the chain (which txs confirmed, what is ready)
advanced check-recover-funds --input-file recovery.json

# Check and write the updated recovery to a different file
advanced check-recover-funds --input-file recovery.json --output-file checked.json

# Export exit state to a file (for safekeeping outside the wallet)
advanced export-unilateral-exit-state --output-file exit-state.json

# Import exit state from a previously exported file
advanced import-unilateral-exit-state --input-file exit-state.json
```

File paths are relative to the app's document directory unless an absolute path is given.

## TypeScript Validation

```bash
make typecheck
```
