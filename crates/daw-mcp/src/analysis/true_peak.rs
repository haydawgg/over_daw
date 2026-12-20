//! Offline stereo reconstruction, measured on the decoded deliverable. A
//! 32-tap Kaiser-windowed sinc per phase (beta 9) avoids the short-FIR
//! under-read on sharp, already limited transients. No meter runs in the
//! realtime callback. One forward FFT serves both channels and every phase.
use daw_core::DecodedAudio;
use rustfft::{Fft, FftPlanner, num_complex::Complex32 as C};
use std::sync::{Arc, OnceLock};

const N: usize = 512;
const TAPS: usize = 32;
const ADVANCE: usize = N - (TAPS - 1);
fn i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1., 1.);
    for k in 1..=32 {
        term *= x * x / (4. * f64::from(k * k));
        sum += term;
        if term < 1e-16 * sum {
            break;
        }
    }
    sum
}
struct Kernel {
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    phases: [Vec<C>; 3],
    l1: f32,
}
impl Kernel {
    fn new() -> Self {
        let mut p = FftPlanner::<f32>::new();
        let forward = p.plan_fft_forward(N);
        let inverse = p.plan_fft_inverse(N);
        let mut l1 = 1.0_f32;
        let phases = std::array::from_fn(|i| {
            let phase = (i + 1) as f64 / 4.;
            let mut h = vec![C::default(); N];
            let mut sum = 0.;
            for (j, v) in h[..TAPS].iter_mut().enumerate() {
                let x = j as f64 - (TAPS / 2 - 1) as f64 - phase;
                let theta = std::f64::consts::PI * x;
                let w = i0(9. * (1. - (x / (TAPS / 2) as f64).powi(2)).max(0.).sqrt()) / i0(9.);
                v.re = (w * theta.sin() / theta) as f32;
                sum += v.re;
            }
            l1 = l1.max(h[..TAPS].iter().map(|v| v.re.abs() / sum).sum());
            for v in &mut h[..TAPS] {
                v.re /= sum * N as f32;
            }
            forward.process(&mut h);
            for v in &mut h {
                *v = v.conj();
            }
            h
        });
        Self {
            forward,
            inverse,
            phases,
            l1,
        }
    }
}
pub(super) fn stereo(audio: &DecodedAudio) -> Option<f32> {
    let l = audio.left_slice();
    let r = audio.right_slice();
    let n = l.len().min(r.len());
    if n == 0 || audio.sample_rate == 0 {
        return None;
    }
    let peak = l[..n]
        .iter()
        .chain(&r[..n])
        .try_fold(0.0_f32, |p, x| x.is_finite().then_some(p.max(x.abs())))?;
    if audio.sample_rate >= 176400 || peak == 0. {
        return Some(peak);
    }
    let factor = if audio.sample_rate >= 88200 { 2 } else { 4 };
    static BANK: OnceLock<Kernel> = OnceLock::new();
    let k = BANK.get_or_init(Kernel::new);
    let mut best = peak;
    let mut src = vec![C::default(); N];
    let mut dst = src.clone();
    let mut scratch = vec![
        C::default();
        k.forward
            .get_inplace_scratch_len()
            .max(k.inverse.get_inplace_scratch_len())
    ];
    // Conceptual stream: TAPS-1 leading/trailing zeros. Every correlation
    // window touching a finite source sample is included, even at EOF.
    for off in (0..n.saturating_add(TAPS - 1)).step_by(ADVANCE) {
        src.fill(C::default());
        let first = off.saturating_sub(TAPS - 1);
        let into = (TAPS - 1).saturating_sub(off);
        let len = n.saturating_sub(first).min(N - into);
        let mut local = 0.0_f32;
        for (b, (&x, &y)) in src[into..into + len]
            .iter_mut()
            .zip(l[first..first + len].iter().zip(&r[first..first + len]))
        {
            *b = C::new(x, y);
            local = local.max(x.abs()).max(y.abs());
        }
        if local * k.l1 <= best {
            continue;
        }
        k.forward.process_with_scratch(&mut src, &mut scratch);
        let count = ADVANCE.min(n + TAPS - 1 - off);
        for (i, h) in k.phases.iter().enumerate() {
            if factor == 2 && i != 1 {
                continue;
            }
            for ((to, &a), &b) in dst.iter_mut().zip(&src).zip(h) {
                *to = a * b;
            }
            k.inverse.process_with_scratch(&mut dst, &mut scratch);
            for x in &dst[..count] {
                best = best.max(x.re.abs()).max(x.im.abs());
            }
        }
    }
    Some(best)
}
