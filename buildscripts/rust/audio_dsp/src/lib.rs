//! Low-allocation, real-time-safe 10-band PCM equalizer for PiliPlus.
//! Control updates use atomics; the audio callback does not allocate or lock.

use std::{
    cell::UnsafeCell,
    hint::spin_loop,
    sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
};

const BANDS: usize = 10;
const MAX_CHANNELS: usize = 32;
const FREQUENCIES: [f32; BANDS] = [
    31.25, 62.5, 125.0, 250.0, 500.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0, 16_000.0,
];

#[derive(Clone, Copy, Default)]
struct Coefficients {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl Coefficients {
    fn peaking(sample_rate: f32, frequency: f32, gain_db: f32) -> Self {
        if gain_db.abs() < 0.0001 || frequency >= sample_rate * 0.49 {
            return Self {
                b0: 1.0,
                ..Self::default()
            };
        }

        let a = 10.0_f32.powf(gain_db / 40.0);
        let omega = 2.0 * std::f32::consts::PI * frequency / sample_rate;
        let (sin, cos) = omega.sin_cos();
        let alpha = sin / 2.0;
        let a0 = 1.0 + alpha / a;

        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha / a) / a0,
        }
    }

    #[inline]
    fn lerp(self, other: Self, amount: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * amount;
        Self {
            b0: mix(self.b0, other.b0),
            b1: mix(self.b1, other.b1),
            b2: mix(self.b2, other.b2),
            a1: mix(self.a1, other.a1),
            a2: mix(self.a2, other.a2),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ChannelState {
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

struct DspState {
    sample_rate: f32,
    channels: usize,
    seen_revision: usize,
    current: [Coefficients; BANDS],
    target: [Coefficients; BANDS],
    states: [[ChannelState; MAX_CHANNELS]; BANDS],
}

pub struct AudioDsp {
    requested: [AtomicU32; BANDS],
    revision: AtomicUsize,
    processing: AtomicBool,
    updating: AtomicBool,
    state: UnsafeCell<DspState>,
}

/// Non-blocking exclusive access to the single-threaded DSP state.
/// Concurrent audio callbacks fail open instead of racing through `UnsafeCell`.
struct ProcessingGuard<'a>(&'a AtomicBool);

/// Serializes control-thread gain writers; audio processing never waits on it.
struct UpdateGuard<'a>(&'a AtomicBool);

impl<'a> ProcessingGuard<'a> {
    fn try_acquire(flag: &'a AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Self(flag))
    }
}

impl<'a> UpdateGuard<'a> {
    fn acquire(flag: &'a AtomicBool) -> Self {
        while flag
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spin_loop();
        }
        Self(flag)
    }
}

impl Drop for UpdateGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Drop for ProcessingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

// SAFETY: control threads only touch atomics. The processing flag grants one
// audio callback exclusive access to DspState; gain writers publish coherent
// snapshots through the revision sequence and never touch DspState directly.
unsafe impl Send for AudioDsp {}
unsafe impl Sync for AudioDsp {}

impl AudioDsp {
    fn new(sample_rate: u32, channels: u32) -> Option<Self> {
        if !(8_000..=384_000).contains(&sample_rate)
            || channels == 0
            || channels as usize > MAX_CHANNELS
        {
            return None;
        }

        let flat = [Coefficients {
            b0: 1.0,
            ..Coefficients::default()
        }; BANDS];

        Some(Self {
            requested: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            revision: AtomicUsize::new(0),
            processing: AtomicBool::new(false),
            updating: AtomicBool::new(false),
            state: UnsafeCell::new(DspState {
                sample_rate: sample_rate as f32,
                channels: channels as usize,
                seen_revision: 0,
                current: flat,
                target: flat,
                states: [[ChannelState::default(); MAX_CHANNELS]; BANDS],
            }),
        })
    }

    fn set_gains(&self, gains: &[f32]) -> bool {
        if gains.len() != BANDS {
            return false;
        }

        let _update = UpdateGuard::acquire(&self.updating);
        self.revision.fetch_add(1, Ordering::AcqRel);

        for (slot, gain) in self.requested.iter().zip(gains.iter().copied()) {
            let safe = if gain.is_finite() {
                gain.clamp(-12.0, 12.0)
            } else {
                0.0
            };
            slot.store(safe.to_bits(), Ordering::Relaxed);
        }

        self.revision.fetch_add(1, Ordering::Release);
        true
    }
}

impl DspState {
    #[inline]
    fn refresh_targets(
        &mut self,
        requested: &[AtomicU32; BANDS],
        revision: &AtomicUsize,
    ) {
        let observed_revision = revision.load(Ordering::Acquire);
        // Odd revisions mean a control thread is currently publishing gains.
        if observed_revision == self.seen_revision || observed_revision & 1 != 0 {
            return;
        }

        let mut target = [Coefficients::default(); BANDS];
        for band in 0..BANDS {
            let gain = f32::from_bits(requested[band].load(Ordering::Relaxed));
            target[band] = Coefficients::peaking(self.sample_rate, FREQUENCIES[band], gain);
        }

        // Do not publish a torn snapshot if a writer started during the read.
        if revision.load(Ordering::Acquire) != observed_revision {
            return;
        }

        self.target = target;
        self.seen_revision = observed_revision;
    }

    fn process(
        &mut self,
        requested: &[AtomicU32; BANDS],
        revision: &AtomicUsize,
        pcm: &mut [f32],
    ) -> bool {
        if !pcm.len().is_multiple_of(self.channels) {
            return false;
        }

        self.refresh_targets(requested, revision);
        let frames = pcm.len() / self.channels;
        if frames == 0 {
            return true;
        }

        for frame in 0..frames {
            let amount = (frame + 1) as f32 / frames as f32;

            for band in 0..BANDS {
                let coeff = self.current[band].lerp(self.target[band], amount);

                for channel in 0..self.channels {
                    let index = frame * self.channels + channel;
                    let input = if pcm[index].is_finite() {
                        pcm[index]
                    } else {
                        0.0
                    };
                    let state = &mut self.states[band][channel];
                    let output = coeff.b0 * input
                        + coeff.b1 * state.x1
                        + coeff.b2 * state.x2
                        - coeff.a1 * state.y1
                        - coeff.a2 * state.y2;

                    state.x2 = state.x1;
                    state.x1 = input;
                    state.y2 = state.y1;
                    state.y1 = if output.is_finite() { output } else { 0.0 };
                    pcm[index] = state.y1;
                }
            }
        }

        self.current = self.target;
        true
    }
}

/// Create a DSP instance. Returns null for unsupported sample rates/channels.
///
/// # Safety
/// The returned pointer must be released exactly once with pili_audio_dsp_destroy.
#[no_mangle]
pub extern "C" fn pili_audio_dsp_create(sample_rate: u32, channels: u32) -> *mut AudioDsp {
    AudioDsp::new(sample_rate, channels)
        .map(Box::new)
        .map(Box::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

/// Set ten EQ gains in dB. Values are clamped to +/-12 dB.
///
/// # Safety
/// handle must be live; gains must point to ten readable f32 values.
#[no_mangle]
pub unsafe extern "C" fn pili_audio_dsp_set_gains(
    handle: *mut AudioDsp,
    gains: *const f32,
    length: usize,
) -> bool {
    if handle.is_null() || gains.is_null() || length != BANDS {
        return false;
    }

    let values = unsafe { std::slice::from_raw_parts(gains, length) };
    unsafe { &*handle }.set_gains(values)
}

/// Process interleaved f32 PCM in place. Calls must be serialized on one audio thread.
///
/// # Safety
/// handle must be live; pcm must point to frames * channels writable samples.
#[no_mangle]
pub unsafe extern "C" fn pili_audio_dsp_process(
    handle: *mut AudioDsp,
    pcm: *mut f32,
    frames: usize,
) -> bool {
    if handle.is_null() || (pcm.is_null() && frames != 0) {
        return false;
    }

    let dsp = unsafe { &*handle };
    if frames == 0 {
        return true;
    }

    // Never block the real-time audio thread. If mpv invokes this filter
    // concurrently, leave the frame untouched so the caller can bypass EQ.
    let Some(_processing) = ProcessingGuard::try_acquire(&dsp.processing) else {
        return false;
    };

    let state = unsafe { &mut *dsp.state.get() };
    if frames > usize::MAX / state.channels {
        return false;
    }

    let samples = unsafe { std::slice::from_raw_parts_mut(pcm, frames * state.channels) };
    state.process(&dsp.requested, &dsp.revision, samples)
}

/// Destroy a handle. No processing call may be in flight.
///
/// # Safety
/// handle must be null or a live handle not previously destroyed.
#[no_mangle]
pub unsafe extern "C" fn pili_audio_dsp_destroy(handle: *mut AudioDsp) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_eq_preserves_signal() {
        let dsp = AudioDsp::new(48_000, 2).unwrap();
        let mut pcm: Vec<f32> = (0..512).map(|i| (i as f32 * 0.07).sin() * 0.5).collect();
        let state = unsafe { &mut *dsp.state.get() };
        let original = pcm.clone();

        assert!(state.process(&dsp.requested, &dsp.revision, &mut pcm));
        for (a, b) in pcm.iter().zip(original) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn positive_gain_changes_signal_and_stays_finite() {
        let dsp = AudioDsp::new(48_000, 2).unwrap();
        assert!(dsp.set_gains(&[0.0, 0.0, 6.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));

        let mut pcm = Vec::with_capacity(8192 * 2);
        for frame in 0..8192 {
            let sample = (2.0 * std::f32::consts::PI * 125.0 * frame as f32 / 48_000.0)
                .sin()
                * 0.25;
            pcm.extend_from_slice(&[sample, sample]);
        }

        let original = pcm.clone();
        let state = unsafe { &mut *dsp.state.get() };
        assert!(state.process(&dsp.requested, &dsp.revision, &mut pcm));
        assert!(pcm.iter().all(|sample| sample.is_finite()));

        let changed = pcm
            .iter()
            .zip(original.iter())
            .skip(1024 * 2)
            .any(|(processed, input)| (processed - input).abs() > 1e-4);
        assert!(changed, "EQ boost at 125 Hz must alter a 125 Hz tone");
    }

    #[test]
    fn rejects_invalid_audio_shapes() {
        assert!(AudioDsp::new(48_000, 0).is_none());
        assert!(AudioDsp::new(48_000, 33).is_none());
        assert!(AudioDsp::new(48_000, 16).is_some());

        let dsp = AudioDsp::new(48_000, 2).unwrap();
        let state = unsafe { &mut *dsp.state.get() };
        assert!(!state.process(&dsp.requested, &dsp.revision, &mut [0.0; 3]));
    }

    #[test]
    fn non_finite_pcm_samples_are_sanitized() {
        let dsp = AudioDsp::new(48_000, 2).unwrap();
        let mut pcm = [f32::NAN, f32::INFINITY, 0.25, -0.25];
        let state = unsafe { &mut *dsp.state.get() };

        assert!(state.process(&dsp.requested, &dsp.revision, &mut pcm));
        assert_eq!(pcm, [0.0, 0.0, 0.25, -0.25]);
    }

    #[test]
    fn c_abi_round_trip_and_null_guards() {
        let null = std::ptr::null_mut();
        let gains = [0.0_f32, 0.0, 6.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];

        assert!(!unsafe { pili_audio_dsp_set_gains(null, gains.as_ptr(), BANDS) });
        assert!(!unsafe { pili_audio_dsp_process(null, std::ptr::null_mut(), 0) });

        let handle = pili_audio_dsp_create(48_000, 2);
        assert!(!handle.is_null());
        assert!(unsafe { pili_audio_dsp_set_gains(handle, gains.as_ptr(), BANDS) });

        let mut pcm = [0.0_f32; 2];
        assert!(unsafe { pili_audio_dsp_process(handle, pcm.as_mut_ptr(), 1) });
        unsafe {
            pili_audio_dsp_destroy(handle);
            pili_audio_dsp_destroy(null);
        }
    }

    #[test]
    fn concurrent_processing_is_rejected_without_mutating_pcm() {
        let handle = pili_audio_dsp_create(48_000, 2);
        assert!(!handle.is_null());
        let dsp = unsafe { &*handle };
        dsp.processing.store(true, Ordering::Relaxed);

        let mut pcm = [0.25_f32, -0.25];
        let original = pcm;
        assert!(!unsafe { pili_audio_dsp_process(handle, pcm.as_mut_ptr(), 1) });
        assert_eq!(pcm, original);

        dsp.processing.store(false, Ordering::Relaxed);
        unsafe { pili_audio_dsp_destroy(handle) };
    }

    #[test]
    fn gain_updates_are_clamped_and_non_finite_is_neutral() {
        let dsp = AudioDsp::new(48_000, 2).unwrap();
        assert!(dsp.set_gains(&[99.0, f32::NAN, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        assert_eq!(
            f32::from_bits(dsp.requested[0].load(Ordering::Relaxed)),
            12.0
        );
        assert_eq!(
            f32::from_bits(dsp.requested[1].load(Ordering::Relaxed)),
            0.0
        );
    }
}
