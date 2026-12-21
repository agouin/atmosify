//! A tiny HTTP server that lends files to cast devices: the device fetches the media itself.
//! Only files that are being cast are reachable, each under an unguessable token
//! (`/m/<32 hex>.<ext>`), and only while it is published. GET and HEAD with byte ranges (the
//! receivers seek and probe with ranges), CORS headers for web-based receivers, no directory
//! listing. One server per process, started on first use, on `ATMOSIFY_CAST_PORT` or a free
//! port (the Fedora Workstation firewall zone allows 1025–65535 by default).

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};

#[derive(Clone)]
struct Entry {
    path: PathBuf,
    mime: String,
}

pub struct MediaServer {
    port: u16,
    files: Arc<Mutex<HashMap<String, Entry>>>,
}

/// A file reachable by cast devices until this is dropped.
pub struct Published {
    token: String,
    ext: String,
    port: u16,
    files: Arc<Mutex<HashMap<String, Entry>>>,
}

impl Published {
    /// The URL a device at `peer` should fetch (served from the local address that routes to it).
    pub fn url_for(&self, peer: IpAddr) -> Result<String> {
        let ip = local_ip_for(peer)?;
        let host = match ip {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        };
        Ok(format!("http://{host}:{}/m/{}.{}", self.port, self.token, self.ext))
    }
}

impl Drop for Published {
    fn drop(&mut self) {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.token);
    }
}

/// The local address the kernel would use to reach `peer`: the right interface even with
/// several (bridges, Docker), with nothing sent.
pub fn local_ip_for(peer: IpAddr) -> Result<IpAddr> {
    let bind: SocketAddr = if peer.is_ipv4() { "0.0.0.0:0".parse()? } else { "[::]:0".parse()? };
    let s = UdpSocket::bind(bind)?;
    s.connect((peer, 9)).with_context(|| format!("no route to {peer}"))?;
    Ok(s.local_addr()?.ip())
}

/// 128 random bits, hex.
fn token() -> String {
    let mut b = [0u8; 16];
    if File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        let seed = format!("{:?}{}{:p}", std::time::SystemTime::now(), std::process::id(), &b);
        b.copy_from_slice(&blake3::hash(seed.as_bytes()).as_bytes()[..16]);
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The MIME type a cast receiver expects for a media file, by extension.
pub fn mime_for(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    Some(match ext.as_str() {
        "mp4" | "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "mka" | "mkv" => "audio/x-matroska",
        "ec3" | "eac3" => "audio/eac3",
        "ac3" => "audio/ac3",
        _ => return None,
    })
}

static SERVER: OnceLock<std::result::Result<MediaServer, String>> = OnceLock::new();

impl MediaServer {
    /// The process's server, started on first use.
    pub fn get() -> Result<&'static MediaServer> {
        SERVER.get_or_init(|| MediaServer::start().map_err(|e| format!("{e:#}"))).as_ref().map_err(|e| anyhow::anyhow!("{e}"))
    }

    fn start() -> Result<MediaServer> {
        let port: u16 = match std::env::var("ATMOSIFY_CAST_PORT") {
            Ok(p) => p.parse().with_context(|| format!("ATMOSIFY_CAST_PORT={p} is not a port"))?,
            Err(_) => 0,
        };
        let listener = TcpListener::bind(("0.0.0.0", port)).with_context(|| format!("starting the cast media server on port {port}"))?;
        let port = listener.local_addr()?.port();
        let files: Arc<Mutex<HashMap<String, Entry>>> = Arc::default();
        let f2 = files.clone();
        std::thread::Builder::new().name("atmosify-cast-http".into()).spawn(move || {
            for conn in listener.incoming().flatten() {
                let files = f2.clone();
                let _ = std::thread::Builder::new().name("atmosify-cast-conn".into()).spawn(move || {
                    if let Err(e) = handle(conn, &files) {
                        tracing::debug!("cast http: {e:#}");
                    }
                });
            }
        })?;
        tracing::info!("cast media server on port {port}");
        Ok(MediaServer { port, files })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Make `path` fetchable until the returned handle is dropped.
    pub fn publish(&self, path: &Path, mime: &str) -> Result<Published> {
        if !path.is_file() {
            bail!("{} is not a file", path.display());
        }
        let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_else(|| "bin".into());
        let token = token();
        self.files.lock().unwrap_or_else(|e| e.into_inner()).insert(token.clone(), Entry { path: path.to_path_buf(), mime: mime.into() });
        Ok(Published { token, ext, port: self.port, files: self.files.clone() })
    }
}

/// `bytes=a-b`, `bytes=a-`, `bytes=-n` against a file of `len` bytes → inclusive (start, end).
/// `None`: unsatisfiable. Multi-range requests are answered with the first range.
fn parse_range(h: &str, len: u64) -> Option<(u64, u64)> {
    let spec = h.trim().strip_prefix("bytes=")?.split(',').next()?.trim();
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    if len == 0 {
        return None;
    }
    if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 {
            return None;
        }
        return Some((len.saturating_sub(n), len - 1));
    }
    let start: u64 = a.parse().ok()?;
    if start >= len {
        return None;
    }
    let end = if b.is_empty() { len - 1 } else { b.parse::<u64>().ok()?.min(len - 1) };
    (end >= start).then_some((start, end))
}

const CORS: &str = "Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\n\
                    Access-Control-Allow-Headers: Range, Content-Type\r\n\
                    Access-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges\r\n";

fn simple(out: &mut TcpStream, status: &str) -> Result<()> {
    write!(out, "HTTP/1.1 {status}\r\n{CORS}Content-Length: 0\r\nConnection: close\r\n\r\n")?;
    Ok(())
}

fn handle(conn: TcpStream, files: &Mutex<HashMap<String, Entry>>) -> Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(10)))?;
    conn.set_write_timeout(Some(Duration::from_secs(60)))?;
    let mut out = conn.try_clone()?;
    let mut rd = BufReader::new(conn);
    let mut line = String::new();
    rd.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let mut range = None;
    let mut total = line.len();
    loop {
        let mut h = String::new();
        if rd.read_line(&mut h)? == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        total += h.len();
        if total > 16 * 1024 {
            return simple(&mut out, "431 Request Header Fields Too Large");
        }
        if let Some((k, v)) = h.split_once(':')
            && k.trim().eq_ignore_ascii_case("range")
        {
            range = Some(v.trim().to_string());
        }
    }
    if method == "OPTIONS" {
        return simple(&mut out, "204 No Content");
    }
    if method != "GET" && method != "HEAD" {
        return simple(&mut out, "405 Method Not Allowed");
    }
    let path = target.split('?').next().unwrap_or("");
    let tok = path.strip_prefix("/m/").and_then(|r| r.split('.').next()).unwrap_or("");
    let entry = files.lock().unwrap_or_else(|e| e.into_inner()).get(tok).cloned();
    let Some(entry) = entry.filter(|_| tok.len() == 32) else {
        return simple(&mut out, "404 Not Found");
    };
    let mut f = File::open(&entry.path)?;
    let len = f.metadata()?.len();
    let (status, start, end) = match range.as_deref() {
        Some(r) => match parse_range(r, len) {
            Some((a, b)) => ("206 Partial Content", a, b),
            None => {
                write!(out, "HTTP/1.1 416 Range Not Satisfiable\r\n{CORS}Content-Range: bytes */{len}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
                return Ok(());
            }
        },
        None => ("200 OK", 0, len.saturating_sub(1)),
    };
    let n = if len == 0 { 0 } else { end - start + 1 };
    let mut head = format!(
        "HTTP/1.1 {status}\r\n{CORS}Content-Type: {}\r\nContent-Length: {n}\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nConnection: close\r\n",
        entry.mime
    );
    if status.starts_with("206") {
        head += &format!("Content-Range: bytes {start}-{end}/{len}\r\n");
    }
    head += "\r\n";
    out.write_all(head.as_bytes())?;
    if method == "GET" && n > 0 {
        f.seek(SeekFrom::Start(start))?;
        std::io::copy(&mut f.take(n), &mut out)?;
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-", 100), Some((0, 99)));
        assert_eq!(parse_range("bytes=10-19", 100), Some((10, 19)));
        assert_eq!(parse_range("bytes=90-200", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=-500", 100), Some((0, 99)));
        assert_eq!(parse_range("bytes=100-", 100), None);
        assert_eq!(parse_range("bytes=5-4", 100), None);
        assert_eq!(parse_range("bytes=0-1, 5-6", 100), Some((0, 1)));
        assert_eq!(parse_range("items=0-1", 100), None);
    }

    fn get(port: u16, path: &str, range: Option<&str>) -> (String, Vec<u8>) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let r = range.map(|r| format!("Range: {r}\r\n")).unwrap_or_default();
        write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\n{r}\r\n").unwrap();
        let mut all = vec![];
        s.read_to_end(&mut all).unwrap();
        let split = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        (String::from_utf8_lossy(&all[..split]).into_owned(), all[split + 4..].to_vec())
    }

    #[test]
    fn serves_published_files_only() {
        let dir = std::env::temp_dir().join(format!("atmosify-serve-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("song [Atmos 5.1.2-FH].mp4");
        let data: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
        std::fs::write(&file, &data).unwrap();
        let srv = MediaServer::get().unwrap();
        let p = srv.publish(&file, "audio/mp4").unwrap();
        let url = p.url_for("127.0.0.1".parse().unwrap()).unwrap();
        let path = url.split_once(&format!(":{}", srv.port())).unwrap().1.to_string();
        assert!(path.starts_with("/m/") && path.ends_with(".mp4"), "{path}");

        let (h, body) = get(srv.port(), &path, None);
        assert!(h.starts_with("HTTP/1.1 200") && h.contains("Content-Type: audio/mp4"), "{h}");
        assert_eq!(body, data);
        let (h, body) = get(srv.port(), &path, Some("bytes=100-199"));
        assert!(h.starts_with("HTTP/1.1 206") && h.contains("Content-Range: bytes 100-199/5000"), "{h}");
        assert_eq!(body, &data[100..200]);
        let (h, _) = get(srv.port(), &path, Some("bytes=6000-"));
        assert!(h.starts_with("HTTP/1.1 416"), "{h}");
        let (h, _) = get(srv.port(), "/m/00000000000000000000000000000000.mp4", None);
        assert!(h.starts_with("HTTP/1.1 404"), "{h}");
        let (h, _) = get(srv.port(), "/etc/passwd", None);
        assert!(h.starts_with("HTTP/1.1 404"), "{h}");
        drop(p);
        let (h, _) = get(srv.port(), &path, None);
        assert!(h.starts_with("HTTP/1.1 404"), "unpublished: {h}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
