//! Query (and card) embedding clients of the switch: a local llama-server (`POST /v1/embeddings`, the OpenAI-style
//! endpoint the search lab used; bge-m3) and a read-only vector cache directory (`<sha256(text)>.f32`, the search lab's
//! query cache; for benchmarks without a server). Card and query text never leave this machine: only a loopback URL is
//! accepted.
use super::payload::unit_in_place;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Embeds texts into unit vectors. `limit`: the whole call must answer within it (the switch's timeout).
pub trait Embedder: Send + Sync {
    fn embed(&self, texts: &[String], limit: Duration) -> Result<Vec<Vec<f32>>, String>;
}

/// A vector shorter than this has no direction to compare.
const MIN_NORM: f64 = 1e-3;

pub(crate) fn norm(v: &[f32]) -> f64 {
    v.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>().sqrt()
}

/// No embedding source configured: every call fails at once (switch auto ranks lexically, switch on is an error).
pub struct NoEmbedder;
impl Embedder for NoEmbedder {
    fn embed(&self, _: &[String], _: Duration) -> Result<Vec<Vec<f32>>, String> {
        Err("no embedding server configured".into())
    }
}

pub struct HttpEmbedder {
    addr: Addr,
    host: String,
}

enum Addr {
    Tcp(SocketAddr),
    Unix(PathBuf),
}

/// A connected socket whose next read and write give up after a time limit.
trait Socket: Read + Write {
    fn limit(&self, d: Duration) -> std::io::Result<()>;
}
impl Socket for TcpStream {
    fn limit(&self, d: Duration) -> std::io::Result<()> {
        self.set_read_timeout(Some(d)).and_then(|()| self.set_write_timeout(Some(d)))
    }
}
impl Socket for UnixStream {
    fn limit(&self, d: Duration) -> std::io::Result<()> {
        self.set_read_timeout(Some(d)).and_then(|()| self.set_write_timeout(Some(d)))
    }
}

impl HttpEmbedder {
    /// `http://127.0.0.1:<port>` or `http://localhost:<port>` only.
    pub fn new(url: &str) -> Result<HttpEmbedder, String> {
        let rest = url.strip_prefix("http://").ok_or_else(|| format!("the embedding server must be on this machine (http://127.0.0.1:<port>), not {url}"))?;
        let rest = rest.trim_end_matches('/');
        let (host, port) = rest.split_once(':').ok_or_else(|| format!("the embedding server URL needs a port: {url}"))?;
        if host != "127.0.0.1" && host != "localhost" {
            return Err(format!("the embedding server must be on this machine (http://127.0.0.1:<port>), not {url}"));
        }
        let port: u16 = port.parse().map_err(|_| format!("bad port in {url}"))?;
        let addr = ("127.0.0.1", port).to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("no address")?;
        Ok(HttpEmbedder { addr: Addr::Tcp(addr), host: format!("{host}:{port}") })
    }

    /// `new`, or `unix:<absolute path>` for a server that listens on a Unix socket.
    pub fn local(url: &str) -> Result<HttpEmbedder, String> {
        match url.strip_prefix("unix:") {
            Some(p) if p.starts_with('/') => Ok(HttpEmbedder { addr: Addr::Unix(p.into()), host: "localhost".into() }),
            Some(_) => Err(format!("the socket path must be absolute (unix:/path/to.sock), not {url}")),
            None => HttpEmbedder::new(url),
        }
    }

    /// One request, connect included, within `limit`; a reply of more than `max_mb` MB is refused.
    fn request(&self, body: &str, limit: Duration, max_mb: usize) -> Result<String, String> {
        let t0 = Instant::now();
        let late = || format!("no answer in {} ms", limit.as_millis());
        let left = || limit.checked_sub(t0.elapsed()).filter(|d| !d.is_zero()).ok_or_else(late);
        let failed = |e: std::io::Error| if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) { late() } else { format!("embedding server: {e}") };
        let mut s: Box<dyn Socket> = match &self.addr {
            Addr::Tcp(a) => {
                let s = TcpStream::connect_timeout(a, left()?).map_err(failed)?;
                s.set_nodelay(true).ok();
                Box::new(s)
            }
            Addr::Unix(p) => Box::new(connect_unix(p, left()?).map_err(failed)?),
        };
        let req = format!("POST /v1/embeddings HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", self.host, body.len());
        let mut rest = req.as_bytes();
        while !rest.is_empty() {
            s.limit(left()?).map_err(|e| e.to_string())?;
            match s.write(rest).map_err(failed)? {
                0 => return Err("embedding server: closed the connection".into()),
                n => rest = &rest[n..],
            }
        }
        let mut buf = vec![];
        let mut chunk = [0u8; 65536];
        loop {
            // macOS refuses a new limit once the server has closed a Unix socket; the reply is buffered and the last limit holds
            s.limit(left()?).ok();
            match s.read(&mut chunk).map_err(failed)? {
                0 => break,
                k => buf.extend_from_slice(&chunk[..k]),
            }
            if buf.len() > max_mb << 20 {
                return Err(format!("embedding server: the reply is larger than {max_mb} MB"));
            }
        }
        let text = String::from_utf8(buf).map_err(|_| "embedding server: reply is not UTF-8".to_string())?;
        let (head, body) = text.split_once("\r\n\r\n").ok_or("embedding server: malformed reply")?;
        let status = head.split_whitespace().nth(1).unwrap_or("");
        if status != "200" {
            return Err(format!("embedding server answered {status}"));
        }
        if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
            return dechunk(body);
        }
        Ok(body.to_string())
    }
}

/// `UnixStream::connect`, given up after `limit`: Linux lets a connect wait while the server's queue is full, for as long
/// as the send timeout says (macOS refuses it at once), and std sets that timeout only on a connected socket.
fn connect_unix(p: &Path, limit: Duration) -> std::io::Result<UnixStream> {
    let path = p.as_os_str().as_bytes();
    // SAFETY: all zeros is a valid sockaddr_un
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if path.len() >= addr.sun_path.len() || path.contains(&0) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "the socket path is too long or holds a zero byte"));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (to, from) in addr.sun_path.iter_mut().zip(path) {
        *to = *from as libc::c_char;
    }
    let ok = |r: libc::c_int| if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(r) };
    // SAFETY: a new descriptor, owned by the stream from here on; `addr` outlives the connect call and its size is its own
    unsafe {
        let s = UnixStream::from_raw_fd(ok(libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0))?);
        ok(libc::fcntl(s.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC))?;
        s.set_write_timeout(Some(limit))?;
        ok(libc::connect(s.as_raw_fd(), (&raw const addr).cast(), std::mem::size_of_val(&addr) as libc::socklen_t))?;
        Ok(s)
    }
}

fn dechunk(mut s: &str) -> Result<String, String> {
    let mut out = String::new();
    loop {
        let (size, rest) = s.split_once("\r\n").ok_or("embedding server: malformed chunk")?;
        let n = usize::from_str_radix(size.split(';').next().unwrap_or("").trim(), 16).map_err(|_| "embedding server: malformed chunk size")?;
        if n == 0 {
            return Ok(out);
        }
        out.push_str(rest.get(..n).ok_or("embedding server: truncated chunk")?);
        s = rest.get(n + 2..).ok_or("embedding server: truncated chunk")?;
    }
}

impl Embedder for HttpEmbedder {
    fn embed(&self, texts: &[String], limit: Duration) -> Result<Vec<Vec<f32>>, String> {
        let body = serde_json::json!({"input": texts, "encoding_format": "float"}).to_string();
        let reply = self.request(&body, limit, if texts.len() == 1 { 1 } else { 64 })?;
        let v: serde_json::Value = serde_json::from_str(&reply).map_err(|_| "embedding server: reply is not JSON".to_string())?;
        let mut data: Vec<&serde_json::Value> = v.get("data").and_then(|d| d.as_array()).ok_or("embedding server: no data")?.iter().collect();
        data.sort_by_key(|d| d.get("index").and_then(|i| i.as_u64()).unwrap_or(0));
        if data.len() != texts.len() {
            return Err("embedding server: wrong number of vectors".into());
        }
        data.into_iter()
            .map(|d| {
                let mut e: Vec<f32> = d.get("embedding").and_then(|x| x.as_array()).ok_or("embedding server: no embedding")?.iter().map(|x| x.as_f64().unwrap_or(f64::NAN) as f32).collect();
                if e.iter().all(|x| x.is_finite()) && norm(&e) < MIN_NORM {
                    return Err("embedding server: the vector has no length (zero or close to it)".to_string());
                }
                unit_in_place(&mut e, true);
                if !e.iter().all(|x| x.is_finite()) {
                    return Err("embedding server: the vector has values that are not finite (overflow or NaN)".to_string());
                }
                Ok(e)
            })
            .collect()
    }
}

/// Read-only cache of unit query vectors: `<dir>/<sha256(text) hex>.f32` (little-endian float32), the search lab's layout.
pub struct CacheEmbedder {
    pub dir: PathBuf,
}

impl Embedder for CacheEmbedder {
    fn embed(&self, texts: &[String], _: Duration) -> Result<Vec<Vec<f32>>, String> {
        texts
            .iter()
            .map(|t| {
                let f = self.dir.join(format!("{}.f32", hex::encode(Sha256::digest(t.as_bytes()))));
                let b = std::fs::read(&f).map_err(|_| format!("query vector not in the cache ({})", f.display()))?;
                let v: Vec<f32> = b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
                if b.len() % 4 != 0 || !v.iter().all(|x| x.is_finite()) {
                    return Err(format!("query vector cache: {} is not a finite float32 vector", f.display()));
                }
                Ok(v)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_servers_are_accepted() {
        assert!(HttpEmbedder::new("http://127.0.0.1:18092").is_ok());
        assert!(HttpEmbedder::new("http://localhost:18092/").is_ok());
        for u in ["http://10.0.0.1:18092", "https://127.0.0.1:1", "http://127.0.0.1", "http://example.com:80"] {
            assert!(HttpEmbedder::new(u).is_err(), "{u}");
        }
    }

    #[test]
    fn a_unix_socket_is_local_too() {
        for u in ["unix:rel.sock", "unix:", "http://10.0.0.1:18092", "http://example.com:80"] {
            assert!(HttpEmbedder::local(u).is_err(), "{u}");
        }
        assert!(HttpEmbedder::local("http://127.0.0.1:18092").is_ok());
        let path = std::env::temp_dir().join(format!("ks-embed-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 4096];
            let _ = s.read(&mut b);
            let body = r#"{"data":[{"index":0,"embedding":[3.0,4.0]}]}"#;
            write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        });
        let e = HttpEmbedder::local(&format!("unix:{}", path.display())).unwrap();
        assert_eq!(e.embed(&["q".into()], Duration::from_millis(2000)).unwrap(), vec![vec![0.6f32, 0.8]]);
        h.join().unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(e.embed(&["q".into()], Duration::from_millis(700)).is_err(), "no server");
    }

    /// An embedder whose server is `serve`, run on the one connection it gets.
    fn served(serve: impl FnOnce(TcpStream) + Send + 'static) -> HttpEmbedder {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || serve(l.accept().unwrap().0));
        HttpEmbedder::new(&format!("http://127.0.0.1:{port}")).unwrap()
    }

    #[test]
    fn a_reply_without_end_is_cut_off() {
        let e = served(|mut s| {
            let _ = s.read(&mut [0u8; 4096]);
            let _ = write!(s, "HTTP/1.1 200 OK\r\n\r\n");
            while s.write_all(&[b' '; 65536]).is_ok() {}
        });
        let err = e.embed(&["q".into()], Duration::from_secs(20)).unwrap_err();
        assert!(err.contains("larger than 1 MB"), "{err}");
    }

    #[test]
    fn a_vector_without_length_is_a_failed_embedding() {
        for v in ["0.0,0.0", "1e-9,-1e-9"] {
            let e = served(move |mut s| {
                let _ = s.read(&mut [0u8; 4096]);
                let body = format!(r#"{{"data":[{{"index":0,"embedding":[{v}]}}]}}"#);
                write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            });
            let err = e.embed(&["q".into()], Duration::from_secs(5)).unwrap_err();
            assert!(err.contains("length"), "{err}");
        }
    }

    #[test]
    fn the_limit_covers_a_server_that_does_not_read_and_one_that_drips() {
        let nap = || std::thread::sleep(Duration::from_millis(900));
        let slow_reader = served(move |mut s| {
            // takes a little every 100 ms, so no single write waits for the whole limit
            for _ in 0..12 {
                let _ = s.read(&mut [0u8; 65536]);
                std::thread::sleep(Duration::from_millis(100));
            }
            nap();
        });
        let drip = served(|mut s| {
            let _ = s.read(&mut [0u8; 4096]);
            for _ in 0..40 {
                let _ = s.write_all(b"H");
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        for (e, text) in [(slow_reader, "x".repeat(30_000_000)), (drip, "x".into())] {
            let t0 = Instant::now();
            let err = e.request(&text, Duration::from_millis(400), 1).unwrap_err();
            assert!(err.contains("no answer in 400 ms"), "{err}");
            assert!(t0.elapsed() < Duration::from_millis(800), "{:?}", t0.elapsed());
        }
    }

    /// A Unix socket whose queue of waiting connections is full: Linux lets a connect wait there, macOS refuses it.
    #[test]
    fn a_unix_socket_that_accepts_nobody_does_not_hold_the_connect() {
        use std::os::fd::AsRawFd;
        let path = std::env::temp_dir().join(format!("ks-embed-full-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert_eq!(unsafe { libc::listen(l.as_raw_fd(), 1) }, 0);
        let mut held = vec![];
        let refused = (0..20).find_map(|_| {
            let t0 = Instant::now();
            match connect_unix(&path, Duration::from_millis(200)) {
                Ok(s) => {
                    held.push(s);
                    None
                }
                Err(_) => Some(t0.elapsed()),
            }
        });
        assert!(refused.expect("the queue never filled") < Duration::from_millis(600));
        std::fs::remove_file(&path).unwrap();
        assert!(connect_unix(&PathBuf::from("/".to_string() + &"x".repeat(200)), Duration::from_millis(200)).is_err(), "a path no socket can have");
    }

    #[test]
    fn a_closed_port_fails_fast() {
        // bind and drop a listener to get a port nobody listens on
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let e = HttpEmbedder::new(&format!("http://127.0.0.1:{port}")).unwrap();
        let t0 = Instant::now();
        assert!(e.embed(&["x".into()], Duration::from_millis(700)).is_err());
        assert!(t0.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn server_reply_is_parsed_and_normalized() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 4096];
            let _ = s.read(&mut b);
            let body = r#"{"data":[{"index":0,"embedding":[3.0,4.0]}]}"#;
            write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        });
        let e = HttpEmbedder::new(&format!("http://127.0.0.1:{port}")).unwrap();
        let v = e.embed(&["q".into()], Duration::from_millis(2000)).unwrap();
        h.join().unwrap();
        assert_eq!(v, vec![vec![0.6f32, 0.8]]);
    }

    #[test]
    fn a_silent_server_times_out() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (_s, _) = l.accept().unwrap();
            std::thread::sleep(Duration::from_millis(400));
        });
        let e = HttpEmbedder::new(&format!("http://127.0.0.1:{port}")).unwrap();
        let t0 = Instant::now();
        let err = e.embed(&["q".into()], Duration::from_millis(100)).unwrap_err();
        assert!(err.contains("no answer"), "{err}");
        assert!(t0.elapsed() < Duration::from_millis(300));
        h.join().unwrap();
    }
    #[test]
    fn values_that_overflow_float32_are_refused() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 4096];
            let _ = s.read(&mut b);
            let body = r#"{"data":[{"index":0,"embedding":[1e39,1.0]}]}"#;
            write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        });
        let e = HttpEmbedder::new(&format!("http://127.0.0.1:{port}")).unwrap();
        let err = e.embed(&["q".into()], Duration::from_millis(2000)).unwrap_err();
        h.join().unwrap();
        assert!(err.contains("finite"), "{err}");
    }
}
