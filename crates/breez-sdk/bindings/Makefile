UNAME := $(shell uname)
OS_NAME=$(shell uname | tr '[:upper:]' '[:lower:]')
FFI_DIR := ffi/
BIN_NAME := libbreez_sdk_spark_bindings
TARGET_DIR := ../../../target/
RELEASE_DIR := $(TARGET_DIR)release

ifeq ($(UNAME), Darwin)
	CLANG_PREFIX += AR=$(shell brew --prefix llvm)/bin/llvm-ar CC=$(shell brew --prefix llvm)/bin/clang
	BIN_EXT := dylib
else ifeq ($(UNAME), Linux)
	BIN_EXT := so
endif

BIN_PATH := $(RELEASE_DIR)/$(BIN_NAME).$(BIN_EXT)
INSTALL_PREFIX := CARGO_TARGET_DIR="$(TARGET_DIR)"

bindings-csharp: build-release install-uniffi-bindgen-cs
	uniffi-bindgen-cs --library $(BIN_PATH) --no-format -o $(FFI_DIR)csharp -c ./uniffi.toml

bindings-kotlin: build-release install-uniffi-bindgen-gobley
	gobley-uniffi-bindgen --library -o $(FFI_DIR)kotlin \
		--crate-configs breez_sdk_spark_bindings=./uniffi.toml \
		--crate-configs breez_sdk_spark=../core/uniffi.toml \
		$(BIN_PATH)

bindings-golang: build-release install-uniffi-bindgen-golang
	uniffi-bindgen-go --library $(BIN_PATH) -o $(FFI_DIR)golang -c ./uniffi.toml

bindings-python: build-release
	cargo run -p uniffi-bindgen -- generate --library $(BIN_PATH) --no-format --language python -o $(FFI_DIR)python

bindings-swift: build-release
	cargo run -p uniffi-bindgen -- generate --library $(BIN_PATH) --no-format --language swift -o $(FFI_DIR)swift

build-release:
	cargo build --release $(if $(CARGO_FEATURES),--features $(CARGO_FEATURES))

build-release-target-%: install-target-%
	cargo build --release --target $* $(if $(CARGO_FEATURES),--features $(CARGO_FEATURES))

install-uniffi-bindgen-cs:
	$(INSTALL_PREFIX) cargo install uniffi-bindgen-cs --git https://github.com/breez/uniffi-bindgen-cs --rev c1c339be6ae66493e4cf2a299d204f14283e6472 --locked

install-uniffi-bindgen-gobley:
	@command -v gobley-uniffi-bindgen >/dev/null 2>&1 || $(INSTALL_PREFIX) cargo install gobley-uniffi-bindgen --git https://github.com/breez/gobley --rev 9d658a6750f44d690e4143e609ba3dd65df432e8 --locked

install-uniffi-bindgen-golang:
	$(INSTALL_PREFIX) cargo install uniffi-bindgen-go --git https://github.com/breez/uniffi-bindgen-go --rev 16dbddf8a782f848915e92200321645117f1df02 --locked

# Pinned to a commit of the v0.29.4-with-fixes branch, which still moves. Override
# UNIFFI_DART_GIT with a file:// URL to install from a local checkout. --force
# replaces a generator from another commit that cargo doesn't track, such as one
# a CI cache restored. It builds in a throwaway target directory: in a shared one,
# cargo reuses the previous commit's build after the pin moves.
UNIFFI_DART_GIT ?= https://github.com/breez/uniffi-dart
UNIFFI_DART_REV ?= da31cf57be5ebaa6545dc2dc7653764fc3461758
install-uniffi-bindgen-dart:
	env -u CARGO_TARGET_DIR cargo install --force uniffi-dart --git $(UNIFFI_DART_GIT) --rev $(UNIFFI_DART_REV) --features binary --bin uniffi_bindgen_dart

install-target-%:
	$(CLANG_PREFIX) rustup target add $*

## Android
check-ndk:
	@if [ ! -d "${ANDROID_NDK_HOME}" ] ; then \
		echo "Error: Please, set the ANDROID_NDK_HOME env variable to point to your NDK folder" ; \
		exit 1 ; \
	fi

build-ndk-release-target-%: check-ndk install-target-%
	cargo ndk -t $* -o $(FFI_DIR)kotlin/jniLibs build --release

build-android: install-uniffi-bindgen-gobley build-ndk-release-target-aarch64-linux-android build-ndk-release-target-armv7-linux-androideabi build-ndk-release-target-i686-linux-android build-ndk-release-target-x86_64-linux-android
	gobley-uniffi-bindgen --library -o $(FFI_DIR)kotlin \
		--crate-configs breez_sdk_spark_bindings=./uniffi.toml \
		--crate-configs breez_sdk_spark=../core/uniffi.toml \
		$(TARGET_DIR)aarch64-linux-android/release/$(BIN_NAME).so

package-android: build-android
	rm -f $(FFI_DIR)kotlin/jniLibs/**/*spark.so
	cp -r $(FFI_DIR)kotlin/jniLibs langs/android/lib/src/main
	cp -r $(FFI_DIR)kotlin/main/kotlin/breez_sdk_spark langs/android/lib/src/main/kotlin/
	cd langs/android && ./gradlew assemble
	mkdir -p $(FFI_DIR)android
	cp langs/android/lib/build/outputs/aar/lib-release.aar $(FFI_DIR)android

## Apple
build-ios-universal: build-release-target-aarch64-apple-ios build-release-target-x86_64-apple-ios build-release-target-aarch64-apple-ios-sim
	mkdir -p $(TARGET_DIR)ios-universal/release
	mkdir -p $(TARGET_DIR)ios-universal-sim/release
	# build universal lib for arm device and x86 sim
	lipo -create -output $(TARGET_DIR)ios-universal/release/$(BIN_NAME).a $(TARGET_DIR)aarch64-apple-ios/release/$(BIN_NAME).a $(TARGET_DIR)x86_64-apple-ios/release/$(BIN_NAME).a
	lipo -create -output $(TARGET_DIR)ios-universal/release/$(BIN_NAME).dylib $(TARGET_DIR)aarch64-apple-ios/release/$(BIN_NAME).dylib $(TARGET_DIR)x86_64-apple-ios/release/$(BIN_NAME).dylib
	# build universal lib for arm sim and x86 sim
	lipo -create -output $(TARGET_DIR)ios-universal-sim/release/$(BIN_NAME).a $(TARGET_DIR)aarch64-apple-ios-sim/release/$(BIN_NAME).a $(TARGET_DIR)x86_64-apple-ios/release/$(BIN_NAME).a
	lipo -create -output $(TARGET_DIR)ios-universal-sim/release/$(BIN_NAME).dylib $(TARGET_DIR)aarch64-apple-ios-sim/release/$(BIN_NAME).dylib $(TARGET_DIR)x86_64-apple-ios/release/$(BIN_NAME).dylib

build-darwin-universal: build-aarch64-apple-darwin build-x86_64-apple-darwin
	mkdir -p $(TARGET_DIR)darwin-universal/release
	lipo -create -output $(TARGET_DIR)darwin-universal/release/$(BIN_NAME).dylib $(TARGET_DIR)aarch64-apple-darwin/release/$(BIN_NAME).dylib $(TARGET_DIR)x86_64-apple-darwin/release/$(BIN_NAME).dylib
	lipo -create -output $(TARGET_DIR)darwin-universal/release/$(BIN_NAME).a $(TARGET_DIR)aarch64-apple-darwin/release/$(BIN_NAME).a $(TARGET_DIR)x86_64-apple-darwin/release/$(BIN_NAME).a

build-aarch64-apple-darwin: install-target-aarch64-apple-darwin
	cargo lipo --release --targets aarch64-apple-darwin

build-x86_64-apple-darwin: install-target-x86_64-apple-darwin
	cargo lipo --release --targets x86_64-apple-darwin

package-xcframework-no-binaries: bindings-swift
	mkdir -p langs/swift/Sources/BreezSdkSpark
	mv $(FFI_DIR)swift/*.swift langs/swift/Sources/BreezSdkSpark/
	cp $(FFI_DIR)swift/breez_sdk_*FFI.h langs/swift/breez_sdk_sparkFFI.xcframework/ios-arm64/breez_sdk_sparkFFI.framework/Headers
	cp $(FFI_DIR)swift/breez_sdk_*FFI.h langs/swift/breez_sdk_sparkFFI.xcframework/ios-arm64_x86_64-simulator/breez_sdk_sparkFFI.framework/Headers
	cp $(FFI_DIR)swift/breez_sdk_*FFI.h langs/swift/breez_sdk_sparkFFI.xcframework/macos-arm64_x86_64/breez_sdk_sparkFFI.framework/Versions/A/Headers
	cd langs/swift && swift build

package-xcframework: build-ios-universal build-darwin-universal package-xcframework-no-binaries
	cp $(TARGET_DIR)aarch64-apple-ios/release/$(BIN_NAME).dylib langs/swift/breez_sdk_sparkFFI.xcframework/ios-arm64/breez_sdk_sparkFFI.framework/breez_sdk_sparkFFI
	cp $(TARGET_DIR)ios-universal-sim/release/$(BIN_NAME).dylib langs/swift/breez_sdk_sparkFFI.xcframework/ios-arm64_x86_64-simulator/breez_sdk_sparkFFI.framework/breez_sdk_sparkFFI
	cp $(TARGET_DIR)darwin-universal/release/$(BIN_NAME).dylib langs/swift/breez_sdk_sparkFFI.xcframework/macos-arm64_x86_64/breez_sdk_sparkFFI.framework/Versions/A/breez_sdk_sparkFFI
	install_name_tool -id @rpath/breez_sdk_sparkFFI.framework/breez_sdk_sparkFFI langs/swift/breez_sdk_sparkFFI.xcframework/ios-arm64/breez_sdk_sparkFFI.framework/breez_sdk_sparkFFI
	install_name_tool -id @rpath/breez_sdk_sparkFFI.framework/breez_sdk_sparkFFI langs/swift/breez_sdk_sparkFFI.xcframework/ios-arm64_x86_64-simulator/breez_sdk_sparkFFI.framework/breez_sdk_sparkFFI
	install_name_tool -id @rpath/breez_sdk_sparkFFI.framework/Versions/A/breez_sdk_sparkFFI langs/swift/breez_sdk_sparkFFI.xcframework/macos-arm64_x86_64/breez_sdk_sparkFFI.framework/Versions/A/breez_sdk_sparkFFI
	install_name_tool -id @rpath/breez_sdk_sparkFFI.framework/breez_sdk_sparkFFI langs/swift/breez_sdk_sparkFFI.xcframework/macos-arm64_x86_64/breez_sdk_sparkFFI.framework/breez_sdk_sparkFFI

## Kotlin Multiplatform
KMP_BASE := langs/kotlin-multiplatform/breez-sdk-spark-kmp/src
KMP_JVM_RESOURCES := $(KMP_BASE)/jvmMain/resources
KOTLIN_PACKAGE := kotlin/breez_sdk_spark
ifeq ($(UNAME), Darwin)
KMP_JVM_NATIVE_TARGETS := build-kotlin-multiplatform-jvm-darwin-binaries
endif
ifeq ($(UNAME), Linux)
KMP_JVM_NATIVE_TARGETS := build-kotlin-multiplatform-jvm-linux-binaries
endif

# Build only the minimum needed for uniffi-bindgen (one Android arch)
build-kotlin-multiplatform-bindgen-only: install-uniffi-bindgen-gobley build-ndk-release-target-aarch64-linux-android
	gobley-uniffi-bindgen --library -o $(FFI_DIR)kmp \
		--crate-configs breez_sdk_spark_bindings=./uniffi.kotlin-multiplatform.toml \
		--crate-configs breez_sdk_spark=../core/uniffi.kotlin-multiplatform.toml \
		$(TARGET_DIR)aarch64-linux-android/release/$(BIN_NAME).so

# Run bindgen using the host's release library, no Android NDK build required.
# Used by the docs-snippets check to avoid cross-compiling for Android.
build-kotlin-multiplatform-bindgen-host: install-uniffi-bindgen-gobley build-release
	gobley-uniffi-bindgen --library -o $(FFI_DIR)kmp \
		--crate-configs breez_sdk_spark_bindings=./uniffi.kotlin-multiplatform.toml \
		--crate-configs breez_sdk_spark=../core/uniffi.kotlin-multiplatform.toml \
		$(BIN_PATH)
	cp -r $(FFI_DIR)kmp/* $(KMP_BASE)/

# Build Android arm64 bindings (cross-compile + bindgen + jniLibs copy).
# Used by the cli-ci `kotlin-multiplatform-android` job for the Android
# Kotlin compile + AAR smoke check on PRs.
build-kotlin-multiplatform-bindgen-android-arm64: install-uniffi-bindgen-gobley build-ndk-release-target-aarch64-linux-android
	gobley-uniffi-bindgen --library -o $(FFI_DIR)kmp \
		--crate-configs breez_sdk_spark_bindings=./uniffi.kotlin-multiplatform.toml \
		--crate-configs breez_sdk_spark=../core/uniffi.kotlin-multiplatform.toml \
		$(TARGET_DIR)aarch64-linux-android/release/$(BIN_NAME).so
	cp -r $(FFI_DIR)kmp/* $(KMP_BASE)/
	mkdir -p $(KMP_BASE)/androidMain/jniLibs/arm64-v8a
	cp $(FFI_DIR)kotlin/jniLibs/arm64-v8a/$(BIN_NAME).so $(KMP_BASE)/androidMain/jniLibs/arm64-v8a/

# Build all binaries + run bindgen
build-kotlin-multiplatform: build-kotlin-multiplatform-bindgen-only build-ndk-release-target-armv7-linux-androideabi build-ndk-release-target-i686-linux-android build-ndk-release-target-x86_64-linux-android

# Copy JVM native libraries into JNA's expected classpath resource locations.
build-kotlin-multiplatform-jvm-darwin-binaries: build-aarch64-apple-darwin build-x86_64-apple-darwin
	mkdir -p $(KMP_JVM_RESOURCES)/darwin-aarch64
	mkdir -p $(KMP_JVM_RESOURCES)/darwin-x86-64
	cp $(TARGET_DIR)aarch64-apple-darwin/release/$(BIN_NAME).dylib $(KMP_JVM_RESOURCES)/darwin-aarch64/$(BIN_NAME).dylib
	cp $(TARGET_DIR)x86_64-apple-darwin/release/$(BIN_NAME).dylib $(KMP_JVM_RESOURCES)/darwin-x86-64/$(BIN_NAME).dylib

build-kotlin-multiplatform-jvm-linux-binaries: build-release-target-aarch64-unknown-linux-gnu build-release-target-x86_64-unknown-linux-gnu
	mkdir -p $(KMP_JVM_RESOURCES)/linux-aarch64
	mkdir -p $(KMP_JVM_RESOURCES)/linux-x86-64
	cp $(TARGET_DIR)aarch64-unknown-linux-gnu/release/$(BIN_NAME).so $(KMP_JVM_RESOURCES)/linux-aarch64/$(BIN_NAME).so
	cp $(TARGET_DIR)x86_64-unknown-linux-gnu/release/$(BIN_NAME).so $(KMP_JVM_RESOURCES)/linux-x86-64/$(BIN_NAME).so

# Package with dummy binaries (useful for testing)
package-kotlin-multiplatform-dummy-binaries: build-kotlin-multiplatform-bindgen-only
	cp -r $(FFI_DIR)kmp/* $(KMP_BASE)/
	cd langs/kotlin-multiplatform && ./gradlew :breez-sdk-spark-kmp:assemble

# Full package with all binaries
package-kotlin-multiplatform: build-kotlin-multiplatform $(KMP_JVM_NATIVE_TARGETS)
	cp -r $(FFI_DIR)kmp/* $(KMP_BASE)/
	rm -f $(FFI_DIR)kotlin/jniLibs/**/*spark.so
	cp -r $(FFI_DIR)kotlin/jniLibs/ $(KMP_BASE)/androidMain/jniLibs/
	cd langs/kotlin-multiplatform && ./gradlew :breez-sdk-spark-kmp:assemble

package-nuget: bindings-csharp build-aarch64-apple-darwin build-x86_64-apple-darwin build-release-target-aarch64-unknown-linux-gnu build-release-target-x86_64-unknown-linux-gnu build-release-target-i686-pc-windows-msvc build-release-target-x86_64-pc-windows-msvc
	mkdir -p langs/csharp/src/runtimes/osx-arm64/native
	mkdir -p langs/csharp/src/runtimes/osx-x64/native
	mkdir -p langs/csharp/src/runtimes/linux-x64/native
	mkdir -p langs/csharp/src/runtimes/linux-arm64/native
	mkdir -p langs/csharp/src/runtimes/win-x86/native
	mkdir -p langs/csharp/src/runtimes/win-x64/native
	cp $(TARGET_DIR)aarch64-apple-darwin/release/$(BIN_NAME).dylib langs/csharp/src/runtimes/osx-arm64/native/$(BIN_NAME).dylib
	cp $(TARGET_DIR)x86_64-apple-darwin/release/$(BIN_NAME).dylib langs/csharp/src/runtimes/osx-x64/native/$(BIN_NAME).dylib
	cp $(TARGET_DIR)x86_64-unknown-linux-gnu/release/$(BIN_NAME).so langs/csharp/src/runtimes/linux-x64/native/$(BIN_NAME).so
	cp $(TARGET_DIR)aarch64-unknown-linux-gnu/release/$(BIN_NAME).so langs/csharp/src/runtimes/linux-arm64/native/$(BIN_NAME).so
	cp $(TARGET_DIR)i686-pc-windows-msvc/release/$(BIN_NAME).dll langs/csharp/src/runtimes/win-x86/native/$(BIN_NAME).dll
	cp $(TARGET_DIR)x86_64-pc-windows-msvc/release/$(BIN_NAME).dll langs/csharp/src/runtimes/win-x64/native/$(BIN_NAME).dll
	cp -r $(FFI_DIR)csharp/*.cs langs/csharp/src/
	cd langs/csharp/src && dotnet pack -c Release

package-nuget-no-binaries: bindings-csharp
	rm -f langs/csharp/src/*.cs
	cp $(FFI_DIR)csharp/breez_sdk_spark.cs langs/csharp/src/
	cd langs/csharp/src && dotnet pack -c Release
