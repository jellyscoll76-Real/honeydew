//! Debug-build-only Playlist counters and scoped timings for performance investigation.
//!
//! These counters describe the work done by Rust UI code. They do not include egui tessellation after the view returns,
//! GPU execution/presentation, Android scheduling, or allocator/GC activity. They intentionally make no rendering or
//! audio-policy changes.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use eframe::egui::{Color32, Painter, Rect, Stroke, StrokeKind, pos2, vec2};

use crate::metrics::FontSize;
use crate::ui::UiCtx;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Snapshot {
    total_clips: usize,
    examined: usize,
    visible: usize,
    painted: usize,
    enumerate_ms: f32,
    paint_ms: f32,
    pattern_ms: f32,
    pattern_calls: usize,
    waveform_source_hits: usize,
    waveform_source_misses: usize,
    waveform_mesh_hits: usize,
    waveform_mesh_misses: usize,
    waveform_mesh_evictions: usize,
    waveform_mesh_rebuilds: usize,
    waveform_mesh_rebuild_ms: f32,
    waveform_mesh_vertices: usize,
    waveform_mesh_bytes: usize,
    piano_roll_ms: f32,
    frame_id: u64,
}

thread_local! {
    static FRAME: Cell<Snapshot> = const { Cell::new(Snapshot {
        total_clips: 0,
        examined: 0,
        visible: 0,
        painted: 0,
        enumerate_ms: 0.0,
        paint_ms: 0.0,
        pattern_ms: 0.0,
        pattern_calls: 0,
        waveform_source_hits: 0,
        waveform_source_misses: 0,
        waveform_mesh_hits: 0,
        waveform_mesh_misses: 0,
        waveform_mesh_evictions: 0,
        waveform_mesh_rebuilds: 0,
        waveform_mesh_rebuild_ms: 0.0,
        waveform_mesh_vertices: 0,
        waveform_mesh_bytes: 0,
        piano_roll_ms: 0.0,
        frame_id: 0,
    }) };
}

fn millis(duration: Duration) -> f32 {
    duration.as_secs_f32() * 1000.0
}

static AUDIO_SPANS: AtomicU64 = AtomicU64::new(0);
static AUDIO_IDLE_SPANS: AtomicU64 = AtomicU64::new(0);
static AUDIO_ACTIVE_VOICES: AtomicU64 = AtomicU64::new(0);
static AUDIO_CLIP_NS: AtomicU64 = AtomicU64::new(0);
static AUDIO_CLIP_MAX_NS: AtomicU64 = AtomicU64::new(0);
static AUDIO_CLIP_HISTOGRAM: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];

#[cfg(target_os = "android")]
#[derive(Default)]
struct FrameSamples {
    start: Option<f64>,
    last: Option<f64>,
    work_ms: Vec<f32>,
    interval_ms: Vec<f32>,
    last_playlist_frame: u64,
}

#[cfg(target_os = "android")]
thread_local! {
    static FRAME_SAMPLES: std::cell::RefCell<FrameSamples> = std::cell::RefCell::new(FrameSamples::default());
}

#[cfg(target_os = "android")]
fn logcat(message: &str) {
    use std::ffi::CString;
    use std::ffi::{c_char, c_int};
    #[link(name = "log")]
    unsafe extern "C" {
        fn __android_log_write(priority: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }
    if let Ok(text) = CString::new(message) {
        // SAFETY: both C strings remain alive for this synchronous Android log call.
        unsafe {
            __android_log_write(4, c"BanaForgePerf".as_ptr(), text.as_ptr());
        }
    }
}

/// Measure one pad/span's `process_at` work on the audio thread. Atomic counters only; log I/O is deferred to the UI.
pub(crate) fn audio_clip_process(elapsed: Duration, active_voices: usize) {
    AUDIO_SPANS.fetch_add(1, Ordering::Relaxed);
    if active_voices == 0 {
        AUDIO_IDLE_SPANS.fetch_add(1, Ordering::Relaxed);
    }
    AUDIO_ACTIVE_VOICES.fetch_add(active_voices as u64, Ordering::Relaxed);
    let ns = elapsed.as_nanos().min(u64::MAX as u128) as u64;
    AUDIO_CLIP_NS.fetch_add(ns, Ordering::Relaxed);
    AUDIO_CLIP_MAX_NS.fetch_max(ns, Ordering::Relaxed);
    AUDIO_CLIP_HISTOGRAM[duration_bucket(ns)].fetch_add(1, Ordering::Relaxed);
}

#[cfg(any(target_os = "android", test))]
fn percentile(samples: &[f32], q: f32) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f32::total_cmp);
    let index = ((q.clamp(0.0, 1.0) * sorted.len() as f32).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[index]
}

fn duration_bucket(ns: u64) -> usize {
    (u64::BITS - ns.max(1).leading_zeros() - 1) as usize
}

#[cfg(any(target_os = "android", test))]
fn histogram_percentile_upper_us(histogram: &[u64; 64], q: f64) -> f64 {
    let total: u64 = histogram.iter().sum();
    if total == 0 {
        return 0.0;
    }
    let target = (q.clamp(0.0, 1.0) * total as f64).ceil().max(1.0) as u64;
    let mut seen = 0_u64;
    for (bucket, count) in histogram.iter().enumerate() {
        seen += count;
        if seen >= target {
            let upper_ns = if bucket == 63 {
                u64::MAX as f64
            } else {
                (1_u64 << (bucket + 1)) as f64
            };
            return upper_ns / 1_000.0;
        }
    }
    0.0
}

/// Capture one app-frame sample; emit five-second windows to Android logcat without touching the audio thread.
#[cfg(target_os = "android")]
pub(crate) fn app_frame(now: f64, work: Duration, audio_cpu: f32, underruns: u64) {
    FRAME_SAMPLES.with(|samples| {
        let mut samples = samples.borrow_mut();
        if samples.work_ms.capacity() == 0 {
            samples.work_ms = Vec::with_capacity(2048);
            samples.interval_ms = Vec::with_capacity(2048);
        }
        let start = *samples.start.get_or_insert(now);
        if let Some(last) = samples.last {
            samples.interval_ms.push(((now - last).max(0.0) * 1000.0) as f32);
        }
        samples.work_ms.push(millis(work));
        samples.last = Some(now);
        if now - start < 5.0 {
            return;
        }

        let elapsed = (now - start).max(f64::EPSILON);
        let (work_p50, work_p95) = (
            percentile(&samples.work_ms, 0.50),
            percentile(&samples.work_ms, 0.95),
        );
        let (interval_p50, interval_p95) = (
            percentile(&samples.interval_ms, 0.50),
            percentile(&samples.interval_ms, 0.95),
        );
        let work_mean = samples.work_ms.iter().sum::<f32>() / samples.work_ms.len().max(1) as f32;
        let fps = samples.interval_ms.len() as f64 / elapsed;
        logcat(&format!(
            "frame window_s={elapsed:.2} frames={} intervals={} fps={fps:.1} app_work_ms_mean={work_mean:.3} app_work_ms_p50={work_p50:.3} app_work_ms_p95={work_p95:.3} interval_ms_p50={interval_p50:.3} interval_ms_p95={interval_p95:.3} audio_cpu_pct={:.1} underruns={underruns}",
            samples.work_ms.len(),
            samples.interval_ms.len(),
            audio_cpu.clamp(0.0, 1.0) * 100.0
        ));

        let audio = (
            AUDIO_SPANS.swap(0, Ordering::Relaxed),
            AUDIO_IDLE_SPANS.swap(0, Ordering::Relaxed),
            AUDIO_ACTIVE_VOICES.swap(0, Ordering::Relaxed),
            AUDIO_CLIP_NS.swap(0, Ordering::Relaxed),
            AUDIO_CLIP_MAX_NS.swap(0, Ordering::Relaxed),
        );
        let histogram = std::array::from_fn(|i| AUDIO_CLIP_HISTOGRAM[i].swap(0, Ordering::Relaxed));
        let process_at_p50_us = histogram_percentile_upper_us(&histogram, 0.50);
        let process_at_p95_us = histogram_percentile_upper_us(&histogram, 0.95);
        let process_at_mean_us = if audio.0 == 0 {
            0.0
        } else {
            audio.3 as f64 / audio.0 as f64 / 1_000.0
        };
        logcat(&format!(
            "audio_clips spans={} no_active_voice={} active_voice_sum={} process_at_mean_us={process_at_mean_us:.3} process_at_p50_us_bin={process_at_p50_us:.3} process_at_p95_us_bin={process_at_p95_us:.3} process_at_max_us={:.3}",
            audio.0,
            audio.1,
            audio.2,
            audio.4 as f64 / 1_000.0
        ));

        let frame = FRAME.with(Cell::get);
        if frame.frame_id != samples.last_playlist_frame {
            logcat(&format!(
                "playlist clips_total={} examined={} visible={} painted={} enumerate_ms={:.3} paint_ms={:.3} pattern_ms={:.3} pattern_calls={} wave_source_hit={} wave_source_miss={} wave_mesh_hit={} wave_mesh_miss={} wave_mesh_evictions={} wave_mesh_rebuilds={} wave_mesh_rebuild_ms={:.3} wave_mesh_vertices={} wave_mesh_bytes={} piano_roll_ms={:.3}",
                frame.total_clips, frame.examined, frame.visible, frame.painted,
                frame.enumerate_ms, frame.paint_ms, frame.pattern_ms, frame.pattern_calls,
                frame.waveform_source_hits, frame.waveform_source_misses,
                frame.waveform_mesh_hits, frame.waveform_mesh_misses,
                frame.waveform_mesh_evictions, frame.waveform_mesh_rebuilds,
                frame.waveform_mesh_rebuild_ms, frame.waveform_mesh_vertices,
                frame.waveform_mesh_bytes, frame.piano_roll_ms
            ));
            samples.last_playlist_frame = frame.frame_id;
        }

        samples.start = Some(now);
        samples.work_ms.clear();
        samples.interval_ms.clear();
    });
}

/// Begin one Playlist frame after its clip candidates have been enumerated and culled.
pub(crate) fn begin_playlist_frame(
    total_clips: usize,
    examined: usize,
    visible: usize,
    enumerate: Duration,
) {
    FRAME.with(|frame| {
        let frame_id = frame.get().frame_id.wrapping_add(1);
        frame.set(Snapshot {
            total_clips,
            examined,
            visible,
            enumerate_ms: millis(enumerate),
            frame_id,
            ..Snapshot::default()
        });
    });
}

/// Record time spent painting/setting up the intersecting clip blocks and their interactions.
pub(crate) fn finish_clip_paint(painted: usize, elapsed: Duration) {
    FRAME.with(|frame| {
        let mut snapshot = frame.get();
        snapshot.painted = painted;
        snapshot.paint_ms = millis(elapsed);
        frame.set(snapshot);
    });
}

/// Record the Playlist's repeated notes/drums and automation miniature work.
pub(crate) fn pattern_work(elapsed: Duration) {
    FRAME.with(|frame| {
        let mut snapshot = frame.get();
        snapshot.pattern_ms += millis(elapsed);
        snapshot.pattern_calls += 1;
        frame.set(snapshot);
    });
}

/// Count a cached sample-summary lookup result.
pub(crate) fn waveform_source(hit: bool) {
    FRAME.with(|frame| {
        let mut snapshot = frame.get();
        if hit {
            snapshot.waveform_source_hits += 1;
        } else {
            snapshot.waveform_source_misses += 1;
        }
        frame.set(snapshot);
    });
}

/// Count a waveform mesh lookup result.
pub(crate) fn waveform_mesh(hit: bool) {
    FRAME.with(|frame| {
        let mut snapshot = frame.get();
        if hit {
            snapshot.waveform_mesh_hits += 1;
        } else {
            snapshot.waveform_mesh_misses += 1;
        }
        frame.set(snapshot);
    });
}

/// Count stale-entry and LRU/budget removals from the bounded waveform cache.
pub(crate) fn waveform_mesh_evicted(count: usize) {
    FRAME.with(|frame| {
        let mut snapshot = frame.get();
        snapshot.waveform_mesh_evictions += count;
        frame.set(snapshot);
    });
}

/// Record geometry construction work, excluding the later cache insertion/eviction bookkeeping.
pub(crate) fn waveform_mesh_rebuilt(elapsed: Duration, vertices: usize, bytes: usize) {
    FRAME.with(|frame| {
        let mut snapshot = frame.get();
        snapshot.waveform_mesh_rebuilds += 1;
        snapshot.waveform_mesh_rebuild_ms += millis(elapsed);
        snapshot.waveform_mesh_vertices += vertices;
        snapshot.waveform_mesh_bytes += bytes;
        frame.set(snapshot);
    });
}

/// Record the complete Piano Roll UI call, including its interactions and miniature note drawing.
pub(crate) fn piano_roll_work(elapsed: Duration) {
    FRAME.with(|frame| {
        let mut snapshot = frame.get();
        snapshot.piano_roll_ms = millis(elapsed);
        frame.set(snapshot);
    });
}

/// Paint a compact debug HUD over the Playlist. Values are from the current Playlist frame; times exclude backend/GPU
/// work and the separate Piano Roll number is the editor call from this same app frame when it is visible.
pub(crate) fn paint(painter: &Painter, grid: Rect, cx: &UiCtx) {
    let snapshot = FRAME.with(Cell::get);
    let visible = snapshot.visible;
    let rejected = snapshot.examined.saturating_sub(visible);
    let lines = [
        format!(
            "Playlist clips total {} | examined {} | visible {} | off-screen {} | painted {}",
            snapshot.total_clips, snapshot.examined, visible, rejected, snapshot.painted
        ),
        format!(
            "enumerate {:.2} ms | clip paint {:.2} ms | pattern {:.2} ms / {} calls",
            snapshot.enumerate_ms, snapshot.paint_ms, snapshot.pattern_ms, snapshot.pattern_calls
        ),
        format!(
            "wave source H/M {}/{} | mesh H/M {}/{} | evict {} | rebuild {} / {:.2} ms | Piano Roll {:.2} ms",
            snapshot.waveform_source_hits,
            snapshot.waveform_source_misses,
            snapshot.waveform_mesh_hits,
            snapshot.waveform_mesh_misses,
            snapshot.waveform_mesh_evictions,
            snapshot.waveform_mesh_rebuilds,
            snapshot.waveform_mesh_rebuild_ms,
            snapshot.piano_roll_ms
        ),
    ];
    let font = cx.m.font_id(FontSize::Pt8);
    let color = cx.theme.colors.text.to_color32();
    let galleys = lines.map(|line| painter.layout_no_wrap(line, font.clone(), color));
    let pad = cx.m.u(0.2);
    let line_h = galleys[0].size().y;
    let width = galleys.iter().map(|g| g.size().x).fold(0.0_f32, f32::max);
    let at = pos2(grid.left() + pad, grid.top() + pad);
    let rect = Rect::from_min_size(
        at,
        vec2(width + 2.0 * pad, 3.0 * line_h + 2.0 * pad),
    );
    painter.rect_filled(rect, cx.m.u(0.15), Color32::from_black_alpha(210));
    painter.rect_stroke(
        rect,
        cx.m.u(0.15),
        Stroke::new(1.0 / cx.m.ppp(), color.gamma_multiply(0.25)),
        StrokeKind::Inside,
    );
    for (row, galley) in galleys.into_iter().enumerate() {
        painter.galley(
            rect.min + vec2(pad, pad + row as f32 * line_h),
            galley,
            color,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_percentiles_use_nearest_rank_and_handle_empty_samples() {
        assert_eq!(percentile(&[], 0.95), 0.0);
        assert_eq!(percentile(&[5.0, 1.0, 4.0, 2.0, 3.0], 0.50), 3.0);
        assert_eq!(percentile(&[5.0, 1.0, 4.0, 2.0, 3.0], 0.95), 5.0);

        let mut histogram = [0_u64; 64];
        histogram[duration_bucket(1_000)] = 1;
        histogram[duration_bucket(2_000)] = 1;
        histogram[duration_bucket(4_000)] = 2;
        assert_eq!(histogram_percentile_upper_us(&histogram, 0.5), 2.048);
        assert_eq!(histogram_percentile_upper_us(&histogram, 0.95), 4.096);
        assert_eq!(histogram_percentile_upper_us(&[0; 64], 0.95), 0.0);
    }

    #[test]
    fn playlist_diagnostic_counters_reset_and_accumulate_per_frame() {
        begin_playlist_frame(100, 20, 7, Duration::from_micros(250));
        finish_clip_paint(6, Duration::from_micros(900));
        pattern_work(Duration::from_micros(400));
        pattern_work(Duration::from_micros(300));
        waveform_source(true);
        waveform_source(false);
        waveform_mesh(true);
        waveform_mesh(false);
        waveform_mesh_evicted(2);
        waveform_mesh_rebuilt(Duration::from_micros(1250), 12, 480);

        let got = FRAME.with(Cell::get);
        assert_eq!(got.total_clips, 100);
        assert_eq!((got.examined, got.visible, got.painted), (20, 7, 6));
        assert!((got.enumerate_ms - 0.25).abs() < 1e-4);
        assert!((got.paint_ms - 0.9).abs() < 1e-4);
        assert!((got.pattern_ms - 0.7).abs() < 1e-4);
        assert_eq!(got.pattern_calls, 2);
        assert_eq!(
            (got.waveform_source_hits, got.waveform_source_misses),
            (1, 1)
        );
        assert_eq!((got.waveform_mesh_hits, got.waveform_mesh_misses), (1, 1));
        assert_eq!(got.waveform_mesh_evictions, 2);
        assert_eq!(got.waveform_mesh_rebuilds, 1);
        assert!((got.waveform_mesh_rebuild_ms - 1.25).abs() < 1e-4);
        assert_eq!((got.waveform_mesh_vertices, got.waveform_mesh_bytes), (12, 480));

        let previous_frame_id = got.frame_id;
        begin_playlist_frame(3, 2, 2, Duration::ZERO);
        let reset = FRAME.with(Cell::get);
        assert_eq!(reset.total_clips, 3);
        assert_eq!(reset.frame_id, previous_frame_id + 1);
        assert_eq!(reset.pattern_calls, 0);
        assert_eq!(
            (reset.waveform_source_hits, reset.waveform_source_misses),
            (0, 0)
        );
        assert_eq!((reset.waveform_mesh_hits, reset.waveform_mesh_misses), (0, 0));
        assert_eq!(reset.waveform_mesh_evictions, 0);
        assert_eq!(reset.waveform_mesh_rebuilds, 0);
        assert_eq!(reset.waveform_mesh_rebuild_ms, 0.0);
    }
}
