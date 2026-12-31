/**
 * Command registry and all command handlers for the Breez SDK React Native CLI.
 *
 * Mirrors ALL commands from the Rust CLI:
 *   get-info, get-payment, fetch-lightning-send-status, sync, list-payments,
 *   receive, pay, pay-batch, lnurl-pay, lnurl-withdraw, lnurl-auth,
 *   claim-htlc-payment, fetch-htlc-payments, claim-deposit, fetch-claim-deposit-quote, parse,
 *   refund-deposit, list-unclaimed-deposits, buy-bitcoin,
 *   check-lightning-address-available, get-lightning-address,
 *   register-lightning-address, delete-lightning-address, list-fiat-currencies,
 *   list-fiat-rates, recommended-fees, get-tokens-metadata,
 *   fetch-conversion-limits, get-user-settings, set-user-settings,
 *   get-spark-status, advanced (subcommand), bridging (subcommand),
 *   issuer (subcommand), contacts (subcommand), token-allowances (subcommand),
 *   pull-payment, webhooks (subcommand)
 */

import {
  Bolt11InvoiceDescription,
  InputType_Tags,
  ReceiveFee_Tags,
  ReceivePaymentMethod,
  SendPaymentMethod_Tags,
  SendPaymentOptions,
  OnchainConfirmationSpeed,
  ConversionType,
  ConversionOptions,
  FeePolicy,
  PaymentType,
  PaymentStatus,
  AssetFilter,
  PaymentDetailsFilter,
  MaxFee,
  MaxOnchainFee,
  Fee,
  SparkHtlcStatus,
  SparkMasterIdentityPublicKey,
  TokenTransactionType,
  BuyBitcoinRequest,
  MoonpayDelivery,
  MtPelerinAmount,
  getSparkStatus,
  PaymentRequest,
  CrossChainRouteFilter,
  CrossChainProvider,
  CrossChainFeeMode,
  SparkAsset,
} from '@breeztech/breez-sdk-spark-react-native'
import type {
  BatchRecipient,
  BreezSdkInterface,
  TokenIssuerInterface,
  CrossChainRoutePair,
  CrossChainAddressDetails,
  PullReceiver,
} from '@breeztech/breez-sdk-spark-react-native'
import { generateRandomBytes, sha256Hash, bytesToHex } from './crypto_utils'
import { formatValue } from './serialization'
import { dispatchAdvancedCommand } from './advanced'
import { dispatchBridgingCommand } from './bridging'
import { dispatchIssuerCommand } from './issuer'
import { dispatchContactsCommand } from './contacts'
import { dispatchTokenAllowancesCommand } from './token_allowances'
import { dispatchWebhooksCommand } from './webhooks'
import { dispatchStableBalanceCommand } from './stable_balance'

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/** A registered CLI command. */
interface CommandDef {
  name: string
  description: string
  run: (sdk: BreezSdkInterface, tokenIssuer: TokenIssuerInterface, args: string[]) => Promise<string>
}

// ---------------------------------------------------------------------------
// Argument parsing helpers
// ---------------------------------------------------------------------------

/**
 * Parse a named flag value from args. Returns the value after the flag, or undefined.
 * Supports both --long-name and -short forms.
 */
function parseFlag(args: string[], ...flags: string[]): string | undefined {
  for (const flag of flags) {
    const idx = args.indexOf(flag)
    if (idx !== -1 && idx + 1 < args.length) {
      return args[idx + 1]
    }
  }
  return undefined
}

/**
 * Check if a boolean flag is present in the argument array.
 */
function hasFlag(args: string[], ...flags: string[]): boolean {
  return flags.some(f => args.includes(f))
}

/**
 * Collect the arguments that are not a flag or a flag's value. `booleanFlags`
 * lists the flags that stand alone, so the argument after them is positional.
 */
function positionalArgs(args: string[], booleanFlags: string[] = []): string[] {
  const positional: string[] = []
  for (let i = 0; i < args.length; i++) {
    if (!args[i].startsWith('-')) {
      positional.push(args[i])
    } else if (!booleanFlags.includes(args[i])) {
      i++
    }
  }
  return positional
}

/**
 * Parse an optional numeric flag. Returns undefined if not provided.
 */
function parseNumericFlag(args: string[], ...flags: string[]): number | undefined {
  const val = parseFlag(args, ...flags)
  if (val === undefined) return undefined
  const num = parseInt(val, 10)
  if (isNaN(num)) return undefined
  return num
}

/**
 * Parse an optional bigint flag. Returns undefined if not provided.
 */
function parseBigIntFlag(args: string[], ...flags: string[]): bigint | undefined {
  const val = parseFlag(args, ...flags)
  if (val === undefined) return undefined
  try {
    return BigInt(val)
  } catch {
    return undefined
  }
}

/**
 * Parse a multi-value flag (comma-separated). Returns undefined if not provided.
 */
function parseMultiFlag(args: string[], ...flags: string[]): string[] | undefined {
  const val = parseFlag(args, ...flags)
  if (val === undefined) return undefined
  return val.split(',').map(s => s.trim()).filter(s => s.length > 0)
}

/**
 * Split a command line string into arguments, handling double-quoted strings.
 */
export function splitArgs(line: string): string[] {
  const args: string[] = []
  let current = ''
  let inQuote = false

  for (const ch of line) {
    if (ch === '"') {
      inQuote = !inQuote
    } else if (ch === ' ' && !inQuote) {
      if (current.length > 0) {
        args.push(current)
        current = ''
      }
    } else {
      current += ch
    }
  }
  if (current.length > 0) {
    args.push(current)
  }
  return args
}

// ---------------------------------------------------------------------------
// Command Names (used for help and completion)
// ---------------------------------------------------------------------------

export const COMMAND_NAMES = [
  'get-info',
  'get-payment',
  'fetch-lightning-send-status',
  'sync',
  'list-payments',
  'receive',
  'pay',
  'pay-batch',
  'lnurl-pay',
  'lnurl-withdraw',
  'lnurl-auth',
  'claim-htlc-payment',
  'fetch-htlc-payments',
  'claim-deposit',
  'fetch-claim-deposit-quote',
  'parse',
  'refund-deposit',
  'list-unclaimed-deposits',
  'buy-bitcoin',
  'bridging',
  'check-lightning-address-available',
  'get-lightning-address',
  'register-lightning-address',
  'authorize-lightning-address-transfer',
  'claim-lightning-address-transfer',
  'delete-lightning-address',
  'list-fiat-currencies',
  'list-fiat-rates',
  'recommended-fees',
  'get-tokens-metadata',
  'fetch-conversion-limits',
  'get-user-settings',
  'set-user-settings',
  'get-spark-status',
  'advanced',
  'issuer',
  'contacts',
  'token-allowances',
  'pull-payment',
  'webhooks',
  'stable-balance',
]

// ---------------------------------------------------------------------------
// Command Registry
// ---------------------------------------------------------------------------

export function buildCommandRegistry(): Map<string, CommandDef> {
  const registry = new Map<string, CommandDef>()

  const commands: CommandDef[] = [
    { name: 'get-info', description: 'Get balance information', run: handleGetInfo },
    { name: 'get-payment', description: 'Get the payment with the given ID', run: handleGetPayment },
    { name: 'fetch-lightning-send-status', description: 'Fetch the status of a Lightning payment of a Bolt11 invoice from the operators', run: handleFetchLightningSendStatus },
    { name: 'sync', description: 'Sync wallet state', run: handleSync },
    { name: 'list-payments', description: 'List payments', run: handleListPayments },
    { name: 'receive', description: 'Receive a payment', run: handleReceive },
    { name: 'pay', description: 'Pay the given payment request', run: handlePay },
    { name: 'pay-batch', description: 'Pay several recipients with one token transaction', run: handlePayBatch },
    { name: 'lnurl-pay', description: 'Pay using LNURL', run: handleLnurlPay },
    { name: 'lnurl-withdraw', description: 'Withdraw using LNURL', run: handleLnurlWithdraw },
    { name: 'lnurl-auth', description: 'Authenticate using LNURL', run: handleLnurlAuth },
    { name: 'claim-htlc-payment', description: 'Claim an HTLC payment', run: handleClaimHtlcPayment },
    { name: 'fetch-htlc-payments', description: 'Fetch the HTLC payments locked to a payment hash from the operators', run: handleFetchHtlcPayments },
    { name: 'claim-deposit', description: 'Claim an on-chain deposit', run: handleClaimDeposit },
    { name: 'fetch-claim-deposit-quote', description: 'Quote both ways of claiming a deposit', run: handleFetchClaimDepositQuote },
    { name: 'parse', description: 'Parse an input (invoice, address, LNURL)', run: handleParse },
    { name: 'refund-deposit', description: 'Refund an on-chain deposit', run: handleRefundDeposit },
    { name: 'list-unclaimed-deposits', description: 'List unclaimed on-chain deposits', run: handleListUnclaimedDeposits },
    { name: 'buy-bitcoin', description: 'Buy Bitcoin via external provider', run: handleBuyBitcoin },
    { name: 'bridging', description: 'Bridging commands (use "bridging help" for details)', run: handleBridging },
    { name: 'check-lightning-address-available', description: 'Check if a lightning address username is available', run: handleCheckLightningAddress },
    { name: 'get-lightning-address', description: 'Get registered lightning address', run: handleGetLightningAddress },
    { name: 'register-lightning-address', description: 'Register a lightning address', run: handleRegisterLightningAddress },
    { name: 'authorize-lightning-address-transfer', description: 'Authorize transferring your lightning address to another pubkey', run: handleAuthorizeLightningAddressTransfer },
    { name: 'claim-lightning-address-transfer', description: 'Claim a lightning address transfer', run: handleClaimLightningAddressTransfer },
    { name: 'delete-lightning-address', description: 'Delete lightning address', run: handleDeleteLightningAddress },
    { name: 'list-fiat-currencies', description: 'List fiat currencies', run: handleListFiatCurrencies },
    { name: 'list-fiat-rates', description: 'List available fiat rates', run: handleListFiatRates },
    { name: 'recommended-fees', description: 'Get recommended BTC fees', run: handleRecommendedFees },
    { name: 'get-tokens-metadata', description: 'Get metadata for token(s)', run: handleGetTokensMetadata },
    { name: 'fetch-conversion-limits', description: 'Fetch conversion limits for a token', run: handleFetchConversionLimits },
    { name: 'get-user-settings', description: 'Get user settings', run: handleGetUserSettings },
    { name: 'set-user-settings', description: 'Update user settings', run: handleSetUserSettings },
    { name: 'get-spark-status', description: 'Get Spark network service status', run: handleGetSparkStatus },
    { name: 'advanced', description: 'Expert-only commands (use "advanced help" for details)', run: handleAdvanced },
    { name: 'issuer', description: 'Token issuer commands (use "issuer help" for details)', run: handleIssuer },
    { name: 'contacts', description: 'Contacts commands (use "contacts help" for details)', run: handleContacts },
    { name: 'token-allowances', description: 'Token allowance commands (use "token-allowances help" for details)', run: handleTokenAllowances },
    { name: 'pull-payment', description: 'Pull a payment from a wallet that granted this wallet an allowance', run: handlePullPayment },
    { name: 'webhooks', description: 'Webhook commands (use "webhooks help" for details)', run: handleWebhooks },
    { name: 'stable-balance', description: 'Stable balance commands (use "stable-balance help" for details)', run: handleStableBalance },
  ]

  for (const cmd of commands) {
    registry.set(cmd.name, cmd)
  }

  return registry
}

/**
 * Print a help message listing all available commands.
 */
export function printHelp(registry: Map<string, CommandDef>): string {
  const lines = ['', 'Available commands:']

  const names = Array.from(registry.keys()).sort()
  for (const name of names) {
    const cmd = registry.get(name)!
    lines.push(`  ${name.padEnd(40)} ${cmd.description}`)
  }

  lines.push('')
  lines.push(`  ${'exit / quit'.padEnd(40)} Exit the CLI`)
  lines.push(`  ${'help'.padEnd(40)} Show this help message`)
  lines.push('')

  return lines.join('\n')
}

/**
 * Execute a command string against the SDK.
 *
 * @param input - The raw command line string from the user
 * @param sdk - The BreezSdkInterface instance
 * @param tokenIssuer - The TokenIssuerInterface instance
 * @param registry - The command registry
 * @returns Object with output text and whether to continue the REPL
 */
export async function executeCommand(
  input: string,
  sdk: BreezSdkInterface,
  tokenIssuer: TokenIssuerInterface,
  registry: Map<string, CommandDef>
): Promise<{ output: string; shouldContinue: boolean }> {
  const trimmed = input.trim()

  if (trimmed === '' ) {
    return { output: '', shouldContinue: true }
  }

  if (trimmed === 'exit' || trimmed === 'quit') {
    return { output: 'Goodbye!', shouldContinue: false }
  }

  if (trimmed === 'help') {
    return { output: printHelp(registry), shouldContinue: true }
  }

  const allArgs = splitArgs(trimmed)
  const cmdName = allArgs[0]
  const cmdArgs = allArgs.slice(1)

  const cmd = registry.get(cmdName)
  if (!cmd) {
    return {
      output: `Unknown command: ${cmdName}. Type 'help' for available commands.`,
      shouldContinue: true,
    }
  }

  try {
    const output = await cmd.run(sdk, tokenIssuer, cmdArgs)
    return { output, shouldContinue: true }
  } catch (error: unknown) {
    const message = error instanceof Error ? error.message : String(error)
    return { output: `Error: ${message}`, shouldContinue: true }
  }
}

// ---------------------------------------------------------------------------
// Command Handlers
// ---------------------------------------------------------------------------

// --- get-info ---

async function handleGetInfo(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  // --ensure-synced can be used as a bare flag (presence = true) or with a value
  const ensureSyncedStr = parseFlag(args, '--ensure-synced', '-e')
  let ensureSynced: boolean | undefined
  if (ensureSyncedStr === 'true' || ensureSyncedStr === 'false') {
    ensureSynced = ensureSyncedStr === 'true'
  } else if (hasFlag(args, '--ensure-synced', '-e')) {
    ensureSynced = true
  }

  const result = await sdk.getInfo({ ensureSynced })
  return formatValue(result)
}

// --- get-payment ---

async function handleGetPayment(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  if (args.length < 1) {
    return 'Usage: get-payment <payment_id>'
  }

  const result = await sdk.getPayment({ paymentId: args[0] })
  return formatValue(result)
}

// --- fetch-lightning-send-status ---

async function handleFetchLightningSendStatus(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  if (args.length < 1) {
    return 'Usage: fetch-lightning-send-status <invoice>'
  }

  const result = await sdk.fetchLightningSendStatus({ invoice: args[0] })
  return formatValue(result)
}

// --- sync ---

async function handleSync(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, _args: string[]): Promise<string> {
  const result = await sdk.syncWallet({})
  return formatValue(result)
}

// --- list-payments ---

async function handleListPayments(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const limit = parseNumericFlag(args, '--limit', '-l') ?? 10
  const offset = parseNumericFlag(args, '--offset', '-o') ?? 0
  const fromTimestamp = parseBigIntFlag(args, '--from-timestamp')
  const toTimestamp = parseBigIntFlag(args, '--to-timestamp')
  const sortAscendingStr = parseFlag(args, '--sort-ascending')
  const sortAscending = sortAscendingStr !== undefined ? sortAscendingStr === 'true' : undefined

  // Type filter: --type-filter or -t (comma-separated)
  const typeFilterStr = parseMultiFlag(args, '--type-filter', '-t')
  const typeFilter: PaymentType[] | undefined = typeFilterStr?.map(s => {
    switch (s.toLowerCase()) {
      case 'send': return PaymentType.Send
      case 'receive': return PaymentType.Receive
      default: return undefined
    }
  }).filter((v): v is PaymentType => v !== undefined)

  // Status filter: --status-filter or -s (comma-separated)
  const statusFilterStr = parseMultiFlag(args, '--status-filter', '-s')
  const statusFilter: PaymentStatus[] | undefined = statusFilterStr?.map(s => {
    switch (s.toLowerCase()) {
      case 'completed': return PaymentStatus.Completed
      case 'pending': return PaymentStatus.Pending
      case 'failed': return PaymentStatus.Failed
      default: return undefined
    }
  }).filter((v): v is PaymentStatus => v !== undefined)

  // Asset filter: --asset-filter or -a
  const assetFilterStr = parseFlag(args, '--asset-filter', '-a')
  let assetFilter: AssetFilter | undefined
  if (assetFilterStr) {
    if (assetFilterStr.toLowerCase() === 'bitcoin') {
      assetFilter = new AssetFilter.Bitcoin()
    } else if (assetFilterStr.toLowerCase() === 'token') {
      const assetTokenId = parseFlag(args, '--asset-token-id')
      assetFilter = new AssetFilter.Token({ tokenIdentifier: assetTokenId })
    }
  }

  // Payment details filter
  const sparkHtlcStatusFilterStr = parseMultiFlag(args, '--spark-htlc-status-filter')
  const txHash = parseFlag(args, '--tx-hash')
  const txType = parseFlag(args, '--tx-type')

  let paymentDetailsFilter: PaymentDetailsFilter[] | undefined
  if (sparkHtlcStatusFilterStr || txHash || txType) {
    paymentDetailsFilter = []
    if (sparkHtlcStatusFilterStr) {
      const htlcStatuses = sparkHtlcStatusFilterStr.map(s => {
        switch (s.toLowerCase()) {
          case 'waitingforpreimage': return SparkHtlcStatus.WaitingForPreimage
          case 'preimageshared': return SparkHtlcStatus.PreimageShared
          case 'returned': return SparkHtlcStatus.Returned
          default: return undefined
        }
      }).filter((v): v is SparkHtlcStatus => v !== undefined)
      paymentDetailsFilter.push(new PaymentDetailsFilter.Spark({
        htlcStatus: htlcStatuses.length > 0 ? htlcStatuses : undefined,
        conversionRefundNeeded: undefined,
      }))
    }
    if (txHash) {
      paymentDetailsFilter.push(new PaymentDetailsFilter.Token({
        txHash,
        txType: undefined,
        conversionRefundNeeded: undefined,
      }))
    }
    if (txType) {
      let parsedTxType: TokenTransactionType | undefined
      switch (txType.toLowerCase()) {
        case 'transfer': parsedTxType = TokenTransactionType.Transfer; break
        case 'mint': parsedTxType = TokenTransactionType.Mint; break
        case 'burn': parsedTxType = TokenTransactionType.Burn; break
        default: parsedTxType = undefined
      }
      paymentDetailsFilter.push(new PaymentDetailsFilter.Token({
        txType: parsedTxType,
        txHash: undefined,
        conversionRefundNeeded: undefined,
      }))
    }
  }

  const result = await sdk.listPayments({
    limit,
    offset,
    typeFilter,
    statusFilter,
    assetFilter,
    paymentDetailsFilter,
    fromTimestamp,
    toTimestamp,
    sortAscending,
  })
  return formatValue(result)
}

// --- receive ---

async function handleReceive(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const method = parseFlag(args, '--method', '-m')
  if (!method) {
    return 'Usage: receive -m <method> [options]\nMethods: sparkaddress, sparkinvoice, bitcoin, bolt11, crosschain\n\nOptions:\n  -d, --description <desc>       Optional description\n  -a, --amount <amount>          Amount in sats or token base units\n  -t, --token-identifier <id>    Token identifier (sparkinvoice/crosschain)\n  -e, --expiry-secs <secs>       Expiry time in seconds from now\n  -s, --sender-public-key <key>  Sender public key (sparkinvoice only)\n  --hodl                         Create a HODL invoice (bolt11 only)\n  --preimage <hex>               Preimage (hex) for bolt11 invoice (conflicts with --hodl)\n  --description-hash <hex>       Description hash (hex SHA-256) for bolt11 invoice (conflicts with -d)\n  --fees-included                Deduct a partner fee from the amount (bolt11 only)\n  --cross-chain-max-slippage-bps   Max slippage bps (crosschain)\n  --cross-chain-fees-included      Deduct fees from amount (crosschain)\n  --cross-chain-target-overpay-bps Overpay buffer bps (crosschain)\n  --cross-chain-to-bitcoin         Deliver as Bitcoin instead of stable token\n  --cross-chain-refund-address <addr> Payer refund address (crosschain)'
  }

  const description = parseFlag(args, '--description', '-d')
  const amountStr = parseFlag(args, '--amount', '-a')
  const tokenIdentifier = parseFlag(args, '--token-identifier', '-t')
  const expirySecsStr = parseFlag(args, '--expiry-secs', '-e')
  const senderPublicKey = parseFlag(args, '--sender-public-key', '-s')
  const hodl = hasFlag(args, '--hodl')
  const callerPreimage = parseFlag(args, '--preimage')
  const descriptionHash = parseFlag(args, '--description-hash')
  const newAddress = hasFlag(args, '--new-address')
  const feesIncluded = hasFlag(args, '--fees-included')
  const crossChainMaxSlippageBps = parseNumericFlag(args, '--cross-chain-max-slippage-bps')
  const crossChainFeesIncluded = hasFlag(args, '--cross-chain-fees-included')
  const crossChainTargetOverpayBps = parseNumericFlag(args, '--cross-chain-target-overpay-bps')
  const crossChainToBitcoin = hasFlag(args, '--cross-chain-to-bitcoin')
  const crossChainRefundAddress = parseFlag(args, '--cross-chain-refund-address')
  const routeIndex = parseNumericFlag(args, '--route')

  const amount = amountStr !== undefined ? BigInt(amountStr) : undefined
  const expirySecs = expirySecsStr !== undefined ? parseInt(expirySecsStr, 10) : undefined

  let paymentMethod: InstanceType<typeof ReceivePaymentMethod.SparkAddress>
    | InstanceType<typeof ReceivePaymentMethod.SparkInvoice>
    | InstanceType<typeof ReceivePaymentMethod.BitcoinAddress>
    | InstanceType<typeof ReceivePaymentMethod.Bolt11Invoice>
    | InstanceType<typeof ReceivePaymentMethod.CrossChain>

  const lines: string[] = []

  switch (method.toLowerCase()) {
    case 'sparkaddress':
      paymentMethod = new ReceivePaymentMethod.SparkAddress()
      break

    case 'sparkinvoice': {
      // Compute expiry time as UNIX timestamp from expiry_secs offset
      let expiryTime: bigint | undefined
      if (expirySecs !== undefined) {
        const nowSecs = BigInt(Math.floor(Date.now() / 1000))
        expiryTime = nowSecs + BigInt(expirySecs)
      }

      paymentMethod = new ReceivePaymentMethod.SparkInvoice({
        amount,
        tokenIdentifier,
        expiryTime,
        description,
        senderPublicKey,
      })
      break
    }

    case 'bitcoin':
      paymentMethod = new ReceivePaymentMethod.BitcoinAddress({ newAddress })
      break

    case 'bolt11': {
      if (hodl && callerPreimage) {
        return 'Error: --hodl and --preimage are mutually exclusive'
      }
      if (description && descriptionHash) {
        return 'Error: --description and --description-hash are mutually exclusive'
      }

      let paymentHash: string | undefined

      if (hodl) {
        // Generate a random preimage and compute payment hash
        const preimageBytes = generateRandomBytes(32)
        const preimage = bytesToHex(preimageBytes)
        const hashBytes = sha256Hash(preimageBytes)
        paymentHash = bytesToHex(hashBytes)

        lines.push(`HODL invoice preimage: ${preimage}`)
        lines.push(`Payment hash: ${paymentHash}`)
        lines.push('Save the preimage! Use `claim-htlc-payment` with it to settle.')
      }

      const amountSats = amount !== undefined ? amount : undefined
      paymentMethod = new ReceivePaymentMethod.Bolt11Invoice({
        description: descriptionHash
          ? new Bolt11InvoiceDescription.Hash({ hash: descriptionHash })
          : new Bolt11InvoiceDescription.Memo({ memo: description ?? '' }),
        amountSats,
        expirySecs,
        paymentHash,
        receiverIdentityPublicKey: undefined,
        preimage: callerPreimage,
        feePolicy: feesIncluded ? FeePolicy.FeesIncluded : undefined,
      })
      break
    }

    case 'crosschain': {
      if (amount === undefined) {
        return 'Error: --amount is required for cross-chain receive'
      }
      if (crossChainToBitcoin && tokenIdentifier) {
        return 'Error: --cross-chain-to-bitcoin conflicts with --token-identifier'
      }
      const filter = new CrossChainRouteFilter.Receive({ contractAddress: undefined, deliveryMethod: undefined })
      const routeResult = await selectCrossChainRoute(sdk, filter, routeIndex)
      lines.push(routeResult.message)

      const feeMode = crossChainFeesIncluded
        ? CrossChainFeeMode.FeesIncluded
        : undefined
      const destination = crossChainToBitcoin
        ? new SparkAsset.Bitcoin()
        : tokenIdentifier
          ? new SparkAsset.Token({ tokenIdentifier })
          : undefined

      paymentMethod = new ReceivePaymentMethod.CrossChain({
        route: routeResult.route,
        amount,
        destination,
        feeMode,
        maxSlippageBps: crossChainMaxSlippageBps,
        targetOverpayBps: crossChainTargetOverpayBps,
        refundAddress: crossChainRefundAddress,
      })
      break
    }

    default:
      return `Invalid payment method: ${method}\nAvailable methods: sparkaddress, sparkinvoice, bitcoin, bolt11, crosschain`
  }

  const result = await sdk.receivePayment({ paymentMethod })

  if (result.fee.tag === ReceiveFee_Tags.Fixed && result.fee.inner.amount > 0) {
    lines.push(`Prepared payment requires fee of ${result.fee.inner.amount} sats/token base units`)
    lines.push('')
  } else if (result.fee.tag === ReceiveFee_Tags.Rate) {
    const { bps, fixedSats } = result.fee.inner
    lines.push(`Prepared payment requires fee of ${bps} bps of the amount sent plus ${fixedSats} sats`)
    lines.push('')
  }
  lines.push(formatValue(result))
  return lines.join('\n')
}

// --- pay ---

async function handlePay(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const paymentRequestInput = parseFlag(args, '--payment-request', '-r')
  if (!paymentRequestInput) {
    return 'Usage: pay -r <payment_request> [-a <amount>] [-t <token_identifier>] [-i <idempotency_key>] [--from-bitcoin] [--from-token <token_id>] [-s <max_slippage_bps>] [--cross-chain-max-slippage-bps <bps>] [--fees-included]'
  }

  const amount = parseBigIntFlag(args, '--amount', '-a')
  const tokenIdentifier = parseFlag(args, '--token-identifier', '-t')
  const idempotencyKey = parseFlag(args, '--idempotency-key', '-i')
  const convertFromBitcoin = hasFlag(args, '--from-bitcoin')
  const convertFromTokenIdentifier = parseFlag(args, '--from-token')
  const maxSlippageBps = parseNumericFlag(args, '--convert-max-slippage-bps', '-s')
  const crossChainMaxSlippageBps = parseNumericFlag(args, '--cross-chain-max-slippage-bps')
  const routeIndex = parseNumericFlag(args, '--route')
  const feesIncluded = hasFlag(args, '--fees-included')

  // Build conversion options
  let conversionOptions: ConversionOptions | undefined

  if (convertFromBitcoin) {
    conversionOptions = ConversionOptions.create({
      conversionType: new ConversionType.FromBitcoin(),
      maxSlippageBps,
      completionTimeoutSecs: undefined,
    })
  } else if (convertFromTokenIdentifier) {
    conversionOptions = ConversionOptions.create({
      conversionType: new ConversionType.ToBitcoin({
        fromTokenIdentifier: convertFromTokenIdentifier,
      }),
      maxSlippageBps,
      completionTimeoutSecs: undefined,
    })
  }

  const feePolicy = feesIncluded ? FeePolicy.FeesIncluded : undefined

  const lines: string[] = []

  // Check if the input is a cross-chain address. If so, we need
  // route selection before we can prepare.
  let paymentRequest: InstanceType<typeof PaymentRequest.Input>
    | InstanceType<typeof PaymentRequest.CrossChain>
  const parsed = await sdk.parse(paymentRequestInput)
  if (parsed.tag === InputType_Tags.CrossChainAddress) {
    const addressDetails: CrossChainAddressDetails = parsed.inner[0]
    const routeResult = await selectCrossChainRoute(
      sdk,
      new CrossChainRouteFilter.Send({ addressDetails, deliveryMethod: undefined }),
      routeIndex,
    )
    lines.push(routeResult.message)
    paymentRequest = new PaymentRequest.CrossChain({
      address: addressDetails.address,
      route: routeResult.route,
      maxSlippageBps: crossChainMaxSlippageBps,
      targetOverpayBps: undefined,
    })
  } else {
    paymentRequest = new PaymentRequest.Input({ input: paymentRequestInput })
  }

  const prepareResponse = await sdk.prepareSendPayment({
    paymentRequest,
    amount,
    tokenIdentifier,
    conversionOptions,
    feePolicy,
  })

  // Show conversion estimate if present
  if (prepareResponse.conversionEstimate) {
    const est = prepareResponse.conversionEstimate
    const isFromBitcoin = est.options?.conversionType?.tag === 'FromBitcoin'
    const units = isFromBitcoin ? 'sats' : 'token base units'
    lines.push(`Estimated conversion of ${est.amount} ${units} with a ${est.fee} ${units} fee`)
  }

  // Show cross-chain quote details
  if (prepareResponse.paymentMethod?.tag === SendPaymentMethod_Tags.CrossChainAddress) {
    const pm = prepareResponse.paymentMethod.inner
    const serviceFeeAsset = serviceFeeDenomination(pm.serviceFeeAsset, pm.serviceFeeAssetDecimals)
    const denomination = tokenIdentifier || prepareResponse.tokenIdentifier ? 'token base units' : 'sats'
    lines.push(
      `Cross-chain send: ${pm.amountIn} ${denomination} (~${pm.assetAmountIn} ${pm.route.asset})` +
      ` -> ~${pm.estimatedOut} ${pm.route.asset} on ${pm.route.chain} to ${pm.recipientAddress}`
    )
    lines.push(`Fee (total, in ${pm.route.asset}): ${pm.feeAmount}`)
    lines.push(`Service fee: ${pm.serviceFeeAmount} ${serviceFeeAsset}`)
    lines.push(`Source transfer fee: ${pm.sourceTransferFeeSats} sats`)
  }

  // Determine payment options based on the payment method type
  let options: InstanceType<typeof SendPaymentOptions.BitcoinAddress>
    | InstanceType<typeof SendPaymentOptions.Bolt11Invoice>
    | InstanceType<typeof SendPaymentOptions.SparkAddress>
    | undefined

  if (prepareResponse.paymentMethod?.tag === SendPaymentMethod_Tags.BitcoinAddress) {
    const feeQuote = prepareResponse.paymentMethod.inner.feeQuote
    const fastFee = feeQuote.speedFast.userFeeSat + feeQuote.speedFast.l1BroadcastFeeSat
    const mediumFee = feeQuote.speedMedium.userFeeSat + feeQuote.speedMedium.l1BroadcastFeeSat
    const slowFee = feeQuote.speedSlow.userFeeSat + feeQuote.speedSlow.l1BroadcastFeeSat
    lines.push(`Fee options:`)
    lines.push(`  1. Fast: ${fastFee} sats`)
    lines.push(`  2. Medium: ${mediumFee} sats`)
    lines.push(`  3. Slow: ${slowFee} sats`)
    lines.push(`Using Medium speed by default. (In interactive mode, user would choose.)`)
    options = new SendPaymentOptions.BitcoinAddress({
      confirmationSpeed: OnchainConfirmationSpeed.Medium,
    })
  } else if (prepareResponse.paymentMethod?.tag === SendPaymentMethod_Tags.Bolt11Invoice) {
    const pm = prepareResponse.paymentMethod.inner
    if (pm.sparkTransferFeeSats !== undefined && pm.sparkTransferFeeSats !== null) {
      lines.push(`Spark transfer fee: ${pm.sparkTransferFeeSats} sats`)
      lines.push(`Lightning fee: ${pm.lightningFeeSats} sats`)
      lines.push(`Using Lightning by default.`)
    }
    options = new SendPaymentOptions.Bolt11Invoice({
      preferSpark: false,
      completionTimeoutSecs: 0,
    })
  } else if (prepareResponse.paymentMethod?.tag === SendPaymentMethod_Tags.SparkAddress) {
    const pm = prepareResponse.paymentMethod.inner
    // HTLC options are only valid for Bitcoin payments, not token payments
    const isTokenPayment = pm.tokenIdentifier !== undefined && pm.tokenIdentifier !== null

    if (!isTokenPayment) {
      // Check for HTLC flags
      const htlcPaymentHash = parseFlag(args, '--htlc-payment-hash')
      const htlcExpiry = parseNumericFlag(args, '--htlc-expiry-secs')

      if (htlcPaymentHash) {
        options = new SendPaymentOptions.SparkAddress({
          htlcOptions: {
            paymentHash: htlcPaymentHash,
            expiryDurationSecs: BigInt(htlcExpiry ?? 3600),
          },
        })
        lines.push(`Creating HTLC transfer with payment hash: ${htlcPaymentHash}`)
      }
    }
  }

  const sendResponse = await sdk.sendPayment({
    prepareResponse,
    options,
    idempotencyKey,
  })

  lines.push(formatValue(sendResponse))
  return lines.join('\n')
}

// --- pay-batch ---

function parseBatchRecipient(s: string): BatchRecipient {
  const parts = s.split(':')
  const paymentRequest = parts[0]
  if (!paymentRequest) {
    throw new Error(`Missing payment request in '${s}'`)
  }
  const amountStr = parts.length > 1 ? parts[1] : undefined
  let amount: bigint | undefined
  if (amountStr !== undefined && amountStr !== '') {
    const parsed = Number(amountStr)
    if (isNaN(parsed)) {
      throw new Error(`Invalid amount '${amountStr}': must be a valid number`)
    }
    amount = BigInt(amountStr)
  }
  const tokenId = parts.length > 2 ? parts[2] : undefined
  const tokenIdentifier = tokenId !== undefined && tokenId !== '' ? tokenId : undefined
  if (parts.length > 3) {
    throw new Error(
      `Invalid recipient '${s}'. Expected 'payment_request[:amount[:token_identifier]]'`
    )
  }
  return { paymentRequest, amount, tokenIdentifier }
}

function parseRepeatedFlag(args: string[], ...flags: string[]): string[] {
  const values: string[] = []
  for (let i = 0; i < args.length; i++) {
    if (flags.includes(args[i]) && i + 1 < args.length) {
      values.push(args[i + 1])
      i++
    }
  }
  return values
}

async function handlePayBatch(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const recipientArgs = parseRepeatedFlag(args, '-r', '--recipient')
  if (recipientArgs.length === 0) {
    return 'Usage: pay-batch -r <recipient> [-r <recipient> ...]\n' +
      'Each recipient: payment_request[:amount[:token_identifier]]'
  }

  const recipients: BatchRecipient[] = recipientArgs.map(parseBatchRecipient)

  const prepareResponse = await sdk.prepareSendBatch({ recipients })

  const lines: string[] = []
  for (const total of prepareResponse.totals) {
    const asset = total.tokenIdentifier ?? 'sats'
    lines.push(`Sending ${total.amount} base units of ${asset}`)
  }

  const response = await sdk.sendBatch({ prepareResponse })

  lines.push(formatValue(response.payments))
  return lines.join('\n')
}

// --- lnurl-pay ---

async function handleLnurlPay(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  // The first positional argument is the LNURL/lightning address
  const positional = positionalArgs(args, ['--fees-included'])
  const flagArgs = args

  if (positional.length < 1) {
    return 'Usage: lnurl-pay <lnurl_or_address> [-a <amount>] [-c <comment>] [-v <true/false>] [-i <idempotency_key>] [-t <token_identifier>] [--from-token <token_id>] [-s <max_slippage_bps>] [--fees-included]'
  }

  const lnurl = positional[0]
  const comment = parseFlag(flagArgs, '--comment', '-c')
  const validateStr = parseFlag(flagArgs, '--validate', '-v')
  const validateSuccessUrl = validateStr !== undefined ? validateStr === 'true' : undefined
  const idempotencyKey = parseFlag(flagArgs, '--idempotency-key', '-i')
  const tokenIdentifier = parseFlag(flagArgs, '--token-identifier', '-t')
  const convertFromTokenIdentifier = parseFlag(flagArgs, '--from-token')
  const maxSlippageBps = parseNumericFlag(flagArgs, '--convert-max-slippage-bps', '-s')
  const feesIncluded = hasFlag(flagArgs, '--fees-included')

  // Build conversion options
  let conversionOptions: ConversionOptions | undefined

  if (convertFromTokenIdentifier) {
    conversionOptions = ConversionOptions.create({
      conversionType: new ConversionType.ToBitcoin({
        fromTokenIdentifier: convertFromTokenIdentifier,
      }),
      maxSlippageBps,
      completionTimeoutSecs: undefined,
    })
  }

  const feePolicy = feesIncluded ? FeePolicy.FeesIncluded : undefined

  const input = await sdk.parse(lnurl)

  let payRequest: unknown
  if (input.tag === InputType_Tags.LightningAddress) {
    payRequest = input.inner[0].payRequest
  } else if (input.tag === InputType_Tags.LnurlPay) {
    payRequest = input.inner[0]
  } else {
    return 'Error: Input is not an LNURL-pay or lightning address'
  }

  const lines: string[] = []

  // In the Rust CLI, this prompts for amount interactively.
  // Since we cannot prompt interactively in a single command, require amount as a flag.
  const amountStr = parseFlag(flagArgs, '--amount', '-a')
  if (!amountStr) {
    lines.push(formatValue(payRequest))
    lines.push('')
    const unitHint = tokenIdentifier ? ' (in token base units)' : ''
    lines.push(`Please provide amount with -a flag${unitHint}: lnurl-pay <lnurl> -a <amount>`)
    return lines.join('\n')
  }

  const amount = BigInt(amountStr)

  const prepareResponse = await sdk.prepareLnurlPay({
    amount,
    payRequest: payRequest as any,
    comment,
    validateSuccessActionUrl: validateSuccessUrl,
    tokenIdentifier,
    conversionOptions,
    feePolicy,
  })

  if (prepareResponse.conversionEstimate) {
    const est = prepareResponse.conversionEstimate
    lines.push(`Estimated conversion of ${est.amount} token base units with a ${est.fee} token base units fee`)
  }

  lines.push(`Prepared payment: fees = ${prepareResponse.feeSats} sats`)

  const result = await sdk.lnurlPay({
    prepareResponse,
    idempotencyKey,
  })

  lines.push(formatValue(result))
  return lines.join('\n')
}

// --- lnurl-withdraw ---

async function handleLnurlWithdraw(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const positional = positionalArgs(args)

  if (positional.length < 1) {
    return 'Usage: lnurl-withdraw <lnurl> [-a <amount_sats>] [--timeout <secs>]'
  }

  const lnurl = positional[0]
  const timeoutStr = parseFlag(args, '--timeout', '-t')
  const completionTimeoutSecs = timeoutStr !== undefined ? parseInt(timeoutStr, 10) : undefined

  const input = await sdk.parse(lnurl)
  if (input.tag !== InputType_Tags.LnurlWithdraw) {
    return 'Error: Input is not an LNURL-withdraw'
  }

  const withdrawRequest = input.inner[0]
  const lines: string[] = []

  // In the Rust CLI, this prompts for amount. Here we require it as a flag.
  const amountSatsStr = parseFlag(args, '--amount', '-a')
  if (!amountSatsStr) {
    lines.push(formatValue(withdrawRequest))
    lines.push('')
    const minWithdrawable = Number((withdrawRequest.minWithdrawable + 999n) / 1000n)
    const maxWithdrawable = Number(withdrawRequest.maxWithdrawable / 1000n)
    lines.push(`Please provide amount with -a flag (min ${minWithdrawable} sat, max ${maxWithdrawable} sat)`)
    return lines.join('\n')
  }

  const amountSats = BigInt(amountSatsStr)

  const result = await sdk.lnurlWithdraw({
    amountSats,
    withdrawRequest,
    completionTimeoutSecs,
  })

  lines.push(formatValue(result))
  return lines.join('\n')
}

// --- lnurl-auth ---

async function handleLnurlAuth(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  if (args.length < 1) {
    return 'Usage: lnurl-auth <lnurl>'
  }

  const input = await sdk.parse(args[0])
  if (input.tag !== InputType_Tags.LnurlAuth) {
    return 'Error: Input is not an LNURL-auth'
  }

  const authRequest = input.inner[0]
  const action = authRequest.action ?? 'auth'
  const lines: string[] = []
  lines.push(`Authenticating with ${authRequest.domain} (action: ${action})`)

  const result = await sdk.lnurlAuth(authRequest)
  lines.push(formatValue(result))
  return lines.join('\n')
}

// --- claim-htlc-payment ---

async function handleClaimHtlcPayment(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const positional = positionalArgs(args)
  if (positional.length < 1) {
    return 'Usage: claim-htlc-payment <preimage> [--transfer-id <id>] [--min-amount-sats <sats>]'
  }

  const transferId = parseFlag(args, '--transfer-id')
  const minAmountStr = parseFlag(args, '--min-amount-sats')
  const minAmountSats = minAmountStr && /^\d+$/.test(minAmountStr) ? BigInt(minAmountStr) : undefined
  if (minAmountSats === undefined && args.some((arg) => arg.startsWith('--min-amount-sats'))) {
    return 'Invalid minimum amount'
  }
  const result = await sdk.claimHtlcPayment({ preimage: positional[0], transferId, minAmountSats })
  return formatValue(result)
}

// --- fetch-htlc-payments ---

async function handleFetchHtlcPayments(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  if (args.length < 1) {
    return 'Usage: fetch-htlc-payments <payment_hash>'
  }

  const result = await sdk.fetchHtlcPayments({ paymentHash: args[0] })
  return formatValue(result)
}

// --- claim-deposit ---

async function handleClaimDeposit(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const positional = positionalArgs(args)
  if (positional.length < 2) {
    return 'Usage: claim-deposit <txid> <vout> [--fee-sat N] [--sat-per-vbyte N | --recommended-fee-leeway N] [--proportional-ppm N]'
  }

  const txid = positional[0]
  const vout = parseInt(positional[1], 10)
  if (isNaN(vout)) {
    return `Invalid vout: ${positional[1]}`
  }

  const feeSatStr = parseFlag(args, '--fee-sat')
  const satPerVbyteStr = parseFlag(args, '--sat-per-vbyte')
  const recommendedFeeLeewayStr = parseFlag(args, '--recommended-fee-leeway')
  const proportionalPpmStr = parseFlag(args, '--proportional-ppm')
  const proportionalPpm = proportionalPpmStr !== undefined ? Number(proportionalPpmStr) : undefined

  const maxFeeResult = claimMaxFee(
    feeSatStr !== undefined ? BigInt(feeSatStr) : undefined,
    satPerVbyteStr !== undefined ? BigInt(satPerVbyteStr) : undefined,
    recommendedFeeLeewayStr !== undefined ? BigInt(recommendedFeeLeewayStr) : undefined,
    proportionalPpm,
  )
  if (typeof maxFeeResult === 'string') {
    return maxFeeResult
  }

  const result = await sdk.claimDeposit({
    txid,
    vout,
    maxFee: maxFeeResult,
  })
  return formatValue(result)
}

// --- fetch-claim-deposit-quote ---

async function handleFetchClaimDepositQuote(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const positional = positionalArgs(args)
  if (positional.length < 2) {
    return 'Usage: fetch-claim-deposit-quote <txid> <vout>'
  }

  const txid = positional[0]
  const vout = parseInt(positional[1], 10)
  if (isNaN(vout)) {
    return `Invalid vout: ${positional[1]}`
  }

  const result = await sdk.fetchClaimDepositQuote({ txid, vout })
  return formatValue(result)
}

// --- parse ---

async function handleParse(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  if (args.length < 1) {
    return 'Usage: parse <input>'
  }

  const result = await sdk.parse(args[0])
  return formatValue(result)
}

// --- refund-deposit ---

async function handleRefundDeposit(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const positional = positionalArgs(args)
  if (positional.length < 3) {
    return 'Usage: refund-deposit <txid> <vout> <destination_address> [--fee-sat N | --sat-per-vbyte N]'
  }

  const txid = positional[0]
  const vout = parseInt(positional[1], 10)
  if (isNaN(vout)) {
    return `Invalid vout: ${positional[1]}`
  }
  const destinationAddress = positional[2]

  const feeSatStr = parseFlag(args, '--fee-sat')
  const satPerVbyteStr = parseFlag(args, '--sat-per-vbyte')

  if (feeSatStr !== undefined && satPerVbyteStr !== undefined) {
    return 'Cannot specify both --fee-sat and --sat-per-vbyte'
  }

  let fee: Fee
  if (feeSatStr !== undefined) {
    fee = new Fee.Fixed({ amount: BigInt(feeSatStr) })
  } else if (satPerVbyteStr !== undefined) {
    fee = new Fee.Rate({ satPerVbyte: BigInt(satPerVbyteStr) })
  } else {
    return 'Must specify either --fee-sat or --sat-per-vbyte'
  }

  const result = await sdk.refundDeposit({
    txid,
    vout,
    destinationAddress,
    fee,
  })
  return formatValue(result)
}

// --- list-unclaimed-deposits ---

async function handleListUnclaimedDeposits(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, _args: string[]): Promise<string> {
  const result = await sdk.listUnclaimedDeposits({})
  return formatValue(result)
}

// --- buy-bitcoin ---

async function handleBuyBitcoin(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const provider = parseFlag(args, '--provider') ?? 'moonpay'
  const amountSat = parseBigIntFlag(args, '--amount-sat')
  const amount = parseBigIntFlag(args, '--amount')
  const feesIncluded = hasFlag(args, '--fees-included')
  const sourceAmount = parseBigIntFlag(args, '--source-amount')
  const sourceCurrency = parseFlag(args, '--source-currency')
  const redirectUrl = parseFlag(args, '--redirect-url')

  if (amount !== undefined && amountSat !== undefined) {
    return 'Error: --amount and --amount-sat are mutually exclusive'
  }
  if (feesIncluded && amount === undefined) {
    return 'Error: --fees-included requires --amount'
  }
  if (sourceAmount !== undefined && sourceCurrency === undefined) {
    return 'Error: --source-amount requires --source-currency'
  }
  if (sourceCurrency !== undefined && sourceAmount === undefined) {
    return 'Error: --source-currency requires --source-amount'
  }
  if (sourceAmount !== undefined && (amountSat !== undefined || amount !== undefined)) {
    return 'Error: --source-amount conflicts with --amount-sat and --amount'
  }

  let request: InstanceType<typeof BuyBitcoinRequest.Moonpay>
    | InstanceType<typeof BuyBitcoinRequest.CashApp>
    | InstanceType<typeof BuyBitcoinRequest.MtPelerin>

  switch (provider.toLowerCase()) {
    case 'cashapp':
    case 'cash_app':
    case 'cash-app':
      if (amountSat === undefined) {
        return 'Error: --amount-sat is required when --provider is cashapp'
      }
      request = new BuyBitcoinRequest.CashApp({
        amountSats: amountSat,
      })
      break
    case 'mtpelerin':
    case 'mt_pelerin':
    case 'mt-pelerin': {
      let mtPelerinAmount: InstanceType<typeof MtPelerinAmount.Destination>
        | InstanceType<typeof MtPelerinAmount.Source>
      if (amountSat !== undefined) {
        mtPelerinAmount = new MtPelerinAmount.Destination({ amountSats: amountSat })
      } else if (sourceAmount !== undefined && sourceCurrency !== undefined) {
        mtPelerinAmount = new MtPelerinAmount.Source({ amount: sourceAmount, currency: sourceCurrency })
      } else {
        return 'Error: --amount-sat or --source-amount is required when --provider is mtpelerin'
      }
      request = new BuyBitcoinRequest.MtPelerin({
        amount: mtPelerinAmount,
      })
      break
    }
    default: {
      let delivery: InstanceType<typeof MoonpayDelivery.CrossChain>
        | InstanceType<typeof MoonpayDelivery.Bitcoin>
        | undefined
      if (amount !== undefined) {
        delivery = new MoonpayDelivery.CrossChain({
          amount,
          feeMode: feesIncluded ? CrossChainFeeMode.FeesIncluded : undefined,
        })
      } else if (amountSat !== undefined) {
        delivery = new MoonpayDelivery.Bitcoin({ amountSat })
      }
      request = new BuyBitcoinRequest.Moonpay({
        delivery,
        redirectUrl,
      })
      break
    }
  }

  const result = await sdk.buyBitcoin(request)

  const lines = [
    'Open this URL in a browser to complete the purchase:',
    result.url,
  ]
  if (result.crossChainInfo) {
    lines.push('Conversion quote:')
    lines.push(formatValue(result.crossChainInfo))
  }
  return lines.join('\n')
}

// --- bridging (delegation) ---

async function handleBridging(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  return dispatchBridgingCommand(args, sdk)
}

// --- check-lightning-address-available ---

async function handleCheckLightningAddress(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  if (args.length < 1) {
    return 'Usage: check-lightning-address-available <username>'
  }

  const result = await sdk.checkLightningAddressAvailable({ username: args[0] })
  return formatValue(result)
}

// --- get-lightning-address ---

async function handleGetLightningAddress(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, _args: string[]): Promise<string> {
  const result = await sdk.getLightningAddress()
  if (result === null || result === undefined) {
    return 'No lightning address registered'
  }
  return formatValue(result)
}

// --- register-lightning-address ---

async function handleRegisterLightningAddress(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const positional = positionalArgs(args)
  if (positional.length < 1) {
    return 'Usage: register-lightning-address <username> [-d <description>]'
  }

  const username = positional[0]
  const description = parseFlag(args, '--description', '-d')

  const result = await sdk.registerLightningAddress({
    username,
    description,
  })
  return formatValue(result)
}

// --- authorize-lightning-address-transfer ---

async function handleAuthorizeLightningAddressTransfer(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  if (args.length < 1) {
    return 'Usage: authorize-lightning-address-transfer <transferee_pubkey>'
  }

  const result = await sdk.authorizeLightningAddressTransfer({ transfereePubkey: args[0] })
  return formatValue(result)
}

// --- claim-lightning-address-transfer ---

async function handleClaimLightningAddressTransfer(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const positional = positionalArgs(args)
  if (positional.length < 1) {
    return 'Usage: claim-lightning-address-transfer <username> [<description>] --from-pubkey <pubkey> --from-signature <signature> --from-domain <domain> --from-timestamp <secs>'
  }

  const username = positional[0]
  const description = positional.length > 1 ? positional[1] : undefined
  const fromPubkey = parseFlag(args, '--from-pubkey')
  const fromSignature = parseFlag(args, '--from-signature')
  const fromDomain = parseFlag(args, '--from-domain')
  const fromTimestamp = parseFlag(args, '--from-timestamp')

  if (!fromPubkey || !fromSignature || !fromDomain || !fromTimestamp) {
    return 'Error: --from-pubkey, --from-signature, --from-domain and --from-timestamp are required'
  }

  const result = await sdk.claimLightningAddressTransfer({
    authorization: {
      username,
      pubkey: fromPubkey,
      signature: fromSignature,
      domain: fromDomain,
      timestamp: BigInt(fromTimestamp),
    },
    description,
  })
  return formatValue(result)
}

// --- delete-lightning-address ---

async function handleDeleteLightningAddress(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, _args: string[]): Promise<string> {
  await sdk.deleteLightningAddress()
  return 'Lightning address deleted'
}

// --- list-fiat-currencies ---

async function handleListFiatCurrencies(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, _args: string[]): Promise<string> {
  const result = await sdk.listFiatCurrencies()
  return formatValue(result)
}

// --- list-fiat-rates ---

async function handleListFiatRates(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, _args: string[]): Promise<string> {
  const result = await sdk.listFiatRates()
  return formatValue(result)
}

// --- recommended-fees ---

async function handleRecommendedFees(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, _args: string[]): Promise<string> {
  const result = await sdk.recommendedFees()
  return formatValue(result)
}

// --- get-tokens-metadata ---

async function handleGetTokensMetadata(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  if (args.length < 1) {
    return 'Usage: get-tokens-metadata <token_id> [<token_id2> ...]'
  }

  const result = await sdk.getTokensMetadata({ tokenIdentifiers: args })
  return formatValue(result)
}

// --- fetch-conversion-limits ---

async function handleFetchConversionLimits(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const fromBitcoin = hasFlag(args, '--from-bitcoin', '-f')
  const tokenIdentifier = parseFlag(args, '--token', '--token-identifier')

  // Also accept positional argument for token identifier
  const positional = positionalArgs(args, ['--from-bitcoin', '-f'])
  const tokenId = tokenIdentifier ?? (positional.length > 0 ? positional[0] : undefined)

  if (!tokenId) {
    return 'Usage: fetch-conversion-limits <token_id> [--from-bitcoin]\n   or: fetch-conversion-limits --token <token_id> [--from-bitcoin]'
  }

  let conversionType: InstanceType<typeof ConversionType.FromBitcoin> | InstanceType<typeof ConversionType.ToBitcoin>
  let tokenIdentifierParam: string | undefined

  if (fromBitcoin) {
    conversionType = new ConversionType.FromBitcoin()
    tokenIdentifierParam = tokenId
  } else {
    conversionType = new ConversionType.ToBitcoin({
      fromTokenIdentifier: tokenId,
    })
    tokenIdentifierParam = undefined
  }

  const result = await sdk.fetchConversionLimits({
    conversionType,
    tokenIdentifier: tokenIdentifierParam,
  })
  return formatValue(result)
}

// --- get-user-settings ---

async function handleGetUserSettings(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, _args: string[]): Promise<string> {
  const result = await sdk.getUserSettings()
  return formatValue(result)
}

// --- set-user-settings ---

async function handleSetUserSettings(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const privateModeStr = parseFlag(args, '--private', '-p', '--spark-private-mode')
  let sparkPrivateModeEnabled: boolean | undefined
  if (privateModeStr !== undefined) {
    sparkPrivateModeEnabled = privateModeStr === 'true'
  }

  const masterKey = parseFlag(args, '--master-key', '-m')
  const clearMasterKey = hasFlag(args, '--clear-master-key')

  if (masterKey !== undefined && clearMasterKey) {
    return 'Error: --master-key and --clear-master-key are mutually exclusive'
  }

  let sparkMasterIdentityPublicKey: SparkMasterIdentityPublicKey | undefined
  if (masterKey !== undefined) {
    sparkMasterIdentityPublicKey = new SparkMasterIdentityPublicKey.Set({ publicKey: masterKey })
  } else if (clearMasterKey) {
    sparkMasterIdentityPublicKey = new SparkMasterIdentityPublicKey.Unset()
  }

  await sdk.updateUserSettings({
    sparkPrivateModeEnabled,
    stableBalanceActiveLabel: undefined,
    sparkMasterIdentityPublicKey,
  })
  return 'User settings updated'
}

// --- get-spark-status ---

async function handleGetSparkStatus(_sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, _args: string[]): Promise<string> {
  const result = await getSparkStatus({ proxy: undefined })
  return formatValue(result)
}

// --- advanced (delegation) ---

async function handleAdvanced(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  return dispatchAdvancedCommand(args, sdk)
}

// --- issuer (delegation) ---

async function handleIssuer(_sdk: BreezSdkInterface, tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  return dispatchIssuerCommand(args, tokenIssuer)
}

// --- contacts (delegation) ---

async function handleContacts(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  return dispatchContactsCommand(args, sdk)
}

// --- token-allowances (delegation) ---

async function handleTokenAllowances(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  return dispatchTokenAllowancesCommand(args, sdk)
}

// --- pull-payment ---

function parsePullReceiver(s: string): PullReceiver {
  const colonIdx = s.indexOf(':')
  if (colonIdx === -1) {
    return { amount: BigInt(s), receiverAddress: undefined }
  }
  const address = s.substring(0, colonIdx)
  const amountStr = s.substring(colonIdx + 1)
  return { amount: BigInt(amountStr), receiverAddress: address || undefined }
}

async function handlePullPayment(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  const positional = positionalArgs(args)
  if (positional.length < 2) {
    return 'Usage: pull-payment <payer_address> <token_identifier> -r <[address:]amount> [-r ...]'
  }

  const payerAddress = positional[0]
  const tokenIdentifier = positional[1]
  const receiverArgs = parseRepeatedFlag(args, '-r', '--receiver')

  if (receiverArgs.length === 0) {
    return 'Error: at least one -r/--receiver is required'
  }

  const receivers: PullReceiver[] = receiverArgs.map(parsePullReceiver)

  const prepareResponse = await sdk.preparePullPayment({
    payerAddress,
    tokenIdentifier,
    receivers,
  })

  const lines: string[] = []
  lines.push(
    `Pulling ${prepareResponse.amount} base units of ${prepareResponse.tokenIdentifier} from ${prepareResponse.payerAddress}`
  )
  for (const receiver of prepareResponse.receivers) {
    lines.push(`  ${receiver.amount} to ${receiver.receiverAddress ?? ''}`)
  }

  const PULL_RETRY_INTERVAL_MS = 5000
  const PULL_RETRY_WINDOW_MS = 10 * 60 * 1000
  const deadline = Number(prepareResponse.expiryTime) * 1000 + PULL_RETRY_WINDOW_MS

  let lastResult: any
  let lastError: any

  while (true) {
    try {
      lastResult = await sdk.pullPayment({ prepareResponse })
      lastError = undefined
    } catch (e: unknown) {
      lastError = e
      lastResult = undefined
    }

    const now = Date.now()

    if (lastResult && lastResult.status !== PaymentStatus.Pending) {
      break
    }
    if (lastError) {
      const msg = lastError instanceof Error ? lastError.message : String(lastError)
      const isRetryable = msg.includes('NetworkError') || msg.includes('SparkError')
      if (!isRetryable) break
    }
    if (now >= deadline) break

    if (lastResult) {
      lines.push(`The pull ${lastResult.txHash} is pending, checking again in ${PULL_RETRY_INTERVAL_MS / 1000}s`)
    } else if (lastError) {
      const msg = lastError instanceof Error ? lastError.message : String(lastError)
      lines.push(`Sending the pull failed (${msg}), trying again in ${PULL_RETRY_INTERVAL_MS / 1000}s`)
    }

    await new Promise<void>(resolve => setTimeout(() => resolve(), PULL_RETRY_INTERVAL_MS))
  }

  if (lastError) {
    const msg = lastError instanceof Error ? lastError.message : String(lastError)
    return lines.join('\n') + '\n' + `Error: ${msg}`
  }

  lines.push(formatValue(lastResult))
  return lines.join('\n')
}

// --- webhooks (delegation) ---

async function handleWebhooks(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  return dispatchWebhooksCommand(args, sdk)
}

// --- stable-balance (delegation) ---

async function handleStableBalance(sdk: BreezSdkInterface, _tokenIssuer: TokenIssuerInterface, args: string[]): Promise<string> {
  return dispatchStableBalanceCommand(args, sdk)
}

// ---------------------------------------------------------------------------
// Claim fee helpers
// ---------------------------------------------------------------------------

function claimMaxFee(
  feeSat: bigint | undefined,
  satPerVbyte: bigint | undefined,
  recommendedFeeLeeway: bigint | undefined,
  proportionalPpm: number | undefined,
): MaxFee | string | undefined {
  if (satPerVbyte !== undefined && recommendedFeeLeeway !== undefined) {
    return 'Error: Cannot specify both sat_per_vbyte and recommended_fee_leeway'
  }
  if (satPerVbyte !== undefined) {
    return MaxFee.create({
      onchain: new MaxOnchainFee.Rate({ satPerVbyte }),
      proportionalPpm,
      fixedSats: feeSat,
    })
  }
  if (recommendedFeeLeeway !== undefined) {
    return MaxFee.create({
      onchain: new MaxOnchainFee.NetworkRecommended({
        leewaySatPerVbyte: recommendedFeeLeeway,
      }),
      proportionalPpm,
      fixedSats: feeSat,
    })
  }
  if (feeSat !== undefined) {
    return MaxFee.create({
      onchain: new MaxOnchainFee.Fixed({ amount: feeSat }),
      proportionalPpm,
    })
  }
  if (proportionalPpm !== undefined) {
    return 'Error: proportional_ppm requires fee_sat, sat_per_vbyte or recommended_fee_leeway'
  }
  return undefined
}

// ---------------------------------------------------------------------------
// Cross-chain helpers
// ---------------------------------------------------------------------------

function serviceFeeDenomination(asset: string | undefined | null, decimals: number | undefined | null): string {
  if (!asset) return 'sats'
  if (decimals != null) return `${asset} (${decimals} decimals)`
  return asset
}

function requestedAmountLabel(route: CrossChainRoutePair): string {
  if (route.requestedAmount != null) {
    return `, requests ${route.requestedAmount} base units`
  }
  return ''
}

function maybeTruncateAddress(addr: string | undefined | null): string {
  if (!addr) return ''
  if (addr.length > 12) {
    return ` (${addr.slice(0, 6)}...${addr.slice(-6)})`
  }
  return ` (${addr})`
}

async function selectCrossChainRoute(
  sdk: BreezSdkInterface,
  filter: InstanceType<typeof CrossChainRouteFilter.Send> | InstanceType<typeof CrossChainRouteFilter.Receive>,
  preferredIndex: number | undefined,
): Promise<{ route: CrossChainRoutePair; message: string }> {
  const routes: CrossChainRoutePair[] = await sdk.getCrossChainRoutes(filter)

  if (routes.length === 0) {
    throw new Error('No cross-chain routes available')
  }

  if (routes.length === 1) {
    const route = routes[0]
    const message = `Auto-selected route: ${route.asset} on ${route.chain}` +
      `${maybeTruncateAddress(route.contractAddress)} [${CrossChainProvider[route.provider] ?? route.provider}]` +
      requestedAmountLabel(route)
    return { route, message }
  }

  const routeLines = ['Available cross-chain routes:']
  for (let i = 0; i < routes.length; i++) {
    const r = routes[i]
    routeLines.push(
      `  ${i + 1}. ${r.asset} on ${r.chain}` +
      `${maybeTruncateAddress(r.contractAddress)} [${CrossChainProvider[r.provider] ?? r.provider}]` +
      requestedAmountLabel(r)
    )
  }

  const idx = (preferredIndex ?? 1) - 1
  if (idx < 0 || idx >= routes.length) {
    throw new Error(`Route selection out of range (1 to ${routes.length}). Use --route <n> to choose.`)
  }

  const route = routes[idx]
  routeLines.push(`Selected route ${idx + 1}. Use --route <n> to choose a different route.`)
  return { route, message: routeLines.join('\n') }
}
