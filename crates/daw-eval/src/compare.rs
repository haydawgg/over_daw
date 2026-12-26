//! `compare`: what changed between two evals, case by case.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use serde_json::Value;

fn delta(a: Option<f64>, b: Option<f64>) -> String {
    match (a, b) {
        (Some(a), Some(b)) => {
            let d = b - a;
            if d.abs() < 0.05 {
                "±0".into()
            } else {
                format!("{d:+.1}")
            }
        }
        _ => "–".into(),
    }
}

fn num(v: Option<f64>) -> String {
    v.map_or("–".into(), |v| format!("{v:.1}"))
}

/// A Markdown comparison of summary `a` (before) and `b` (after).
#[must_use]
pub fn compare(a: &Value, b: &Value) -> String {
    let mut md = String::new();
    let name = |s: &Value| {
        format!(
            "{} ({}{})",
            s["label"].as_str().unwrap_or("?"),
            s["agent"]["model"]
                .as_str()
                .map(|m| format!("{m}, "))
                .unwrap_or_default(),
            s["commit"].as_str().unwrap_or("unknown commit")
        )
    };
    let _ = writeln!(md, "# Beat eval comparison\n");
    let _ = writeln!(md, "- A: {}\n- B: {}\n", name(a), name(b));
    let _ = writeln!(
        md,
        "**Overall: {} → {} ({})**\n",
        num(a["overall"].as_f64()),
        num(b["overall"].as_f64()),
        delta(a["overall"].as_f64(), b["overall"].as_f64())
    );
    if a["runs_per_case"].as_u64().unwrap_or(1) < 3 || b["runs_per_case"].as_u64().unwrap_or(1) < 3
    {
        let _ = writeln!(
            md,
            "_Fewer than 3 runs per case: differences of a few points are likely noise._\n"
        );
    }
    let _ = writeln!(
        md,
        "| Case | A | B | Δ | Craft Δ | Brief Δ | Mix Δ | Process Δ |"
    );
    let _ = writeln!(md, "|---|---:|---:|---:|---:|---:|---:|---:|");
    let ids: BTreeSet<&String> = a["cases"]
        .as_object()
        .into_iter()
        .chain(b["cases"].as_object())
        .flat_map(|m| m.keys())
        .collect();
    for id in ids {
        let (ca, cb) = (&a["cases"][id], &b["cases"][id]);
        let cat = |k: &str| delta(ca["categories"][k].as_f64(), cb["categories"][k].as_f64());
        let _ = writeln!(
            md,
            "| {id} | {} | {} | {} | {} | {} | {} | {} |",
            num(ca["mean"].as_f64()),
            num(cb["mean"].as_f64()),
            delta(ca["mean"].as_f64(), cb["mean"].as_f64()),
            cat("craft"),
            cat("brief"),
            cat("mix"),
            cat("process"),
        );
    }
    let share = |s: &Value, code: &str| {
        let runs = s["scored_runs"]
            .as_u64()
            .filter(|&n| n > 0)
            .unwrap_or_else(|| s["results"].as_array().map_or(0, Vec::len) as u64)
            .max(1) as f64;
        s["warning_runs"][code].as_f64().unwrap_or(0.) / runs * 100.
    };
    let codes: BTreeSet<&String> = a["warning_runs"]
        .as_object()
        .into_iter()
        .chain(b["warning_runs"].as_object())
        .flat_map(|m| m.keys())
        .collect();
    if !codes.is_empty() {
        let _ = writeln!(md, "\n| beat_report warning | A runs | B runs | Δ |");
        let _ = writeln!(md, "|---|---:|---:|---:|");
        let mut rows: Vec<(&String, f64, f64)> = codes
            .into_iter()
            .map(|c| (c, share(a, c), share(b, c)))
            .collect();
        rows.sort_by(|x, y| {
            (y.2 - y.1)
                .abs()
                .total_cmp(&(x.2 - x.1).abs())
                .then(x.0.cmp(y.0))
        });
        for (code, pa, pb) in rows {
            let _ = writeln!(md, "| `{code}` | {pa:.0}% | {pb:.0}% | {:+.0} |", pb - pa);
        }
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn comparison_shows_case_and_warning_deltas() {
        let a = json!({"label":"before","commit":"aaa","runs_per_case":1,"overall":50.0,
            "cases":{"trap":{"mean":40.0,"categories":{"craft":30.0,"brief":50.0}}},
            "warning_runs":{"flat_velocity":1},"results":[{}]});
        let b = json!({"label":"after","commit":"bbb","agent":{"model":"m"},"runs_per_case":3,"overall":62.5,
            "cases":{"trap":{"mean":55.0,"categories":{"craft":70.0,"brief":50.0}},"house":{"mean":70.0}},
            "warning_runs":{"missing_fill":2},"results":[{},{},{}]});
        let md = compare(&a, &b);
        assert!(md.contains("**Overall: 50.0 → 62.5 (+12.5)**"), "{md}");
        assert!(
            md.contains("| trap | 40.0 | 55.0 | +15.0 | +40.0 | ±0 | – | – |"),
            "{md}"
        );
        assert!(md.contains("| house | – | 70.0 | – |"), "{md}");
        assert!(
            md.contains("| `flat_velocity` | 100% | 0% | -100 |"),
            "{md}"
        );
        assert!(md.contains("| `missing_fill` | 0% | 67% | +67 |"), "{md}");
        assert!(md.contains("likely noise"));
    }

    #[test]
    fn warning_share_uses_scored_runs_denominator() {
        let a = json!({"label":"a","commit":"1","runs_per_case":2,"overall":50.0,
            "scored_runs":2,"cases":{},"warning_runs":{"flat_velocity":1},"results":[{},{},{},{}]});
        let b = json!({"label":"b","commit":"2","runs_per_case":2,"overall":50.0,
            "scored_runs":1,"cases":{},"warning_runs":{"flat_velocity":1},"results":[{},{},{},{}]});
        let md = compare(&a, &b);
        assert!(
            md.contains("| `flat_velocity` | 50% | 100% | +50 |"),
            "{md}"
        );
    }
}
