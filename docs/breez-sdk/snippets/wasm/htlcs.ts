import { createHash } from 'crypto'
import type {
  Payment,
  BreezSdk,
  HtlcPayment,
  PrepareSendPaymentResponse
} from '@breeztech/breez-sdk-spark'

const exampleSendHtlcPayment = async (sdk: BreezSdk): Promise<Payment> => {
  // ANCHOR: send-htlc-payment
  const paymentRequest = '<spark address>'
  // Set the amount you wish to pay the receiver
  const amountSats = BigInt(50_000)

  const prepareResponse = await sdk.prepareSendPayment({
    paymentRequest: { type: 'input', input: paymentRequest },
    amount: amountSats,
    tokenIdentifier: undefined,
    conversionOptions: undefined,
    feePolicy: undefined
  })

  // If the fees are acceptable, continue to create the HTLC Payment
  if (prepareResponse.paymentMethod.type === 'sparkAddress') {
    const fee = prepareResponse.paymentMethod.fee
    console.debug(`Fees: ${fee} sats`)
  }

  const preimage = '<32-byte unique preimage hex>'
  const preimageBuffer = Buffer.from(preimage, 'hex')
  const paymentHash = createHash('sha256').update(preimageBuffer).digest('hex')

  const sendResponse = await sdk.sendPayment({
    prepareResponse,
    options: {
      type: 'sparkAddress',
      htlcOptions: {
        paymentHash,
        expiryDurationSecs: 1000
      }
    }
  })
  const payment = sendResponse.payment
  // ANCHOR_END: send-htlc-payment
  return payment
}

const exampleReceiveHodlInvoicePayment = async (sdk: BreezSdk) => {
  // ANCHOR: receive-hodl-invoice-payment
  const preimage = '<32-byte unique preimage hex>'
  const preimageBuffer = Buffer.from(preimage, 'hex')
  const paymentHash = createHash('sha256').update(preimageBuffer).digest('hex')

  const response = await sdk.receivePayment({
    paymentMethod: {
      type: 'bolt11Invoice',
      description: { type: 'memo', memo: 'HODL invoice' },
      amountSats: 50_000,
      expirySecs: undefined,
      paymentHash,
      receiverIdentityPublicKey: undefined,
      preimage: undefined,
      feePolicy: undefined
    }
  })

  const invoice = response.paymentRequest
  console.log(`HODL invoice: ${invoice}`)
  // ANCHOR_END: receive-hodl-invoice-payment
}

const exampleListClaimableHtlcPayments = async (sdk: BreezSdk): Promise<Payment[]> => {
  // ANCHOR: list-claimable-htlc-payments
  const response = await sdk.listPayments({
    typeFilter: ['receive'],
    statusFilter: ['pending'],
    paymentDetailsFilter: [{
      type: 'spark',
      htlcStatus: ['waitingForPreimage']
    }, {
      type: 'lightning',
      htlcStatus: ['waitingForPreimage']
    }],
    assetFilter: undefined
  })
  const payments = response.payments

  for (const payment of payments) {
    if (payment.details?.type === 'spark' && payment.details.htlcDetails != null) {
      console.log(`Spark HTLC expiry time: ${payment.details.htlcDetails.expiryTime}`)
    } else if (payment.details?.type === 'lightning') {
      console.log(`Lightning HTLC expiry time: ${payment.details.htlcDetails.expiryTime}`)
    }
  }
  // ANCHOR_END: list-claimable-htlc-payments
  return payments
}

const exampleFetchHtlcPayments = async (sdk: BreezSdk): Promise<HtlcPayment[]> => {
  // ANCHOR: fetch-htlc-payments
  const paymentHash = '<payment hash hex>'
  const response = await sdk.fetchHtlcPayments({
    paymentHash
  })
  const payments = response.payments

  for (const payment of payments) {
    console.log(`HTLC payment ID: ${payment.id}`)
  }
  // ANCHOR_END: fetch-htlc-payments
  return payments
}

const exampleClaimHtlcPayment = async (sdk: BreezSdk): Promise<Payment> => {
  // ANCHOR: claim-htlc-payment
  const preimage = '<preimage hex>'
  // Optionally, set the ID of the payment to claim
  const optionalTransferId = '<payment id>'
  // Optionally, set the least you expect to receive
  const optionalMinAmountSats = 50_000
  const response = await sdk.claimHtlcPayment({
    preimage,
    transferId: optionalTransferId,
    minAmountSats: optionalMinAmountSats
  })
  const payment = response.payment
  // ANCHOR_END: claim-htlc-payment
  return payment
}
