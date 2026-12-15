import {
  type BreezSdk,
  type PrepareSendPaymentRequest,
  type SdkError
} from '@breeztech/breez-sdk-spark'

const exampleHandleErrors = async (sdk: BreezSdk, request: PrepareSendPaymentRequest) => {
  // ANCHOR: handle-errors
  try {
    const prepareResponse = await sdk.prepareSendPayment(request)
    console.log(`Payment prepared: ${prepareResponse.paymentMethod.type}`)
  } catch (error) {
    // The SDK throws Error objects whose kind names the variant.
    const sdkError = error as SdkError
    switch (sdkError.kind) {
      case 'insufficientFunds':
        console.log('Not enough funds for this payment')
        break
      case 'crossChainDisabled':
        console.log(`Cross-chain payments are not enabled, see ${sdkError.docsUrl}`)
        break
      default:
        console.log(`Failed to prepare the payment: ${sdkError.message}`)
    }
  }
  // ANCHOR_END: handle-errors
}
