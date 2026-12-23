# Setup

Passkey Login uses a Relying Party (RP) to tie passkeys to your apps. Each platform you target (Web, Android, iOS / macOS) needs a configuration file declaring your app under the RP. Platform authenticators validate the RP association against these files before any WebAuthn ceremony.

## Hosting the configuration files

Two ways to set up the RP:

- **Shared with the Breez ecosystem (Breez-hosted, Android and iOS only).** A passkey registered in one Breez-registered app works in every other Breez-registered app on the same device, with no re-registration. [Contact us](mailto:contact@breez.technology?subject=Passkey%20configuration) to register your app, then pass `PasskeyProvider.BREEZ_RP_ID` as your `rpId`.
- **Scoped to your ecosystem (self-hosted).** A passkey registered against your RP works across the apps and web origins you list in your configuration files. You host the well-known files yourself on an HTTPS domain you control. Pass that domain as your `rpId` (for example, `"<your-rp-domain>"`).

Same code paths in either case; only the `rpId` value and who hosts the JSON differs.

**Web apps need to host their own RP**

We don't add web origins to the Breez shared RP, because browsers limit how many sites can share one RP (5 in practice). Use your own domain as the `rpId`. A passkey created under your own RP can't be used in other Breez-registered apps. To open the same wallet there, the user needs its recovery phrase (see [Backup](uxguide_login.md#backup)).

## Web: Related Origins

A web app served from your RP domain or one of its subdomains doesn't need this file. Host it only if you use the same RP from other domains, and list those domains in it.

**Path**: `/.well-known/webauthn`

```json
{
  "origins": [
    "https://your-app.example",
    "https://your-other-app.example"
  ]
}
```

**Requirements**: Chrome 128+, Edge 128+, Safari 18+, Firefox 152+. HTTPS required (localhost exempt during development).

**Related Origins: developer notes**

**Older browsers don't support Related Origins.** Passkey calls from a domain other than the RP's fail there. To support them, use a separate RP ID per domain.

**Browsers cap the number of distinct sites** in `origins` (5 in practice). Subdomains of one domain count once. For larger app families, partition into multiple RP IDs.

**Browsers cache `.well-known/webauthn` aggressively.** Adding or removing an origin takes effect only after the cache TTL expires.

## Android: Asset Links

**Path**: `/.well-known/assetlinks.json`

```json
[
  {
    "relation": [
      "delegate_permission/common.handle_all_urls",
      "delegate_permission/common.get_login_creds"
    ],
    "target": {
      "namespace": "android_app",
      "package_name": "com.example.yourapp",
      "sha256_cert_fingerprints": [
        "B6:16:AD:FE:C5:C6:D3:4C:93:01:5B:4A:79:20:21:4E:62:43:AB:29:28:EE:34:9A:F2:46:55:4B:54:FC:42:DF"
      ]
    }
  }
]
```

Replace `com.example.yourapp` with your application's package name and the fingerprint with your app's signing certificate SHA256. See the <a target="_blank" href="https://developers.google.com/digital-asset-links/v1/getting-started">Digital Asset Links</a> documentation and <a target="_blank" href="https://developer.android.com/identity/credential-manager/prerequisites">Credential Manager prerequisites</a>.

**Requirements**: Android 9+ (API 28) with Google Play Services, or Android 14+ (API 34) with any compatible authenticator. `compileSdkVersion` must be at least 34 (required by the `androidx.credentials` library, not the device).

## iOS / macOS: Apple App Site Association

**Path**: `/.well-known/apple-app-site-association`

```json
{
  "webcredentials": {
    "apps": [
      "TEAMID.com.example.yourapp"
    ]
  }
}
```

Replace `TEAMID` with your Apple Developer Team ID and `com.example.yourapp` with your bundle identifier. Your app must also declare the <a target="_blank" href="https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.developer.associated-domains">Associated Domains</a> capability in Xcode (**Signing & Capabilities**, then **Associated Domains**, then add `webcredentials:<your-rp-domain>`).

**iOS / macOS: Associated Domains entitlement required**

Without the Associated Domains entitlement declared in Xcode, passkey operations on iOS / macOS fail with a configuration error, even when `PasskeyClient.check_availability` returns `PasskeyAvailability::Available`.

**iOS / macOS: Expo Managed Workflow**

If you're using Expo, the Breez SDK plugin can configure the Associated Domains entitlement automatically. See the <a href="install_react_native.html#plugin-options">React Native/Expo installation guide</a> for details on the <code>enablePasskey</code> option.

**Requirements**: iOS 18.0+, macOS 15.0+.

---

Identifier casing: `get_info` here is `getInfo` in Swift, Kotlin, JavaScript, React Native and Flutter, and `GetInfo` in Go and C#. Enum variants: `SdkEvent::Synced` is `SdkEvent.SYNCED` in Python, `SdkEvent.synced` in Swift and Flutter, `SdkEventSynced` in Go, and `SdkEvent.Synced` elsewhere.
