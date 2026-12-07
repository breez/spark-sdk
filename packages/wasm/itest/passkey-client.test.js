'use strict'

// Offline tests for PasskeyClient.signIn through the Node WASM build: how the
// SDK reads the credential ID and user handle a JS PrfProvider returns, and the
// built-in web provider end to end against a stubbed navigator.credentials.get.
// Signing in with a label never reaches the label-store relays.

const assert = require('node:assert/strict')
const { test, before, afterEach } = require('node:test')

const { PasskeyClient } = require('@breeztech/breez-sdk-spark/nodejs')

const CREDENTIAL_ID = new Uint8Array([1, 2, 3, 4])
const USER_ID = new Uint8Array(16).fill(0x0a)

let PasskeyProvider
const originalNavigator = Object.getOwnPropertyDescriptor(globalThis, 'navigator')

before(async () => {
  ;({ PasskeyProvider } = await import('@breeztech/breez-sdk-spark/passkey-prf-provider'))
})

afterEach(() => {
  if (originalNavigator) {
    Object.defineProperty(globalThis, 'navigator', originalNavigator)
  } else {
    delete globalThis.navigator
  }
})

/** Fake PRF output for a salt: the salt bytes zero-padded to 32. */
function prfOutput(saltBytes) {
  const out = new Uint8Array(32)
  out.set(saltBytes.subarray(0, 32))
  return out
}

/** A JS PrfProvider whose deriveSeeds result carries `extra` next to the seeds. */
function stubProvider(extra) {
  return {
    deriveSeeds: async (salts) => ({
      seeds: salts.map((salt) => prfOutput(new TextEncoder().encode(salt))),
      ...extra,
    }),
    isSupported: async () => true,
    createPasskey: async () => {
      throw new Error('not used by signIn')
    },
    checkDomainAssociation: async () => ({ type: 'skipped', reason: 'test' }),
  }
}

function signIn(prfProvider) {
  return new PasskeyClient(prfProvider).signIn({ label: 'personal' })
}

function mnemonicOf(response) {
  const { mnemonic } = response.wallet.seed
  assert.equal(typeof mnemonic, 'string')
  return mnemonic
}

test('returns the provider user ID, not the credential ID', async () => {
  const response = await signIn(stubProvider({ credentialId: CREDENTIAL_ID, userId: USER_ID }))
  assert.deepEqual(response.credential.credentialId, CREDENTIAL_ID)
  assert.deepEqual(response.credential.userId, USER_ID)
})

test('reads a user ID given as an ArrayBuffer', async () => {
  const response = await signIn(
    stubProvider({ credentialId: CREDENTIAL_ID, userId: USER_ID.slice().buffer }),
  )
  assert.deepEqual(response.credential.userId, USER_ID)
})

test('an unusable user ID is absent and leaves the wallet unchanged', async () => {
  const baseline = await signIn(stubProvider({ credentialId: CREDENTIAL_ID }))
  for (const userId of [undefined, null, 'not-bytes', 16, {}, new Uint8Array(0)]) {
    const response = await signIn(stubProvider({ credentialId: CREDENTIAL_ID, userId }))
    assert.deepEqual(response.credential.credentialId, CREDENTIAL_ID)
    assert.equal(response.credential.userId ?? null, null, `userId ${String(userId)}`)
    assert.equal(mnemonicOf(response), mnemonicOf(baseline))
  }
})

test('a user ID without a credential ID is dropped', async () => {
  const response = await signIn(stubProvider({ userId: USER_ID }))
  assert.equal(response.credential ?? null, null)
})

test('the built-in web provider returns the asserted user handle', async () => {
  const get = async (options) => {
    const { first, second } = options.publicKey.extensions.prf.eval
    return {
      rawId: CREDENTIAL_ID.slice().buffer,
      response: { userHandle: USER_ID.slice().buffer },
      getClientExtensionResults: () => ({
        prf: { results: { first: prfOutput(first).buffer, second: prfOutput(second).buffer } },
      }),
    }
  }
  Object.defineProperty(globalThis, 'navigator', {
    value: { credentials: { get } },
    configurable: true,
    writable: true,
  })

  const response = await signIn(new PasskeyProvider())
  assert.deepEqual(response.credential.credentialId, CREDENTIAL_ID)
  assert.deepEqual(response.credential.userId, USER_ID)

  const viaStub = await signIn(stubProvider({ credentialId: CREDENTIAL_ID }))
  assert.equal(mnemonicOf(response), mnemonicOf(viaStub))
})
