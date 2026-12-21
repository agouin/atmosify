//! One blocking HTTP client for store lookups (`ureq`, no async runtime: the D17 reasoning).
//! Requests carry the search text and a generic client name, nothing about you.

use std::sync::OnceLock;
use std::time::Duration;

pub const USER_AGENT: &str = "music-search/0.1";

pub fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_global(Some(Duration::from_secs(12)))
            .http_status_as_error(true)
            .build()
            .into()
    })
}

/// GET a small file (cover art), at most `limit` bytes.
pub fn get_bytes(url: &str, limit: u64) -> anyhow::Result<Vec<u8>> {
    let mut r = agent().get(url).call()?;
    Ok(r.body_mut().with_config().limit(limit).read_to_vec()?)
}

/// `a b&c` → `a%20b%26c` (RFC 3986 unreserved characters kept).
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `a%20b+c` → `a b c` (query-string decoding; `+` is a space).
pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                Ok(v) => {
                    out.push(v);
                    i += 2;
                }
                Err(_) => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = "Bad Computer & Ryan Coss — 4D?";
        assert_eq!(decode(&encode(s)), s);
        assert_eq!(decode("a+b%20c%2"), "a b c%2");
        assert_eq!(encode("riddle (vip)"), "riddle%20%28vip%29");
    }
}
