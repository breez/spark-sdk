package example

import (
	"errors"
	"log"

	"github.com/breez/breez-sdk-spark-go/breez_sdk_spark"
)

// ANCHOR: implement-prf-provider
// Implement the PrfProvider interface for a custom authenticator (hardware
// key, FIDO2, file-backed). Every method is required: satisfying a Go
// interface has no defaults, unlike the Rust trait.
type CustomPrfProvider struct{}

func (p *CustomPrfProvider) DeriveSeeds(
	request breez_sdk_spark.DeriveSeedsRequest,
) (breez_sdk_spark.DeriveSeedsOutput, error) {
	// Return one 32-byte PRF output per salt, in input order.
	panic("Implement using WebAuthn or native passkey APIs")
}

func (p *CustomPrfProvider) IsSupported() (bool, error) {
	panic("Check platform passkey availability")
}

func (p *CustomPrfProvider) CreatePasskey(
	excludeCredentials [][]byte,
	salts []string,
) (breez_sdk_spark.CreatePasskeyOutput, error) {
	// Register a credential and return its ID plus attestation.
	//
	// Return a nil Seeds unless the platform evaluated PRF during the create
	// ceremony and gave one output per salt. Seeds returned here must equal
	// what DeriveSeeds returns for the same salts.
	panic("Implement registration via native passkey API")
}

func (p *CustomPrfProvider) CheckDomainAssociation() (breez_sdk_spark.DomainAssociation, error) {
	return breez_sdk_spark.DomainAssociationSkipped{
		Reason: "CustomPrfProvider does not verify domain association",
	}, nil
}

// ANCHOR_END: implement-prf-provider

func CheckAvailability() {
	prfProvider := &CustomPrfProvider{}
	passkey, _ := breez_sdk_spark.NewPasskeyClient(prfProvider, nil, nil)

	// ANCHOR: check-availability
	availability, err := passkey.CheckAvailability()
	if err != nil {
		return
	}
	switch r := availability.(type) {
	case breez_sdk_spark.PasskeyAvailabilityAvailable:
		// Show passkey as primary option.
		_ = r
	case breez_sdk_spark.PasskeyAvailabilityPrfUnsupported:
		// Fall back to mnemonic flow.
		_ = r
	case breez_sdk_spark.PasskeyAvailabilityNotAssociated:
		log.Printf("Domain association failed (source=%s): %s", r.Source, r.Reason)
	case breez_sdk_spark.PasskeyAvailabilitySkipped:
		// No verification source on this platform; proceed normally.
		_ = r
	}
	// ANCHOR_END: check-availability
}

func SetupPasskeyClient() (*breez_sdk_spark.PasskeyClient, error) {
	// ANCHOR: setup-client
	prfProvider := &CustomPrfProvider{}
	apiKey := "<breez api key>"
	// Fails when the config carries a proxy the relay transport cannot honour.
	return breez_sdk_spark.NewPasskeyClient(prfProvider, &apiKey, nil)
	// ANCHOR_END: setup-client
}

func ConnectWithPasskey() (*breez_sdk_spark.BreezSdk, error) {
	prfProvider := &CustomPrfProvider{}
	passkey, _ := breez_sdk_spark.NewPasskeyClient(prfProvider, nil, nil)

	// ANCHOR: connect-with-passkey
	// Silent sign-in for a returning user, fall-through to register on a fresh device.
	// No label: derives the default wallet and discovers this passkey's full label set.
	response, err := passkey.ConnectWithPasskey(breez_sdk_spark.ConnectWithPasskeyRequest{})
	if err != nil {
		return nil, err
	}

	if len(response.Labels) > 1 {
		// Returning multi-wallet user: let them pick a label and SignIn to it.
		// passkey.SignIn(breez_sdk_spark.SignInRequest{Label: &chosenLabel})
	}

	config := breez_sdk_spark.DefaultConfig(breez_sdk_spark.NetworkMainnet)
	sdk, err := breez_sdk_spark.Connect(breez_sdk_spark.ConnectRequest{
		Config:     config,
		Seed:       response.Wallet.Seed,
		StorageDir: "./.data",
	})
	if err != nil {
		return nil, err
	}
	// ANCHOR_END: connect-with-passkey
	return sdk, nil
}

func SignInExistingUser() (*breez_sdk_spark.SignInResponse, error) {
	prfProvider := &CustomPrfProvider{}
	passkey, _ := breez_sdk_spark.NewPasskeyClient(prfProvider, nil, nil)

	// ANCHOR: sign-in
	// Returning-user-only sign-in. No fall-through to register.
	label := "personal"
	response, err := passkey.SignIn(breez_sdk_spark.SignInRequest{Label: &label})
	if err != nil {
		return nil, err
	}
	return &response, nil
	// ANCHOR_END: sign-in
}

func RegisterNewPasskey() (*breez_sdk_spark.BreezSdk, error) {
	prfProvider := &CustomPrfProvider{}
	passkey, _ := breez_sdk_spark.NewPasskeyClient(prfProvider, nil, nil)

	// ANCHOR: register-passkey
	label := "personal"
	response, err := passkey.Register(breez_sdk_spark.RegisterRequest{Label: &label})
	if err != nil {
		return nil, err
	}

	config := breez_sdk_spark.DefaultConfig(breez_sdk_spark.NetworkMainnet)
	sdk, err := breez_sdk_spark.Connect(breez_sdk_spark.ConnectRequest{
		Config:     config,
		Seed:       response.Wallet.Seed,
		StorageDir: "./.data",
	})
	if err != nil {
		return nil, err
	}
	// ANCHOR_END: register-passkey
	return sdk, nil
}

func CredentialMetadata() error {
	prfProvider := &CustomPrfProvider{}
	passkey, _ := breez_sdk_spark.NewPasskeyClient(prfProvider, nil, nil)

	// ANCHOR: credential-metadata
	label := "personal"
	response, err := passkey.Register(breez_sdk_spark.RegisterRequest{Label: &label})
	if err != nil {
		return err
	}

	if response.Credential != nil {
		// Persist to reopen the same wallet on sign-in
		log.Println(response.Credential.CredentialId)
		// Authenticator model (display hint, unverified)
		log.Println(response.Credential.Aaguid)
		// Whether the passkey syncs across devices
		log.Println(response.Credential.BackupEligible)
	}

	// Pin the stored credential ID so the OS can't substitute a sibling
	// credential, which would derive a different wallet.
	signInResponse, err := passkey.SignIn(breez_sdk_spark.SignInRequest{
		Label:            &label,
		AllowCredentials: &[][]byte{
			// stored CredentialId bytes
		},
	})
	if err != nil {
		return err
	}
	// Pass to connect() to open the wallet
	log.Println(signInResponse.Wallet.Seed)
	// Label this wallet was derived from
	log.Println(signInResponse.Wallet.Label)
	// This passkey's labels (populated on discovery sign-in)
	log.Println(signInResponse.Labels)
	// Credential signed in with (credential_id only)
	log.Println(signInResponse.Credential)
	// ANCHOR_END: credential-metadata
	return nil
}

func ListLabels() ([]string, error) {
	prfProvider := &CustomPrfProvider{}
	breezApiKey := "<breez api key>"
	passkey, _ := breez_sdk_spark.NewPasskeyClient(prfProvider, &breezApiKey, nil)
	// ANCHOR: list-labels
	labels, err := passkey.Labels().List()
	if err != nil {
		return nil, err
	}
	for _, label := range labels {
		log.Printf("Found label: %s", label)
	}
	// ANCHOR_END: list-labels
	return labels, nil
}

func StoreLabel() error {
	prfProvider := &CustomPrfProvider{}
	breezApiKey := "<breez api key>"
	passkey, _ := breez_sdk_spark.NewPasskeyClient(prfProvider, &breezApiKey, nil)
	// ANCHOR: store-label
	err := passkey.Labels().Store("personal")
	if err != nil {
		return err
	}
	// ANCHOR_END: store-label
	return nil
}

func CheckDomain() error {
	// ANCHOR: domain-association
	// Diagnostic only: never blocks the ceremony.
	prfProvider := &CustomPrfProvider{}
	result, err := prfProvider.CheckDomainAssociation()
	if err != nil {
		return err
	}

	switch r := result.(type) {
	case breez_sdk_spark.DomainAssociationAssociated:
		// Safe to proceed.
		_ = r
	case breez_sdk_spark.DomainAssociationNotAssociated:
		log.Printf("Domain association failed (source=%s): %s", r.Source, r.Reason)
		return nil
	case breez_sdk_spark.DomainAssociationSkipped:
		// Verification could not be performed; proceed normally.
		_ = r
	}
	// ANCHOR_END: domain-association
	return nil
}

func RecoverFromAlreadyExists() (*breez_sdk_spark.Wallet, error) {
	prfProvider := &CustomPrfProvider{}
	passkey, _ := breez_sdk_spark.NewPasskeyClient(prfProvider, nil, nil)

	// ANCHOR: recover-already-exists
	label := "personal"
	registerResponse, err := passkey.Register(breez_sdk_spark.RegisterRequest{
		Label:              &label,
		ExcludeCredentials: &[][]byte{
			// app-persisted credential IDs from prior registrations
		},
	})
	if err == nil {
		return &registerResponse.Wallet, nil
	}

	if !errors.Is(err, breez_sdk_spark.ErrPrfProviderErrorCredentialAlreadyExists) {
		return nil, err
	}

	// A matching credential already exists; sign in to it instead.
	signInResponse, err := passkey.SignIn(breez_sdk_spark.SignInRequest{Label: &label})
	if err != nil {
		return nil, err
	}
	return &signInResponse.Wallet, nil
	// ANCHOR_END: recover-already-exists
}

func HandleTimeout() (*breez_sdk_spark.SignInResponse, error) {
	prfProvider := &CustomPrfProvider{}
	passkey, _ := breez_sdk_spark.NewPasskeyClient(prfProvider, nil, nil)

	// ANCHOR: handle-timeout
	// Biometric inactivity timeout, distinct from a user cancel.
	label := "personal"
	response, err := passkey.SignIn(breez_sdk_spark.SignInRequest{Label: &label})
	if err != nil {
		if errors.Is(err, breez_sdk_spark.ErrPrfProviderErrorUserTimedOut) {
			// Show a retry UI. Do NOT auto-retry without user input.
			log.Print("Sign-in timed out: show \"Try Again\" UI.")
		}
		return nil, err
	}
	return &response, nil
	// ANCHOR_END: handle-timeout
}
