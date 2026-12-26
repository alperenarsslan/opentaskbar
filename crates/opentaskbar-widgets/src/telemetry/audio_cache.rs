//! Shared audio telemetry snapshot fetched on background workers.
//!
//! Every audio read used to run Core Audio COM calls on the dock UI thread: the
//! 1 Hz sensor poll read the render endpoint, the island card activated the
//! capture endpoint and read device names, and the mixer flyout walked every
//! WASAPI session on open and on each live update. A slow endpoint or device
//! transition therefore hitched the dock.
//!
//! Consumers now read a cheap shared snapshot and *claim* a refresh when their
//! tier is stale; the fetch runs on the telemetry worker pool and publishes a
//! new snapshot, then drains the notify callbacks of the requesters so live
//! surfaces can repaint. Local writes (volume, mute) patch the snapshot
//! optimistically so a click is reflected immediately, with the next
//! background fetch confirming the real endpoint state.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::media_ext::AudioAppSession;

/// Callback invoked on the fetch worker once a requested snapshot is published.
pub type AudioNotify = Arc<dyn Fn() + Send + Sync>;

/// Which snapshot tiers a consumer needs. Larger kinds include the data of
/// smaller ones: a `Full` fetch also refreshes detail and state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AudioFetch {
    /// Render endpoint volume/mute (the 1 Hz dock poll).
    State,
    /// Microphone state and default device names (island card, chip tooltip).
    Detail,
    /// Per-app mixer sessions (audio flyout).
    Full,
}

/// How long a cached render volume/mute pair is served before a refresh is
/// claimed. Matches the previous per-thread memo TTL.
const STATE_TTL: Duration = Duration::from_secs(1);
/// Device names and the mic endpoint change rarely; the island card reads them
/// on this longer TTL instead of activating COM devices every second.
const DETAIL_TTL: Duration = Duration::from_secs(5);
/// How long cached mixer rows are served; the flyout re-enumerates on open and
/// on live updates within this bound.
const SESSIONS_TTL: Duration = Duration::from_secs(1);

/// Upper bound on pending notify callbacks so a burst of requesters cannot grow
/// the queue without limit; the oldest callback is dropped first.
const MAX_LISTENERS: usize = 8;

fn ttl(kind: AudioFetch) -> Duration {
    match kind {
        AudioFetch::State => STATE_TTL,
        AudioFetch::Detail => DETAIL_TTL,
        AudioFetch::Full => SESSIONS_TTL,
    }
}

/// The shared audio telemetry snapshot. Timestamps are fetch attempts, not
/// successes: a device that fails to read still counts as fresh until its TTL
/// expires, so a missing endpoint cannot turn the poll into a hot loop.
#[derive(Clone, Default)]
pub struct AudioTelemetry {
    /// Render endpoint `(volume 0-100, muted)`.
    pub audio: (u32, bool),
    /// Capture endpoint `(volume 0-100, muted)`, `None` without a mic device.
    pub mic: Option<(u32, bool)>,
    /// Friendly name of the default render device.
    pub out_name: Option<String>,
    /// Friendly name of the default capture device.
    pub in_name: Option<String>,
    /// Deduplicated per-app mixer rows.
    pub sessions: Vec<AudioAppSession>,
    state_at: Option<Instant>,
    detail_at: Option<Instant>,
    sessions_at: Option<Instant>,
}

/// One completed fetch, applied tier-wise by [`AudioCacheCore::publish`].
pub struct FetchedAudio {
    pub audio: (u32, bool),
    pub mic: Option<(u32, bool)>,
    pub out_name: Option<String>,
    pub in_name: Option<String>,
    pub sessions: Vec<AudioAppSession>,
}

/// What the caller must do after a request.
#[derive(Debug)]
pub enum AudioClaim {
    /// The requested tier is already fresh.
    Fresh,
    /// The caller must run the fetch itself (on a worker) and publish it.
    Start(AudioFetch),
    /// A fetch is already in flight; the request was coalesced into it
    /// (upgraded when the new request needs a larger kind).
    Queued,
}

/// Result of publishing a fetch.
pub struct Published {
    /// Drained notify callbacks; invoke them outside the cache lock.
    pub listeners: Vec<AudioNotify>,
    /// The coalesced fetch that must still run, if any.
    pub next: Option<AudioFetch>,
}

/// Testable core of the shared cache: pure state transitions with an injected
/// clock, no COM or threads.
pub struct AudioCacheCore {
    snapshot: Arc<AudioTelemetry>,
    in_flight: Option<AudioFetch>,
    pending: Option<AudioFetch>,
    listeners: Vec<AudioNotify>,
}

impl Default for AudioCacheCore {
    fn default() -> Self {
        Self {
            snapshot: Arc::new(AudioTelemetry::default()),
            in_flight: None,
            pending: None,
            listeners: Vec::new(),
        }
    }
}

impl AudioCacheCore {
    /// Evaluates a read request: registers `notify` only when a refresh is
    /// actually claimed, so fresh data never produces a spurious repaint.
    pub fn request(
        &mut self,
        kind: AudioFetch,
        notify: Option<AudioNotify>,
        now: Instant,
    ) -> AudioClaim {
        if !self.stale(kind, now) {
            return AudioClaim::Fresh;
        }
        if let Some(notify) = notify {
            if self.listeners.len() >= MAX_LISTENERS {
                self.listeners.remove(0);
            }
            self.listeners.push(notify);
        }
        if self.in_flight.is_none() {
            self.in_flight = Some(kind);
            AudioClaim::Start(kind)
        } else {
            self.pending = std::cmp::max(self.pending, Some(kind));
            AudioClaim::Queued
        }
    }

    fn stale(&self, kind: AudioFetch, now: Instant) -> bool {
        let at = match kind {
            AudioFetch::State => self.snapshot.state_at,
            AudioFetch::Detail => self.snapshot.detail_at,
            AudioFetch::Full => self.snapshot.sessions_at,
        };
        at.is_none_or(|at| now.saturating_duration_since(at) >= ttl(kind))
    }

    /// Publishes a finished fetch as the current snapshot. Returns the drained
    /// listeners and the coalesced fetch that must still run; listeners are
    /// held back while a queued fetch remains so a request burst notifies once
    /// with the final data.
    pub fn publish(&mut self, kind: AudioFetch, data: FetchedAudio, now: Instant) -> Published {
        let mut snapshot = (*self.snapshot).clone();
        snapshot.audio = data.audio;
        snapshot.state_at = Some(now);
        if matches!(kind, AudioFetch::Detail | AudioFetch::Full) {
            snapshot.mic = data.mic;
            snapshot.out_name = data.out_name;
            snapshot.in_name = data.in_name;
            snapshot.detail_at = Some(now);
        }
        if kind == AudioFetch::Full {
            snapshot.sessions = data.sessions;
            snapshot.sessions_at = Some(now);
        }
        self.snapshot = Arc::new(snapshot);
        self.in_flight = None;
        match self.pending.take() {
            Some(next) => {
                self.in_flight = Some(next);
                Published {
                    listeners: Vec::new(),
                    next: Some(next),
                }
            }
            None => Published {
                listeners: std::mem::take(&mut self.listeners),
                next: None,
            },
        }
    }

    /// Optimistically patches the render volume/mute after a local write and
    /// marks the state tier fresh so the written value is served immediately.
    pub fn note_state(&mut self, audio: (u32, bool), now: Instant) {
        let mut snapshot = (*self.snapshot).clone();
        snapshot.audio = audio;
        snapshot.state_at = Some(now);
        self.snapshot = Arc::new(snapshot);
    }

    /// Optimistically patches the mic state after a local write.
    pub fn note_mic(&mut self, mic: Option<(u32, bool)>, now: Instant) {
        let mut snapshot = (*self.snapshot).clone();
        snapshot.mic = mic;
        snapshot.detail_at = Some(now);
        self.snapshot = Arc::new(snapshot);
    }

    /// Forces the next request of every tier to claim a refresh (the default
    /// device changed).
    pub fn invalidate(&mut self) {
        let mut snapshot = (*self.snapshot).clone();
        snapshot.state_at = None;
        snapshot.detail_at = None;
        snapshot.sessions_at = None;
        self.snapshot = Arc::new(snapshot);
    }

    /// Drops the cached snapshot (its widget was disabled): the next read
    /// refetches and pending listeners are dropped with their surfaces.
    pub fn clear(&mut self) {
        self.snapshot = Arc::new(AudioTelemetry::default());
        self.in_flight = None;
        self.pending = None;
        self.listeners.clear();
    }

    /// Releases the in-flight claim after a fetch could not be scheduled; the
    /// next request retries because the data is still stale.
    pub fn fetch_abandoned(&mut self) -> Published {
        self.in_flight = None;
        self.pending = None;
        Published {
            listeners: std::mem::take(&mut self.listeners),
            next: None,
        }
    }
}

fn cache() -> &'static Mutex<AudioCacheCore> {
    static CACHE: OnceLock<Mutex<AudioCacheCore>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(AudioCacheCore::default()))
}

fn lock() -> std::sync::MutexGuard<'static, AudioCacheCore> {
    cache().lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads the shared snapshot, claiming a background refresh for stale tiers.
/// Never blocks: the returned snapshot may be up to one tier TTL old.
pub fn audio_snapshot(kind: AudioFetch, notify: Option<AudioNotify>) -> Arc<AudioTelemetry> {
    let mut core = lock();
    let snapshot = core.snapshot.clone();
    if let AudioClaim::Start(fetch) = core.request(kind, notify, Instant::now()) {
        drop(core);
        spawn_fetch(fetch);
    }
    snapshot
}

/// Reads the shared snapshot without claiming a refresh (pure repaint paths).
pub fn audio_snapshot_peek() -> Arc<AudioTelemetry> {
    lock().snapshot.clone()
}

/// Forces the next read of every tier to claim a refresh (device changed).
pub fn invalidate_audio_cache() {
    lock().invalidate();
}

/// Drops the cached snapshot (its widget was disabled).
pub fn clear_audio_cache() {
    lock().clear();
}

/// Optimistically patches the render volume/mute after a local write.
pub(crate) fn note_audio_state(audio: (u32, bool)) {
    lock().note_state(audio, Instant::now());
}

/// Optimistically patches the mic state after a local write.
#[allow(dead_code)]
pub(crate) fn note_mic_state(mic: Option<(u32, bool)>) {
    lock().note_mic(mic, Instant::now());
}

fn spawn_fetch(kind: AudioFetch) {
    let submitted = super::worker_pool::submit(Box::new(move || run_fetch(kind)));
    if submitted.is_err() {
        let abandoned = lock().fetch_abandoned();
        for notify in abandoned.listeners {
            notify();
        }
        opentaskbar_core::log::warn(
            "Audio telemetry fetch could not be scheduled; the next request retries.",
        );
    }
}

fn run_fetch(kind: AudioFetch) {
    finish_fetch(kind, fetch_audio(kind));
}

fn finish_fetch(kind: AudioFetch, data: FetchedAudio) {
    let published = {
        let mut core = lock();
        core.publish(kind, data, Instant::now())
    };
    for notify in published.listeners {
        notify();
    }
    if let Some(next) = published.next {
        spawn_fetch(next);
    }
}

/// Runs the COM reads for one fetch on the calling (worker) thread.
fn fetch_audio(kind: AudioFetch) -> FetchedAudio {
    let _com = super::audio::AudioComGuard::new();
    let audio = super::audio::read_audio_state();
    let (mic, out_name, in_name) = if kind == AudioFetch::State {
        (None, None, None)
    } else {
        (
            super::audio::read_mic_state(),
            super::audio::default_audio_device_name(false),
            super::audio::default_audio_device_name(true),
        )
    };
    let sessions = if kind == AudioFetch::Full {
        crate::media_ext::list_app_sessions()
    } else {
        Vec::new()
    };
    FetchedAudio {
        audio,
        mic,
        out_name,
        in_name,
        sessions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn data(audio: (u32, bool)) -> FetchedAudio {
        FetchedAudio {
            audio,
            mic: Some((50, false)),
            out_name: Some("Speakers".to_owned()),
            in_name: Some("Mic".to_owned()),
            sessions: Vec::new(),
        }
    }

    #[test]
    fn a_fresh_tier_is_served_without_claiming_a_fetch() {
        let mut core = AudioCacheCore::default();
        let now = Instant::now();
        assert!(matches!(
            core.request(AudioFetch::State, None, now),
            AudioClaim::Start(AudioFetch::State)
        ));
        core.publish(AudioFetch::State, data((40, false)), now);
        assert!(matches!(
            core.request(AudioFetch::State, None, now),
            AudioClaim::Fresh
        ));
    }

    #[test]
    fn a_stale_tier_claims_a_fetch_and_registers_its_listener() {
        let mut core = AudioCacheCore::default();
        let notified = Arc::new(AtomicUsize::new(0));
        let listener = Arc::clone(&notified);
        let claim = core.request(
            AudioFetch::State,
            Some(Arc::new(move || {
                listener.fetch_add(1, Ordering::SeqCst);
            })),
            Instant::now(),
        );
        let AudioClaim::Start(kind) = claim else {
            panic!("an empty cache must claim a fetch");
        };
        assert_eq!(kind, AudioFetch::State);
        let published = core.publish(AudioFetch::State, data((40, false)), Instant::now());
        assert!(published.next.is_none());
        for notify in published.listeners {
            notify();
        }
        assert_eq!(notified.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_request_while_in_flight_is_queued_and_upgraded() {
        let mut core = AudioCacheCore::default();
        let now = Instant::now();
        let make_listener = || Some(Arc::new(|| {}) as AudioNotify);
        assert!(matches!(
            core.request(AudioFetch::State, make_listener(), now),
            AudioClaim::Start(AudioFetch::State)
        ));
        assert!(matches!(
            core.request(AudioFetch::State, make_listener(), now),
            AudioClaim::Queued
        ));
        assert!(matches!(
            core.request(AudioFetch::Full, make_listener(), now),
            AudioClaim::Queued
        ));
        let published = core.publish(AudioFetch::State, data((40, false)), now);
        assert_eq!(published.next, Some(AudioFetch::Full));
        assert!(
            published.listeners.is_empty(),
            "listeners wait for the final fetch of the burst"
        );
        let published = core.publish(AudioFetch::Full, data((41, false)), now);
        assert!(published.next.is_none());
        assert_eq!(published.listeners.len(), 3, "all requesters are notified");
    }

    #[test]
    fn a_state_publish_does_not_touch_the_session_tier() {
        let mut core = AudioCacheCore::default();
        let now = Instant::now();
        core.publish(AudioFetch::State, data((40, false)), now);
        assert!(matches!(
            core.request(AudioFetch::Full, None, now),
            AudioClaim::Start(AudioFetch::Full)
        ));
    }

    #[test]
    fn a_notified_request_on_fresh_data_registers_no_listener() {
        let mut core = AudioCacheCore::default();
        core.publish(AudioFetch::Full, data((40, false)), Instant::now());
        let notified = Arc::new(AtomicUsize::new(0));
        let listener = Arc::clone(&notified);
        assert!(matches!(
            core.request(
                AudioFetch::Full,
                Some(Arc::new(move || {
                    listener.fetch_add(1, Ordering::SeqCst);
                })),
                Instant::now()
            ),
            AudioClaim::Fresh
        ));
        let published = core.publish(AudioFetch::Full, data((41, false)), Instant::now());
        assert!(published.listeners.is_empty(), "fresh data notifies nobody");
    }

    #[test]
    fn a_write_patches_the_snapshot_and_defers_the_refresh() {
        let mut core = AudioCacheCore::default();
        let now = Instant::now();
        core.publish(AudioFetch::State, data((40, false)), now);
        core.note_state((55, true), now);
        let snapshot = core.snapshot.clone();
        assert_eq!(snapshot.audio, (55, true));
        assert!(
            matches!(
                core.request(AudioFetch::State, None, now),
                AudioClaim::Fresh
            ),
            "the written value is served without a fetch"
        );
    }

    #[test]
    fn invalidation_forces_every_tier_to_refetch() {
        let mut core = AudioCacheCore::default();
        let now = Instant::now();
        core.publish(AudioFetch::Full, data((40, false)), now);
        core.invalidate();
        assert!(matches!(
            core.request(AudioFetch::State, None, now),
            AudioClaim::Start(AudioFetch::State)
        ));
        core.publish(AudioFetch::State, data((41, false)), now);
        assert!(matches!(
            core.request(AudioFetch::Full, None, now),
            AudioClaim::Start(AudioFetch::Full)
        ));
    }

    #[test]
    fn an_unschedulable_fetch_releases_the_claim_for_a_retry() {
        let mut core = AudioCacheCore::default();
        let now = Instant::now();
        assert!(matches!(
            core.request(AudioFetch::State, None, now),
            AudioClaim::Start(_)
        ));
        let published = core.fetch_abandoned();
        assert!(published.next.is_none());
        assert!(
            matches!(
                core.request(AudioFetch::State, None, now),
                AudioClaim::Start(_)
            ),
            "the still-stale request retries"
        );
    }

    #[test]
    fn clearing_drops_the_snapshot_and_pending_listeners() {
        let mut core = AudioCacheCore::default();
        let now = Instant::now();
        core.publish(AudioFetch::Full, data((40, false)), now);
        core.clear();
        assert_eq!(core.snapshot.audio, (0, false));
        assert!(matches!(
            core.request(AudioFetch::State, None, now),
            AudioClaim::Start(_)
        ));
    }

    #[test]
    fn the_listener_queue_is_bounded() {
        let mut core = AudioCacheCore::default();
        let now = Instant::now();
        for index in 0..(MAX_LISTENERS + 4) {
            let claim = core.request(AudioFetch::State, Some(Arc::new(|| {})), now);
            if index == 0 {
                assert!(matches!(claim, AudioClaim::Start(_)));
            } else {
                assert!(matches!(claim, AudioClaim::Queued));
            }
        }
        assert_eq!(core.listeners.len(), MAX_LISTENERS);
    }
}
