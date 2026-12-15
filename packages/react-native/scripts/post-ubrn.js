#!/usr/bin/env node
/**
 * Apply hand-edits to uniffi-bindgen-react-native-generated files after
 * running `yarn ubrn:android`, `yarn ubrn:ios`, or `yarn ubrn:checkout`.
 *
 * The code generator is unaware of the built-in passkey PRF provider, so
 * each regeneration would otherwise silently drop the few lines required
 * to:
 *
 *   1. android/build.gradle
 *        - add androidx.credentials / kotlinx-coroutines dependencies
 *          (needed by the hand-written BreezSdkSparkPasskeyModule.kt and
 *          CredentialManagerPrfCore.kt)
 *        - add `src/main/kotlin` to the Android gradle sourceSets so
 *          those hand-written files (which live under
 *          `android/src/main/kotlin/...` to survive `yarn ubrn:clean`)
 *          are actually compiled
 *        - guard `apply plugin: "kotlin-android"` so it is skipped when AGP
 *          has already registered the `kotlin` extension (AGP 9+ built-in
 *          Kotlin), which otherwise fails configuration
 *
 *   2. android/src/main/java/.../BreezSdkSparkReactNativePackage.kt
 *        - register BreezSdkSparkPasskeyModule alongside the generated
 *          UniFFI TurboModule so React Native can find it at runtime
 *
 *   3. BreezSdkSparkReactNative.podspec
 *        - narrow `public_header_files` to the ObjC PRF helper. The pod
 *          gained Swift with the passkey provider, so CocoaPods now builds
 *          an ObjC module from the umbrella header, and the generated C++
 *          and ObjC++ headers cannot be parsed as ObjC
 *
 *   4. cpp/generated/*.cpp (checked, never patched)
 *        - fail if the generated code comes from templates older than the
 *          pinned uniffi-bindgen-react-native: each file must contain the
 *          `OwnedBuffer` code and no raw `new uint8_t[]` copy. The pinned
 *          templates free the native copy of each string and RustBuffer
 *          passed over JSI when the JS engine garbage-collects its
 *          ArrayBuffer, which keeps memory use flat over many calls
 *
 * The PasskeyProvider class is exposed via a subpath export
 * (`@breeztech/breez-sdk-spark-react-native/passkey-prf-provider`) declared
 * in package.json `exports`, so no edit to the generated `src/index.tsx`
 * is required.
 *
 * Each patch is idempotent (runs as a no-op if already applied) and
 * errors loudly if its anchor cannot be found. If uniffi-bindgen-react-native
 * changes its output format, this script fails fast with an actionable
 * message instead of silently producing a broken package.
 *
 * Invoked automatically by the `ubrn:*` npm scripts; can also be run
 * manually via `yarn post-ubrn`.
 */

'use strict';

const fs = require('fs');
const path = require('path');

const args = process.argv.slice(2);
const checkMode = args.includes('--check') || args.includes('--dry-run');

const repoRoot = path.resolve(__dirname, '..');
const drift = [];
const errors = [];

function patchFile(relPath, label, patcher) {
  const filePath = path.join(repoRoot, relPath);
  if (!fs.existsSync(filePath)) {
    console.log(`[post-ubrn] ${label}: skipping, file not yet generated (${relPath})`);
    return;
  }
  let before, after;
  try {
    before = fs.readFileSync(filePath, 'utf8');
    after = patcher(before, label, relPath);
  } catch (err) {
    errors.push({ label, relPath, message: err.message });
    return;
  }
  if (before === after) {
    console.log(`[post-ubrn] ${label}: already patched (${relPath})`);
    return;
  }
  if (checkMode) {
    drift.push({ label, relPath });
    console.log(`[post-ubrn] ${label}: WOULD PATCH (${relPath})`);
    return;
  }
  fs.writeFileSync(filePath, after);
  console.log(`[post-ubrn] ${label}: patched (${relPath})`);
}

function requireAnchor(content, anchor, label, relPath) {
  if (!content.includes(anchor)) {
    throw new Error(
      `anchor not found. The uniffi-bindgen-react-native output format may ` +
        `have changed (check the installed version against the one this ` +
        `script was written for). See CLAUDE.md "Generated Files Policy" ` +
        `for how to update the patches. Expected anchor text:\n${anchor}`
    );
  }
}

// ---------------------------------------------------------------------------
// 1. android/build.gradle
// ---------------------------------------------------------------------------

patchFile(
  'android/build.gradle',
  'androidx.credentials dependencies',
  (content, label, relPath) => {
    if (content.includes('androidx.credentials:credentials:1.3.0')) {
      return content;
    }
    const anchor = '  implementation "org.jetbrains.kotlin:kotlin-stdlib:$kotlin_version"';
    requireAnchor(content, anchor, label, relPath);
    const injected = [
      anchor,
      '  implementation "androidx.credentials:credentials:1.3.0"',
      '  implementation "androidx.credentials:credentials-play-services-auth:1.3.0"',
      '  implementation "org.jetbrains.kotlinx:kotlinx-coroutines-android:1.8.0"',
    ].join('\n');
    return content.replace(anchor, injected);
  }
);

patchFile(
  'android/build.gradle',
  'src/main/kotlin sourceSet',
  (content, label, relPath) => {
    if (content.includes("main.kotlin.srcDirs += 'src/main/kotlin'")) {
      return content;
    }
    // The generated build.gradle already has a `sourceSets { main { ... } }`
    // block (for the new-architecture jni dirs). Extend it by adding the
    // hand-written kotlin source dir right after the opening `main {`.
    const anchor = `  sourceSets {
    main {
      if (isNewArchitectureEnabled()) {`;
    requireAnchor(content, anchor, label, relPath);
    return content.replace(
      anchor,
      `  sourceSets {
    main {
      main.kotlin.srcDirs += 'src/main/kotlin'
      if (isNewArchitectureEnabled()) {`
    );
  }
);

patchFile(
  'android/build.gradle',
  'AGP 9 built-in Kotlin guard',
  (content, label, relPath) => {
    if (content.includes("project.extensions.findByName('kotlin')")) {
      return content;
    }
    // Anchored on both applies, not just the Kotlin one: the guard is only
    // correct after AGP has registered its extensions, so a reordering
    // upstream must fail here rather than inject it where findByName always
    // returns null.
    const anchor = `apply plugin: "com.android.library"
apply plugin: "kotlin-android"`;
    requireAnchor(content, anchor, label, relPath);
    const injected = `apply plugin: "com.android.library"
// AGP 9 ships built-in Kotlin support and registers the \`kotlin\` extension
// itself. Applying the Kotlin plugin on top of it fails configuration with
// "Cannot add extension with name 'kotlin'". Only apply it when nothing has
// registered that extension yet.
if (project.extensions.findByName('kotlin') == null) {
  apply plugin: "kotlin-android"
}`;
    return content.replace(anchor, injected);
  }
);

// ---------------------------------------------------------------------------
// 2. android/src/main/java/.../BreezSdkSparkReactNativePackage.kt
// ---------------------------------------------------------------------------

const PACKAGE_KT_REL =
  'android/src/main/java/com/breeztech/breezsdkspark/BreezSdkSparkReactNativePackage.kt';

patchFile(
  PACKAGE_KT_REL,
  'BreezSdkSparkPasskeyModule getModule() registration',
  (content, label, relPath) => {
    if (content.includes('BreezSdkSparkPasskeyModule.NAME ->')) {
      return content;
    }
    const anchor = `  override fun getModule(name: String, reactContext: ReactApplicationContext): NativeModule? {
    return if (name == BreezSdkSparkReactNativeModule.NAME) {
      BreezSdkSparkReactNativeModule(reactContext)
    } else {
      null
    }
  }`;
    const replacement = `  override fun getModule(name: String, reactContext: ReactApplicationContext): NativeModule? {
    return when (name) {
      BreezSdkSparkReactNativeModule.NAME -> BreezSdkSparkReactNativeModule(reactContext)
      BreezSdkSparkPasskeyModule.NAME -> BreezSdkSparkPasskeyModule(reactContext)
      else -> null
    }
  }`;
    requireAnchor(content, anchor, label, relPath);
    return content.replace(anchor, replacement);
  }
);

patchFile(
  PACKAGE_KT_REL,
  'BreezSdkSparkPasskeyModule ReactModuleInfo registration',
  (content, label, relPath) => {
    if (content.includes('moduleInfos[BreezSdkSparkPasskeyModule.NAME]')) {
      return content;
    }
    const anchor = `        true // isTurboModule
      )
      moduleInfos
    }
  }
}`;
    const replacement = `        true // isTurboModule
      )
      moduleInfos[BreezSdkSparkPasskeyModule.NAME] = ReactModuleInfo(
        BreezSdkSparkPasskeyModule.NAME,
        BreezSdkSparkPasskeyModule.NAME,
        false,  // canOverrideExistingModule
        false,  // needsEagerInit
        false,  // isCxxModule
        false // isTurboModule (standard native module)
      )
      moduleInfos
    }
  }
}`;
    requireAnchor(content, anchor, label, relPath);
    return content.replace(anchor, replacement);
  }
);

// ---------------------------------------------------------------------------
// 3. BreezSdkSparkReactNative.podspec
// ---------------------------------------------------------------------------

patchFile(
  'BreezSdkSparkReactNative.podspec',
  'public_header_files (keep C++ out of the ObjC umbrella)',
  (content, label, relPath) => {
    const declaration = '  s.public_header_files = "ios/PasskeyPRFHelper.h"';
    if (content.includes(declaration)) {
      return content;
    }
    // Any other value silently re-widens the umbrella, so refuse to inject a
    // second, conflicting assignment.
    if (/^\s*s\.public_header_files\s*=/m.test(content)) {
      throw new Error(
        `podspec already declares s.public_header_files with an unexpected ` +
          `value. The pod contains Swift, so its umbrella must stay ObjC-only. ` +
          `Reconcile by hand before regenerating.`
      );
    }
    const anchor = '  s.vendored_frameworks = "build/RnBreezSdkSpark.xcframework"';
    requireAnchor(content, anchor, label, relPath);
    const injected = [
      '  # The pod contains Swift, so CocoaPods builds an ObjC module from the umbrella',
      '  # header, which is parsed as ObjC and not ObjC++. Every other header here is',
      '  # C++ or reaches it transitively (BreezSdkSparkReactNative.h imports the',
      '  # ObjC++ codegen spec under RCT_NEW_ARCH_ENABLED), so only the helper the',
      '  # Swift sources need is public.',
      declaration,
      anchor,
    ].join('\n');
    return content.replace(anchor, injected);
  }
);

// ---------------------------------------------------------------------------
// 4. cpp/generated/*.cpp
// ---------------------------------------------------------------------------

const GENERATED_CPP_DIR = 'cpp/generated';
// Every generated .cpp includes both RustBufferHelper.cpp, which defines
// OwnedBuffer, and StringHelper.cpp, the only template that emits
// OwnedBuffer::clear(.
const REQUIRED_TEMPLATE_CODE = ['class OwnedBuffer', 'OwnedBuffer::clear('];
const OLD_TEMPLATE_CODE = ['new uint8_t['];

function checkGeneratedTemplateVersion() {
  const label = 'generated C++ template version';
  const dir = path.join(repoRoot, GENERATED_CPP_DIR);
  const files = fs.existsSync(dir)
    ? fs.readdirSync(dir).filter((f) => f.endsWith('.cpp'))
    : [];
  if (files.length === 0) {
    console.log(`[post-ubrn] ${label}: skipping, not yet generated (${GENERATED_CPP_DIR})`);
    return;
  }
  for (const file of files) {
    const relPath = `${GENERATED_CPP_DIR}/${file}`;
    const content = fs.readFileSync(path.join(repoRoot, relPath), 'utf8');
    const problems = [
      ...REQUIRED_TEMPLATE_CODE.filter((code) => !content.includes(code)).map(
        (code) => `lacks ${code}`
      ),
      ...OLD_TEMPLATE_CODE.filter((code) => content.includes(code)).map(
        (code) => `has ${code}`
      ),
    ];
    if (problems.length > 0) {
      errors.push({
        label,
        relPath,
        message:
          `${problems.join(' and ')}, so it comes from older ` +
          `uniffi-bindgen-react-native templates.`,
      });
    } else {
      console.log(`[post-ubrn] ${label}: ok (${relPath})`);
    }
  }
}

checkGeneratedTemplateVersion();

if (errors.length > 0) {
  console.error('');
  console.error(`[post-ubrn] ${errors.length} step(s) failed:`);
  for (const { label, relPath, message } of errors) {
    console.error(`  - ${label} (${relPath})`);
    console.error(`    ${message.split('\n').join('\n    ')}`);
  }
  process.exit(2);
}

if (checkMode && drift.length > 0) {
  console.error('');
  console.error(
    `[post-ubrn] ${drift.length} generated file(s) are out of sync with the ` +
      `committed hand-edits:`
  );
  for (const { label, relPath } of drift) {
    console.error(`  - ${label} (${relPath})`);
  }
  console.error('');
  console.error(
    'Run `yarn post-ubrn` inside packages/react-native and commit the diff, ' +
      'or revert whatever change dropped the patches. See CLAUDE.md ' +
      '"Generated Files Policy" for context.'
  );
  process.exit(1);
}

console.log('[post-ubrn] done.');
