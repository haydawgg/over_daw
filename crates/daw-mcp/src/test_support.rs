use std::path::Path;

pub(crate) fn write_test_stereo_wav(path: &Path, sample_rate: u32, left: &[f32], right: &[f32]) {
    let frames = left.len().min(right.len());
    let data_bytes = (frames * 4) as u32; // stereo 16-bit PCM
    let riff_size = 36 + data_bytes;
    let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&riff_size.to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes()); // PCM fmt chunk size
    bytes.extend_from_slice(&1_u16.to_le_bytes()); // PCM format
    bytes.extend_from_slice(&2_u16.to_le_bytes()); // stereo
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    bytes.extend_from_slice(&4_u16.to_le_bytes()); // block align
    bytes.extend_from_slice(&16_u16.to_le_bytes()); // bits per sample
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..frames {
        let ls = (left[i].clamp(-1.0, 1.0) * 32767.0).round() as i16;
        let rs = (right[i].clamp(-1.0, 1.0) * 32767.0).round() as i16;
        bytes.extend_from_slice(&ls.to_le_bytes());
        bytes.extend_from_slice(&rs.to_le_bytes());
    }
    std::fs::write(path, bytes).unwrap();
}
