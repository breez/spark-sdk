import {
  type BreezSdk,
  connect,
  defaultConfig,
  getSparkStatus,
  initLogging,
  type LogEntry,
  type SdkEvent,
  SdkBuilder,
  type Seed
} from '@breeztech/breez-sdk-spark'

// Init stub
const init = async () => {}

const exampleGettingStarted = async () => {
  // ANCHOR: init-sdk
  // Call init to load the WASM module before calling any other SDK methods.
  // This is not needed when using the SDK via require() in Node.js.
  //
  // For SSR frameworks (Next.js, SvelteKit, Nuxt), use the /ssr subpath:
  //   import init, { connect } from '@breeztech/breez-sdk-spark/ssr'
  // The /ssr import is safe during server-side rendering. Call init() on the
  // client only (e.g., inside useEffect or onMount).
  //
  // import init from '@breeztech/breez-sdk-spark'
  await init()

  // Construct the seed using a mnemonic, entropy or passkey
  const mnemonic = '<mnemonic words>'
  const seed: Seed = { type: 'mnemonic', mnemonic, passphrase: undefined }

  // Create the default config
  const config = defaultConfig('mainnet')
  config.apiKey = '<breez api key>'

  // Connect to the SDK using the simplified connect method
  const sdk = await connect({
    config,
    seed,
    storageDir: './.data'
  })
  // ANCHOR_END: init-sdk
}

const exampleFetchNodeInfo = async (sdk: BreezSdk) => {
  // ANCHOR: fetch-balance
  const info = await sdk.getInfo({
    // ensureSynced: true will ensure the SDK is synced with the Spark network
    // before returning the balance
    ensureSynced: false
  })
  const identityPubkey = info.identityPubkey
  const balanceSats = info.balanceSats
  // ANCHOR_END: fetch-balance
}

const exampleLogging = async () => {
  // ANCHOR: logging
  class JsLogger {
    log = (l: LogEntry) => {
      console.log(`[${l.level}]: ${l.line}`)
    }
  }

  const logger = new JsLogger()
  await initLogging(logger)

  // To use the SDK's console logger instead:
  // await initLogging(new ConsoleLogger())
  // ANCHOR_END: logging
}

const exampleAddEventListener = async (sdk: BreezSdk) => {
  // ANCHOR: add-event-listener
  class JsEventListener {
    onEvent = async (event: SdkEvent) => {
      switch (event.type) {
        case 'synced': {
          // Data has been synchronized with the network. When this event is received,
          // it is recommended to refresh the payment list and wallet balance.
          break
        }
        case 'newDeposits': {
          // Detected deposits, as DepositInfo. Only those with isMature set
          // have enough confirmations to be claimed. Show the rest as pending.
          const newDeposits = event.newDeposits
          break
        }
        case 'unclaimedDeposits': {
          // Deposits the SDK could not claim. Each claimError says why,
          // most often the fee exceeded the configured maximum.
          const unclaimedDeposits = event.unclaimedDeposits
          break
        }
        case 'claimedDeposits': {
          // Deposits claimed into the wallet. An instant (0-conf) claim is
          // reported here on submission and settles shortly after.
          const claimedDeposits = event.claimedDeposits
          break
        }
        case 'paymentSucceeded': {
          // A payment completed. The cached balance is already refreshed,
          // so getInfo returns the new value.
          const payment = event.payment
          break
        }
        case 'paymentPending': {
          // A payment is awaiting confirmation. It arrives again as
          // succeeded or failed once it settles.
          const pendingPayment = event.payment
          break
        }
        case 'paymentFailed': {
          // A payment failed. payment.details carries the method-specific
          // context to show the user.
          const failedPayment = event.payment
          break
        }
        case 'paymentMetadataUpdated': {
          // Details of a payment already reported changed, such as the
          // conversion info of a cross-chain receive.
          const updatedPayment = event.payment
          break
        }
        case 'autoOptimization': {
          // Background optimizer progress: started, round completed, or a
          // terminal outcome. Manual optimizeLeaves calls do not emit these.
          const optimizationEvent = event.optimizationEvent
          break
        }
        case 'lightningAddressChanged': {
          // The lightning address changed on another device. Unset when the
          // address was deleted.
          const lightningAddress = event.lightningAddress
          break
        }
        case 'unilateralExitStateChanged': {
          // The unilateral exit state changed, so a previously exported
          // one is now out of date. Export it again.
          break
        }
        case 'stableBalanceConversionFailed': {
          // A stable balance conversion failed. When retryInSecs is set,
          // the SDK retries after it.
          const conversion = event.conversion
          const retryInSecs = event.retryInSecs
          break
        }
        case 'recoverableFunds': {
          // Funds left the balance and wait to be recovered on-chain.
          // Quote their recovery with prepareRecoverFunds.
          const recoverableFundsSats = event.recoverableFundsSats
          break
        }
        default: {
          // Handle any future event types
          break
        }
      }
    }
  }

  const eventListener = new JsEventListener()

  const listenerId = await sdk.addEventListener(eventListener)
  // ANCHOR_END: add-event-listener
}

const exampleRemoveEventListener = async (sdk: BreezSdk, listenerId: string) => {
  // ANCHOR: remove-event-listener
  await sdk.removeEventListener(listenerId)
  // ANCHOR_END: remove-event-listener
}

const exampleGetSparkStatus = async () => {
  // ANCHOR: spark-status
  try {
    const sparkStatus = await getSparkStatus()

    switch (sparkStatus.status) {
      case 'operational': {
        console.log('Spark is fully operational')
        break
      }
      case 'degraded': {
        console.log('Spark is experiencing degraded performance')
        break
      }
      case 'partial': {
        console.log('Spark is partially unavailable')
        break
      }
      case 'major': {
        console.log('Spark is experiencing a major outage')
        break
      }
      case 'unknown': {
        console.log('Spark status is unknown')
        break
      }
    }

    console.log(`Last updated: ${sparkStatus.lastUpdated}`)
  } catch (error) {
    console.log('Could not check the Spark status:', error)
  }
  // ANCHOR_END: spark-status
}

const exampleDisconnect = async (sdk: BreezSdk) => {
  // ANCHOR: disconnect
  await sdk.disconnect()
  // Frees the SDK's native memory now instead of when it is garbage collected.
  sdk.free()
  // ANCHOR_END: disconnect
}
