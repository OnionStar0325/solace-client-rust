//! Message template rendering, shared by GUI send and CLI send.
//!
//! Supported placeholders:
//! * `${1}`, `${2}`, ... – positional inputs (CLI arguments)
//! * `${<TimeKeyVariable>}` – current time as `yyyyMMddHHmmssfffffff`
//! * `$[a,b,c]` – one random value from the digit list (picked per occurrence)

use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context as _, Result};
use chrono::{DateTime, Local, Timelike};
use rand::seq::SliceRandom;
use rand::Rng;
use regex::Regex;
use serde::Deserialize;

// Compiled once (the .NET client rebuilt the regex and `Random` per message).
static RANDOM_PICK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\[((?:,|[0-9])+)\]").unwrap());

pub struct RenderContext<'a> {
    pub inputs: &'a [String],
    pub time_key_variable: Option<&'a str>,
    pub now: DateTime<Local>,
}

impl<'a> RenderContext<'a> {
    pub fn new(inputs: &'a [String], time_key_variable: Option<&'a str>) -> Self {
        Self { inputs, time_key_variable, now: Local::now() }
    }
}

/// `yyyyMMddHHmmssfffffff` (7 fractional digits = 100 ns ticks, like .NET).
pub fn time_key(now: &DateTime<Local>) -> String {
    format!("{}{:07}", now.format("%Y%m%d%H%M%S"), now.nanosecond() % 1_000_000_000 / 100)
}

pub fn render<R: Rng + ?Sized>(template: &str, ctx: &RenderContext<'_>, rng: &mut R) -> String {
    let mut out = template.to_owned();
    for (i, input) in ctx.inputs.iter().enumerate() {
        let key = format!("${{{}}}", i + 1);
        if out.contains(&key) {
            out = out.replace(&key, input);
        }
    }
    if let Some(var) = ctx.time_key_variable.filter(|v| !v.is_empty()) {
        let key = format!("${{{var}}}");
        if out.contains(&key) {
            out = out.replace(&key, &time_key(&ctx.now));
        }
    }
    if out.contains("$[") {
        out = RANDOM_PICK
            .replace_all(&out, |caps: &regex::Captures<'_>| {
                let values: Vec<&str> = caps[1].split(',').filter(|v| !v.is_empty()).collect();
                values.choose(rng).copied().unwrap_or("").to_owned()
            })
            .into_owned();
    }
    out
}

/// CLI template file: `{ "Message": [ "...", "..." ] }`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TemplateFile {
    pub message: Vec<String>,
}

impl TemplateFile {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .with_context(|| format!("cannot parse {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn renders_all_placeholder_kinds() {
        let inputs = vec!["A".to_string(), "B".to_string()];
        let now = Local.with_ymd_and_hms(2024, 1, 2, 3, 4, 5).unwrap();
        let ctx = RenderContext { inputs: &inputs, time_key_variable: Some("TimeKey"), now };
        let mut rng = rand::thread_rng();
        let out = render("${1}-${2}-${TimeKey}-$[7,7]-${3}", &ctx, &mut rng);
        assert_eq!(out, "A-B-202401020304050000000-7-${3}");
    }

    #[test]
    fn time_key_has_21_digits() {
        assert_eq!(time_key(&Local::now()).len(), 21);
    }
}
