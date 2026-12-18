//! Values in their units for child-only plug-ins' generic controls.
//!
//! LV2 describes a control's unit with a printf-style template
//! (`units:render`, such as `"%f dB"`), and names the common units in its
//! units extension. The helper sends the template; the DAW renders values
//! with it, so the text follows every edit without a round trip.

/// The LV2 units extension's namespace.
pub(crate) const LV2_UNITS: &str = "http://lv2plug.in/ns/extensions/units#";

/// Render templates of the units the LV2 units extension defines, by the
/// name after its namespace (as `units.ttl` gives them).
const LV2_PREDEFINED_UNITS: &[(&str, &str)] = &[
    ("bar", "%f bars"),
    ("beat", "%f beats"),
    ("bpm", "%f BPM"),
    ("cent", "%f ct"),
    ("cm", "%f cm"),
    ("coef", "* %f"),
    ("db", "%f dB"),
    ("degree", "%f deg"),
    ("frame", "%f frames"),
    ("hz", "%f Hz"),
    ("inch", "%f in"),
    ("khz", "%f kHz"),
    ("km", "%f km"),
    ("m", "%f m"),
    ("mhz", "%f MHz"),
    ("midiNote", "MIDI note %d"),
    ("mile", "%f mi"),
    ("min", "%f min"),
    ("mm", "%f mm"),
    ("ms", "%f ms"),
    ("oct", "%f oct"),
    ("pc", "%f%%"),
    ("s", "%f s"),
    ("semitone12TET", "%f semi"),
];

/// The render template of a unit the LV2 units extension defines.
#[cfg_attr(not(lv2_host), allow(dead_code))]
pub(crate) fn lv2_predefined_unit(uri: &str) -> Option<&'static str> {
    let name = uri.strip_prefix(LV2_UNITS)?;
    LV2_PREDEFINED_UNITS
        .iter()
        .find(|(unit, _)| *unit == name)
        .map(|(_, render)| *render)
}

/// A template from a unit symbol alone (`units:symbol "dB"`).
#[cfg_attr(not(lv2_host), allow(dead_code))]
pub(crate) fn template_from_symbol(symbol: &str) -> String {
    format!("%f {}", symbol.trim().replace('%', "%%"))
}

/// A number with no more decimals than it needs: two from 1 up, three
/// below, trailing zeros dropped.
fn short_number(value: f64) -> String {
    let decimals = if value.abs() >= 1.0 { 2 } else { 3 };
    let text = format!("{value:.decimals$}");
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        &text
    };
    if text == "-0" {
        "0".to_owned()
    } else {
        text.to_owned()
    }
}

/// `value` rendered with a printf-style `template`: the first conversion
/// (`%f`, `%.2f`, `%g`, `%e`, `%d`, `%i`) takes the value and `%%` is a
/// percent sign. A bare `%f` or `%g` uses as few decimals as the value
/// needs, where C would print six. `stepped` values print as whole
/// numbers. `None` for an empty template.
pub(crate) fn render_unit(template: &str, value: f64, stepped: bool) -> Option<String> {
    let template = template.trim();
    if template.is_empty() {
        return None;
    }
    let number = |precision: Option<usize>, conversion: char| -> String {
        if stepped || matches!(conversion, 'd' | 'i' | 'u') {
            return format!("{}", value.round() as i64);
        }
        match (conversion, precision) {
            ('e' | 'E', Some(p)) => format!("{value:.p$e}"),
            ('e' | 'E', None) => format!("{value:e}"),
            (_, Some(p)) => format!("{value:.p$}"),
            (_, None) => short_number(value),
        }
    };
    let mut out = String::with_capacity(template.len() + 8);
    let mut used = false;
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'%') {
            chars.next();
            out.push('%');
            continue;
        }
        // Flags and width do not matter in a label; precision does.
        let mut plus = false;
        while let Some(&flag) = chars.peek() {
            if "-+ #0".contains(flag) {
                plus |= flag == '+';
                chars.next();
            } else {
                break;
            }
        }
        while chars.peek().is_some_and(char::is_ascii_digit) {
            chars.next();
        }
        let mut precision = None;
        if chars.peek() == Some(&'.') {
            chars.next();
            let mut digits = 0_usize;
            while let Some(digit) = chars.peek().and_then(|c| c.to_digit(10)) {
                digits = (digits * 10 + digit as usize).min(9);
                chars.next();
            }
            precision = Some(digits);
        }
        // Length modifiers such as `l` in `%lf`.
        while chars.peek().is_some_and(|c| matches!(c, 'l' | 'h' | 'L')) {
            chars.next();
        }
        match chars.next() {
            Some(conversion @ ('f' | 'F' | 'g' | 'G' | 'e' | 'E' | 'd' | 'i' | 'u')) if !used => {
                used = true;
                let text = number(precision, conversion);
                if plus && value >= 0.0 && !text.starts_with('-') {
                    out.push('+');
                }
                out.push_str(&text);
            }
            // A second conversion, or one with no value to give: dropped.
            Some(_) | None => {}
        }
    }
    if !used {
        // A template with no conversion is a bare unit name.
        return Some(format!("{} {}", number(None, 'f'), out.trim()));
    }
    Some(out.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_render_the_value_in_its_unit() {
        assert_eq!(render_unit("%f dB", -6.0, false).unwrap(), "-6 dB");
        assert_eq!(render_unit("%f dB", -6.021, false).unwrap(), "-6.02 dB");
        assert_eq!(render_unit("%f Hz", 1000.0, false).unwrap(), "1000 Hz");
        assert_eq!(render_unit("%f s", 0.125, false).unwrap(), "0.125 s");
        assert_eq!(render_unit("%.1f ms", 2.345, false).unwrap(), "2.3 ms");
        assert_eq!(render_unit("%f%%", 50.0, false).unwrap(), "50%");
        assert_eq!(
            render_unit("MIDI note %d", 60.4, false).unwrap(),
            "MIDI note 60"
        );
        assert_eq!(render_unit("* %f", 0.5, false).unwrap(), "* 0.5");
        assert_eq!(render_unit("%+.1f dB", 3.0, false).unwrap(), "+3.0 dB");
        assert_eq!(render_unit("%lf Hz", 440.0, false).unwrap(), "440 Hz");
        assert_eq!(render_unit("%f semi", 3.0, true).unwrap(), "3 semi");
        assert_eq!(render_unit("%f dB", -0.0001, false).unwrap(), "0 dB");
    }

    #[test]
    fn odd_templates_still_give_a_label() {
        assert!(render_unit("", 1.0, false).is_none());
        assert!(render_unit("   ", 1.0, false).is_none());
        assert_eq!(render_unit("dB", 1.5, false).unwrap(), "1.5 dB");
        assert_eq!(render_unit("%f to %f", 2.0, false).unwrap(), "2 to");
        assert_eq!(render_unit("%.99f x", 1.0, false).unwrap(), "1.000000000 x");
    }

    #[test]
    fn lv2_units_resolve_to_templates() {
        assert_eq!(
            lv2_predefined_unit(&format!("{LV2_UNITS}db")),
            Some("%f dB")
        );
        assert_eq!(lv2_predefined_unit(&format!("{LV2_UNITS}pc")), Some("%f%%"));
        assert_eq!(lv2_predefined_unit(&format!("{LV2_UNITS}nope")), None);
        assert_eq!(lv2_predefined_unit("urn:other#db"), None);
        assert_eq!(template_from_symbol(" % "), "%f %%");
    }
}
