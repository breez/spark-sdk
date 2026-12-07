using System.Numerics;
using Breez.Sdk.Spark;

namespace BreezSdkSnippets
{
    class ReceivePayment
    {
        async Task ReceiveLightning(BreezSdk sdk)
        {
            // ANCHOR: receive-payment-lightning-bolt11
            var description = "<invoice description>";
            // Optionally set the invoice amount you wish the payer to send
            var optionalAmountSats = 5_000UL;
            // Optionally set the expiry duration in seconds
            var optionalExpirySecs = 3600U;
            string? optionalReceiverIdentityPublicKey = null;
            var paymentMethod = new ReceivePaymentMethod.Bolt11Invoice(
                description: new Bolt11InvoiceDescription.Memo(memo: description),
                amountSats: optionalAmountSats,
                expirySecs: optionalExpirySecs,
                paymentHash: null,
                receiverIdentityPublicKey: optionalReceiverIdentityPublicKey,
                preimage: null
            );
            var request = new ReceivePaymentRequest(paymentMethod: paymentMethod);
            var response = await sdk.ReceivePayment(request: request);

            var paymentRequest = response.paymentRequest;
            Console.WriteLine($"Payment Request: {paymentRequest}");
            var receiveFeeSats = response.fee;
            Console.WriteLine($"Fees: {receiveFeeSats} sats");
            // ANCHOR_END: receive-payment-lightning-bolt11
        }

        async Task ReceiveLightningDescriptionHash(BreezSdk sdk)
        {
            // ANCHOR: receive-payment-lightning-bolt11-description-hash
            // The hex SHA-256 of the exact metadata your LNURL-pay endpoint sent
            var descriptionHash = "<hex sha256 of the lnurl-pay metadata>";
            var paymentMethod = new ReceivePaymentMethod.Bolt11Invoice(
                description: new Bolt11InvoiceDescription.Hash(hash: descriptionHash),
                amountSats: 5_000UL,
                expirySecs: null,
                paymentHash: null,
                receiverIdentityPublicKey: null,
                preimage: null
            );
            var request = new ReceivePaymentRequest(paymentMethod: paymentMethod);
            var response = await sdk.ReceivePayment(request: request);

            var paymentRequest = response.paymentRequest;
            Console.WriteLine($"Payment Request: {paymentRequest}");
            // ANCHOR_END: receive-payment-lightning-bolt11-description-hash
        }

        async Task ReceiveOnchain(BreezSdk sdk)
        {
            // ANCHOR: receive-payment-onchain
            bool? newAddress = null; // Set to true to get a new address
            var request = new ReceivePaymentRequest(
                paymentMethod: new ReceivePaymentMethod.BitcoinAddress(
                    newAddress: newAddress)
            );
            var response = await sdk.ReceivePayment(request: request);

            var paymentRequest = response.paymentRequest;
            Console.WriteLine($"Payment Request: {paymentRequest}");
            var receiveFeeSats = response.fee;
            Console.WriteLine($"Fees: {receiveFeeSats} sats");
            // ANCHOR_END: receive-payment-onchain
        }

        async Task ReceiveSparkAddress(BreezSdk sdk)
        {
            // ANCHOR: receive-payment-spark-address
            var request = new ReceivePaymentRequest(
                paymentMethod: new ReceivePaymentMethod.SparkAddress()
            );
            var response = await sdk.ReceivePayment(request: request);

            var paymentRequest = response.paymentRequest;
            Console.WriteLine($"Payment Request: {paymentRequest}");
            var receiveFeeSats = response.fee;
            Console.WriteLine($"Fees: {receiveFeeSats} sats");
            // ANCHOR_END: receive-payment-spark-address
        }

        async Task ReceiveSparkInvoice(BreezSdk sdk)
        {
            // ANCHOR: receive-payment-spark-invoice
            var optionalDescription = "<invoice description>";
            var optionalAmountSats = new BigInteger(5000);
            // Optionally set the expiry UNIX timestamp in seconds
            var optionalExpiryTimeSeconds = 1716691200UL;
            var optionalSenderPublicKey = "<sender public key>";

            var request = new ReceivePaymentRequest(
                paymentMethod: new ReceivePaymentMethod.SparkInvoice(
                    description: optionalDescription,
                    amount: optionalAmountSats,
                    expiryTime: optionalExpiryTimeSeconds,
                    senderPublicKey: optionalSenderPublicKey,
                    tokenIdentifier: null
                )
            );
            var response = await sdk.ReceivePayment(request: request);

            var paymentRequest = response.paymentRequest;
            Console.WriteLine($"Payment Request: {paymentRequest}");
            var receiveFeeSats = response.fee;
            Console.WriteLine($"Fees: {receiveFeeSats} sats");
            // ANCHOR_END: receive-payment-spark-invoice
        }
    }
}
