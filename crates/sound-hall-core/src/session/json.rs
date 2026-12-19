//! Small, write-only JSON helpers for native and Wasm clients.
use std::fmt::Write;

/// Escape one JSON string, including the surrounding quotes.
pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\x00'..='\x1f' => write!(out, "\\u{:04x}", c as u32).unwrap(),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn preset_json(p: &crate::PresetMetadata) -> String {
    format!(
        r#"{{"bank":{},"program":{},"name":{},"name_ja":{},"engine":{},"pitch_range":[{},{}]}}"#,
        p.bank,
        p.program,
        quote(p.name_en),
        quote(p.name_ja),
        quote(p.patch.engine_name()),
        p.pitch_range.0,
        p.pitch_range.1
    )
}

pub fn patch_json(p: &crate::PresetMetadata) -> String {
    let mut out = preset_json(p);
    out.pop();
    out.push_str(",\"parameters\":{");
    for (i, param) in crate::synth::design::parameters(p).iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let choices = param
            .choices
            .iter()
            .map(|s| quote(s))
            .collect::<Vec<_>>()
            .join(",");
        write!(
            out,
            r#"{}:{{"value":{},"min":{},"max":{},"discrete":{},"choices":[{}]}}"#,
            quote(&param.key),
            param.value,
            param.min,
            param.max,
            param.discrete,
            choices
        )
        .unwrap();
    }
    out.push_str("}}");
    out
}
