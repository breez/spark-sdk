'use strict'

// Offline tests for the web PasskeyProvider's deriveSeeds against a stubbed
// navigator.credentials.get: the seeds and credential ID it returns, and the
// user handle it reads from the assertion. No network.

const assert = require('node:assert/strict')
const { test, before, afterEach } = require('node:test')

const CREDENTIAL_ID = new Uint8Array([1, 2, 3, 4])
const HANDLE = new Uint8Array(16).fill(0x0a)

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
  return out.buffer
}

function expectedSeed(salt) {
  return new Uint8Array(prfOutput(new TextEncoder().encode(salt)))
}

/**
 * Stubs navigator.credentials.get. Call N answers with `responses[N]` (the
 * last one repeats): `userHandle` is the assertion's handle, `dropSecond`
 * drops `prf.results.second`. Returns the request options of each call.
 */
function stubAssertions(responses) {
  const calls = []
  const get = async (options) => {
    const response = responses[Math.min(calls.length, responses.length - 1)]
    calls.push(options)
    const { first, second } = options.publicKey.extensions.prf.eval
    const results = { first: prfOutput(first) }
    if (second && !response.dropSecond) {
      results.second = prfOutput(second)
    }
    return {
      rawId: CREDENTIAL_ID.slice().buffer,
      response: { userHandle: response.userHandle },
      getClientExtensionResults: () => ({ prf: { results } }),
    }
  }
  Object.defineProperty(globalThis, 'navigator', {
    value: { credentials: { get } },
    configurable: true,
    writable: true,
  })
  return calls
}

function handleBuffer() {
  return HANDLE.slice().buffer
}

test('seeds and credential ID do not depend on the user handle', async () => {
  const salts = ['account-master', 'personal']
  const results = []
  for (const userHandle of [handleBuffer(), null]) {
    stubAssertions([{ userHandle }])
    results.push(await new PasskeyProvider().deriveSeeds(salts))
  }
  for (const result of results) {
    assert.deepEqual(result.seeds, salts.map(expectedSeed))
    assert.deepEqual(result.credentialId, CREDENTIAL_ID)
  }
})

test('returns the user handle, or null without one', async () => {
  for (const salts of [['personal'], ['account-master', 'personal']]) {
    stubAssertions([{ userHandle: handleBuffer() }])
    const withHandle = await new PasskeyProvider().deriveSeeds(salts)
    assert.deepEqual(withHandle.userId, HANDLE)

    stubAssertions([{ userHandle: null }])
    const withoutHandle = await new PasskeyProvider().deriveSeeds(salts)
    assert.equal(withoutHandle.userId, null)
  }
})

test('keeps the handle when the pinned recovery assertion omits it', async () => {
  const calls = stubAssertions([
    { userHandle: handleBuffer(), dropSecond: true },
    { userHandle: null },
  ])
  const salts = ['account-master', 'personal']
  const result = await new PasskeyProvider().deriveSeeds(salts)

  assert.equal(calls.length, 2)
  assert.deepEqual(
    calls[1].publicKey.allowCredentials.map((c) => c.id),
    [CREDENTIAL_ID],
  )
  assert.deepEqual(result.seeds, salts.map(expectedSeed))
  assert.deepEqual(result.userId, HANDLE)
})

test('a malformed handle reads as absent without failing the derive', async () => {
  for (const userHandle of ['not-bytes', 16, {}, new ArrayBuffer(0), undefined]) {
    stubAssertions([{ userHandle }])
    const result = await new PasskeyProvider().deriveSeeds(['personal'])
    assert.deepEqual(result.seeds, [expectedSeed('personal')])
    assert.equal(result.userId, null, `handle ${String(userHandle)}`)
  }
})

test('accepts a handle given as a typed array view', async () => {
  const backing = new Uint8Array(20).fill(0xff)
  backing.set(HANDLE, 2)
  stubAssertions([{ userHandle: backing.subarray(2, 18) }])
  const result = await new PasskeyProvider().deriveSeeds(['personal'])
  assert.deepEqual(result.userId, HANDLE)
})

test('a later derive does not reuse an earlier handle', async () => {
  const provider = new PasskeyProvider()
  stubAssertions([{ userHandle: handleBuffer() }])
  assert.deepEqual((await provider.deriveSeeds(['personal'])).userId, HANDLE)

  stubAssertions([{ userHandle: null }])
  assert.equal((await provider.deriveSeeds(['personal'])).userId, null)
})

test('empty salts run no assertion', async () => {
  const calls = stubAssertions([{ userHandle: handleBuffer() }])
  const result = await new PasskeyProvider().deriveSeeds([])
  assert.deepEqual(result, { seeds: [], credentialId: null, userId: null })
  assert.equal(calls.length, 0)
})
