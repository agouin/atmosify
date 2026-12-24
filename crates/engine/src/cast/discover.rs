//! Finding Google Cast devices: mDNS `_googlecast._tcp` through the system's Avahi daemon
//! (`avahi-browse`, a subprocess like ffmpeg and the AWS CLI, D3/D17). Avahi already answers
//! mDNS on every interface, so there is no second responder to fight over port 5353.

use std::io::Read;
use std::net::IpAddr;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// A Cast receiver on the network.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Destination {
    /// The device's Cast id (TXT `id`): stable across address changes.
    pub id: String,
    /// The name it was given in Google Home (TXT `fn`), e.g. `77" OLED`.
    pub name: String,
    /// Model (TXT `md`), e.g. `S90HD`.
    pub model: String,
    pub host: IpAddr,
    pub port: u16,
}

impl Destination {
    pub fn describe(&self) -> String {
        format!("{} ({}) at {}:{}", self.name, self.model, self.host, self.port)
    }
}

/// Undo Avahi's label escaping: `\DDD` (decimal byte) and `\X`.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(u8::is_ascii_digit) {
            let v = (b[i + 1] - b'0') as u32 * 100 + (b[i + 2] - b'0') as u32 * 10 + (b[i + 3] - b'0') as u32;
            out.push(v.min(255) as u8);
            i += 4;
        } else if b[i] == b'\\' && i + 1 < b.len() {
            out.push(b[i + 1]);
            i += 2;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The TXT field of a parsable line: `"k=v" "k2=v2"`, with `\"` and `\\` escapes inside.
fn txt_records(s: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut rec = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    if let Some(n) = chars.next() {
                        rec.push(n);
                    }
                }
                '"' => break,
                c => rec.push(c),
            }
        }
        if let Some((k, v)) = rec.split_once('=') {
            out.push((k.to_ascii_lowercase(), v.to_string()));
        }
    }
    out
}

/// Parse `avahi-browse -rpt` output: one `Destination` per Cast id, IPv4 preferred.
pub fn parse_avahi(text: &str) -> Vec<Destination> {
    let mut found: Vec<Destination> = vec![];
    for line in text.lines() {
        // =;iface;proto;name;type;domain;host;address;port;txt
        let f: Vec<&str> = line.splitn(10, ';').collect();
        if f.len() < 10 || f[0] != "=" || f[4] != "_googlecast._tcp" {
            continue;
        }
        let Ok(host) = f[7].parse::<IpAddr>() else { continue };
        if let IpAddr::V6(v6) = host
            && (v6.segments()[0] & 0xffc0) == 0xfe80
        {
            continue; // link-local needs a scope id: skip, the IPv4 record will do
        }
        let Ok(port) = f[8].parse::<u16>() else { continue };
        let txt = txt_records(f[9]);
        let get = |k: &str| txt.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone());
        let id = get("id").unwrap_or_else(|| unescape(f[3]));
        let d = Destination { name: get("fn").unwrap_or_else(|| unescape(f[3])), model: get("md").unwrap_or_default(), id, host, port };
        match found.iter_mut().find(|x| x.id == d.id) {
            Some(x) if x.host.is_ipv6() && d.host.is_ipv4() => *x = d,
            Some(_) => {}
            None => found.push(d),
        }
    }
    found.sort_by_key(|d| d.name.to_lowercase());
    found
}

/// Browse for Cast devices (≈ 1–3 s: Avahi answers from its cache and resolves the rest).
pub fn discover(timeout: Duration) -> Result<Vec<Destination>> {
    // `--no-db-lookup` keeps the service type raw (`_googlecast._tcp`), as `parse_avahi` expects.
    // An Avahi built without gdbm has no type database and rejects the option: it needs none.
    let (st, out, err) = browse(&["--no-db-lookup"], timeout)?;
    let (st, out, err) = if rejects_no_db_lookup(st, &err) { browse(&[], timeout)? } else { (st, out, err) };
    if let Some(st) = st
        && !st.success()
    {
        bail!("avahi-browse failed ({st}): {} (is avahi-daemon running?)", err.trim());
    }
    Ok(parse_avahi(&out))
}

fn rejects_no_db_lookup(status: Option<ExitStatus>, stderr: &str) -> bool {
    status.is_some_and(|s| !s.success()) && stderr.contains("no-db-lookup")
}

/// One `avahi-browse` run: its exit status (`None`: killed at the timeout), stdout and stderr.
fn browse(extra: &[&str], timeout: Duration) -> Result<(Option<ExitStatus>, String, String)> {
    let mut child = Command::new("avahi-browse")
        .args(["--resolve", "--parsable", "--terminate"])
        .args(extra)
        .arg("_googlecast._tcp")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("`avahi-browse` not found: install avahi-tools (finds Cast devices over mDNS)")?;
    let mut stdout = child.stdout.take().context("avahi-browse stdout")?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let t0 = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if t0.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let text = reader.join().unwrap_or_default();
    let mut err = String::new();
    if status.is_some()
        && let Some(mut e) = child.stderr.take()
    {
        let _ = e.read_to_string(&mut err);
    }
    Ok((status, text, err))
}

/// Find a device by its Cast id, else by its name (case-insensitive).
pub fn find(id: &str, name: &str) -> Result<Destination> {
    let all = discover(Duration::from_secs(6))?;
    all.iter()
        .find(|d| d.id == id)
        .or_else(|| all.iter().find(|d| d.name.eq_ignore_ascii_case(name)))
        .cloned()
        .with_context(|| {
            let names: Vec<&str> = all.iter().map(|d| d.name.as_str()).collect();
            format!("cast device “{name}” not found on the network (found: {})", if names.is_empty() { "none".into() } else { names.join(", ") })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"+;eno2np1;IPv4;S90HD-60074a6a22906941fdeca39c38a8f1f0;_googlecast._tcp;local
=;eno2np1;IPv4;S90HD-60074a6a22906941fdeca39c38a8f1f0;_googlecast._tcp;local;60074a6a-2290-6941-fdec-a39c38a8f1f0.local;192.168.1.35;8009;"rm=6A6466A74C3F96CB" "md=S90HD" "fn=77\" OLED" "id=60074a6a22906941fdeca39c38a8f1f0"
=;eno2np1;IPv6;S90HD-60074a6a22906941fdeca39c38a8f1f0;_googlecast._tcp;local;60074a6a-2290-6941-fdec-a39c38a8f1f0.local;fe80::1;8009;"md=S90HD" "fn=77\" OLED" "id=60074a6a22906941fdeca39c38a8f1f0"
=;br0;IPv4;S90HD-60074a6a22906941fdeca39c38a8f1f0;_googlecast._tcp;local;60074a6a-2290-6941-fdec-a39c38a8f1f0.local;192.168.1.35;8009;"md=S90HD" "fn=77\" OLED" "id=60074a6a22906941fdeca39c38a8f1f0"
=;eno2np1;IPv4;V435-G0-d87f;_googlecast._tcp;local;d87f.local;192.168.1.121;8009;"rs=" "fn=Gym" "md=V435-G0" "id=d87f9ecf"
=;eno2np1;IPv4;RX-V6A\032BD3B32;_raop._tcp;local;RX-V6A-BD3B32.local;192.168.1.160;7000;"am=RX-V6A"
"#;

    #[test]
    fn parses_avahi() {
        let d = parse_avahi(SAMPLE);
        assert_eq!(d.len(), 2, "{d:?}");
        assert_eq!(d[0].name, "77\" OLED");
        assert_eq!(d[0].model, "S90HD");
        assert_eq!(d[0].host, "192.168.1.35".parse::<IpAddr>().unwrap());
        assert_eq!(d[0].port, 8009);
        assert_eq!(d[1].name, "Gym");
    }

    #[test]
    fn retries_only_when_the_option_is_rejected() {
        use std::os::unix::process::ExitStatusExt;
        let (ok, failed) = (ExitStatus::from_raw(0), ExitStatus::from_raw(1 << 8));
        assert!(rejects_no_db_lookup(Some(failed), "avahi-browse: unrecognized option '--no-db-lookup'\n"));
        assert!(!rejects_no_db_lookup(Some(failed), "Failed to create client object: Daemon not running\n"));
        assert!(!rejects_no_db_lookup(Some(ok), ""));
        assert!(!rejects_no_db_lookup(None, ""));
    }

    #[test]
    fn unescapes_labels() {
        assert_eq!(unescape(r"RX-V6A\032BD3B32"), "RX-V6A BD3B32");
        assert_eq!(unescape(r"77\034\032OLED"), "77\" OLED");
        assert_eq!(unescape(r"a\.b"), "a.b");
    }
}
