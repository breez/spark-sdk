package main

import (
	"bufio"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	breez_sdk_spark "github.com/breez/breez-sdk-spark-go/breez_sdk_spark"
)

// PasskeyProvider identifies which PRF provider to use.
type PasskeyProvider int

const (
	PasskeyProviderFile PasskeyProvider = iota
	PasskeyProviderYubiKey
	PasskeyProviderFido2
)

// PasskeyConfig holds passkey-related CLI options.
type PasskeyConfig struct {
	Provider   PasskeyProvider
	Label      *string
	ListLabels bool
	StoreLabel bool
	RpID       *string
}

// parsePasskeyProvider parses a provider name string into a PasskeyProvider.
func parsePasskeyProvider(s string) (PasskeyProvider, error) {
	switch strings.ToLower(s) {
	case "file":
		return PasskeyProviderFile, nil
	case "yubikey":
		return PasskeyProviderYubiKey, nil
	case "fido2":
		return PasskeyProviderFido2, nil
	default:
		return 0, fmt.Errorf("invalid passkey provider '%s' (valid: file, yubikey, fido2)", s)
	}
}

// ---------------------------------------------------------------------------
// File-based PRF provider
// ---------------------------------------------------------------------------

const secretFileName = "seedless-restore-secret"

// FilePrfProvider implements breez_sdk_spark.PrfProvider using
// HMAC-SHA256 with a secret stored in a file.
type FilePrfProvider struct {
	secret [32]byte
}

// NewFilePrfProvider creates a FilePrfProvider. If the secret file doesn't
// exist a random 32-byte secret is generated and persisted.
func NewFilePrfProvider(dataDir string) (*FilePrfProvider, error) {
	secretPath := filepath.Join(dataDir, secretFileName)

	data, err := os.ReadFile(secretPath)
	if err == nil {
		if len(data) != 32 {
			return nil, fmt.Errorf("invalid secret file: expected 32 bytes, got %d", len(data))
		}
		var secret [32]byte
		copy(secret[:], data)
		return &FilePrfProvider{secret: secret}, nil
	}
	if !os.IsNotExist(err) {
		return nil, fmt.Errorf("failed to read secret file: %w", err)
	}

	// Generate new random secret
	var secret [32]byte
	if _, err := rand.Read(secret[:]); err != nil {
		return nil, fmt.Errorf("failed to generate secret: %w", err)
	}

	if err := os.MkdirAll(dataDir, 0755); err != nil {
		return nil, fmt.Errorf("failed to create data directory: %w", err)
	}
	if err := os.WriteFile(secretPath, secret[:], 0600); err != nil {
		return nil, fmt.Errorf("failed to write secret file: %w", err)
	}

	return &FilePrfProvider{secret: secret}, nil
}

func (f *FilePrfProvider) DeriveSeeds(request breez_sdk_spark.DeriveSeedsRequest) (breez_sdk_spark.DeriveSeedsOutput, error) {
	seeds := make([][]byte, 0, len(request.Salts))
	for _, salt := range request.Salts {
		mac := hmac.New(sha256.New, f.secret[:])
		mac.Write([]byte(salt))
		seeds = append(seeds, mac.Sum(nil))
	}
	return breez_sdk_spark.DeriveSeedsOutput{Seeds: seeds, CredentialId: nil, UserId: nil}, nil
}

func (f *FilePrfProvider) IsSupported() (bool, error) {
	return true, nil
}

func (f *FilePrfProvider) CreatePasskey(excludeCredentials [][]byte, salts []string) (breez_sdk_spark.CreatePasskeyOutput, error) {
	return breez_sdk_spark.CreatePasskeyOutput{}, fmt.Errorf(
		"file-backed PRF provider does not implement create-credential; " +
			"use sign-in by label instead")
}

func (f *FilePrfProvider) CheckDomainAssociation() (breez_sdk_spark.DomainAssociation, error) {
	return breez_sdk_spark.DomainAssociationSkipped{
		Reason: "FilePrfProvider does not verify domain association",
	}, nil
}

// ---------------------------------------------------------------------------
// Stub providers for hardware-dependent backends
// ---------------------------------------------------------------------------

type notYetSupportedProvider struct {
	name string
}

func (p *notYetSupportedProvider) notYet() error {
	return fmt.Errorf("%s passkey provider is not yet supported in the Go CLI", p.name)
}

func (p *notYetSupportedProvider) DeriveSeeds(_ breez_sdk_spark.DeriveSeedsRequest) (breez_sdk_spark.DeriveSeedsOutput, error) {
	return breez_sdk_spark.DeriveSeedsOutput{}, p.notYet()
}

func (p *notYetSupportedProvider) IsSupported() (bool, error) {
	return false, p.notYet()
}

func (p *notYetSupportedProvider) CreatePasskey(_ [][]byte, _ []string) (breez_sdk_spark.CreatePasskeyOutput, error) {
	return breez_sdk_spark.CreatePasskeyOutput{}, p.notYet()
}

func (p *notYetSupportedProvider) CheckDomainAssociation() (breez_sdk_spark.DomainAssociation, error) {
	return breez_sdk_spark.DomainAssociationSkipped{
		Reason: fmt.Sprintf("%s does not verify domain association", p.name),
	}, nil
}

// ---------------------------------------------------------------------------
// Passkey seed resolution (orchestration)
// ---------------------------------------------------------------------------

// resolvePasskeySeed derives a wallet seed using the given PRF provider,
// matching the Rust CLI's resolve_passkey_seed logic.
func resolvePasskeySeed(
	provider breez_sdk_spark.PrfProvider,
	breezAPIKey *string,
	label *string,
	listLabels bool,
	storeLabel bool,
	proxy *breez_sdk_spark.ProxyConfig,
) (breez_sdk_spark.Seed, error) {
	var passkeyConfig *breez_sdk_spark.PasskeyConfig
	if proxy != nil {
		passkeyConfig = &breez_sdk_spark.PasskeyConfig{
			Proxy: proxy,
		}
	}
	passkey, err := breez_sdk_spark.NewPasskeyClient(provider, breezAPIKey, passkeyConfig)
	if err = liftError(err); err != nil {
		return nil, err
	}

	// --list-labels: discovery sign-in (no cached label) returns the
	// published label set; prompt the user to pick one.
	resolvedName := label
	if listLabels {
		fmt.Println("Querying Nostr for available labels...")
		discovery, err := passkey.SignIn(breez_sdk_spark.SignInRequest{Label: nil})
		if err = liftError(err); err != nil {
			return nil, fmt.Errorf("failed to discover labels: %w", err)
		}
		labels := discovery.Labels

		if len(labels) == 0 {
			return nil, fmt.Errorf("no labels found on Nostr for this identity")
		}

		fmt.Println("Available labels:")
		for i, name := range labels {
			fmt.Printf("  %d: %s\n", i+1, name)
		}

		fmt.Printf("Select label (1-%d): ", len(labels))
		reader := bufio.NewReader(os.Stdin)
		input, _ := reader.ReadString('\n')
		idx, err := strconv.Atoi(strings.TrimSpace(input))
		if err != nil {
			return nil, fmt.Errorf("invalid selection")
		}
		if idx < 1 || idx > len(labels) {
			return nil, fmt.Errorf("selection out of range")
		}

		selected := labels[idx-1]
		resolvedName = &selected
	}

	// --store-label: publish to Nostr
	if storeLabel && resolvedName != nil {
		fmt.Printf("Publishing label '%s' to Nostr...\n", *resolvedName)
		if err := liftError(passkey.Labels().Store(*resolvedName)); err != nil {
			return nil, fmt.Errorf("failed to store label: %w", err)
		}
		fmt.Printf("Label '%s' published successfully.\n", *resolvedName)
	}

	response, err := passkey.SignIn(breez_sdk_spark.SignInRequest{Label: resolvedName})
	if err = liftError(err); err != nil {
		return nil, fmt.Errorf("failed to derive wallet: %w", err)
	}
	return response.Wallet.Seed, nil
}

// buildPrfProvider creates a PrfProvider for the given provider type.
func buildPrfProvider(provider PasskeyProvider, dataDir string) (breez_sdk_spark.PrfProvider, error) {
	switch provider {
	case PasskeyProviderFile:
		return NewFilePrfProvider(dataDir)
	case PasskeyProviderYubiKey:
		return &notYetSupportedProvider{name: "YubiKey"}, nil
	case PasskeyProviderFido2:
		return &notYetSupportedProvider{name: "FIDO2"}, nil
	default:
		return nil, fmt.Errorf("unknown passkey provider")
	}
}
