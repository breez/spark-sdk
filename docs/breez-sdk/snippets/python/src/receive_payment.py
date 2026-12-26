# pylint: disable=duplicate-code
import logging
from breez_sdk_spark import (
    Bolt11InvoiceDescription,
    BreezSdk,
    ReceiveFee,
    ReceivePaymentMethod,
    ReceivePaymentRequest,
)


async def receive_lightning(sdk: BreezSdk):
    # ANCHOR: receive-payment-lightning-bolt11
    try:
        description = "<invoice description>"
        # Optionally set the invoice amount you wish the payer to send
        optional_amount_sats = 5_000
        # Optionally set the expiry duration in seconds
        optional_expiry_secs = 3600
        # Set this to create an invoice for another Spark identity
        optional_receiver_identity_public_key = None
        # Set to FeePolicy.FEES_INCLUDED to deduct a partner fee from the amount
        # instead of adding it on top for the payer
        optional_fee_policy = None
        payment_method = ReceivePaymentMethod.BOLT11_INVOICE(
            description=Bolt11InvoiceDescription.MEMO(memo=description),
            amount_sats=optional_amount_sats,
            expiry_secs=optional_expiry_secs,
            payment_hash=None,
            receiver_identity_public_key=optional_receiver_identity_public_key,
            preimage=None,
            fee_policy=optional_fee_policy,
        )
        request = ReceivePaymentRequest(payment_method=payment_method)
        response = await sdk.receive_payment(request=request)

        payment_request = response.payment_request
        logging.debug(f"Payment Request: {payment_request}")
        fee = response.fee
        if isinstance(fee, ReceiveFee.FIXED):
            logging.debug(f"Fees: {fee.amount} sats")
        # Only on an amountless invoice: a share of what the payer sends
        elif isinstance(fee, ReceiveFee.RATE):
            logging.debug(
                f"Fees: {fee.bps} bps of the amount sent plus {fee.fixed_sats} sats"
            )
        return response
    except Exception as error:
        logging.error(error)
        raise
    # ANCHOR_END: receive-payment-lightning-bolt11


async def receive_lightning_description_hash(sdk: BreezSdk):
    # ANCHOR: receive-payment-lightning-bolt11-description-hash
    try:
        # The hex SHA-256 of the exact metadata your LNURL-pay endpoint sent
        description_hash = "<hex sha256 of the lnurl-pay metadata>"
        payment_method = ReceivePaymentMethod.BOLT11_INVOICE(
            description=Bolt11InvoiceDescription.HASH(hash=description_hash),
            amount_sats=5_000,
            expiry_secs=None,
            payment_hash=None,
            receiver_identity_public_key=None,
            preimage=None,
            fee_policy=None,
        )
        request = ReceivePaymentRequest(payment_method=payment_method)
        response = await sdk.receive_payment(request=request)

        payment_request = response.payment_request
        logging.debug(f"Payment Request: {payment_request}")
        return response
    except Exception as error:
        logging.error(error)
        raise
    # ANCHOR_END: receive-payment-lightning-bolt11-description-hash


async def receive_onchain(sdk: BreezSdk):
    # ANCHOR: receive-payment-onchain
    try:
        new_address = None  # Set to True to get a new address
        request = ReceivePaymentRequest(
            payment_method=ReceivePaymentMethod.BITCOIN_ADDRESS(
                new_address=new_address)
        )
        response = await sdk.receive_payment(request=request)

        payment_request = response.payment_request
        logging.debug(f"Payment Request: {payment_request}")
        if isinstance(response.fee, ReceiveFee.FIXED):
            logging.debug(f"Fees: {response.fee.amount} sats")
        return response
    except Exception as error:
        logging.error(error)
        raise
    # ANCHOR_END: receive-payment-onchain


async def receive_spark_address(sdk: BreezSdk):
    # ANCHOR: receive-payment-spark-address
    try:
        request = ReceivePaymentRequest(
            payment_method=ReceivePaymentMethod.SPARK_ADDRESS()
        )
        response = await sdk.receive_payment(request=request)

        payment_request = response.payment_request
        logging.debug(f"Payment Request: {payment_request}")
        if isinstance(response.fee, ReceiveFee.FIXED):
            logging.debug(f"Fees: {response.fee.amount} sats")
        return response
    except Exception as error:
        logging.error(error)
        raise
    # ANCHOR_END: receive-payment-spark-address


async def receive_spark_invoice(sdk: BreezSdk):
    # ANCHOR: receive-payment-spark-invoice
    try:
        optional_description = "<invoice description>"
        optional_amount_sats = 5_000
        # Optionally set the expiry UNIX timestamp in seconds
        optional_expiry_time_seconds = 1716691200
        optional_sender_public_key = "<sender public key>"

        request = ReceivePaymentRequest(
            payment_method=ReceivePaymentMethod.SPARK_INVOICE(
                description=optional_description,
                amount=optional_amount_sats,
                expiry_time=optional_expiry_time_seconds,
                sender_public_key=optional_sender_public_key,
                token_identifier=None,
            )
        )
        response = await sdk.receive_payment(request=request)

        payment_request = response.payment_request
        logging.debug(f"Payment Request: {payment_request}")
        if isinstance(response.fee, ReceiveFee.FIXED):
            logging.debug(f"Fees: {response.fee.amount} sats")
        return response
    except Exception as error:
        logging.error(error)
        raise
    # ANCHOR_END: receive-payment-spark-invoice
