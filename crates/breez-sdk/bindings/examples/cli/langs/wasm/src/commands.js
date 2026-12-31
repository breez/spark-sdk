'use strict'

const { Command, Option } = require('commander')
const crypto = require('crypto')
const { printValue } = require('./serialization')
const { registerAdvancedCommands } = require('./advanced')
const { registerBridgingCommands, BRIDGING_COMMAND_NAMES } = require('./bridging')
const { registerIssuerCommands } = require('./issuer')
const { registerContactsCommands } = require('./contacts')
const { registerWebhooksCommands } = require('./webhooks')
const { registerStableBalanceCommands } = require('./stable-balance')
const { registerTokenAllowanceCommands } = require('./token-allowances')

// ---------------------------------------------------------------------------
// Command names for tab completion
// ---------------------------------------------------------------------------

/**
 * All command names including subcommands, used for REPL tab completion.
 */
const COMMAND_NAMES = [
  'get-info',
  'get-payment',
  'fetch-lightning-send-status',
  'sync',
  'list-payments',
  'receive',
  'pay',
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
  ...BRIDGING_COMMAND_NAMES,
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
  'issuer token-balance',
  'issuer token-metadata',
  'issuer create-token',
  'issuer mint-token',
  'issuer burn-token',
  'issuer freeze-token',
  'issuer unfreeze-token',
  'contacts add',
  'contacts update',
  'contacts delete',
  'contacts list',
  'webhooks register',
  'webhooks unregister',
  'webhooks list',
  'stable-balance get',
  'stable-balance set',
  'stable-balance unset',
  'pay-batch',
  'pull-payment',
  'token-allowances create',
  'token-allowances revoke',
  'token-allowances list',
  'advanced recover-funds',
  'advanced check-recover-funds',
  'advanced export-unilateral-exit-state',
  'advanced import-unilateral-exit-state'
]

/**
 * Prompt the user for input via readline.
 *
 * @param {import('readline').Interface} rl - The readline interface
 * @param {string} prompt - The prompt to display
 * @returns {Promise<string>} The user's input
 */
function question(rl, prompt) {
  return new Promise((resolve) => {
    rl.question(prompt, (answer) => {
      resolve(answer)
    })
  })
}

/**
 * Prompt the user for input with a default value.
 *
 * @param {import('readline').Interface} rl - The readline interface
 * @param {string} prompt - The prompt to display
 * @param {string} defaultVal - The default value if user presses enter
 * @returns {Promise<string>} The user's input or default value
 */
async function questionWithDefault(rl, prompt, defaultVal) {
  const answer = await question(rl, prompt)
  return answer.trim() === '' ? defaultVal : answer.trim()
}

/**
 * Build the commander program with all commands registered.
 *
 * @param {() => object} getSdk - Function that returns the SDK instance
 * @param {() => object} getTokenIssuer - Function that returns the TokenIssuer instance
 * @param {() => object} getGetSparkStatus - Function that returns the getSparkStatus function
 * @param {import('readline').Interface} rl - The readline interface for interactive prompts
 * @returns {Command} The configured commander program
 */
function buildProgram(getSdk, getTokenIssuer, getGetSparkStatus, rl) {
  const program = new Command()
  program.exitOverride()
  program.name('breez-cli').description('CLI client for Breez SDK with Spark')

  // --- get-info ---
  program
    .command('get-info')
    .description('Get balance information')
    .option('-e, --ensure-synced [value]', 'Force sync')
    .action(async (options) => {
      const sdk = getSdk()
      const ensureSynced = options.ensureSynced != null
        ? options.ensureSynced === 'true' || options.ensureSynced === true
        : undefined
      const value = await sdk.getInfo({ ensureSynced })
      printValue(value)
    })

  // --- get-payment ---
  program
    .command('get-payment')
    .description('Get the payment with the given ID')
    .argument('<payment_id>', 'The ID of the payment to retrieve')
    .action(async (paymentId) => {
      const sdk = getSdk()
      const value = await sdk.getPayment({ paymentId })
      printValue(value)
    })

  // --- fetch-lightning-send-status ---
  program
    .command('fetch-lightning-send-status')
    .description('Fetch the status of this wallet\'s Lightning payment of a Bolt11 invoice from the operators')
    .argument('<invoice>', 'The Bolt11 invoice to look up')
    .action(async (invoice) => {
      const sdk = getSdk()
      const value = await sdk.fetchLightningSendStatus({ invoice })
      printValue(value)
    })

  // --- sync ---
  program
    .command('sync')
    .description('Sync wallet state')
    .action(async () => {
      const sdk = getSdk()
      const value = await sdk.syncWallet({})
      printValue(value)
    })

  // --- list-payments ---
  program
    .command('list-payments')
    .description('List payments')
    .option('-t, --type-filter <types...>', 'Filter by payment type')
    .option('-s, --status-filter <statuses...>', 'Filter by payment status')
    .option('-a, --asset-filter <filter>', 'Filter by asset (bitcoin or token:<identifier>)')
    .option('--spark-htlc-status-filter <statuses...>', 'Filter by Spark HTLC status')
    .option('--tx-hash <hash>', 'Filter by token transaction hash')
    .option('--tx-type <type>', 'Filter by token transaction type')
    .option('--from-timestamp <timestamp>', 'Only include payments created after this timestamp (inclusive)', parseInt)
    .option('--to-timestamp <timestamp>', 'Only include payments created before this timestamp (exclusive)', parseInt)
    .option('-l, --limit <number>', 'Number of payments to show', parseInt, 10)
    .option('-o, --offset <number>', 'Number of payments to skip', parseInt, 0)
    .option('--sort-ascending [value]', 'Sort payments in ascending order')
    .action(async (options) => {
      const sdk = getSdk()

      // Build payment details filter
      const paymentDetailsFilter = []
      if (options.sparkHtlcStatusFilter) {
        paymentDetailsFilter.push({
          type: 'spark',
          htlcStatus: options.sparkHtlcStatusFilter
        })
      }
      if (options.txHash) {
        paymentDetailsFilter.push({
          type: 'token',
          txHash: options.txHash
        })
      }
      if (options.txType) {
        paymentDetailsFilter.push({
          type: 'token',
          txType: options.txType
        })
      }

      // Build asset filter
      let assetFilter
      if (options.assetFilter) {
        if (options.assetFilter === 'bitcoin') {
          assetFilter = { type: 'bitcoin' }
        } else if (options.assetFilter.startsWith('token:')) {
          assetFilter = { type: 'token', tokenIdentifier: options.assetFilter.slice(6) }
        }
      }

      const sortAscending = options.sortAscending != null
        ? options.sortAscending === 'true' || options.sortAscending === true
        : undefined

      const value = await sdk.listPayments({
        typeFilter: options.typeFilter,
        statusFilter: options.statusFilter,
        assetFilter,
        paymentDetailsFilter: paymentDetailsFilter.length > 0 ? paymentDetailsFilter : undefined,
        fromTimestamp: options.fromTimestamp,
        toTimestamp: options.toTimestamp,
        limit: options.limit,
        offset: options.offset,
        sortAscending
      })
      printValue(value)
    })

  // --- receive ---
  program
    .command('receive')
    .description('Receive a payment')
    .requiredOption('-m, --method <method>', 'Payment method: sparkaddress, sparkinvoice, bitcoin, bolt11, crosschain')
    .option('-d, --description <text>', 'Optional description for the invoice')
    .option('-a, --amount <number>', 'The amount the payer should send, in sats, token base units, or (for cross-chain receive) the source asset\'s base units')
    .option('-t, --token-identifier <id>', 'Optional token identifier')
    .option('-e, --expiry-secs <seconds>', 'Optional expiry time in seconds from now', parseInt)
    .option('-s, --sender-public-key <key>', 'Optional sender public key (spark invoice only)')
    .option('--hodl', 'Create a HODL invoice (bolt11 only)', false)
    .option('--preimage <hex>', 'Preimage (hex) to create the bolt11 invoice for, instead of one the SDK generates')
    .option('--description-hash <hex>', 'Description hash (hex SHA-256) for the bolt11 invoice, instead of a description')
    .option('--new-address', 'Request a new bitcoin deposit address instead of reusing the current one', false)
    .option('--fees-included', 'Deduct a partner fee on a bolt11 invoice from the amount instead of adding it on top for the payer', false)
    .option('--cross-chain-max-slippage-bps <bps>', 'Maximum slippage in basis points for cross-chain receives (10..500)', parseInt)
    .option('--cross-chain-fees-included', 'Deduct fees from the specified amount for cross-chain receives', false)
    .option('--cross-chain-target-overpay-bps <bps>', 'Overpay buffer in basis points for cross-chain receives (0..500)', parseInt)
    .option('--cross-chain-to-bitcoin', 'Deliver a cross-chain receive as Bitcoin (sats) instead of the active stable-balance token', false)
    .option('--cross-chain-refund-address <address>', 'Payer\'s address on the route\'s chain for refunding undeliverable cross-chain deposits')
    .action(async (options) => {
      const sdk = getSdk()
      let paymentMethod

      const method = options.method.toLowerCase()

      switch (method) {
        case 'sparkaddress': {
          paymentMethod = { type: 'sparkAddress' }
          break
        }
        case 'sparkinvoice': {
          const amount = options.amount != null ? options.amount : undefined
          let expiryTime
          if (options.expirySecs != null) {
            expiryTime = Math.floor(Date.now() / 1000) + options.expirySecs
          }
          paymentMethod = {
            type: 'sparkInvoice',
            amount,
            tokenIdentifier: options.tokenIdentifier,
            expiryTime,
            description: options.description,
            senderPublicKey: options.senderPublicKey
          }
          break
        }
        case 'bitcoin': {
          paymentMethod = { type: 'bitcoinAddress', newAddress: options.newAddress || undefined }
          break
        }
        case 'bolt11': {
          if (options.hodl && options.preimage) {
            console.error('--hodl and --preimage cannot be used together')
            return
          }
          if (options.description && options.descriptionHash) {
            console.error('--description and --description-hash cannot be used together')
            return
          }

          let paymentHash
          if (options.hodl) {
            const preimageBytes = crypto.randomBytes(32)
            const preimage = preimageBytes.toString('hex')
            const hash = crypto.createHash('sha256').update(preimageBytes).digest('hex')

            console.log(`HODL invoice preimage: ${preimage}`)
            console.log(`Payment hash: ${hash}`)
            console.log("Save the preimage! Use `claim-htlc-payment` with it to settle.")

            paymentHash = hash
          }

          paymentMethod = {
            type: 'bolt11Invoice',
            description: options.descriptionHash
              ? { type: 'hash', hash: options.descriptionHash }
              : { type: 'memo', memo: options.description || '' },
            amountSats: options.amount != null ? parseInt(options.amount, 10) : undefined,
            expirySecs: options.expirySecs,
            paymentHash,
            receiverIdentityPublicKey: undefined,
            preimage: options.preimage,
            feePolicy: options.feesIncluded ? 'feesIncluded' : undefined
          }
          break
        }
        case 'crosschain': {
          if (options.amount == null) {
            throw new Error('--amount is required for cross-chain receive')
          }
          if (options.crossChainToBitcoin && options.tokenIdentifier != null) {
            throw new Error('--cross-chain-to-bitcoin and --token-identifier cannot be used together')
          }
          const route = await selectCrossChainRoute(sdk, rl, { type: 'receive', contractAddress: undefined })
          const feeMode = options.crossChainFeesIncluded ? 'feesIncluded' : undefined
          let destination
          if (options.crossChainToBitcoin) {
            destination = { type: 'bitcoin' }
          } else if (options.tokenIdentifier != null) {
            destination = { type: 'token', tokenIdentifier: options.tokenIdentifier }
          }
          paymentMethod = {
            type: 'crossChain',
            route,
            amount: options.amount,
            destination,
            feeMode,
            maxSlippageBps: options.crossChainMaxSlippageBps,
            targetOverpayBps: options.crossChainTargetOverpayBps,
            refundAddress: options.crossChainRefundAddress
          }
          break
        }
        default: {
          throw new Error(`Invalid payment method: ${method}. Use: sparkaddress, sparkinvoice, bitcoin, bolt11, crosschain`)
        }
      }

      const receiveResult = await sdk.receivePayment({ paymentMethod })

      if (receiveResult.fee.type === 'fixed' && BigInt(receiveResult.fee.amount) > 0n) {
        console.log(`Prepared payment requires fee of ${receiveResult.fee.amount} sats/token base units\n`)
      } else if (receiveResult.fee.type === 'rate') {
        const { bps, fixedSats } = receiveResult.fee
        console.log(`Prepared payment requires fee of ${bps} bps of the amount sent plus ${fixedSats} sats\n`)
      }

      printValue(receiveResult)
    })

  // --- pay ---
  program
    .command('pay')
    .description('Pay the given payment request')
    .requiredOption('-r, --payment-request <request>', 'The payment request to pay')
    .option('-a, --amount <number>', 'Optional amount to pay')
    .option('-t, --token-identifier <id>', 'Optional token identifier')
    .option('-i, --idempotency-key <key>', 'Optional idempotency key')
    .option('--from-bitcoin', 'Convert from Bitcoin to fulfill the payment')
    .option('--from-token <identifier>', 'Convert from the specified token to Bitcoin')
    .option('-s, --convert-max-slippage-bps <bps>', 'Max slippage in basis points for conversion', parseInt)
    .option('--cross-chain-max-slippage-bps <bps>', 'Max slippage in basis points for cross-chain sends (10..500)', parseInt)
    .option('--fees-included', 'Deduct fees from the specified amount', false)
    .action(async (options) => {
      const sdk = getSdk()

      // Build conversion options
      let conversionOptions
      if (options.fromBitcoin) {
        conversionOptions = {
          conversionType: { type: 'fromBitcoin' },
          maxSlippageBps: options.convertMaxSlippageBps,
          completionTimeoutSecs: undefined
        }
      } else if (options.fromToken) {
        conversionOptions = {
          conversionType: { type: 'toBitcoin', fromTokenIdentifier: options.fromToken },
          maxSlippageBps: options.convertMaxSlippageBps,
          completionTimeoutSecs: undefined
        }
      }

      const feePolicy = options.feesIncluded ? 'feesIncluded' : undefined

      // Check if the input is a cross-chain address
      let paymentRequest
      const parsed = await sdk.parse(options.paymentRequest).catch(() => null)
      if (parsed && parsed.type === 'crossChainAddress') {
        const address = parsed.address
        const route = await selectCrossChainRoute(sdk, rl, { type: 'send', addressDetails: parsed })
        paymentRequest = {
          type: 'crossChain',
          address,
          route,
          maxSlippageBps: options.crossChainMaxSlippageBps,
          targetOverpayBps: undefined
        }
      } else {
        paymentRequest = { type: 'input', input: options.paymentRequest }
      }

      const prepareResponse = await sdk.prepareSendPayment({
        paymentRequest,
        amount: options.amount != null ? BigInt(options.amount) : undefined,
        tokenIdentifier: options.tokenIdentifier,
        conversionOptions,
        feePolicy
      })

      // Handle conversion estimate confirmation
      if (prepareResponse.conversionEstimate) {
        const estimate = prepareResponse.conversionEstimate
        const [inUnits, outUnits] = estimate.options && estimate.options.conversionType &&
          estimate.options.conversionType.type === 'fromBitcoin'
          ? ['sats', 'token base units']
          : ['token base units', 'sats']
        console.log(`Estimated conversion from ${estimate.amountIn} ${inUnits} to ${estimate.amountOut} ${outUnits} with a ${estimate.fee} token base units fee`)
        const answer = await questionWithDefault(rl, 'Do you want to continue (y/n): ', 'y')
        if (answer.toLowerCase() !== 'y') {
          throw new Error('Payment cancelled')
        }
      }

      // Show cross-chain quote details before confirming
      if (prepareResponse.paymentMethod && prepareResponse.paymentMethod.type === 'crossChainAddress') {
        const pm = prepareResponse.paymentMethod
        const serviceFeeDenom = serviceFeeDenomination(pm.serviceFeeAsset, pm.serviceFeeAssetDecimals)
        const denomination = options.tokenIdentifier || prepareResponse.tokenIdentifier ? 'token base units' : 'sats'
        console.log(
          `Cross-chain send: ${pm.amountIn} ${denomination} (~${pm.assetAmountIn} ${pm.route.asset})` +
          ` -> ~${pm.estimatedOut} ${pm.route.asset} on ${pm.route.chain} to ${pm.recipientAddress}`
        )
        console.log(`Fee (total, in ${pm.route.asset}): ${pm.feeAmount}`)
        console.log(`Service fee: ${pm.serviceFeeAmount} ${serviceFeeDenom}`)
        console.log(`Source transfer fee: ${pm.sourceTransferFeeSats} sats`)
        const answer = await questionWithDefault(rl, 'Do you want to continue (y/n): ', 'y')
        if (answer.toLowerCase() !== 'y') {
          throw new Error('Payment cancelled')
        }
      }

      // Read payment options based on method type
      const paymentOptions = await readPaymentOptions(prepareResponse.paymentMethod, rl)

      const sendPaymentResponse = await sdk.sendPayment({
        prepareResponse,
        options: paymentOptions,
        idempotencyKey: options.idempotencyKey
      })

      printValue(sendPaymentResponse)
    })

  // --- pay-batch ---
  program
    .command('pay-batch')
    .description('Pay several recipients with one token transaction')
    .requiredOption('-r, --recipient <values...>', 'Recipients as payment_request[:amount[:token_identifier]]')
    .action(async (options) => {
      const sdk = getSdk()

      const recipients = options.recipient.map((r) => {
        const parts = r.split(':')
        const paymentRequest = parts[0]
        if (!paymentRequest) {
          throw new Error(`Missing payment request in '${r}'`)
        }
        const amountStr = parts[1]
        let amount
        if (amountStr != null && amountStr !== '') {
          amount = BigInt(amountStr)
        }
        const tokenId = parts[2]
        let tokenIdentifier
        if (tokenId != null && tokenId !== '') {
          tokenIdentifier = tokenId
        }
        if (parts.length > 3) {
          throw new Error(`Invalid recipient '${r}'. Expected 'payment_request[:amount[:token_identifier]]'`)
        }
        return { paymentRequest, amount, tokenIdentifier }
      })

      const prepareResponse = await sdk.prepareSendBatch({ recipients })

      for (const total of prepareResponse.totals) {
        const asset = total.tokenIdentifier || 'sats'
        console.log(`Sending ${total.amount} base units of ${asset}`)
      }
      const answer = await questionWithDefault(rl, 'Do you want to continue (y/n): ', 'y')
      if (answer.toLowerCase() !== 'y') {
        throw new Error('Payment cancelled')
      }

      const response = await sdk.sendBatch({ prepareResponse })

      printValue(response.payments)
    })

  // --- lnurl-pay ---
  program
    .command('lnurl-pay')
    .description('Pay using LNURL')
    .argument('<lnurl>', 'LN Address or LNURL-pay endpoint')
    .option('-c, --comment <text>', 'Optional comment for the invoice')
    .option('-v, --validate [value]', 'Validate the success action URL')
    .option('-i, --idempotency-key <key>', 'Optional idempotency key')
    .option('-t, --token-identifier <id>', 'Optional token identifier (amount in token base units)')
    .option('--from-token <identifier>', 'Convert from the specified token to Bitcoin')
    .option('-s, --convert-max-slippage-bps <bps>', 'Max slippage in basis points for conversion', parseInt)
    .option('--fees-included', 'Deduct fees from the specified amount', false)
    .action(async (lnurl, options) => {
      const sdk = getSdk()

      // Build conversion options
      let conversionOptions
      if (options.fromToken) {
        conversionOptions = {
          conversionType: { type: 'toBitcoin', fromTokenIdentifier: options.fromToken },
          maxSlippageBps: options.convertMaxSlippageBps,
          completionTimeoutSecs: undefined
        }
      }

      const feePolicy = options.feesIncluded ? 'feesIncluded' : undefined

      const input = await sdk.parse(lnurl)
      let payRequest
      if (input.type === 'lightningAddress') {
        payRequest = input.payRequest
      } else if (input.type === 'lnurlPay') {
        payRequest = input
      } else {
        throw new Error('Invalid input: expected LNURL-pay or lightning address')
      }

      const minSendable = Math.ceil(payRequest.minSendable / 1000)
      const maxSendable = Math.floor(payRequest.maxSendable / 1000)
      const prompt = options.tokenIdentifier
        ? `Amount to pay (min ${minSendable} sat, max ${maxSendable} sat) in token base units: `
        : `Amount to pay (min ${minSendable} sat, max ${maxSendable} sat): `
      const amountStr = await question(rl, prompt)
      const amount = BigInt(amountStr)

      const validateSuccessActionUrl = options.validate != null
        ? options.validate === 'true' || options.validate === true
        : undefined

      const prepareResponse = await sdk.prepareLnurlPay({
        amount,
        comment: options.comment,
        payRequest,
        validateSuccessActionUrl,
        tokenIdentifier: options.tokenIdentifier,
        conversionOptions,
        feePolicy
      })

      // Handle conversion estimate confirmation
      if (prepareResponse.conversionEstimate) {
        const estimate = prepareResponse.conversionEstimate
        const [inUnits, outUnits] = estimate.options && estimate.options.conversionType &&
          estimate.options.conversionType.type === 'fromBitcoin'
          ? ['sats', 'token base units']
          : ['token base units', 'sats']
        console.log(`Estimated conversion from ${estimate.amountIn} ${inUnits} to ${estimate.amountOut} ${outUnits} with a ${estimate.fee} token base units fee`)
        const answer = await questionWithDefault(rl, 'Do you want to continue (y/n): ', 'y')
        if (answer.toLowerCase() !== 'y') {
          throw new Error('Payment cancelled')
        }
      }

      console.log(`Prepared payment:`)
      printValue(prepareResponse)
      console.log('Do you want to continue? (y/n)')
      const confirm = await questionWithDefault(rl, '', 'y')
      if (confirm.toLowerCase() !== 'y') {
        return
      }

      const payRes = await sdk.lnurlPay({
        prepareResponse,
        idempotencyKey: options.idempotencyKey
      })

      printValue(payRes)
    })

  // --- lnurl-withdraw ---
  program
    .command('lnurl-withdraw')
    .description('Withdraw using LNURL')
    .argument('<lnurl>', 'LNURL-withdraw endpoint')
    .option('-t, --timeout <seconds>', 'Optional completion timeout in seconds', parseInt)
    .action(async (lnurl, options) => {
      const sdk = getSdk()
      const input = await sdk.parse(lnurl)

      if (input.type !== 'lnurlWithdraw') {
        throw new Error('Invalid input: expected LNURL-withdraw')
      }

      const minWithdrawable = Math.ceil(input.minWithdrawable / 1000)
      const maxWithdrawable = Math.floor(input.maxWithdrawable / 1000)
      const amountStr = await question(rl, `Amount to withdraw (min ${minWithdrawable} sat, max ${maxWithdrawable} sat): `)
      const amountSats = parseInt(amountStr, 10)
      if (isNaN(amountSats)) {
        throw new Error('Invalid amount provided')
      }

      const res = await sdk.lnurlWithdraw({
        amountSats,
        withdrawRequest: input,
        completionTimeoutSecs: options.timeout
      })

      printValue(res)
    })

  // --- lnurl-auth ---
  program
    .command('lnurl-auth')
    .description('Authenticate using LNURL')
    .argument('<lnurl>', 'LNURL-auth endpoint')
    .action(async (lnurl) => {
      const sdk = getSdk()
      const input = await sdk.parse(lnurl)

      if (input.type !== 'lnurlAuth') {
        throw new Error('Invalid input: expected LNURL-auth')
      }

      const action = input.action || 'auth'
      const answer = await questionWithDefault(rl, `Authenticate with ${input.domain} (action: ${action})? (y/n): `, 'y')
      if (answer.toLowerCase() !== 'y') {
        return
      }

      const res = await sdk.lnurlAuth(input)
      printValue(res)
    })

  // --- claim-htlc-payment ---
  program
    .command('claim-htlc-payment')
    .description('Claim an HTLC payment')
    .argument('<preimage>', 'The preimage of the HTLC (hex string)')
    .option('--transfer-id <id>', 'The ID of the payment to claim. The claim fails unless the claimable HTLC is this payment')
    .option('--min-amount-sats <number>', 'The least this wallet has to get from the HTLC, in sats. The claim fails if it gets less', (value) => (value.trim() ? Number(value) : NaN))
    .action(async (preimage, options) => {
      const sdk = getSdk()
      const res = await sdk.claimHtlcPayment({
        preimage,
        transferId: options.transferId,
        minAmountSats: options.minAmountSats
      })
      printValue(res.payment)
    })

  // --- fetch-htlc-payments ---
  program
    .command('fetch-htlc-payments')
    .description('Fetch the HTLC payments locked to a payment hash from the operators')
    .argument('<payment_hash>', 'The payment hash to look up (hex string)')
    .action(async (paymentHash) => {
      const sdk = getSdk()
      const value = await sdk.fetchHtlcPayments({ paymentHash })
      printValue(value)
    })

  // --- claim-deposit ---
  program
    .command('claim-deposit')
    .description('Claim an on-chain deposit')
    .argument('<txid>', 'The txid of the deposit')
    .argument('<vout>', 'The vout of the deposit')
    .option('--fee-sat <amount>', 'The max fee in sats to claim the deposit. Combined with --sat-per-vbyte or --recommended-fee-leeway, it is a fixed amount added on top of that fee.', parseInt)
    .option('--sat-per-vbyte <rate>', 'The max fee per vbyte to claim the deposit', parseInt)
    .option('--recommended-fee-leeway <amount>', 'Use recommended fee with this leeway in sat/vbyte', parseInt)
    .option('--proportional-ppm <amount>', 'A share of the deposit amount, in parts per million, allowed on top of the max fee', parseInt)
    .action(async (txid, vout, options) => {
      const sdk = getSdk()
      const voutNum = parseInt(vout, 10)

      let onchain
      let fixedSats
      if (options.satPerVbyte != null && options.recommendedFeeLeeway != null) {
        throw new Error('Cannot specify both sat_per_vbyte and recommended_fee_leeway')
      } else if (options.satPerVbyte != null) {
        onchain = { type: 'rate', satPerVbyte: options.satPerVbyte }
        fixedSats = options.feeSat
      } else if (options.recommendedFeeLeeway != null) {
        onchain = { type: 'networkRecommended', leewaySatPerVbyte: options.recommendedFeeLeeway }
        fixedSats = options.feeSat
      } else if (options.feeSat != null) {
        onchain = { type: 'fixed', amount: options.feeSat }
      } else if (options.proportionalPpm != null) {
        throw new Error('proportional_ppm requires fee_sat, sat_per_vbyte or recommended_fee_leeway')
      }

      const maxFee = onchain != null ? { onchain, proportionalPpm: options.proportionalPpm, fixedSats } : undefined

      const value = await sdk.claimDeposit({
        txid,
        vout: voutNum,
        maxFee
      })
      printValue(value)
    })

  // --- fetch-claim-deposit-quote ---
  program
    .command('fetch-claim-deposit-quote')
    .description('Quote both ways of claiming a deposit')
    .argument('<txid>', 'The txid of the deposit')
    .argument('<vout>', 'The vout of the deposit')
    .action(async (txid, vout) => {
      const sdk = getSdk()
      const voutNum = parseInt(vout, 10)
      const value = await sdk.fetchClaimDepositQuote({ txid, vout: voutNum })
      printValue(value)
    })

  // --- parse ---
  program
    .command('parse')
    .description('Parse an input (invoice, address, LNURL)')
    .argument('<input>', 'The input to parse')
    .action(async (input) => {
      const sdk = getSdk()
      const value = await sdk.parse(input)
      printValue(value)
    })

  // --- refund-deposit ---
  program
    .command('refund-deposit')
    .description('Refund an on-chain deposit')
    .argument('<txid>', 'The txid of the deposit')
    .argument('<vout>', 'The vout of the deposit')
    .argument('<destination_address>', 'Destination address')
    .option('--fee-sat <amount>', 'The fee in sats (fixed)', parseInt)
    .option('--sat-per-vbyte <rate>', 'The fee per vbyte (rate)', parseInt)
    .action(async (txid, vout, destinationAddress, options) => {
      const sdk = getSdk()
      const voutNum = parseInt(vout, 10)

      let fee
      if (options.feeSat != null && options.satPerVbyte != null) {
        throw new Error('Cannot specify both fee_sat and sat_per_vbyte')
      } else if (options.feeSat != null) {
        fee = { type: 'fixed', amount: options.feeSat }
      } else if (options.satPerVbyte != null) {
        fee = { type: 'rate', satPerVbyte: options.satPerVbyte }
      } else {
        throw new Error('Must specify either --fee-sat or --sat-per-vbyte')
      }

      const value = await sdk.refundDeposit({
        txid,
        vout: voutNum,
        destinationAddress,
        fee
      })
      printValue(value)
    })

  // --- list-unclaimed-deposits ---
  program
    .command('list-unclaimed-deposits')
    .description('List unclaimed on-chain deposits')
    .action(async () => {
      const sdk = getSdk()
      const value = await sdk.listUnclaimedDeposits({})
      printValue(value)
    })

  // --- buy-bitcoin ---
  program
    .command('buy-bitcoin')
    .description('Buy Bitcoin using an external provider')
    .option('--provider <provider>', 'Provider to use: "moonpay" (default), "cashapp" or "mtpelerin"', 'moonpay')
    .option('--amount-sat <amount>', 'Amount in satoshis (meaning depends on provider)', parseInt)
    .option('--amount <number>', 'Deliver as USDC on Solana (MoonPay only): USD amount in 6-decimal base units, so 1000000 = $1')
    .option('--fees-included', 'Deduct the conversion fee from --amount instead of adding it on top', false)
    .option('--source-amount <number>', 'Fiat to spend, in whole units of --source-currency (Mt Pelerin only)', parseInt)
    .option('--source-currency <code>', 'Currency of --source-amount, such as EUR (Mt Pelerin only)')
    .option('--redirect-url <url>', 'Custom redirect URL after purchase completion (MoonPay only)')
    .action(async (options) => {
      const sdk = getSdk()
      if (options.amountSat != null && options.amount != null) {
        throw new Error('--amount-sat and --amount cannot be used together')
      }
      if (options.feesIncluded && options.amount == null) {
        throw new Error('--fees-included requires --amount')
      }
      if (options.sourceAmount != null && options.sourceCurrency == null) {
        throw new Error('--source-amount requires --source-currency')
      }
      if (options.sourceCurrency != null && options.sourceAmount == null) {
        throw new Error('--source-currency requires --source-amount')
      }
      if (options.sourceAmount != null && (options.amountSat != null || options.amount != null)) {
        throw new Error('--source-amount cannot be used with --amount-sat or --amount')
      }
      const provider = (options.provider || 'moonpay').toLowerCase()
      let request
      if (provider === 'cashapp' || provider === 'cash_app' || provider === 'cash-app') {
        if (options.amountSat == null) {
          throw new Error('--amount-sat is required when --provider is cashapp')
        }
        request = { type: 'cashApp', amountSats: options.amountSat }
      } else if (provider === 'mtpelerin' || provider === 'mt_pelerin' || provider === 'mt-pelerin') {
        let amount
        if (options.amountSat != null) {
          amount = { type: 'destination', amountSats: options.amountSat }
        } else if (options.sourceAmount != null && options.sourceCurrency != null) {
          amount = { type: 'source', amount: options.sourceAmount, currency: options.sourceCurrency }
        } else {
          throw new Error('--amount-sat or --source-amount is required when --provider is mtpelerin')
        }
        request = { type: 'mtPelerin', amount }
      } else {
        let delivery
        if (options.amount != null) {
          delivery = {
            type: 'crossChain',
            amount: BigInt(options.amount),
            feeMode: options.feesIncluded ? 'feesIncluded' : undefined
          }
        } else if (options.amountSat != null) {
          delivery = { type: 'bitcoin', amountSat: options.amountSat }
        }
        request = {
          type: 'moonpay',
          delivery,
          redirectUrl: options.redirectUrl
        }
      }
      const value = await sdk.buyBitcoin(request)
      console.log('Open this URL in a browser to complete the purchase:')
      console.log(value.url)
      if (value.crossChainInfo) {
        console.log('Conversion quote:')
        printValue(value.crossChainInfo)
      }
    })

  // --- check-lightning-address-available ---
  program
    .command('check-lightning-address-available')
    .description('Check if a lightning address username is available')
    .argument('<username>', 'The username to check')
    .action(async (username) => {
      const sdk = getSdk()
      const res = await sdk.checkLightningAddressAvailable({ username })
      printValue(res)
    })

  // --- get-lightning-address ---
  program
    .command('get-lightning-address')
    .description('Get registered lightning address')
    .action(async () => {
      const sdk = getSdk()
      const res = await sdk.getLightningAddress()
      printValue(res)
    })

  // --- register-lightning-address ---
  program
    .command('register-lightning-address')
    .description('Register a lightning address')
    .argument('<username>', 'The lightning address username')
    .argument('[description]', 'Description in the lnurl response and the invoice')
    .action(async (username, description) => {
      const sdk = getSdk()
      const res = await sdk.registerLightningAddress({
        username,
        description
      })
      printValue(res)
    })

  // --- authorize-lightning-address-transfer ---
  program
    .command('authorize-lightning-address-transfer')
    .description('Authorize transferring the registered lightning address to another pubkey')
    .argument('<transferee_pubkey>', 'The new owner\'s identity public key (hex-encoded compressed secp256k1)')
    .action(async (transfereePubkey) => {
      const sdk = getSdk()
      const res = await sdk.authorizeLightningAddressTransfer({ transfereePubkey })
      printValue(res)
    })

  // --- claim-lightning-address-transfer ---
  program
    .command('claim-lightning-address-transfer')
    .description('Claim a lightning address transfer authorized by the current owner')
    .argument('<username>', 'The username being taken over')
    .argument('[description]', 'Description in the lnurl response and the invoice')
    .requiredOption('--from-pubkey <pubkey>', 'The current owner\'s identity public key (hex-encoded compressed secp256k1)')
    .requiredOption('--from-signature <signature>', 'The current owner\'s signature authorizing the transfer (hex-encoded DER ECDSA)')
    .requiredOption('--from-domain <domain>', 'The lightning address domain the authorization is for')
    .requiredOption('--from-timestamp <secs>', 'When the authorization was produced (seconds since the Unix epoch)')
    .action(async (username, description, options) => {
      const sdk = getSdk()
      const res = await sdk.claimLightningAddressTransfer({
        authorization: {
          username,
          pubkey: options.fromPubkey,
          signature: options.fromSignature,
          domain: options.fromDomain,
          timestamp: BigInt(options.fromTimestamp)
        },
        description
      })
      printValue(res)
    })

  // --- delete-lightning-address ---
  program
    .command('delete-lightning-address')
    .description('Delete lightning address')
    .action(async () => {
      const sdk = getSdk()
      await sdk.deleteLightningAddress()
      console.log('Lightning address deleted')
    })

  // --- list-fiat-currencies ---
  program
    .command('list-fiat-currencies')
    .description('List fiat currencies')
    .action(async () => {
      const sdk = getSdk()
      const res = await sdk.listFiatCurrencies()
      printValue(res)
    })

  // --- list-fiat-rates ---
  program
    .command('list-fiat-rates')
    .description('List available fiat rates')
    .action(async () => {
      const sdk = getSdk()
      const res = await sdk.listFiatRates()
      printValue(res)
    })

  // --- recommended-fees ---
  program
    .command('recommended-fees')
    .description('Get the recommended BTC fees based on the configured chain service')
    .action(async () => {
      const sdk = getSdk()
      const res = await sdk.recommendedFees()
      printValue(res)
    })

  // --- get-tokens-metadata ---
  program
    .command('get-tokens-metadata')
    .description('Get metadata for token(s)')
    .argument('<token_identifiers...>', 'The token identifiers to get metadata for')
    .action(async (tokenIdentifiers) => {
      const sdk = getSdk()
      const res = await sdk.getTokensMetadata({ tokenIdentifiers })
      printValue(res)
    })

  // --- fetch-conversion-limits ---
  program
    .command('fetch-conversion-limits')
    .description('Fetch conversion limits for a token')
    .argument('<token_identifier>', 'The token identifier')
    .option('-f, --from-bitcoin', 'Convert from bitcoin to token', false)
    .action(async (tokenIdentifier, options) => {
      const sdk = getSdk()

      let request
      if (options.fromBitcoin) {
        request = {
          conversionType: { type: 'fromBitcoin' },
          tokenIdentifier
        }
      } else {
        request = {
          conversionType: { type: 'toBitcoin', fromTokenIdentifier: tokenIdentifier },
          tokenIdentifier: undefined
        }
      }

      const res = await sdk.fetchConversionLimits(request)
      printValue(res)
    })

  // --- get-user-settings ---
  program
    .command('get-user-settings')
    .description('Get user settings')
    .action(async () => {
      const sdk = getSdk()
      const res = await sdk.getUserSettings()
      printValue(res)
    })

  // --- set-user-settings ---
  program
    .command('set-user-settings')
    .description('Update user settings')
    .option('-p, --private [value]', 'Whether spark private mode is enabled')
    .option('-m, --master-key <key>', 'Hex encoded public key to designate as the wallet\'s master identity')
    .option('--clear-master-key', 'Remove the wallet\'s designated master identity')
    .action(async (options) => {
      const sdk = getSdk()
      if (options.masterKey && options.clearMasterKey) {
        throw new Error('Cannot specify both --master-key and --clear-master-key')
      }
      let sparkPrivateModeEnabled
      if (options.private != null) {
        sparkPrivateModeEnabled = options.private === 'true' || options.private === true
      }
      let sparkMasterIdentityPublicKey
      if (options.masterKey) {
        sparkMasterIdentityPublicKey = { type: 'set', publicKey: options.masterKey }
      } else if (options.clearMasterKey) {
        sparkMasterIdentityPublicKey = { type: 'unset' }
      }
      await sdk.updateUserSettings({
        sparkPrivateModeEnabled,
        stableBalanceActiveLabel: undefined,
        sparkMasterIdentityPublicKey
      })
      console.log('User settings updated')
    })

  // --- get-spark-status ---
  program
    .command('get-spark-status')
    .description('Get the status of the Spark network services')
    .action(async () => {
      const getSparkStatus = getGetSparkStatus()
      const res = await getSparkStatus()
      printValue(res)
    })

  // --- advanced subcommands ---
  registerAdvancedCommands(program, getSdk, rl)

  // --- bridging subcommands ---
  registerBridgingCommands(program, getSdk, rl)

  // --- issuer subcommands ---
  registerIssuerCommands(program, getTokenIssuer)

  // --- contacts subcommands ---
  registerContactsCommands(program, getSdk)

  // --- webhooks subcommands ---
  registerWebhooksCommands(program, getSdk)

  // --- stable-balance subcommands ---
  registerStableBalanceCommands(program, getSdk)

  // --- token-allowances subcommands + pull-payment ---
  registerTokenAllowanceCommands(program, getSdk, rl)

  return program
}

/**
 * Read payment options interactively based on the payment method type.
 *
 * @param {object} paymentMethod - The payment method from prepare response
 * @param {import('readline').Interface} rl - The readline interface
 * @returns {Promise<object|undefined>} The payment options or undefined
 */
async function readPaymentOptions(paymentMethod, rl) {
  if (!paymentMethod || !paymentMethod.type) {
    return undefined
  }

  switch (paymentMethod.type) {
    case 'bitcoinAddress': {
      const feeQuote = paymentMethod.feeQuote
      const fastFee = (feeQuote.speedFast.userFeeSat || 0) + (feeQuote.speedFast.l1BroadcastFeeSat || 0)
      const mediumFee = (feeQuote.speedMedium.userFeeSat || 0) + (feeQuote.speedMedium.l1BroadcastFeeSat || 0)
      const slowFee = (feeQuote.speedSlow.userFeeSat || 0) + (feeQuote.speedSlow.l1BroadcastFeeSat || 0)

      console.log('Please choose payment fee:')
      console.log(`1. Fast: ${fastFee}`)
      console.log(`2. Medium: ${mediumFee}`)
      console.log(`3. Slow: ${slowFee}`)

      const choice = await questionWithDefault(rl, 'Choose (1/2/3): ', '1')
      let confirmationSpeed
      switch (choice) {
        case '1': confirmationSpeed = 'fast'; break
        case '2': confirmationSpeed = 'medium'; break
        case '3': confirmationSpeed = 'slow'; break
        default: throw new Error('Invalid confirmation speed')
      }

      return { type: 'bitcoinAddress', confirmationSpeed }
    }

    case 'bolt11Invoice': {
      const sparkTransferFeeSats = paymentMethod.sparkTransferFeeSats
      const lightningFeeSats = paymentMethod.lightningFeeSats

      if (sparkTransferFeeSats != null) {
        console.log('Choose payment option:')
        console.log(`1. Spark transfer fee: ${sparkTransferFeeSats} sats`)
        console.log(`2. Lightning fee: ${lightningFeeSats} sats`)
        const choice = await questionWithDefault(rl, 'Choose (1/2): ', '1')
        if (choice === '1') {
          return {
            type: 'bolt11Invoice',
            preferSpark: true,
            completionTimeoutSecs: 0
          }
        }
      }

      return {
        type: 'bolt11Invoice',
        preferSpark: false,
        completionTimeoutSecs: 0
      }
    }

    case 'sparkAddress': {
      // HTLC options are only valid for Bitcoin payments, not token payments
      if (paymentMethod.tokenIdentifier) {
        return undefined
      }

      const htlcAnswer = await questionWithDefault(rl, 'Do you want to create an HTLC transfer? (y/n): ', 'n')
      if (htlcAnswer.toLowerCase() !== 'y') {
        return undefined
      }

      const paymentHash = await question(rl, 'Please enter the HTLC payment hash (hex string) or leave empty to generate a new preimage and associated hash: ')
      let finalPaymentHash
      if (paymentHash.trim() === '') {
        const preimageBytes = crypto.randomBytes(32)
        const preimage = preimageBytes.toString('hex')
        finalPaymentHash = crypto.createHash('sha256').update(preimageBytes).digest('hex')

        console.log(`Generated preimage: ${preimage}`)
        console.log(`Associated payment hash: ${finalPaymentHash}`)
      } else {
        finalPaymentHash = paymentHash.trim()
      }

      const expiryStr = await question(rl, 'Please enter the HTLC expiry duration in seconds: ')
      const expiryDurationSecs = parseInt(expiryStr, 10)
      if (isNaN(expiryDurationSecs)) {
        throw new Error('Invalid expiry duration')
      }

      return {
        type: 'sparkAddress',
        htlcOptions: {
          paymentHash: finalPaymentHash,
          expiryDurationSecs
        }
      }
    }

    case 'sparkInvoice':
    case 'crossChainAddress': {
      return undefined
    }

    default:
      return undefined
  }
}

/**
 * Fetch cross-chain routes for an address and prompt the user to select one.
 * Auto-selects if only a single route is available.
 */
async function selectCrossChainRoute(sdk, rl, filter) {
  const routes = await sdk.getCrossChainRoutes(filter)

  if (!routes || routes.length === 0) {
    throw new Error('No cross-chain routes available')
  }

  if (routes.length === 1) {
    const route = routes[0]
    console.log(
      `Auto-selected route: ${route.asset} on ${route.chain}` +
      `${maybeTruncateAddress(route.contractAddress)} [${route.provider}]` +
      `${requestedAmountLabel(route)}`
    )
    return route
  }

  console.log('Available cross-chain routes:')
  for (let i = 0; i < routes.length; i++) {
    const route = routes[i]
    console.log(
      `  ${i + 1}. ${route.asset} on ${route.chain}` +
      `${maybeTruncateAddress(route.contractAddress)} [${route.provider}]` +
      `${requestedAmountLabel(route)}`
    )
  }

  const line = await question(rl, 'Select route: ')
  const choice = parseInt(line.trim(), 10)
  if (isNaN(choice) || choice < 1 || choice > routes.length) {
    throw new Error('Selection out of range')
  }

  return routes[choice - 1]
}

function serviceFeeDenomination(asset, decimals) {
  if (asset == null) return 'sats'
  if (decimals != null) return `${asset} (${decimals} decimals)`
  return asset
}

function requestedAmountLabel(route) {
  if (route.requestedAmount != null) {
    return `, requests ${route.requestedAmount} base units`
  }
  return ''
}

function maybeTruncateAddress(addr) {
  if (!addr) return ''
  if (addr.length > 12) {
    return ` (${addr.slice(0, 6)}...${addr.slice(-6)})`
  }
  return ` (${addr})`
}

module.exports = { buildProgram, COMMAND_NAMES }
