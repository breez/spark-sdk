# pylint: disable=too-many-branches
# pylint: disable=too-many-branches
import logging
from breez_sdk_spark import (
    BreezSdk,
    connect,
    ConnectRequest,
    default_config,
    EventListener,
    get_spark_status,
    GetInfoRequest,
    GetSparkStatusRequest,
    init_logging,
    LogEntry,
    Logger,
    Network,
    SdkEvent,
    Seed,
    ServiceStatus,
)


async def init_sdk():
    # ANCHOR: init-sdk
    # Construct the seed using a mnemonic, entropy or passkey
    mnemonic = "<mnemonic words>"
    seed = Seed.MNEMONIC(mnemonic=mnemonic, passphrase=None)
    # Create the default config
    config = default_config(network=Network.MAINNET)
    config.api_key = "<breez api key>"
    try:
        # Connect to the SDK using the simplified connect method
        sdk = await connect(
            request=ConnectRequest(config=config, seed=seed, storage_dir="./.data")
        )
        return sdk
    except Exception as error:
        logging.error(error)
        raise
    # ANCHOR_END: init-sdk


async def fetch_balance(sdk: BreezSdk):
    # ANCHOR: fetch-balance
    try:
        # ensure_synced: True will ensure the SDK is synced with the Spark network
        # before returning the balance
        info = await sdk.get_info(request=GetInfoRequest(ensure_synced=False))
        identity_pubkey = info.identity_pubkey
        balance_sats = info.balance_sats
    except Exception as error:
        logging.error(error)
        raise
    # ANCHOR_END: fetch-balance


# ANCHOR: logging
class SdkLogger(Logger):
    def log(self, l: LogEntry):
        logging.debug(f"Received log [{l.level}]: {l.line}")


def set_logger(logger: SdkLogger):
    try:
        init_logging(log_dir=None, app_logger=logger, log_filter=None)
    except Exception as error:
        logging.error(error)
        raise


# ANCHOR_END: logging


# ANCHOR: add-event-listener
class SdkListener(EventListener):
    async def on_event(self, event: SdkEvent):
        if isinstance(event, SdkEvent.SYNCED):
            # Data has been synchronized with the network. When this event is received,
            # it is recommended to refresh the payment list and wallet balance.
            pass
        elif isinstance(event, SdkEvent.NEW_DEPOSITS):
            # Detected deposits, as DepositInfo. Only those with is_mature set
            # have enough confirmations to be claimed. Show the rest as pending.
            new_deposits = event.new_deposits
        elif isinstance(event, SdkEvent.UNCLAIMED_DEPOSITS):
            # Deposits the SDK could not claim. Each claim_error says why,
            # most often the fee exceeded the configured maximum.
            unclaimed_deposits = event.unclaimed_deposits
        elif isinstance(event, SdkEvent.CLAIMED_DEPOSITS):
            # Deposits claimed into the wallet. An instant (0-conf) claim is
            # reported here on submission and settles shortly after.
            claimed_deposits = event.claimed_deposits
        elif isinstance(event, SdkEvent.PAYMENT_SUCCEEDED):
            # A payment completed. The cached balance is already refreshed,
            # so get_info returns the new value.
            payment = event.payment
        elif isinstance(event, SdkEvent.PAYMENT_PENDING):
            # A payment is awaiting confirmation. It arrives again as
            # succeeded or failed once it settles.
            pending_payment = event.payment
        elif isinstance(event, SdkEvent.PAYMENT_FAILED):
            # A payment failed. payment.details carries the method-specific
            # context to show the user.
            failed_payment = event.payment
        elif isinstance(event, SdkEvent.PAYMENT_METADATA_UPDATED):
            # Details of a payment already reported changed, such as the
            # conversion info of a cross-chain receive.
            updated_payment = event.payment
        elif isinstance(event, SdkEvent.AUTO_OPTIMIZATION):
            # Background optimizer progress: started, round completed, or a
            # terminal outcome. Manual optimize_leaves calls do not emit these.
            optimization_event = event.optimization_event
        elif isinstance(event, SdkEvent.LIGHTNING_ADDRESS_CHANGED):
            # The lightning address changed on another device. Unset when the
            # address was deleted.
            lightning_address = event.lightning_address
        elif isinstance(event, SdkEvent.UNILATERAL_EXIT_STATE_CHANGED):
            # The unilateral exit state changed, so a previously exported
            # one is now out of date. Export it again.
            pass
        elif isinstance(event, SdkEvent.STABLE_BALANCE_CONVERSION_FAILED):
            # A stable balance conversion failed. When retry_in_secs is set,
            # the SDK retries after it.
            conversion = event.conversion
            retry_in_secs = event.retry_in_secs
        elif isinstance(event, SdkEvent.RECOVERABLE_FUNDS):
            # Funds left the balance and wait to be recovered on-chain.
            # Quote their recovery with prepare_recover_funds.
            recoverable_funds_sats = event.recoverable_funds_sats
        else:
            # Handle any future event types
            pass


async def add_event_listener(sdk: BreezSdk, listener: SdkListener):
    try:
        listener_id = await sdk.add_event_listener(listener=listener)
        return listener_id
    except Exception as error:
        logging.error(error)
        raise


# ANCHOR_END: add-event-listener


# ANCHOR: remove-event-listener
async def remove_event_listener(sdk: BreezSdk, listener_id: str):
    try:
        await sdk.remove_event_listener(id=listener_id)
    except Exception as error:
        logging.error(error)
        raise


# ANCHOR_END: remove-event-listener


# pylint: disable=broad-exception-caught
# ANCHOR: spark-status
async def getting_started_spark_status():
    try:
        spark_status = await get_spark_status(request=GetSparkStatusRequest())

        if spark_status.status == ServiceStatus.OPERATIONAL:
            logging.debug("Spark is fully operational")
        elif spark_status.status == ServiceStatus.DEGRADED:
            logging.debug("Spark is experiencing degraded performance")
        elif spark_status.status == ServiceStatus.PARTIAL:
            logging.debug("Spark is partially unavailable")
        elif spark_status.status == ServiceStatus.MAJOR:
            logging.debug("Spark is experiencing a major outage")
        elif spark_status.status == ServiceStatus.UNKNOWN:
            logging.debug("Spark status is unknown")

        logging.debug(f"Last updated: {spark_status.last_updated}")
    except Exception as error:
        logging.debug(f"Could not check the Spark status: {error}")


# ANCHOR_END: spark-status
# pylint: enable=broad-exception-caught


# ANCHOR: disconnect
async def disconnect(sdk: BreezSdk):
    try:
        await sdk.disconnect()
    except Exception as error:
        logging.error(error)
        raise


# ANCHOR_END: disconnect
