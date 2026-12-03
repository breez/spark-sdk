package example

import (
	"errors"
	"log"

	"github.com/breez/breez-sdk-spark-go/breez_sdk_spark"
)

func InitSdk() (*breez_sdk_spark.BreezSdk, error) {
	// ANCHOR: init-sdk
	// Construct the seed using a mnemonic, entropy or passkey
	mnemonic := "<mnemonic words>"
	var seed breez_sdk_spark.Seed = breez_sdk_spark.SeedMnemonic{
		Mnemonic:   mnemonic,
		Passphrase: nil,
	}

	// Create the default config
	apiKey := "<breez api key>"
	config := breez_sdk_spark.DefaultConfig(breez_sdk_spark.NetworkMainnet)
	config.ApiKey = &apiKey

	connectRequest := breez_sdk_spark.ConnectRequest{
		Config:     config,
		Seed:       seed,
		StorageDir: "./.data",
	}

	// Connect to the SDK using the simplified connect method
	sdk, err := breez_sdk_spark.Connect(connectRequest)

	return sdk, err
	// ANCHOR_END: init-sdk
}

func FetchBalance(sdk *breez_sdk_spark.BreezSdk) error {
	// ANCHOR: fetch-balance
	ensureSynced := false
	info, err := sdk.GetInfo(breez_sdk_spark.GetInfoRequest{
		// EnsureSynced: true will ensure the SDK is synced with the Spark network
		// before returning the balance
		EnsureSynced: &ensureSynced,
	})

	if err != nil {
		var sdkErr *breez_sdk_spark.SdkError
		if errors.As(err, &sdkErr) {
			// Handle SdkError - can inspect specific variants if needed
			// e.g., switch on sdkErr variant for InsufficientFunds, NetworkError, etc.
		}
		return err
	}

	identityPubkey := info.IdentityPubkey
	balanceSats := info.BalanceSats
	log.Printf("Identity pubkey: %v, Balance: %v sats", identityPubkey, balanceSats)
	// ANCHOR_END: fetch-balance
	return nil
}

// ANCHOR: logging
type SdkLogger struct{}

func (SdkLogger) Log(l breez_sdk_spark.LogEntry) {
	log.Printf("Received log [%v]: %v", l.Level, l.Line)
}

func SetLogger() {
	var loggerImpl breez_sdk_spark.Logger = SdkLogger{}
	breez_sdk_spark.InitLogging(nil, &loggerImpl, nil)
}

// ANCHOR_END: logging

// ANCHOR: add-event-listener
type SdkListener struct{}

func (SdkListener) OnEvent(e breez_sdk_spark.SdkEvent) {
	switch event := e.(type) {
	case breez_sdk_spark.SdkEventSynced:
		// Data has been synchronized with the network. When this event is received,
		// it is recommended to refresh the payment list and wallet balance.
	case breez_sdk_spark.SdkEventNewDeposits:
		// Detected deposits, as DepositInfo. Only those with IsMature set
		// have enough confirmations to be claimed. Show the rest as pending.
		newDeposits := event.NewDeposits
		_ = newDeposits
	case breez_sdk_spark.SdkEventUnclaimedDeposits:
		// Deposits the SDK could not claim. Each ClaimError says why,
		// most often the fee exceeded the configured maximum.
		unclaimedDeposits := event.UnclaimedDeposits
		_ = unclaimedDeposits
	case breez_sdk_spark.SdkEventClaimedDeposits:
		// Deposits claimed into the wallet. An instant (0-conf) claim is
		// reported here on submission and settles shortly after.
		claimedDeposits := event.ClaimedDeposits
		_ = claimedDeposits
	case breez_sdk_spark.SdkEventPaymentSucceeded:
		// A payment completed. The cached balance is already refreshed,
		// so GetInfo returns the new value.
		payment := event.Payment
		_ = payment
	case breez_sdk_spark.SdkEventPaymentPending:
		// A payment is awaiting confirmation. It arrives again as
		// succeeded or failed once it settles.
		pendingPayment := event.Payment
		_ = pendingPayment
	case breez_sdk_spark.SdkEventPaymentFailed:
		// A payment failed. payment.Details carries the method-specific
		// context to show the user.
		failedPayment := event.Payment
		_ = failedPayment
	case breez_sdk_spark.SdkEventPaymentMetadataUpdated:
		// Details of a payment already reported changed, such as the
		// conversion info of a cross-chain receive.
		updatedPayment := event.Payment
		_ = updatedPayment
	case breez_sdk_spark.SdkEventAutoOptimization:
		// Background optimizer progress: started, round completed, or a
		// terminal outcome. Manual OptimizeLeaves calls do not emit these.
		optimizationEvent := event.OptimizationEvent
		_ = optimizationEvent
	case breez_sdk_spark.SdkEventLightningAddressChanged:
		// The lightning address changed on another device. Unset when the
		// address was deleted.
		lightningAddress := event.LightningAddress
		_ = lightningAddress
	case breez_sdk_spark.SdkEventUnilateralExitStateChanged:
		// The unilateral exit state changed, so a previously exported
		// one is now out of date. Export it again.
	case breez_sdk_spark.SdkEventStableBalanceConversionFailed:
		// A stable balance conversion failed. When retryInSecs is set,
		// the SDK retries after it.
		conversion := event.Conversion
		retryInSecs := event.RetryInSecs
		_ = conversion
		_ = retryInSecs
	case breez_sdk_spark.SdkEventRecoverableFunds:
		// Funds left the balance and wait to be recovered on-chain.
		// Quote their recovery with PrepareRecoverFunds.
		recoverableFundsSats := event.RecoverableFundsSats
		_ = recoverableFundsSats
	default:
		// Handle any future event types
	}
}

func AddEventListener(sdk *breez_sdk_spark.BreezSdk, listener SdkListener) string {
	return sdk.AddEventListener(listener)
}

// ANCHOR_END: add-event-listener

// ANCHOR: remove-event-listener
func RemoveEventListener(sdk *breez_sdk_spark.BreezSdk, listenerId string) bool {
	return sdk.RemoveEventListener(listenerId)
}

// ANCHOR_END: remove-event-listener

// ANCHOR: spark-status
func GetSparkStatus() error {
	request := breez_sdk_spark.GetSparkStatusRequest{}
	sparkStatus, err := breez_sdk_spark.GetSparkStatus(request)
	if err != nil {
		log.Printf("Could not check the Spark status: %v", err)
		return nil
	}

	switch sparkStatus.Status {
	case breez_sdk_spark.ServiceStatusOperational:
		log.Printf("Spark is fully operational")
	case breez_sdk_spark.ServiceStatusDegraded:
		log.Printf("Spark is experiencing degraded performance")
	case breez_sdk_spark.ServiceStatusPartial:
		log.Printf("Spark is partially unavailable")
	case breez_sdk_spark.ServiceStatusMajor:
		log.Printf("Spark is experiencing a major outage")
	case breez_sdk_spark.ServiceStatusUnknown:
		log.Printf("Spark status is unknown")
	}

	log.Printf("Last updated: %v", sparkStatus.LastUpdated)
	return nil
}

// ANCHOR_END: spark-status

// ANCHOR: disconnect
func Disconnect(sdk *breez_sdk_spark.BreezSdk) {
	sdk.Disconnect()
	// Frees the SDK's native memory now instead of when it is garbage collected.
	sdk.Destroy()
}

// ANCHOR_END: disconnect
