//! The optional sound played when a snip is taken. Off by default, like Snipping Tool.
//!
//! Every preset is synthesised in-process as 48 kHz 16-bit stereo PCM, so the sounds are identical
//! on Windows 10 and Windows 11, work on stripped Windows installs without `%WINDIR%\Media`, and
//! need no external assets.

use serde::{Deserialize, Deserializer, Serialize};
use std::f64::consts::PI;
use std::sync::{Mutex, OnceLock};
use windows::core::PCWSTR;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureSound {
    #[default]
    Off,
    Shutter,
    Snap,
    Pop,
    Chime,
    Focus,
    Pulse,
}

impl CaptureSound {
    const ALL: [Self; 7] = [
        Self::Off,
        Self::Shutter,
        Self::Snap,
        Self::Pop,
        Self::Chime,
        Self::Focus,
        Self::Pulse,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Shutter => "shutter",
            Self::Snap => "snap",
            Self::Pop => "pop",
            Self::Chime => "chime",
            Self::Focus => "focus",
            Self::Pulse => "pulse",
        }
    }

    /// Maps preset names from earlier versions to their closest replacement.
    pub(crate) fn migrate_legacy(name: &str) -> Option<&'static str> {
        match name {
            "click" | "click-high" => Some(Self::Snap.as_str()),
            "tick" => Some(Self::Focus.as_str()),
            "ding" => Some(Self::Chime.as_str()),
            _ => None,
        }
    }
}

impl std::str::FromStr for CaptureSound {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|sound| sound.as_str() == value)
            .ok_or_else(|| format!("Unknown capture sound: {value}"))
    }
}

impl<'de> Deserialize<'de> for CaptureSound {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(value.parse().unwrap_or_default())
    }
}

/// Plays the sound without blocking. Failures are logged; a snip never fails because of its sound.
pub fn play(sound: CaptureSound) {
    if sound == CaptureSound::Off {
        return;
    }
    let wav = clip(sound);
    // SAFETY: with SND_MEMORY the pointer is the WAV image itself, which is 'static, so it outlives
    // the asynchronous playback. Omitting SND_SYSTEM keeps previews and capture sounds audible
    // through Snippy's own mixer session even when Windows "System Sounds" are muted.
    let played = unsafe {
        PlaySoundW(
            PCWSTR(wav.as_ptr().cast()),
            HMODULE::default(),
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
    };
    if !played.as_bool() {
        log::warn!("Could not play the {} capture sound", sound.as_str());
    }
}

/// Built clips, by preset; each is leaked once so asynchronous playback can keep reading it.
type ClipCache = Mutex<Vec<(CaptureSound, &'static [u8])>>;

/// Builds each clip once and keeps it for the life of the process (a handful of small buffers).
fn clip(sound: CaptureSound) -> &'static [u8] {
    static CLIPS: OnceLock<ClipCache> = OnceLock::new();
    let clips = CLIPS.get_or_init(|| Mutex::new(Vec::new()));
    let mut clips = clips
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((_, wav)) = clips.iter().find(|(cached, _)| *cached == sound) {
        return wav;
    }
    let wav: &'static [u8] = Box::leak(build(sound).into_boxed_slice());
    clips.push((sound, wav));
    wav
}

const RATE: u32 = 48_000;
const RATE_F: f64 = RATE as f64;
const CHANNELS: u16 = 2;
/// Leading and trailing zero padding keeps Windows WaveOut/WASAPI from swallowing the first
/// transient or cutting off the decay tail when closing short async clips.
const LEAD_SILENCE_MS: usize = 12;
const TAIL_SILENCE_MS: usize = 120;

fn build(sound: CaptureSound) -> Vec<u8> {
    match sound {
        CaptureSound::Off | CaptureSound::Shutter => synth_shutter(),
        CaptureSound::Snap => synth_snap(),
        CaptureSound::Pop => synth_pop(),
        CaptureSound::Chime => synth_chime(),
        CaptureSound::Focus => synth_focus(),
        CaptureSound::Pulse => synth_pulse(),
    }
}

/// Precision two-stage DSLR mechanical shutter (crisp): mirror/first curtain snap + chassis thump,
/// followed 46 ms later by the firmer second curtain latch and a smooth, natural room decay.
fn synth_shutter() -> Vec<u8> {
    let mut buf = StereoBuf::new(380);
    let mut rng_l = Rng::new(0x51A7_7E11);
    let mut rng_r = Rng::new(0x9E37_79B9);

    // Stage 1 (0 ms): first curtain release + metallic leaf edge + camera body thump.
    buf.add_noise_burst(0.0, 32.0, 2850.0, 1.8, 0.5, 6.5, 0.58, &mut rng_l, &mut rng_r);
    buf.add_noise_burst(0.0, 20.0, 5400.0, 1.6, 0.35, 4.0, 0.24, &mut rng_l, &mut rng_r);
    buf.add_chirp(0.0, 80.0, 215.0, 78.0, 10.0, 0.8, 24.0, 0.44, 0.0);
    buf.add_tone(0.0, 45.0, 1960.0, 0.4, 9.0, 0.07, -0.14);
    buf.add_tone(0.0, 32.0, 3820.0, 0.35, 6.0, 0.04, 0.14);

    // Stage 2 (46 ms): firmer second curtain latch + deeper chassis settle.
    buf.add_noise_burst(46.0, 52.0, 2250.0, 1.7, 0.6, 10.5, 0.72, &mut rng_l, &mut rng_r);
    buf.add_noise_burst(46.0, 34.0, 4500.0, 1.5, 0.4, 6.5, 0.26, &mut rng_l, &mut rng_r);
    buf.add_chirp(46.0, 120.0, 175.0, 62.0, 13.0, 1.0, 34.0, 0.50, 0.0);
    buf.add_tone(46.0, 65.0, 1620.0, 0.45, 14.0, 0.065, 0.12);

    // Subtle spring settle tick (70 ms).
    buf.add_noise_burst(70.0, 36.0, 3400.0, 2.2, 0.5, 6.5, 0.10, &mut rng_l, &mut rng_r);

    buf.add_room_tail(0.22, 0.42, 3000.0);
    buf.finalize(0.155, 0.80, 90.0)
}

/// Crisp tactile switch snap (crisp): fast polymer/ceramic click, tight low "thock", and a subtle
/// 13 ms release detent followed by a smooth, natural room decay.
fn synth_snap() -> Vec<u8> {
    let mut buf = StereoBuf::new(280);
    let mut rng_l = Rng::new(0xC10C_4E01);
    let mut rng_r = Rng::new(0xA5A5_1337);

    // Crisp transient without harsh ultrasonic hiss.
    buf.add_noise_burst(0.0, 24.0, 3300.0, 1.8, 0.35, 4.2, 0.52, &mut rng_l, &mut rng_r);
    buf.add_noise_burst(0.0, 16.0, 5600.0, 1.5, 0.3, 2.6, 0.17, &mut rng_l, &mut rng_r);

    // Ceramic/polymer modal pair + tight physical thock.
    buf.add_tone(0.0, 48.0, 1180.0, 0.35, 8.5, 0.38, -0.09);
    buf.add_tone(0.0, 34.0, 2420.0, 0.3, 5.4, 0.18, 0.09);
    buf.add_chirp(0.5, 80.0, 310.0, 90.0, 6.5, 0.5, 17.0, 0.54, 0.0);

    // Subtle release detent at 13 ms.
    buf.add_tone(13.0, 32.0, 2750.0, 0.3, 4.2, 0.10, 0.05);
    buf.add_noise_burst(13.0, 24.0, 4100.0, 2.0, 0.35, 3.5, 0.09, &mut rng_l, &mut rng_r);

    buf.add_room_tail(0.18, 0.38, 3200.0);
    buf.finalize(0.145, 0.78, 75.0)
}

/// Velvet droplet/marimba pop (soft): smooth rising pitch body in a warm mid register that rings
/// out gently with a natural soft room decay.
fn synth_pop() -> Vec<u8> {
    let mut buf = StereoBuf::new(400);
    let mut rng_l = Rng::new(0x0B0B_B1E1);
    let mut rng_r = Rng::new(0x0B0B_B1E2);

    // Smooth rising fundamental (220 Hz -> 520 Hz) + warm lowpassed 2nd harmonic.
    let frames = ms_to_frames(340.0);
    let mut phase = 0.0;
    let mut lp_l = Biquad::lowpass(2400.0, 0.707);
    let mut lp_r = Biquad::lowpass(2400.0, 0.707);
    for i in 0..frames {
        let t = i as f64 / RATE_F;
        let freq = 520.0 - 300.0 * (-t / 0.024).exp();
        phase += 2.0 * PI * freq / RATE_F;
        let env_main = ad_env(t, 0.006, 0.056);
        let env_h2 = ad_env(t, 0.0055, 0.024);
        let base = phase.sin() * env_main * 0.88;
        let h2_l = (2.0 * phase + 0.16).sin() * env_h2 * 0.12;
        let h2_r = (2.0 * phase - 0.16).sin() * env_h2 * 0.12;
        buf.add_stereo_frame(i, lp_l.process(base + h2_l), lp_r.process(base + h2_r));
    }

    // Gentle airy crest right as the pitch settles.
    buf.add_noise_burst(18.0, 42.0, 1400.0, 2.8, 3.0, 10.0, 0.08, &mut rng_l, &mut rng_r);
    buf.add_tone(18.0, 140.0, 1040.0, 4.5, 32.0, 0.09, 0.0);

    buf.add_room_tail(0.24, 0.46, 2600.0);
    buf.finalize(0.14, 0.74, 110.0)
}

/// Warm frosted-glass stereo chord (soft): staggered D5 + A5 fifth with gentle D6 overtone that
/// blooms smoothly and dissolves completely into silence.
fn synth_chime() -> Vec<u8> {
    let mut buf = StereoBuf::new(860);

    // Note 1: D5 (587.33 Hz), panned gently left.
    buf.add_tone(0.0, 760.0, 587.33, 7.5, 165.0, 0.62, -0.20);
    buf.add_tone(0.0, 420.0, 1174.66, 6.0, 78.0, 0.15, -0.16);
    buf.add_tone(0.0, 220.0, 1762.0, 5.0, 38.0, 0.04, -0.22);

    // Note 2: A5 (880.00 Hz, pure fifth), panned gently right.
    buf.add_tone(48.0, 740.0, 880.00, 8.5, 175.0, 0.56, 0.20);
    buf.add_tone(48.0, 360.0, 1760.00, 6.5, 72.0, 0.09, 0.16);

    // Delicate D6 shimmer sealing the fifth without piercing highs.
    buf.add_tone(92.0, 620.0, 1174.66, 10.0, 135.0, 0.10, 0.0);

    buf.add_room_tail(0.28, 0.54, 2600.0);
    buf.finalize(0.13, 0.70, 180.0)
}

/// Gentle twin-tone focus lock (soft): two silky, click-free confirmation tones (A5 -> E6) with
/// natural exponential decay and a soft stereo tail.
fn synth_focus() -> Vec<u8> {
    let mut buf = StereoBuf::new(540);

    // Tone 1 (0 ms) at A5 (880 Hz), softly decaying into Tone 2.
    buf.add_tone(0.0, 260.0, 880.00, 6.5, 42.0, 0.54, -0.12);
    buf.add_tone(0.0, 200.0, 440.00, 7.0, 48.0, 0.18, -0.08);

    // Tone 2 (72 ms) at E6 (1318.51 Hz, warm fifth up), ringing out smoothly to silence.
    buf.add_tone(72.0, 420.0, 1318.51, 7.5, 92.0, 0.50, 0.12);
    buf.add_tone(72.0, 340.0, 659.25, 8.0, 85.0, 0.18, 0.08);
    buf.add_tone(72.0, 210.0, 1977.77, 8.0, 42.0, 0.04, 0.14);

    buf.add_room_tail(0.25, 0.50, 2600.0);
    buf.finalize(0.125, 0.68, 140.0)
}

/// Silky warm FM-pluck capture pulse (soft): gentle sub cushion under a wide stereo pitch-glided
/// pluck (D4 -> A4) filtered through a warm lowpass with a long, unhurried decay.
fn synth_pulse() -> Vec<u8> {
    let mut buf = StereoBuf::new(700);

    // Warm sub cushion (no harsh high-frequency click).
    buf.add_chirp(0.0, 220.0, 145.0, 66.0, 20.0, 5.0, 58.0, 0.36, 0.0);

    // Wide stereo 2-op FM pluck gliding D4 (293.66 Hz) -> A4 (440 Hz).
    let frames = ms_to_frames(640.0);
    let mut car_l = 0.0;
    let mut car_r = 0.0;
    let mut mod_l = 0.0;
    let mut mod_r = 0.0;
    let mut lp_l = Biquad::lowpass(2300.0, 0.707);
    let mut lp_r = Biquad::lowpass(2300.0, 0.707);
    for i in 0..frames {
        let t = i as f64 / RATE_F;
        let base_freq = 440.0 - 146.34 * (-t / 0.014).exp();
        let freq_l = base_freq - 1.3;
        let freq_r = base_freq + 1.3;
        car_l += 2.0 * PI * freq_l / RATE_F;
        car_r += 2.0 * PI * freq_r / RATE_F;
        mod_l += 2.0 * PI * (freq_l * 2.0) / RATE_F;
        mod_r += 2.0 * PI * (freq_r * 2.0) / RATE_F;

        let fm_index = 0.65 * (-t / 0.045).exp() + 0.03;
        let env = ad_env(t, 0.006, 0.145);
        let l = lp_l.process((car_l + fm_index * mod_l.sin()).sin()) * env * 0.66;
        let r = lp_r.process((car_r + fm_index * mod_r.sin()).sin()) * env * 0.66;
        buf.add_stereo_frame(i, l, r);
    }

    buf.add_room_tail(0.26, 0.52, 2400.0);
    buf.finalize(0.135, 0.72, 160.0)
}

struct StereoBuf {
    left: Vec<f64>,
    right: Vec<f64>,
}

impl StereoBuf {
    fn new(length_ms: usize) -> Self {
        let frames = ms_to_frames(length_ms as f64);
        Self {
            left: vec![0.0; frames],
            right: vec![0.0; frames],
        }
    }

    fn add_stereo_frame(&mut self, index: usize, l: f64, r: f64) {
        if index < self.left.len() {
            self.left[index] += l;
            self.right[index] += r;
        }
    }

    fn add_pan_frame(&mut self, index: usize, sample: f64, pan: f64) {
        if index < self.left.len() {
            let (gl, gr) = pan_gains(pan);
            self.left[index] += sample * gl;
            self.right[index] += sample * gr;
        }
    }

    /// Adds a bandpass-filtered stereo noise burst with smooth attack/decay and subtle interaural
    /// decorrelation so mechanical transients feel physical rather than flat mono static.
    #[allow(clippy::too_many_arguments)]
    fn add_noise_burst(
        &mut self,
        start_ms: f64,
        duration_ms: f64,
        center_hz: f64,
        q: f64,
        attack_ms: f64,
        decay_ms: f64,
        gain: f64,
        rng_l: &mut Rng,
        rng_r: &mut Rng,
    ) {
        let start = ms_to_frames(start_ms);
        let len = ms_to_frames(duration_ms);
        let attack = attack_ms * 0.001;
        let decay = decay_ms * 0.001;
        let mut bp_l = Biquad::bandpass(center_hz, q);
        let mut bp_r = Biquad::bandpass(center_hz * 1.015, q);
        // Subtle 0.25 ms micro-offset on the right channel creates natural acoustic width.
        let r_offset = ms_to_frames(0.25);
        for i in 0..len {
            let t = i as f64 / RATE_F;
            let env = ad_env(t, attack, decay) * gain;
            let nl = bp_l.process(rng_l.next_bipolar()) * env;
            let nr = bp_r.process(rng_r.next_bipolar()) * env;
            let idx_l = start + i;
            if idx_l < self.left.len() {
                self.left[idx_l] += nl * 0.78 + nr * 0.22;
            }
            let idx_r = start + i + r_offset;
            if idx_r < self.right.len() {
                self.right[idx_r] += nr * 0.78 + nl * 0.22;
            }
        }
    }

    /// Adds a phase-continuous exponentially pitch-swept sine wave (body thumps and punches).
    #[allow(clippy::too_many_arguments)]
    fn add_chirp(
        &mut self,
        start_ms: f64,
        duration_ms: f64,
        start_hz: f64,
        end_hz: f64,
        sweep_tau_ms: f64,
        attack_ms: f64,
        decay_ms: f64,
        gain: f64,
        pan: f64,
    ) {
        let start = ms_to_frames(start_ms);
        let len = ms_to_frames(duration_ms);
        let sweep_tau = sweep_tau_ms * 0.001;
        let attack = attack_ms * 0.001;
        let decay = decay_ms * 0.001;
        let mut phase = 0.0;
        for i in 0..len {
            let t = i as f64 / RATE_F;
            let freq = end_hz + (start_hz - end_hz) * (-t / sweep_tau).exp();
            phase += 2.0 * PI * freq / RATE_F;
            let sample = phase.sin() * ad_env(t, attack, decay) * gain;
            self.add_pan_frame(start + i, sample, pan);
        }
    }

    /// Adds a damped sinusoidal modal/harmonic tone with smooth raised-cosine attack.
    #[allow(clippy::too_many_arguments)]
    fn add_tone(
        &mut self,
        start_ms: f64,
        duration_ms: f64,
        freq_hz: f64,
        attack_ms: f64,
        decay_ms: f64,
        gain: f64,
        pan: f64,
    ) {
        let start = ms_to_frames(start_ms);
        let len = ms_to_frames(duration_ms);
        let attack = attack_ms * 0.001;
        let decay = decay_ms * 0.001;
        let step = 2.0 * PI * freq_hz / RATE_F;
        for i in 0..len {
            let t = i as f64 / RATE_F;
            let sample = (i as f64 * step).sin() * ad_env(t, attack, decay) * gain;
            self.add_pan_frame(start + i, sample, pan);
        }
    }

    /// Adds a smooth, lowpass-damped stereo room tail (four parallel damped comb lines with gentle
    /// stereo decorrelation) so every sound dissolves naturally instead of cutting off into silence.
    fn add_room_tail(&mut self, mix: f64, feedback: f64, cutoff_hz: f64) {
        const COMBS_L: [f64; 4] = [19.3, 27.1, 35.7, 44.3];
        const COMBS_R: [f64; 4] = [21.1, 29.3, 37.9, 46.7];
        let n = self.left.len();
        let fb = feedback.clamp(0.0, 0.72);
        let alpha = (2.0 * PI * cutoff_hz / RATE_F).clamp(0.02, 0.85);

        let mut wet_l = vec![0.0; n];
        let mut wet_r = vec![0.0; n];
        for k in 0..4 {
            let dl = ms_to_frames(COMBS_L[k]);
            let dr = ms_to_frames(COMBS_R[k]);
            let mut line_l = vec![0.0; dl];
            let mut line_r = vec![0.0; dr];
            let mut pos_l = 0usize;
            let mut pos_r = 0usize;
            let mut damp_l = 0.0;
            let mut damp_r = 0.0;
            let sign = if k % 2 == 0 { 1.0 } else { -1.0 };
            for i in 0..n {
                let in_l = self.left[i] * 0.75 + self.right[i] * 0.25;
                let in_r = self.right[i] * 0.75 + self.left[i] * 0.25;

                let delayed_l = line_l[pos_l];
                damp_l += alpha * (delayed_l - damp_l);
                line_l[pos_l] = in_l + damp_l * fb;
                pos_l = (pos_l + 1) % dl;

                let delayed_r = line_r[pos_r];
                damp_r += alpha * (delayed_r - damp_r);
                line_r[pos_r] = in_r + damp_r * fb;
                pos_r = (pos_r + 1) % dr;

                wet_l[i] += delayed_l * 0.25 * sign;
                wet_r[i] += delayed_r * 0.25 * sign;
            }
        }

        let mut lp_l = Biquad::lowpass(cutoff_hz, 0.707);
        let mut lp_r = Biquad::lowpass(cutoff_hz, 0.707);
        for i in 0..n {
            self.left[i] += lp_l.process(wet_l[i]) * mix;
            self.right[i] += lp_r.process(wet_r[i]) * mix;
        }
    }

    /// Removes DC offset, fades the tail cleanly, matches perceived RMS loudness under a peak
    /// ceiling with gentle soft-clipping, pads with silent guard bands, and encodes 48 kHz WAV.
    fn finalize(mut self, target_rms: f64, max_peak: f64, fade_ms: f64) -> Vec<u8> {
        let n = self.left.len();

        // 25 Hz highpass removes any residual DC offset before normalization.
        let mut dc_l = Biquad::highpass(25.0, 0.707);
        let mut dc_r = Biquad::highpass(25.0, 0.707);
        for i in 0..n {
            self.left[i] = dc_l.process(self.left[i]);
            self.right[i] = dc_r.process(self.right[i]);
        }

        // Smooth tail fade-out so the buffer always returns naturally to zero.
        let fade_len = ms_to_frames(fade_ms).min(n);
        for k in 0..fade_len {
            let w = 0.5 + 0.5 * (PI * k as f64 / fade_len as f64).cos();
            let idx = n - fade_len + k;
            self.left[idx] *= w;
            self.right[idx] *= w;
        }

        // Measure peak and active RMS (frames above -40 dB of peak) for balanced loudness.
        let peak = self
            .left
            .iter()
            .chain(self.right.iter())
            .fold(0.0_f64, |acc, &s| acc.max(s.abs()));
        let threshold = peak * 0.01;
        let mut sum_sq = 0.0;
        let mut active = 0usize;
        for (&l, &r) in self.left.iter().zip(self.right.iter()) {
            let energy = 0.5 * (l * l + r * r);
            if l.abs() >= threshold || r.abs() >= threshold {
                sum_sq += energy;
                active += 1;
            }
        }
        let rms = if active > 0 {
            (sum_sq / active as f64).sqrt()
        } else {
            0.0
        };

        let ceiling = max_peak.clamp(0.1, 0.94);
        let gain = if peak > 1e-9 && rms > 1e-9 {
            (target_rms / rms).min((ceiling * 1.35) / peak)
        } else {
            1.0
        };

        // Unity-gain soft limiter: linear for quiet/mid levels, smooth saturation near ceiling.
        let soft_limit = |x: f64| -> i16 {
            let sat = ((x * gain) / ceiling).tanh() * ceiling;
            (sat.clamp(-0.98, 0.98) * f64::from(i16::MAX)).round() as i16
        };

        let lead = ms_to_frames(LEAD_SILENCE_MS as f64);
        let tail = ms_to_frames(TAIL_SILENCE_MS as f64);
        let total_frames = lead + n + tail;
        let mut interleaved = Vec::with_capacity(total_frames * usize::from(CHANNELS));
        interleaved.resize(lead * usize::from(CHANNELS), 0);
        for i in 0..n {
            interleaved.push(soft_limit(self.left[i]));
            interleaved.push(soft_limit(self.right[i]));
        }
        interleaved.resize(total_frames * usize::from(CHANNELS), 0);
        wav(CHANNELS, RATE, &interleaved)
    }
}

/// Smooth raised-cosine attack + exponential decay envelope (zero instantaneous step clicks).
fn ad_env(t: f64, attack: f64, decay: f64) -> f64 {
    if t <= 0.0 {
        return 0.0;
    }
    let atk = if attack > 0.0 && t < attack {
        0.5 - 0.5 * (PI * t / attack).cos()
    } else {
        1.0
    };
    atk * (-(t - attack).max(0.0) / decay).exp()
}

/// Equal-power stereo panning for `pan` in `-1.0..=1.0`.
fn pan_gains(pan: f64) -> (f64, f64) {
    let angle = (pan.clamp(-1.0, 1.0) + 1.0) * (PI * 0.25);
    (angle.cos(), angle.sin())
}

fn ms_to_frames(ms: f64) -> usize {
    ((ms * 0.001 * RATE_F).round() as usize).max(1)
}

/// Deterministic xorshift32 PRNG for repeatable, artefact-free stereo noise transients.
struct Rng(u32);

impl Rng {
    fn new(seed: u32) -> Self {
        Self(seed.max(1))
    }

    fn next_bipolar(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        f64::from(x) / f64::from(u32::MAX) * 2.0 - 1.0
    }
}

/// Standard RBJ Audio EQ Cookbook biquad filter in Direct Form II Transposed.
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn lowpass(freq_hz: f64, q: f64) -> Self {
        let (cos_w0, alpha) = Self::omega(freq_hz, q);
        let a0 = 1.0 + alpha;
        Self::from_coeffs(
            (1.0 - cos_w0) * 0.5 / a0,
            (1.0 - cos_w0) / a0,
            (1.0 - cos_w0) * 0.5 / a0,
            -2.0 * cos_w0 / a0,
            (1.0 - alpha) / a0,
        )
    }

    fn highpass(freq_hz: f64, q: f64) -> Self {
        let (cos_w0, alpha) = Self::omega(freq_hz, q);
        let a0 = 1.0 + alpha;
        Self::from_coeffs(
            (1.0 + cos_w0) * 0.5 / a0,
            -(1.0 + cos_w0) / a0,
            (1.0 + cos_w0) * 0.5 / a0,
            -2.0 * cos_w0 / a0,
            (1.0 - alpha) / a0,
        )
    }

    /// Constant 0 dB peak gain bandpass filter.
    fn bandpass(freq_hz: f64, q: f64) -> Self {
        let (cos_w0, alpha) = Self::omega(freq_hz, q);
        let a0 = 1.0 + alpha;
        Self::from_coeffs(
            alpha / a0,
            0.0,
            -alpha / a0,
            -2.0 * cos_w0 / a0,
            (1.0 - alpha) / a0,
        )
    }

    fn omega(freq_hz: f64, q: f64) -> (f64, f64) {
        let f = freq_hz.clamp(20.0, RATE_F * 0.45);
        let w0 = 2.0 * PI * f / RATE_F;
        let alpha = w0.sin() / (2.0 * q.max(0.3));
        (w0.cos(), alpha)
    }

    fn from_coeffs(b0: f64, b1: f64, b2: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0,
            b1,
            b2,
            a1,
            a2,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

fn wav(channels: u16, rate: u32, samples: &[i16]) -> Vec<u8> {
    let block_align = channels * 2;
    let byte_rate = rate * u32::from(block_align);
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Pcm {
        channels: u16,
        rate: u32,
        samples: Vec<i16>,
    }

    fn parse_wav(bytes: &[u8]) -> Result<Pcm, String> {
        if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
            return Err("not a WAV file".to_owned());
        }
        let u16_at = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        let u32_at = |at: usize| {
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        if &bytes[12..16] != b"fmt " || &bytes[36..40] != b"data" {
            return Err("unexpected WAV chunk layout".to_owned());
        }
        let tag = u16_at(20);
        let channels = u16_at(22);
        let rate = u32_at(24);
        let bits = u16_at(34);
        let data_len = u32_at(40) as usize;
        if tag != 1 || bits != 16 || channels == 0 || rate == 0 || bytes.len() != 44 + data_len {
            return Err("invalid PCM header".to_owned());
        }
        let samples = bytes[44..]
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        Ok(Pcm {
            channels,
            rate,
            samples,
        })
    }

    #[test]
    fn names_round_trip_and_unknown_values_turn_the_sound_off() {
        for sound in CaptureSound::ALL {
            assert_eq!(sound.as_str().parse::<CaptureSound>(), Ok(sound));
        }
        let parsed: CaptureSound = serde_json::from_str("\"bogus\"").unwrap();
        assert_eq!(parsed, CaptureSound::Off);
        assert_eq!(
            serde_json::to_string(&CaptureSound::Chime).unwrap(),
            "\"chime\""
        );
    }

    #[test]
    fn legacy_names_migrate_to_valid_presets() {
        for legacy in ["click", "click-high", "tick", "ding"] {
            let migrated = CaptureSound::migrate_legacy(legacy).expect(legacy);
            assert!(migrated.parse::<CaptureSound>().is_ok(), "{legacy} -> {migrated}");
        }
        assert!(CaptureSound::migrate_legacy("shutter").is_none());
        assert!(CaptureSound::migrate_legacy("bogus").is_none());
    }

    #[test]
    fn every_preset_builds_clean_balanced_stereo_wav() {
        for sound in CaptureSound::ALL
            .into_iter()
            .filter(|s| *s != CaptureSound::Off)
        {
            let pcm = parse_wav(&build(sound)).unwrap_or_else(|e| panic!("{sound:?}: {e}"));
            assert_eq!((pcm.channels, pcm.rate), (CHANNELS, RATE), "{sound:?}");

            let frames = pcm.samples.len() / usize::from(CHANNELS);
            assert!(frames > RATE as usize / 20, "{sound:?} too short");
            assert!(frames < RATE as usize * 5 / 4, "{sound:?} too long");

            // Guard silence at start and end prevents driver clicks and tail cutoff.
            let lead_check = ms_to_frames(8.0) * usize::from(CHANNELS);
            let tail_check = ms_to_frames(100.0) * usize::from(CHANNELS);
            assert!(
                pcm.samples[..lead_check].iter().all(|&s| s == 0),
                "{sound:?} lacks leading silence"
            );
            assert!(
                pcm.samples[pcm.samples.len() - tail_check..]
                    .iter()
                    .all(|&s| s == 0),
                "{sound:?} lacks trailing silence"
            );

            // Audible peak without hard clipping.
            let peak = pcm
                .samples
                .iter()
                .map(|s| s.unsigned_abs())
                .max()
                .unwrap_or(0);
            assert!(peak > 5_000, "{sound:?} is too quiet (peak {peak})");
            assert!(peak < 32_500, "{sound:?} clips (peak {peak})");

            // Negligible DC offset.
            let mean = pcm.samples.iter().map(|&s| f64::from(s)).sum::<f64>()
                / pcm.samples.len() as f64;
            assert!(mean.abs() < 60.0, "{sound:?} has DC offset {mean:.1}");

            // Stereo channels are non-identical (genuine stereo width).
            let stereo_diff = pcm
                .samples
                .chunks_exact(2)
                .any(|frame| (i32::from(frame[0]) - i32::from(frame[1])).abs() > 20);
            assert!(stereo_diff, "{sound:?} collapsed to mono");
        }
    }

    #[test]
    #[ignore = "plays every preset through the speakers"]
    fn windows_accepts_and_plays_every_preset() {
        for sound in CaptureSound::ALL
            .into_iter()
            .filter(|s| *s != CaptureSound::Off)
        {
            let wav = clip(sound);
            // SAFETY: synchronous playback of a 'static WAV image.
            let played = unsafe {
                PlaySoundW(
                    PCWSTR(wav.as_ptr().cast()),
                    HMODULE::default(),
                    SND_MEMORY | SND_NODEFAULT,
                )
            };
            assert!(played.as_bool(), "{sound:?}");
            std::thread::sleep(std::time::Duration::from_millis(450));
        }
    }
}
