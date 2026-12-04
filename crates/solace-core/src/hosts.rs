//! Host list specifications (`HostName`, `SEMPHostName`).
//!
//! A specification is a list of entries separated by commas, semicolons or
//! white space. An entry is a host with optional scheme, port and path:
//! `tcp://broker:55555`, `http://10.0.0.5:8080`, `broker`.
//!
//! IPv4 entries may use octet patterns:
//! * `a-b`: every number from `a` to `b`;
//! * `a,b`: the listed numbers;
//! * combined, e.g. `1,5-7`.
//!
//! `tcp://127.0.0,1.1-3:55555` expands to
//! `127.0.0.1 127.0.0.2 127.0.0.3 127.0.1.1 127.0.1.2 127.0.1.3` (each with
//! scheme and port): the rightmost octet varies first, so the narrowest
//! range is used first and wider ranges later.
//!
//! A comma inside an IPv4 address belongs to an octet pattern when the
//! address is not complete yet (fewer than four octets) or when the next
//! fragment is a plain number; `10.0.0.1,10.0.0.2` stays two hosts.

use anyhow::{bail, ensure, Context as _, Result};

/// Expand `spec` into the host list, in use order. Fails on an invalid
/// octet pattern or when the result has more than `max` hosts.
pub fn expand(spec: &str, max: usize) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for entry in split_entries(spec) {
        for host in expand_entry(&entry).with_context(|| format!("invalid host `{entry}`"))? {
            if !out.contains(&host) {
                out.push(host);
            }
            ensure!(out.len() <= max, "`{spec}` maps to more than {max} hosts");
        }
    }
    Ok(out)
}

/// Entries of a specification; commas inside IPv4 octet patterns are kept.
pub fn split_entries(spec: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for chunk in spec.split([';', ' ', '\t', '\r', '\n']).filter(|c| !c.is_empty()) {
        for frag in chunk.split(',').filter(|f| !f.is_empty()) {
            if let Some(last) = out.last_mut() {
                if continues_pattern(last, frag) {
                    last.push(',');
                    last.push_str(frag);
                    continue;
                }
            }
            out.push(frag.to_string());
        }
    }
    out
}

/// `prev` + `,` + `frag` is still one IPv4 octet pattern.
fn continues_pattern(prev: &str, frag: &str) -> bool {
    let (_, host, rest) = parts(prev);
    if !rest.is_empty() || !host.ends_with(|c: char| c.is_ascii_digit()) || !is_pattern_text(host) {
        return false;
    }
    // The fragment up to its port / path must be octet text too.
    let head = frag.split([':', '/']).next().unwrap_or("");
    if head.is_empty() || !frag.starts_with(|c: char| c.is_ascii_digit()) || !is_pattern_text(head) {
        return false;
    }
    let dots = host.matches('.').count() + head.matches('.').count();
    // Incomplete address, or a list item of the last octet (`...1,2`).
    dots <= 3 && (host.matches('.').count() < 3 || !head.contains('.'))
}

fn is_pattern_text(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '-'))
}

/// (scheme incl. `://`, host, rest = `:port/path`).
fn parts(entry: &str) -> (&str, &str, &str) {
    let (scheme, after) = match entry.find("://") {
        Some(i) => entry.split_at(i + 3),
        None => ("", entry),
    };
    let end = after.find([':', '/']).unwrap_or(after.len());
    (scheme, &after[..end], &after[end..])
}

fn expand_entry(entry: &str) -> Result<Vec<String>> {
    let (scheme, host, rest) = parts(entry);
    ensure!(!host.is_empty(), "empty host");
    let octets: Vec<&str> = host.split('.').collect();
    let is_pattern = octets.len() == 4 && octets.iter().all(|o| !o.is_empty() && is_pattern_text(o));
    if !is_pattern {
        ensure!(!host.contains(','), "`,` is only allowed in IPv4 octets");
        return Ok(vec![entry.to_string()]);
    }
    let values: Vec<Vec<u8>> = octets.iter().map(|o| octet_values(o)).collect::<Result<_>>()?;
    let mut hosts = vec![String::new()];
    for (i, vals) in values.iter().enumerate() {
        hosts = hosts
            .iter()
            .flat_map(|prefix| vals.iter().map(move |v| if i == 0 { v.to_string() } else { format!("{prefix}.{v}") }))
            .collect();
    }
    Ok(hosts.into_iter().map(|h| format!("{scheme}{h}{rest}")).collect())
}

/// Values of one octet: `5`, `1-3`, `1,5-7`.
fn octet_values(spec: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for item in spec.split(',') {
        let (from, to) = match item.split_once('-') {
            Some((a, b)) => (number(a)?, number(b)?),
            None => (number(item)?, number(item)?),
        };
        ensure!(from <= to, "range `{item}` goes backwards");
        for v in from..=to {
            if !out.contains(&v) {
                out.push(v);
            }
        }
    }
    Ok(out)
}

fn number(s: &str) -> Result<u8> {
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
        bail!("`{s}` is not an octet number");
    }
    s.parse::<u8>().map_err(|_| anyhow::anyhow!("octet `{s}` is out of range (0-255)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_the_documented_example_in_use_order() {
        assert_eq!(
            expand("127.0.0,1.1-3", 7).unwrap(),
            ["127.0.0.1", "127.0.0.2", "127.0.0.3", "127.0.1.1", "127.0.1.2", "127.0.1.3"]
        );
    }

    #[test]
    fn keeps_scheme_port_and_path() {
        assert_eq!(
            expand("tcp://10.0.0.1-2:55555, tcp://backup:55555", 7).unwrap(),
            ["tcp://10.0.0.1:55555", "tcp://10.0.0.2:55555", "tcp://backup:55555"]
        );
        assert_eq!(
            expand("http://10.0.1,2.5:8080/", 7).unwrap(),
            ["http://10.0.1.5:8080/", "http://10.0.2.5:8080/"]
        );
    }

    #[test]
    fn commas_between_full_addresses_separate_hosts() {
        assert_eq!(expand("10.0.0.1,10.0.0.2", 7).unwrap(), ["10.0.0.1", "10.0.0.2"]);
        assert_eq!(expand("10.0.0.1,3,5-6", 7).unwrap(), ["10.0.0.1", "10.0.0.3", "10.0.0.5", "10.0.0.6"]);
        assert_eq!(expand("tcp://a:55555,tcp://b:55555", 7).unwrap(), ["tcp://a:55555", "tcp://b:55555"]);
        assert_eq!(expand("tcp://a:1,10.0.0.1", 7).unwrap(), ["tcp://a:1", "10.0.0.1"]);
    }

    #[test]
    fn limits_and_errors() {
        // 2 x 4 = 8 hosts > 7.
        let e = expand("10.0.0,1.1-4", 7).unwrap_err().to_string();
        assert!(e.contains("more than 7"), "{e}");
        assert_eq!(expand("10.0.0,1.1-4", 8).unwrap().len(), 8);
        assert!(expand("10.0.0.3-1", 7).unwrap_err().chain().any(|c| c.to_string().contains("backwards")));
        assert!(expand("10.0.0.256", 7).unwrap_err().chain().any(|c| c.to_string().contains("0-255")));
        // Host names and duplicates.
        assert_eq!(expand("broker-1.example.com, broker-1.example.com", 7).unwrap(), ["broker-1.example.com"]);
        assert!(expand("", 7).unwrap().is_empty());
    }
}
