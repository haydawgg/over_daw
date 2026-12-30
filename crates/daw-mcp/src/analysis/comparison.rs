//! Differences are signed after minus before. Monitor attenuation does not
//! change source headroom, crest factor or relative spectral distributions.
use super::*;

pub fn delta(a: &Value, b: &Value, gains: [f64; 2]) -> Value {
    let difference = |key: &str| Some(b[key].as_f64()? - a[key].as_f64()?);
    let mut bands = Map::new();
    if let Some(values) = a["spectral_balance"].as_object() {
        for (key, value) in values {
            if let (Some(x), Some(y)) = (value.as_f64(), b["spectral_balance"][key].as_f64()) {
                bands.insert(key.clone(), json!(round1((y - x) as f32)));
            }
        }
    }
    let excess = |v: &Value| v["true_peak_dbtp"].as_f64().map(|x| x.max(0.));
    let over = excess(a).zip(excess(b)).map(|(x, y)| {
        if y < x {
            "improved"
        } else if y > x {
            "regressed"
        } else {
            "unchanged"
        }
    });
    json!({"order":"after minus before","spectral_percentage_points":bands,"integrated_lufs":difference("integrated_lufs"),
        "matched_rms_db":difference("rms_dbfs").map(|d|d+gains[1]-gains[0]),
        "source_true_peak_db":difference("true_peak_dbtp"),"over_zero_dbtp":over,
        "crest_db":difference("crest_factor_db"),"mono_loss_db":difference("mono_loss_db"),"stereo_correlation":difference("stereo_correlation"),
        "short_term_max_lufs":difference("short_term_max_lufs"),"momentary_max_lufs":difference("momentary_max_lufs"),
        "limits":"Only overs above 0 dBTP have a directional engineering verdict. Other changes depend on intent. Null indicates unavailable measurements."})
}

/// Descriptive audio features only. Never return onset sequences from external material.
pub fn texture(a: &DecodedAudio) -> Value {
    let peaks = daw_engine::audio_edit::detect_transients(a, 0.55);
    let mut gaps = peaks
        .windows(2)
        .map(|w| (w[1] - w[0]) as f64 * 1000. / a.sample_rate as f64)
        .collect::<Vec<_>>();
    gaps.sort_by(f64::total_cmp);
    let size = a.frame_count().div_ceil(8).max(1);
    let envelope: Vec<_> = a
        .left_slice()
        .chunks(size)
        .zip(a.right_slice().chunks(size))
        .map(|(l, r)| {
            let v = l
                .iter()
                .zip(r)
                .map(|(&x, &y)| f64::from(x).powi(2) + f64::from(y).powi(2))
                .sum::<f64>()
                / (2. * l.len() as f64);
            round1(10. * v.max(1e-12).log10() as f32)
        })
        .collect();
    json!({"transients_per_second":peaks.len() as f64/a.duration_secs().max(1e-6),"median_gap_ms":gaps.get(gaps.len()/2),
        "energy_dbfs":envelope,"limits":"Flux peaks can include voice and pitched instruments. Gap and density are rhythm proxies. Eight equal time slices measure energy only."})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matched_delta_separates_source_peak_from_monitor_level() {
        let a = json!({"true_peak_dbtp":2.,"rms_dbfs":-12.,"spectral_balance":{"bass":30}});
        let b = json!({"true_peak_dbtp":-1.,"rms_dbfs":-15.,"spectral_balance":{"bass":20}});
        let v = delta(&a, &b, [-3., 0.]);
        assert_eq!(v["matched_rms_db"], 0.);
        assert_eq!(v["over_zero_dbtp"], "improved");
        assert_eq!(v["spectral_percentage_points"]["bass"], -10.);
        assert!(v["mono_loss_db"].is_null());
    }
}
