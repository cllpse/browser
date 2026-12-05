//! `BROWSER_PROFILE=1`: once a second, prints where the main thread's CPU
//! time went (CEF's work vs. importing frames vs. GPUI) and how CEF's pump
//! requests and frame buffers behave, to stderr.

use std::{
    cell::RefCell,
    sync::LazyLock,
    time::{Duration, Instant},
};

static ENABLED: LazyLock<bool> = LazyLock::new(|| std::env::var_os("BROWSER_PROFILE").is_some());

fn enabled() -> bool {
    *ENABLED
}

#[derive(Clone, Copy)]
pub enum Counter {
    /// `do_message_loop_work`, including the handlers it calls.
    Pump,
    /// Wrapping CEF's dmabuf as a texture.
    Import,
    /// Recording and submitting a frame copy (`BROWSER_COPY_FRAMES`).
    Submit,
    /// Web view renders (count only).
    Render,
    /// Frames shown through the page's subsurface (count only).
    Present,
}

const COUNTERS: usize = 5;

struct Stats {
    since: Instant,
    cpu_at_start: Duration,
    counts: [u32; COUNTERS],
    times: [Duration; COUNTERS],
    requests: u32,
    immediate_requests: u32,
    requested_delay_ms: i64,
    late: Duration,
    late_max: Duration,
    reuse_min: u64,
    pool_max: usize,
}

impl Stats {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            cpu_at_start: thread_cpu(),
            counts: [0; COUNTERS],
            times: [Duration::ZERO; COUNTERS],
            requests: 0,
            immediate_requests: 0,
            requested_delay_ms: 0,
            late: Duration::ZERO,
            late_max: Duration::ZERO,
            reuse_min: u64::MAX,
            pool_max: 0,
        }
    }
}

thread_local! {
    static STATS: RefCell<Option<Stats>> = const { RefCell::new(None) };
}

fn with_stats(f: impl FnOnce(&mut Stats)) {
    if !enabled() {
        return;
    }
    STATS.with_borrow_mut(|stats| f(stats.get_or_insert_with(Stats::new)));
}

/// CPU time this thread has used.
pub fn thread_cpu() -> Duration {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

pub fn add(counter: Counter, cpu: Duration) {
    with_stats(|s| {
        s.counts[counter as usize] += 1;
        s.times[counter as usize] += cpu;
    });
}

/// Measures `f`'s CPU time into `counter`.
pub fn measure<T>(counter: Counter, f: impl FnOnce() -> T) -> T {
    if !enabled() {
        return f();
    }
    let start = thread_cpu();
    let result = f();
    add(counter, thread_cpu().saturating_sub(start));
    result
}

/// A pump request from CEF.
pub fn request(delay_ms: i64) {
    with_stats(|s| {
        s.requests += 1;
        if delay_ms <= 0 {
            s.immediate_requests += 1;
        } else {
            s.requested_delay_ms += delay_ms;
        }
    });
}

/// How late a pump ran after it was due.
pub fn lateness(late: Duration) {
    with_stats(|s| {
        s.late += late;
        s.late_max = s.late_max.max(late);
    });
}

/// A frame arrived in a buffer last used `distance` frames ago, from a pool
/// of `pool` buffers.
pub fn buffer_reuse(distance: u64, pool: usize) {
    with_stats(|s| {
        s.reuse_min = s.reuse_min.min(distance);
        s.pool_max = s.pool_max.max(pool);
    });
}

/// Prints and resets the stats once a second has passed.
pub fn report() {
    if !enabled() {
        return;
    }
    STATS.with_borrow_mut(|slot| {
        let Some(s) = slot.as_ref() else { return };
        let elapsed = s.since.elapsed();
        if elapsed < Duration::from_secs(1) {
            return;
        }
        let secs = elapsed.as_secs_f64();
        let ms = |c: Counter| s.times[c as usize].as_secs_f64() * 1000. / secs;
        let count = |c: Counter| s.counts[c as usize];
        let total = (thread_cpu() - s.cpu_at_start).as_secs_f64() * 1000. / secs;
        let pump = ms(Counter::Pump);
        eprintln!(
            "profile: main thread {total:5.1} ms/s = cef pump {pump:5.1} (import {:4.1}, copy submit {:4.1}) + other/gpui {:5.1} | pumps {} paints {} renders {} subsurface {}",
            ms(Counter::Import),
            ms(Counter::Submit),
            total - pump,
            count(Counter::Pump),
            count(Counter::Import),
            count(Counter::Render),
            count(Counter::Present),
        );
        let delayed = s.requests - s.immediate_requests;
        eprintln!(
            "profile:   requests {} ({} immediate, {} delayed avg {:.1} ms) | pump late avg {:.2} ms max {:.1} ms | buffers {} reused after >= {} frames",
            s.requests,
            s.immediate_requests,
            delayed,
            s.requested_delay_ms as f64 / delayed.max(1) as f64,
            s.late.as_secs_f64() * 1000. / count(Counter::Pump).max(1) as f64,
            s.late_max.as_secs_f64() * 1000.,
            s.pool_max,
            s.reuse_min,
        );
        *slot = None;
    });
}
