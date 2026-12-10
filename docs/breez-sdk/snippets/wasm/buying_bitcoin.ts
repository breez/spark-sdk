import {
  type BreezSdk
} from '@breeztech/breez-sdk-spark'

const buyBitcoin = async (sdk: BreezSdk) => {
  // ANCHOR: buy-bitcoin
  // Optionally, prefill the purchase amount
  const optionalAmountSat = 100_000
  // Optionally, set a redirect URL for after the purchase is completed
  const optionalRedirectUrl = 'https://example.com/purchase-complete'

  const response = await sdk.buyBitcoin({
    type: 'moonpay',
    delivery: {
      type: 'bitcoin',
      amountSat: optionalAmountSat
    },
    redirectUrl: optionalRedirectUrl
  })
  console.log('Open this URL in a browser to complete the purchase:')
  console.log(response.url)
  // ANCHOR_END: buy-bitcoin
}

const buyBitcoinViaCrossChain = async (sdk: BreezSdk) => {
  // ANCHOR: buy-bitcoin-cross-chain
  // USD amount to receive, in 6-decimal base units ($50)
  const amount = BigInt(50_000_000)

  const response = await sdk.buyBitcoin({
    type: 'moonpay',
    delivery: {
      type: 'crossChain',
      amount,
      feeMode: undefined
    },
    redirectUrl: undefined
  })
  console.log('Open this URL in a browser to complete the purchase:')
  console.log(response.url)

  if (response.crossChainInfo !== undefined) {
    const info = response.crossChainInfo
    console.log(`USDC to buy: ${info.depositAmount}`)
    console.log(
      `Expected to receive: ${info.expectedReceivedAmount} ${info.destinationAsset}`
    )
    console.log(`Conversion fee: ${info.serviceFeeAmount}`)
  }
  // ANCHOR_END: buy-bitcoin-cross-chain
}

const buyBitcoinViaCashapp = async (sdk: BreezSdk) => {
  // ANCHOR: buy-bitcoin-cashapp
  // Cash App requires the amount to be specified up front.
  const amountSats = 50_000

  const response = await sdk.buyBitcoin({
    type: 'cashApp',
    amountSats
  })
  console.log('Open this URL in Cash App to complete the purchase:')
  console.log(response.url)
  // ANCHOR_END: buy-bitcoin-cashapp
}

const buyBitcoinViaMtpelerin = async (sdk: BreezSdk) => {
  // ANCHOR: buy-bitcoin-mtpelerin
  const response = await sdk.buyBitcoin({
    type: 'mtPelerin',
    // Prefill the sats to buy, or the fiat to spend with a source amount
    amount: { type: 'destination', amountSats: 100_000 }
  })
  console.log('Open this URL in a browser to complete the purchase:')
  console.log(response.url)
  // ANCHOR_END: buy-bitcoin-mtpelerin
}

const sellBitcoin = async (sdk: BreezSdk) => {
  // ANCHOR: sell-bitcoin
  // USD amount to sell, in 6-decimal base units ($50)
  const amount = BigInt(50_000_000)
  // MoonPay opens this URL with the deposit details once the sale is created
  const redirectUrl = 'https://example.com/sale-created'

  const response = await sdk.sellBitcoin({
    type: 'moonpay',
    amount,
    redirectUrl
  })
  console.log('Open this URL in a browser to set up the sale:')
  console.log(response.url)
  // ANCHOR_END: sell-bitcoin
}
