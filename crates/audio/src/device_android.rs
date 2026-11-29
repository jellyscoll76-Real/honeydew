//! Real Android output profiles. No export renderer or project settings are changed here.
use super::*;
use oboe::{
    AudioApi, AudioOutputCallback, AudioOutputStreamSafe, AudioStream, AudioStreamAsync,
    AudioStreamBase, AudioStreamBuilder, AudioStreamSafe, DataCallbackResult, Output,
    PerformanceMode, SharingMode, Stereo,
};

pub(super) struct Callback<R: AudioRenderer> {
    state: CallbackState<R>,
    scratch: Vec<f32>,
    xruns: u64,
}

impl<R: AudioRenderer> AudioOutputCallback for Callback<R> {
    type FrameType = (f32, Stereo);

    fn on_error_before_close(&mut self, _: &mut dyn AudioOutputStreamSafe, _: oboe::Error) {
        // Reopening happens on the app thread, never Oboe's error or audio thread.
        self.state.shared.failed.store(true, Ordering::Release);
    }

    fn on_audio_ready(
        &mut self,
        stream: &mut dyn AudioOutputStreamSafe,
        data: &mut [(f32, f32)],
    ) -> DataCallbackResult {
        let start = Instant::now();
        let frames = data.len();
        let rate = stream.get_sample_rate() as u32;
        let buffer_frames = stream.get_buffer_size_in_frames().max(0) as u32;
        let _ = self.state.shared.buffer_frames.compare_exchange(
            0,
            buffer_frames,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        let backend_xruns = stream.get_xrun_count().ok();
        if let Some(count) = backend_xruns {
            let count = count.max(0) as u64;
            self.state
                .shared
                .underruns
                .fetch_add(count.saturating_sub(self.xruns), Ordering::Relaxed);
            self.xruns = count;
        }
        // Queue-depth estimate, NOT a measured touch-to-sound latency. Routing and DAC add latency.
        let heard = clock()
            .map(|now| now + i64::from(buffer_frames) * 1_000_000_000 / i64::from(rate.max(1)));
        self.state
            .callback(frames, 2, rate, heard, &mut self.scratch, |at, rendered| {
                for (out, pair) in data[at..].iter_mut().zip(rendered.chunks_exact(2)) {
                    let clean = |s: f32| {
                        if s.is_finite() {
                            s.clamp(-1.0, 1.0)
                        } else {
                            0.0
                        }
                    };
                    *out = (clean(pair[0]), clean(pair[1]));
                }
            });
        // Count duration on the real-time callback, but defer diagnostic formatting/log I/O to snapshot_at.
        let elapsed = start.elapsed();
        let elapsed_ns = elapsed.as_nanos().min(u64::MAX as u128) as u64;
        self.state
            .shared
            .callback_count
            .fetch_add(1, Ordering::Relaxed);
        self.state
            .shared
            .callback_ns_total
            .fetch_add(elapsed_ns, Ordering::Relaxed);
        self.state
            .shared
            .callback_ns_max
            .fetch_max(elapsed_ns, Ordering::Relaxed);
        // OpenSL ES may not expose xruns: report deadline misses instead, without calling them hardware xruns.
        if backend_xruns.is_none()
            && elapsed.as_secs_f64() > frames as f64 / f64::from(rate.max(1))
        {
            self.state.shared.underruns.fetch_add(1, Ordering::Relaxed);
        }
        DataCallbackResult::Continue
    }
}

pub(super) fn open<R: AudioRenderer>(
    mode: BufferMode,
    rate: u32,
    state: CallbackState<R>,
) -> Result<AudioStreamAsync<Output, Callback<R>>, String> {
    let mut builder = AudioStreamBuilder::default()
        // Oboe prefers AAudio on supported Android releases and falls back to OpenSL ES when needed.
        // Keep the modern low-latency path for every profile; Safe modes add queue headroom rather
        // than opting into a different, higher-latency mixer.
        .set_audio_api(AudioApi::Unspecified)
        .set_performance_mode(PerformanceMode::LowLatency)
        .set_sharing_mode(SharingMode::Shared)
        .set_sample_rate(rate as i32)
        .set_format_conversion_allowed(true)
        // Preserve the project rate even when a legacy route needs hardware-rate conversion.
        .set_sample_rate_conversion_quality(oboe::SampleRateConversionQuality::Best)
        .set_format::<f32>()
        .set_channel_count::<Stereo>();
    if mode != BufferMode::Native {
        // Capacity is only the ceiling; the active queue is set below from this route's reported
        // burst size. Keep enough room for Ultra Safe without inflating the Native or active buffers.
        builder = builder.set_buffer_capacity_in_frames(16_384);
    }
    let mut stream = builder
        .set_callback(Callback {
            state,
            scratch: vec![0.0; SUB_BLOCK * 2],
            xruns: 0,
        })
        .open_stream()
        .map_err(|e| format!("Oboe open {mode:?}: {e:?}"))?;
    // Never silently run the DSP at a different rate from its stream.
    if stream.get_sample_rate() != rate as i32 {
        return Err(format!(
            "Oboe rate mismatch: requested {rate}, got {}",
            stream.get_sample_rate()
        ));
    }
    let burst = stream.get_frames_per_burst().max(1);
    let capacity = stream.get_buffer_capacity_in_frames().max(0);
    let requested_buffer = super::android_profile_buffer(mode, burst, capacity);
    let accepted = requested_buffer.map(|frames| stream.set_buffer_size_in_frames(frames));
    diagnostic(format!(
        "BanaForge audio opened: mode={mode:?} backend=Oboe/{:?} performance={:?} rate={}Hz burst={burst} callback={} frames requested_buffer={requested_buffer:?} actual_buffer={} frames capacity={capacity} frames buffer_request={accepted:?}; default Android route (including compatible USB/headsets)",
        stream.get_audio_api(),
        stream.get_performance_mode(),
        stream.get_sample_rate(),
        stream.get_frames_per_callback(),
        stream.get_buffer_size_in_frames(),
    ));
    stream
        .start()
        .map_err(|e| format!("Oboe start {mode:?}: {e:?}"))?;
    Ok(stream)
}

/// Android does not reliably forward Rust stderr to logcat. Log on the app thread only.
pub(super) fn diagnostic(message: String) {
    use std::ffi::{CString, c_char, c_int};
    #[link(name = "log")]
    unsafe extern "C" {
        fn __android_log_write(priority: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }
    if let Ok(text) = CString::new(message) {
        // SAFETY: both strings are NUL-terminated and alive for the duration of the call.
        unsafe {
            __android_log_write(4, c"BanaForgeAudio".as_ptr(), text.as_ptr());
        }
    }
}
