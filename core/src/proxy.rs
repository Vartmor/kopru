//! Yerel proxy: aynı port üzerinde SOCKS5 ve HTTP CONNECT konuşur.
//! Hedef adları DoH ile çözer, istemcinin ilk TLS kaydını bölerek gönderir,
//! sonra trafiği iki yönlü aktarır. Yalnızca 127.0.0.1'e bağlanır.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{timeout, Instant};

use crate::desync;
use crate::doh::{Doh, NxDomain};

pub const DEFAULT_PORT: u16 = 47911;
const MAX_RECORD: usize = 5 + 16384 + 2048;
const LOG_CAP: usize = 200;
const TCP_TIMEOUT: Duration = Duration::from_secs(3);
const HELLO_TIMEOUT: Duration = Duration::from_secs(8);
const HELLO_RETRY_AFTER: Duration = Duration::from_secs(2);

#[derive(Clone, Serialize)]
pub struct LogLine {
    /// Unix zamanı, milisaniye
    pub ts: u64,
    pub level: &'static str,
    pub msg: String,
}

#[derive(Default)]
pub struct Stats {
    pub total: AtomicU64,
    pub active: AtomicU64,
    pub failed: AtomicU64,
    /// Son başarılı bağlantı zamanı (Unix ms), 0 = hiç
    pub last_ok: AtomicU64,
    log: Mutex<VecDeque<LogLine>>,
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl Stats {
    pub fn log(&self, level: &'static str, msg: impl Into<String>) {
        let line = LogLine { ts: now_ms(), level, msg: msg.into() };
        if std::env::var_os("KOPRU_DEBUG").is_some() || level != "debug" {
            eprintln!("[{}] {}", line.level, line.msg);
        }
        if level == "debug" {
            return;
        }
        let mut log = self.log.lock().unwrap();
        if log.len() >= LOG_CAP {
            log.pop_front();
        }
        log.push_back(line);
    }

    pub fn recent_log(&self, n: usize) -> Vec<LogLine> {
        let log = self.log.lock().unwrap();
        log.iter().rev().take(n).rev().cloned().collect()
    }
}

pub struct Proxy {
    pub port: u16,
    pub doh: Arc<Doh>,
    pub stats: Arc<Stats>,
}

impl Proxy {
    /// `port`'tan başlayarak boş bir yerel port bulur ve dinlemeye başlar.
    pub async fn start(port: u16) -> Result<Arc<Proxy>> {
        let mut last = None;
        for p in port..port.saturating_add(20) {
            match TcpListener::bind((Ipv4Addr::LOCALHOST, p)).await {
                Ok(listener) => {
                    let proxy = Arc::new(Proxy {
                        port: p,
                        doh: Arc::new(Doh::new()?),
                        stats: Arc::new(Stats::default()),
                    });
                    proxy.stats.log("info", format!("Köprü 127.0.0.1:{p} üzerinde dinliyor"));
                    let me = proxy.clone();
                    tokio::spawn(async move { me.accept_loop(listener).await });
                    return Ok(proxy);
                }
                Err(e) => last = Some(e),
            }
        }
        Err(anyhow!("boş port bulunamadı: {:?}", last))
    }

    async fn accept_loop(self: Arc<Self>, listener: TcpListener) {
        loop {
            match listener.accept().await {
                Ok((sock, _)) => {
                    let me = self.clone();
                    tokio::spawn(async move {
                        me.stats.total.fetch_add(1, Ordering::Relaxed);
                        me.stats.active.fetch_add(1, Ordering::Relaxed);
                        let _ = me.handle(sock).await;
                        me.stats.active.fetch_sub(1, Ordering::Relaxed);
                    });
                }
                Err(e) => {
                    self.stats.log("error", format!("accept hatası: {e}"));
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }

    async fn handle(&self, mut client: TcpStream) -> Result<()> {
        client.set_nodelay(true)?;
        let mut first = [0u8; 1];
        let n = timeout(Duration::from_secs(15), client.peek(&mut first)).await??;
        if n == 0 {
            return Ok(());
        }
        let socks = first[0] == 0x05;
        let (target, leftover) = if socks {
            (socks5_handshake(&mut client).await?, Vec::new())
        } else {
            http_connect_handshake(&mut client).await?
        };

        let (upstream, remaining) = match self.connect(&target).await {
            Ok(s) => s,
            Err(e) => {
                if e.is::<NxDomain>() {
                    // Discord'un bağlantı yoklamaları bilerek olmayan adlar sorar
                    self.stats.log("debug", format!("{target}: {e}"));
                } else {
                    self.stats.failed.fetch_add(1, Ordering::Relaxed);
                    self.stats.log("error", format!("{target} bağlanamadı: {e:#}"));
                }
                let _ = if socks {
                    client.write_all(&[5, 4, 0, 1, 0, 0, 0, 0, 0, 0]).await
                } else {
                    client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await
                };
                return Err(e);
            }
        };
        if socks {
            client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        } else {
            client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await?;
        }
        self.stats.last_ok.store(now_ms(), Ordering::Relaxed);
        let result = self.relay(client, upstream, remaining, &target, leftover).await;
        if let Err(error) = &result {
            self.stats.failed.fetch_add(1, Ordering::Relaxed);
            self.stats.log("warn", format!("{target}: {error:#}"));
        }
        result
    }

    async fn connect(&self, t: &Target) -> Result<(TcpStream, std::vec::IntoIter<SocketAddr>)> {
        let ips: Vec<IpAddr> = match &t.host {
            Host::Ip(ip) => vec![*ip],
            Host::Name(n) if n.eq_ignore_ascii_case("localhost") => vec![Ipv4Addr::LOCALHOST.into()],
            Host::Name(n) => match self.doh.resolve(n).await {
                Ok(ips) => ips,
                Err(e) if e.is::<NxDomain>() => return Err(e),
                Err(e) => {
                    // DNS sağlayıcıları erişilemezse son çare sistem DNS'i
                    self.stats.log("warn", format!("DNS sağlayıcılarıyla çözülemedi ({n}): {e:#}"));
                    tokio::net::lookup_host((n.as_str(), t.port))
                        .await
                        .context("sistem DNS'i de çözemedi")?
                        .map(|a| a.ip())
                        .collect()
                }
            },
        };
        let mut addrs = ips.into_iter().take(5)
            .map(|ip| SocketAddr::new(ip, t.port)).collect::<Vec<_>>().into_iter();
        let stream = connect_next(&mut addrs, TCP_TIMEOUT).await?;
        Ok((stream, addrs))
    }

    async fn relay(
        &self,
        mut client: TcpStream,
        mut up: TcpStream,
        remaining: std::vec::IntoIter<SocketAddr>,
        t: &Target,
        mut buf: Vec<u8>,
    ) -> Result<()> {
        // İstemcinin ilk verisini al (TLS'te istemci önce konuşur).
        if buf.is_empty() {
            let mut tmp = vec![0u8; 16 * 1024];
            match timeout(Duration::from_secs(5), client.read(&mut tmp)).await {
                Ok(Ok(0)) => return Ok(()),
                Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => {} // sunucu önce konuşan bir protokol: dokunmadan aktar
            }
        }
        // TCP ilk TLS başlığını birden fazla okumaya bölebilir.
        if buf.first() == Some(&0x16) {
            let mut header = [0; 5];
            while buf.len() < 5 {
                let missing = 5 - buf.len();
                let n = timeout(Duration::from_secs(5), client.read(&mut header[..missing])).await??;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&header[..n]);
            }
        }
        let mut split_at = None;
        let mut replayable = false;
        let desync_off = std::env::var_os("KOPRU_NO_DESYNC").is_some();
        if desync_off {
            // yalnızca hata ayıklama: DoH var, bölme yok
        } else if let Some(rec_len) = desync::tls_record_len(&buf) {
            // ClientHello birden fazla okumaya bölünmüş olabilir: kaydın tamamını topla
            if rec_len <= MAX_RECORD {
                let mut tmp = vec![0u8; 16 * 1024];
                while buf.len() < rec_len {
                    let n = timeout(Duration::from_secs(5), client.read(&mut tmp)).await??;
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
            }
            if buf.len() >= rec_len {
                let rest = buf.split_off(rec_len);
                let (mut out, sni) = desync::desync_client_hello(&buf);
                if out.len() > buf.len() {
                    split_at = desync::tls_record_len(&out);
                    let hello_len = u32::from_be_bytes([0, buf[6], buf[7], buf[8]]) as usize;
                    replayable = rest.is_empty() && hello_len + 9 == rec_len;
                }
                self.stats.log("debug", format!("{t} SNI={sni:?} {} bayt", out.len()));
                out.extend_from_slice(&rest);
                buf = out;
            }
        } else if !buf.is_empty() {
            desync::host_spell(&mut buf);
        }
        if let Some(split_at) = split_at {
            if replayable {
                up = handshake_upstream(up, remaining, &buf, split_at).await?;
            } else {
                write_split_hello(&mut up, &buf, split_at).await?;
            }
        } else if !buf.is_empty() {
            up.write_all(&buf).await?;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut up).await;
        Ok(())
    }
}

async fn connect_next(
    addrs: &mut std::vec::IntoIter<SocketAddr>,
    per_address: Duration,
) -> Result<TcpStream> {
    let mut last = anyhow!("adres yok");
    for addr in addrs {
        match timeout(per_address, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                stream.set_nodelay(true)?;
                return Ok(stream);
            }
            Ok(Err(error)) => last = anyhow!("{addr}: {error}"),
            Err(_) => last = anyhow!("{addr}: zaman aşımı"),
        }
    }
    Err(last)
}

async fn write_split_hello(up: &mut TcpStream, buffer: &[u8], split_at: usize) -> Result<()> {
    let (first, rest) = buffer.split_at(split_at);
    up.write_all(first).await?;
    // Kayıtları tek bir TCP yazmasında birleştirme.
    tokio::time::sleep(Duration::from_millis(25)).await;
    up.write_all(rest).await?;
    Ok(())
}

async fn handshake_upstream(
    mut up: TcpStream,
    mut remaining: std::vec::IntoIter<SocketAddr>,
    hello: &[u8],
    split_at: usize,
) -> Result<TcpStream> {
    let deadline = Instant::now() + HELLO_TIMEOUT;
    loop {
        let addr = up.peer_addr()?;
        let wait = if remaining.len() == 0 {
            deadline.saturating_duration_since(Instant::now())
        } else {
            HELLO_RETRY_AFTER.min(deadline.saturating_duration_since(Instant::now()))
        };
        let result = timeout(wait, async {
            write_split_hello(&mut up, hello, split_at).await?;
            match up.peek(&mut [0]).await? {
                0 => bail!("TLS yanıtı gelmeden bağlantı kapandı"),
                _ => anyhow::Ok(()),
            }
        }).await;
        let error = match result {
            Ok(Ok(())) => return Ok(up),
            Ok(Err(error)) => format!("{error:#}"),
            Err(_) => "TLS sunucusundan ilk yanıt alınamadı".into(),
        };
        // Yalnızca ilk ClientHello yeniden gönderilebilir. Sunucu yanıtı
        // istemciye ulaştığında ya da başka veri varsa aynı bağlantıda kalırız.
        if remaining.len() == 0 || Instant::now() >= deadline {
            bail!("{addr}: {error}");
        }
        up = match timeout(
            deadline.saturating_duration_since(Instant::now()),
            connect_next(&mut remaining, HELLO_RETRY_AFTER),
        ).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(next)) => bail!("{addr}: {error}; yedek adres: {next:#}"),
            Err(_) => bail!("{addr}: {error}; yedek adres zaman aşımı"),
        };
    }
}

enum Host {
    Name(String),
    Ip(IpAddr),
}

struct Target {
    host: Host,
    port: u16,
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.host {
            Host::Name(n) => write!(f, "{n}:{}", self.port),
            Host::Ip(IpAddr::V6(ip)) => write!(f, "[{ip}]:{}", self.port),
            Host::Ip(ip) => write!(f, "{ip}:{}", self.port),
        }
    }
}

async fn socks5_handshake(c: &mut TcpStream) -> Result<Target> {
    let mut h = [0u8; 2];
    c.read_exact(&mut h).await?;
    let mut methods = vec![0u8; h[1] as usize];
    c.read_exact(&mut methods).await?;
    if !methods.contains(&0) {
        c.write_all(&[5, 0xFF]).await?;
        bail!("SOCKS5: kimlik doğrulamasız yöntem yok");
    }
    c.write_all(&[5, 0]).await?;

    let mut req = [0u8; 4];
    c.read_exact(&mut req).await?;
    if req[1] != 1 {
        // yalnızca CONNECT; UDP ASSOCIATE / BIND desteklenmiyor
        c.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        bail!("SOCKS5: desteklenmeyen komut {}", req[1]);
    }
    let host = match req[3] {
        1 => {
            let mut a = [0u8; 4];
            c.read_exact(&mut a).await?;
            Host::Ip(IpAddr::V4(Ipv4Addr::from(a)))
        }
        3 => {
            let mut l = [0u8; 1];
            c.read_exact(&mut l).await?;
            let mut name = vec![0u8; l[0] as usize];
            c.read_exact(&mut name).await?;
            Host::Name(String::from_utf8(name).context("SOCKS5: geçersiz alan adı")?)
        }
        4 => {
            let mut a = [0u8; 16];
            c.read_exact(&mut a).await?;
            Host::Ip(IpAddr::V6(Ipv6Addr::from(a)))
        }
        t => bail!("SOCKS5: bilinmeyen adres tipi {t}"),
    };
    let mut p = [0u8; 2];
    c.read_exact(&mut p).await?;
    Ok(Target { host, port: u16::from_be_bytes(p) })
}

/// "CONNECT host:port HTTP/1.1" isteğini okur. Başlıklardan sonra gelmiş
/// veri varsa onu da döndürür.
async fn http_connect_handshake(c: &mut TcpStream) -> Result<(Target, Vec<u8>)> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    let end = loop {
        let n = timeout(Duration::from_secs(10), c.read(&mut tmp)).await??;
        if n == 0 {
            bail!("HTTP: bağlantı erken kapandı");
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > 16 * 1024 {
            bail!("HTTP: başlık çok uzun");
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let line = head.lines().next().unwrap_or_default();
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let authority = parts.next().unwrap_or_default();
    if !method.eq_ignore_ascii_case("CONNECT") {
        c.write_all(b"HTTP/1.1 501 Not Implemented\r\nContent-Length: 0\r\n\r\n").await?;
        bail!("HTTP: yalnızca CONNECT destekleniyor ({method})");
    }
    let (host, port) = authority.rsplit_once(':').context("HTTP: port yok")?;
    let port: u16 = port.parse().context("HTTP: geçersiz port")?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let host = match host.parse::<IpAddr>() {
        Ok(ip) => Host::Ip(ip),
        Err(_) => Host::Name(host.to_string()),
    };
    Ok((Target { host, port }, buf[end..].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn silent_tls_peer_is_retried_without_consuming_response() {
        let silent = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let responding = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let first = TcpStream::connect(silent.local_addr().unwrap()).await.unwrap();
        let others = vec![responding.local_addr().unwrap()].into_iter();
        let hello = b"firstsecond";
        let verify = async {
            let (mut stalled, _) = silent.accept().await.unwrap();
            let mut sent = [0; 11];
            stalled.read_exact(&mut sent).await.unwrap();
            assert_eq!(&sent, hello);
            let (mut working, _) = timeout(Duration::from_secs(5), responding.accept())
                .await.unwrap().unwrap();
            working.read_exact(&mut sent).await.unwrap();
            assert_eq!(&sent, hello);
            working.write_all(b"response").await.unwrap();
        };

        let (reply, ()) = tokio::join!(handshake_upstream(first, others, hello, 5), verify);
        let mut response = [0; 8];
        reply.unwrap().read_exact(&mut response).await.unwrap();
        assert_eq!(&response, b"response");
    }
}
