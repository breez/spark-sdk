# Onboarding

Initialize the `PasskeyClient`, then run the onboarding flow that fits your platform.

## Initialization

`PasskeyClient` is the entry point for every passkey wallet operation. Construct one per app session and reuse it.

On web, iOS, Android, Flutter, and React Native it wires the built-in `PasskeyProvider` for you, defaulting to the Breez shared RP (`keys.breez.technology`): a Breez-registered app needs only its Breez API key. Web apps need to [host their own RP](./passkey_setup.md#hosting-the-configuration-files). Set `ProviderOptions` on the config to use your own RP or customize the picker identity. On other platforms, or for a custom PRF backend (hardware key, file-backed), implement `PrfProvider` and inject it:

```go
prfProvider := &CustomPrfProvider{}
apiKey := "<breez api key>"
// Fails when the config carries a proxy the relay transport cannot honour.
return breez_sdk_spark.NewPasskeyClient(prfProvider, &apiKey, nil)
```



**Parameters:**

| Parameter | Default | Description |
|---|---|---|
| `BreezApiKey` | **required** | Your Breez API key, used to authenticate to the Breez relay for label storage. |
| `DefaultLabel` | `"Default"` | Wallet label used when `PasskeyClient.Register` / `PasskeyClient.SignIn` receive none. Set on `PasskeyConfig`. |

Configure the built-in provider through `ProviderOptions` on `PasskeyConfig` (a `PasskeyProviderOptions`):

| Field | Default | Description |
|---|---|---|
| `RpId` | Breez shared RP | Relying Party ID: your app's domain, or unset for the Breez shared RP (`keys.breez.technology`) if your app is Breez-registered. Changing it later strands existing credentials. |
| `RpName` | `"Breez"` | Display name for your app, shown in some authenticator UIs. |
| `UserName` | `RpName` | Account identifier the OS sign-in picker shows beneath the display name, e.g. `john@doe.com`. Set a stable per-user value to keep each registration a distinct entry. |
| `UserDisplayName` | `UserName` | Human-friendly name the picker shows most prominently, e.g. `John Doe`. |

For platform-specific provider options (iOS `URLSession` / presentation anchor, Android `Activity`, web `authenticatorAttachment`) or a custom PRF backend, build the provider yourself and inject it. See [PRF providers](./passkey_prf_providers.md).

### Checking passkey availability

Call `PasskeyClient.CheckAvailability` before showing the passkey button. One call covers device support and your domain config, so you can hide the option on unsupported devices (older Android / iOS) or surface a configuration error (missing entitlement, undeployed AASA) before the user runs into an opaque WebAuthn failure.

```go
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
```



## Choosing a flow

The right flow depends on the platform:

- **iOS / Android** use a single-call unified flow backed by `PasskeyClient.ConnectWithPasskey`.
- **Web** uses the same unified flow where the browser supports immediate mediation, and two buttons ("Create a new passkey" / "Sign in with a passkey") otherwise.

For explicit control over each path, call `PasskeyClient.SignIn` and `PasskeyClient.Register` directly.

### Unified flow (iOS / Android)

One "Use Passkey" button: a silent sign-in for returning users, with automatic fall-through to registration on a fresh device.

The response's `Credential` field carries whichever credential signed in or was registered. See [Credential metadata](./passkey_credential_metadata.md) for using it.

Call it without a label to support multiple wallets per passkey: `Labels` then holds the returning user's full set (the response wallet is the default label). Show a picker when it has more than one entry and `PasskeyClient.SignIn` to the chosen label.

```go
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
```



### Web flow

`PasskeyClient.ConnectWithPasskey` works on web too, **where the browser supports immediate mediation** (recent Chromium). Check `PasskeyClient.SupportsImmediateMediation` and use the same single-button unified flow.

Where it isn't supported (Safari, Firefox, older browsers), present two buttons: **Create a new passkey** (calls `PasskeyClient.Register`) and **Sign in with a passkey** (calls `PasskeyClient.SignIn`). Without immediate mediation, WebAuthn reports "no credential" and "user cancelled" identically, so the SDK can't auto-detect the flow.

### Sign in and register

Call `PasskeyClient.SignIn` and `PasskeyClient.Register` directly for explicit control: the two web buttons, separate create-a-passkey and sign-in screens, or adding a new label for a returning user. Pass `wallet.seed` to `Connect` in either case.

#### Sign in

Sign in to an existing credential:

```go
// Returning-user-only sign-in. No fall-through to register.
label := "personal"
response, err := passkey.SignIn(breez_sdk_spark.SignInRequest{Label: &label})
if err != nil {
	return nil, err
}
return &response, nil
```



#### Register

Register a fresh credential:

```go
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
```



## Error recovery

Most passkey failures normalize to a `PrfProviderError` variant. Match on the variant to drive recovery:

| Variant | What it means | Recommended action |
|---|---|---|
| `PrfProviderErrorUserCancelled` | User dismissed the OS prompt | Sticky retry UI with "Try Again". |
| `PrfProviderErrorCredentialNotFound` | No matching credential on this device | Fall through to `PasskeyClient.Register`. |
| `PrfProviderErrorCredentialAlreadyExists` | Register hit a credential in `ExcludeCredentials` | Flip to `PasskeyClient.SignIn`; the OS picker surfaces the existing credential. |
| `PrfProviderErrorUserTimedOut` | OS biometric inactivity timeout, distinct from a cancel | Sticky retry with timeout-specific copy. **Do not** auto-retry. |
| `PrfProviderErrorPrfNotSupported` | Authenticator lacks the PRF extension | Fall back to mnemonic onboarding. |
| `PrfProviderErrorConfiguration` | Entitlement missing, AASA stale, or assetlinks malformed | Developer-facing error; surface the `PasskeyAvailabilityNotAssociated` reason. |
| `PrfProviderErrorGeneric` | Network or generic failure | Generic "try again later" UI. |

Those rows cover `PasskeyClient.SignIn`, and
`PasskeyClient.Register` up to the point the credential is created.
Once it exists, a failure from the authenticator arrives as the variant below
instead: a cancel, a timeout or an unsupported authenticator during the
derive no longer surfaces as its own `PrfProviderError`.

`PasskeyClient.Register` has one failure of its own that is **not** a
`PrfProviderError`:

| Variant | What it means | Recommended action |
|---|---|---|
| `PasskeyErrorCreatedButNotDerived` | The passkey was created, then the authenticator failed the derive that followed | Sign in pinned to the `credential_id` on the error. **Do not** register again. |

Handle it explicitly. The passkey exists on the device from that point on, so
registering again leaves the first one behind owning a wallet nothing points
to. A catch-all `else` branch will not fail to compile: it routes this into
your generic "try again" path, which is usually a retry that registers a
second passkey. It carries the underlying
`PrfProviderError` as `source`, so unwrap once and reuse the arms
above. Failures that are not the authenticator's (mnemonic, key derivation,
invalid PRF output) keep their own variant and are not wrapped.

Web exposes typed exception classes (`PasskeyAlreadyExistsError`, `PasskeyTimedOutError`, `PasskeyCredentialNotFoundError`) for `instanceof` matching. Rust callers can branch on the collapsed `error.kind()` instead of every variant.

Two recovery paths are common enough to show in full.

Flip to sign-in when register hits an existing credential:

```go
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
```



Show a sticky retry when the biometric timeout fires:

```go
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
```



See the [UX guide](./uxguide_login.md) for the recommended recovery UX.

## Supported specs

- [Seedless Restore](https://github.com/breez/seedless-restore): passkey-based wallet derivation and discovery
- [Nostr](https://github.com/nostr-protocol/nostr): relay-based event protocol for label storage
- [NIP-42](https://github.com/nostr-protocol/nips/blob/master/42.md): authentication of clients to relays
- [NIP-65](https://github.com/nostr-protocol/nips/blob/master/65.md): relay list metadata
