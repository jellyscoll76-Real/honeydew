# Android performance investigation (debug-only diagnostics)

These diagnostics measure workload; they do not change rendering or audio policy. Debug instrumentation adds timers, an active-voice count scan, and atomic counter updates, so compare like-for-like runs using the same diagnostic build and treat its absolute timings as instrumented-build timings. Build the Rust library with the `dev` profile so `debug_assertions` instrumentation is compiled, and package only the Android **debug** variant. Do not pass `--release`.

## Build and install

Prerequisites: Rust toolchain and `aarch64-linux-android` target, `cargo-ndk`, Android SDK/build tools 36, NDK 28.0.13004108, Java 17+, and an Android device with USB debugging.

From the repository root:

```sh
rustup target add aarch64-linux-android
cargo install cargo-ndk --version 4.1.2 --locked
export ANDROID_HOME="$HOME/Android/Sdk"   # adjust to the installed SDK
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/28.0.13004108"
tools/android-dist.sh --abi arm64-v8a --base --profile=dev
```

`tools/android-dist.sh` defaults to `assembleDebug`; `--profile=dev` is required for the Rust `debug_assertions` measurements. The output is named `target/banaforge-android-<version>-arm64-v8a-base-debug.apk`.

```sh
adb devices
adb install -r target/banaforge-android-*-arm64-v8a-base-debug.apk
adb shell am force-stop dev.daijro.banaforge.debug
adb shell monkey -p dev.daijro.banaforge.debug 1
```

## Collect raw logs

Start capture before launching the app. `BanaForgePerf` carries frame, Playlist, and clip-span diagnostics; `BanaForgeAudio` carries stream-open and callback-window diagnostics.

```sh
adb logcat -c
adb logcat -v threadtime BanaForgePerf:I BanaForgeAudio:I '*:S' | tee android-perf.log
```

Each `BanaForgePerf frame` record covers five seconds and reports measured FPS, app-frame work mean/median/p95, frame-interval median/p95, audio CPU load, and underruns. `playlist` records include the last measured Playlist frame's clip counts/timings, waveform cache hits/misses/evictions, rebuild count/time/geometry bytes, and Piano Roll time. `audio_clips` records report span calls, calls with no active voices, active voices observed, and per-`process_at` mean, p50, p95, and maximum. The per-span percentiles use a log2-nanosecond histogram and are upper-bound estimates for each bucket (the log field names end in `_bin`), not exact raw samples.

`BanaForgeAudio` logs the selected mode, actual Oboe API/performance mode, rate, burst, callback frames, requested buffer, `set_buffer_size_in_frames` result, actual buffer/capacity, callback count/mean/max duration, CPU load, and xrun/deadline counters. A new `BanaForge audio opened` record is expected for every successful profile change; a failure record means the requested stream did not open.

## Controlled comparisons

Use the same device, route, screen brightness, power state, sample rate, project, and app build for every run. Keep the screen awake, avoid background downloads, warm the project for 30 seconds, then capture at least 60 seconds per case; repeat each case three times. Save the project and note device model, Android version, ABI, display refresh rate, route, app commit, mode, and waveform quality with each log.

1. **Waveform/UI:** Make saved project copies with 1, 16, 64, then 128 visible audio clips using the same source sample and clip geometry. For each count, capture stopped/idle, playback, horizontal scrolling, and zooming. Repeat in High, Balanced, and Performance waveform quality. Keep the Playlist viewport and clip visibility constant. Compare logcat frame samples and cache rebuild/hit/eviction counts; compute median/p95 from the collected five-second records, not from a single displayed FPS value.
2. **Audio clips:** Use matched project copies with the same number and source data of clips: one arrangement with many separated/off-playhead clips and no active clip voices, one with fewer simultaneously active voices, and one with the same clip count concentrated in the play range. Keep instruments/effects and master route unchanged. Compare `spans`, `no_active_voice`, `active_voice_sum`, `process_at_ms_sum/max`, audio callback mean/max, CPU load, and underruns. The timings are per debug callback window; also report them separately from frame-work timings.
3. **Sound Modes:** On the same physical device and route, capture Native, Fast, Safe, and Ultra Safe in turn. Wait for the `BanaForge audio opened` line after each change and record its mode, API, performance mode, burst, callback frames, requested/accepted/actual buffer, and capacity. Capture at least 60 seconds of identical playback per mode and record callback timings, CPU, underruns, and any reopen failures. If the open record does not change mode or buffer request after selecting another mode, flag that run as a failed mode-switch test rather than assuming the setting took effect.

Keep the unedited `android-perf.log` with the project files and run metadata. Do not infer physical latency from queue size or claim a cause from correlation alone. App-frame work excludes GPU presentation and OS scheduling; callback timings and UI timings are distinct measures. These diagnostics do not establish a performance bottleneck or demonstrate an optimization.
