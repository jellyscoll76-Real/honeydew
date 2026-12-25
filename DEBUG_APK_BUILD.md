# BanaForge Debug APK with fade controls

This Debug variant is intentionally separate from the existing Debug app. Its application ID is `dev.daijro.banaforge.debug.fade`, so it installs alongside the existing `dev.daijro.banaforge.debug` app and has separate app data. Its signing key is `android/debug.keystore`; the key and `DEBUG_SIGNING.env` are delivered only inside the password-protected source archive and are ignored by Git.

The build sets Android `versionCode` to **500030** (above 500029) while keeping the project `versionName` at `0.5.29-debug`.

## Requirements

- JDK 17 (provides `java` and `keytool`)
- Rust toolchain and `cargo-ndk` 4.1.2
- Android SDK platform 36, Build Tools 36.0.0 and NDK 28.0.13004108
- Python 3, `unzip`, and the project dependencies described in the README

Set `ANDROID_HOME` to the Android SDK directory. From the repository root:

```sh
cargo install cargo-ndk --version 4.1.2 --locked
set -a
. ./DEBUG_SIGNING.env
set +a
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/28.0.13004108"
./tools/android-dist.sh --abi arm64-v8a --base --profile=android-release
```

The APK is written to `target/banaforge-android-0.5.29-arm64-v8a-base-debug.apk`. Verify it before installing:

```sh
"$ANDROID_HOME/build-tools/36.0.0/apksigner" verify --verbose --print-certs target/banaforge-android-0.5.29-arm64-v8a-base-debug.apk
"$ANDROID_HOME/build-tools/36.0.0/aapt" dump badging target/banaforge-android-0.5.29-arm64-v8a-base-debug.apk | head -5
```

The certificate SHA-256 printed by `apksigner` identifies this new Debug key. Because this is a new application ID, it does not replace or update the old Debug app. Back up songs as usual before testing, and keep the keystore and its password safe; anyone with both can sign updates to this separate app.
