//! Small shared FFT used by offline analysis (audio-to-MIDI) and the UI
//! spectrum analyzer.

/// Iterative radix-2 FFT magnitudes (bins `0..magnitudes.len()`, at most
/// `len/2`) of a real signal whose length is a power of two. Allocates its
/// scratch, so never call it on the audio thread. Bins past `len` are left
/// untouched.
///
/// # Panics
///
/// Panics if `input.len()` is not a power of two (including zero).
pub fn fft_magnitudes(input: &[f32], magnitudes: &mut [f32]) {
    let n = input.len();
    assert!(
        n.is_power_of_two(),
        "fft_magnitudes needs a power-of-two length, got {n}"
    );
    if n == 1 {
        // A one-point transform is the sample itself; the bit-reversal
        // shift below would overflow for zero index bits.
        if let Some(dc) = magnitudes.first_mut() {
            *dc = input[0].abs();
        }
        return;
    }
    let mut re: Vec<f32> = input.to_vec();
    let mut im = vec![0.0_f32; n];
    // Bit-reversal permutation.
    let bits = n.trailing_zeros();
    for i in 0..n {
        let reversed = (i as u32).reverse_bits() >> (32 - bits);
        let reversed = reversed as usize;
        if reversed > i {
            re.swap(i, reversed);
            im.swap(i, reversed);
        }
    }
    let mut len = 2_usize;
    while len <= n {
        let angle = -2.0 * std::f32::consts::PI / len as f32;
        let (wlen_re, wlen_im) = (angle.cos(), angle.sin());
        let mut i = 0;
        while i < n {
            let mut w_re = 1.0_f32;
            let mut w_im = 0.0_f32;
            for j in 0..len / 2 {
                let u_re = re[i + j];
                let u_im = im[i + j];
                let v_re = re[i + j + len / 2] * w_re - im[i + j + len / 2] * w_im;
                let v_im = re[i + j + len / 2] * w_im + im[i + j + len / 2] * w_re;
                re[i + j] = u_re + v_re;
                im[i + j] = u_im + v_im;
                re[i + j + len / 2] = u_re - v_re;
                im[i + j + len / 2] = u_im - v_im;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
            }
            i += len;
        }
        len *= 2;
    }
    for (bin, slot) in magnitudes.iter_mut().take(n).enumerate() {
        *slot = (re[bin] * re[bin] + im[bin] * im[bin]).sqrt();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_peaks_in_its_bin() {
        let n = 1024;
        let bin = 37;
        let input: Vec<f32> = (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * bin as f32 * i as f32 / n as f32).sin())
            .collect();
        let mut magnitudes = vec![0.0_f32; n / 2];
        fft_magnitudes(&input, &mut magnitudes);
        let peak = magnitudes
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        assert_eq!(peak, bin);
        assert!((magnitudes[bin] - n as f32 / 2.0).abs() < 1.0);
    }

    #[test]
    fn tiny_inputs_and_oversized_outputs_do_not_panic() {
        let mut one = [9.0_f32; 4];
        fft_magnitudes(&[-0.5], &mut one);
        assert_eq!(one, [0.5, 9.0, 9.0, 9.0]);

        let mut two = [9.0_f32; 4];
        fft_magnitudes(&[1.0, 1.0], &mut two);
        assert_eq!(two, [2.0, 0.0, 9.0, 9.0]);

        fft_magnitudes(&[1.0, 0.0, 0.0, 0.0], &mut []);
    }

    #[test]
    #[should_panic(expected = "power-of-two")]
    fn empty_input_is_rejected_with_a_message() {
        fft_magnitudes(&[], &mut [0.0]);
    }
}
