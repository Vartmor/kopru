//! Alan adı çözümleyici. Operatörün DNS'i Discord alan adlarını çözmediği
//! (ya da yanlış çözdüğü) için tüm adlar burada çözülür:
//!
//! 1. DNS-over-HTTPS (Cloudflare, Google). Sağlayıcılara IP adresiyle
//!    bağlanılır; DoH'nin kendisi için DNS gerekmez, SNI gönderilmez.
//! 2. Olmazsa standart dışı porttan düz DNS (Yandex, UDP 1253). TLS
//!    gerektirmez. UDP yanıtları şifrelenmez ve kimlik doğrulaması içermez.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;
use tokio::time::timeout;

/// Alan adı gerçekten yok: diğer sağlayıcıları ya da sistem DNS'ini denemenin anlamı yok.
#[derive(Debug)]
pub struct NxDomain(pub String);

impl std::fmt::Display for NxDomain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} diye bir alan adı yok", self.0)
    }
}

impl std::error::Error for NxDomain {}

enum Kind {
    /// JSON biçimli DoH (`?name=...&type=...`)
    Json(&'static str),
    /// Düz DNS, UDP
    Udp(SocketAddr),
}

struct Provider {
    name: &'static str,
    kind: Kind,
}

const fn udp(a: u8, b: u8, c: u8, d: u8, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(a, b, c, d)), port)
}

const PROVIDERS: &[Provider] = &[
    Provider {
        name: "Cloudflare",
        kind: Kind::Json("https://1.1.1.1/dns-query"),
    },
    Provider {
        name: "Google",
        kind: Kind::Json("https://8.8.8.8/resolve"),
    },
    Provider {
        name: "Cloudflare 2",
        kind: Kind::Json("https://1.0.0.1/dns-query"),
    },
    Provider {
        name: "Google 2",
        kind: Kind::Json("https://8.8.4.4/resolve"),
    },
    Provider {
        name: "Yandex",
        kind: Kind::Udp(udp(77, 88, 8, 8, 1253)),
    },
    Provider {
        name: "Yandex 2",
        kind: Kind::Udp(udp(77, 88, 8, 1, 1253)),
    },
];

#[derive(Deserialize)]
struct JsonAnswer {
    #[serde(rename = "type")]
    ty: u16,
    data: String,
    #[serde(rename = "TTL", default)]
    ttl: u64,
}

#[derive(Deserialize)]
struct JsonResponse {
    #[serde(rename = "Status")]
    status: u32,
    #[serde(rename = "Answer", default)]
    answer: Vec<JsonAnswer>,
}

/// Teşhis: tek bir sağlayıcının durumu.
#[derive(Clone, Serialize)]
pub struct ProviderCheck {
    pub name: &'static str,
    pub ok: bool,
    pub ms: u64,
    pub detail: String,
}

pub struct Doh {
    client: reqwest::Client,
    cache: Mutex<HashMap<String, (Vec<IpAddr>, Instant)>>,
    preferred: AtomicUsize,
}

/// Hata zincirini kısa, anlaşılır bir açıklamaya çevirir.
pub fn short_error(e: &anyhow::Error) -> String {
    if let Some(detail) = crate::tls::certificate_error(e) {
        return detail;
    }
    let s = format!("{e:#}");
    if s.contains("UnknownIssuer") {
        "sertifika tanınmıyor".into()
    } else if s.contains("certificate") {
        "sertifika reddedildi".into()
    } else if s.contains("timed out") || s.contains("zaman aşımı") {
        "zaman aşımı".into()
    } else if s.contains("refused") {
        "bağlantı reddedildi".into()
    } else {
        s.chars().take(140).collect()
    }
}

impl Doh {
    pub fn new() -> Result<Self> {
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(crate::tls_config())
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(6))
            .build()?;
        Ok(Self {
            client,
            cache: Mutex::new(HashMap::new()),
            preferred: AtomicUsize::new(0),
        })
    }

    /// Son başarılı sağlayıcının adı.
    pub fn provider_name(&self) -> &'static str {
        PROVIDERS[self.preferred.load(Ordering::Relaxed) % PROVIDERS.len()].name
    }

    pub async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>> {
        let key = host.trim_end_matches('.').to_ascii_lowercase();
        if let Some((ips, until)) = self.cache.lock().unwrap().get(&key) {
            if *until > Instant::now() {
                return Ok(ips.clone());
            }
        }
        let start = self.preferred.load(Ordering::Relaxed);
        let mut errors = Vec::new();
        for i in 0..PROVIDERS.len() {
            let idx = (start + i) % PROVIDERS.len();
            match self.query_both(&PROVIDERS[idx], &key).await {
                Ok((ips, ttl)) => {
                    self.preferred.store(idx, Ordering::Relaxed);
                    let ttl = Duration::from_secs(ttl.clamp(60, 3600));
                    self.cache
                        .lock()
                        .unwrap()
                        .insert(key, (ips.clone(), Instant::now() + ttl));
                    return Ok(ips);
                }
                Err(e) if e.is::<NxDomain>() => return Err(e),
                Err(e) => errors.push(format!("{}: {}", PROVIDERS[idx].name, short_error(&e))),
            }
        }
        Err(anyhow!(
            "hiçbir DNS sağlayıcısına ulaşılamadı ({})",
            errors.join("; ")
        ))
    }

    /// Her sağlayıcıyı ayrı ayrı dener (bağlantı testi için).
    pub async fn check_all(&self, host: &str) -> Vec<ProviderCheck> {
        futures_util::future::join_all(PROVIDERS.iter().map(|p| async move {
            let t = Instant::now();
            let result = self.query_both(p, host).await;
            let ms = t.elapsed().as_millis() as u64;
            match result {
                Ok((ips, _)) => ProviderCheck {
                    name: p.name,
                    ok: true,
                    ms,
                    detail: format!("{} adres", ips.len()),
                },
                Err(e) => ProviderCheck {
                    name: p.name,
                    ok: false,
                    ms,
                    detail: short_error(&e),
                },
            }
        }))
        .await
    }

    pub(crate) fn using_udp(&self) -> bool {
        matches!(
            PROVIDERS[self.preferred.load(Ordering::Relaxed)].kind,
            Kind::Udp(_)
        )
    }

    /// Önce IPv4, yoksa IPv6 adresleri.
    async fn query_both(&self, p: &Provider, host: &str) -> Result<(Vec<IpAddr>, u64)> {
        let (v4, ttl) = self.query(p, host, 1).await?;
        if !v4.is_empty() {
            return Ok((v4, ttl));
        }
        let (v6, ttl) = self.query(p, host, 28).await?;
        if v6.is_empty() {
            bail!("{host} için adres bulunamadı");
        }
        Ok((v6, ttl))
    }

    async fn query(&self, p: &Provider, host: &str, ty: u16) -> Result<(Vec<IpAddr>, u64)> {
        match &p.kind {
            Kind::Json(url) => self.query_json(url, host, ty).await,
            Kind::Udp(addr) => query_udp(*addr, host, ty).await,
        }
    }

    async fn query_json(&self, url: &str, host: &str, ty: u16) -> Result<(Vec<IpAddr>, u64)> {
        let resp: JsonResponse = self
            .client
            .get(url)
            .query(&[("name", host), ("type", &ty.to_string())])
            .header("accept", "application/dns-json")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if resp.status == 3 {
            return Err(NxDomain(host.to_string()).into());
        }
        if resp.status != 0 {
            bail!("DNS hata kodu {}", resp.status);
        }
        let mut ttl = u64::MAX;
        let ips: Vec<IpAddr> = resp
            .answer
            .iter()
            .filter(|a| a.ty == ty)
            .filter_map(|a| {
                ttl = ttl.min(a.ttl);
                a.data.parse().ok()
            })
            .collect();
        Ok((ips, if ttl == u64::MAX { 300 } else { ttl }))
    }
}

async fn query_udp(addr: SocketAddr, host: &str, ty: u16) -> Result<(Vec<IpAddr>, u64)> {
    let id = getrandom::u32().map_err(|e| anyhow!("DNS sorgu kimliği üretilemedi: {e}"))? as u16;
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    sock.connect(addr).await?;
    let q = wire::build_query(id, host, ty)?;
    let mut buf = [0u8; 1500];
    for _ in 0..2 {
        sock.send(&q).await?;
        let deadline = Instant::now() + Duration::from_millis(1500);
        // Kimliği tutmayan (geç kalmış ya da sahte) yanıtları atla
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match timeout(left, sock.recv(&mut buf)).await {
                Ok(Ok(n)) => match wire::parse_response(&buf[..n], &q, ty) {
                    Ok(Some(r)) => return Ok(r),
                    Ok(None) => continue,
                    Err(e) if e.is::<NxDomain>() => {
                        return Err(NxDomain(host.to_string()).into());
                    }
                    Err(e) => return Err(e),
                },
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => break,
            }
        }
    }
    bail!("zaman aşımı")
}

/// DNS mesaj biçimi (RFC 1035), yalnızca gereken kadarı.
mod wire {
    use super::*;

    pub fn build_query(id: u16, host: &str, ty: u16) -> Result<Vec<u8>> {
        let mut q = Vec::with_capacity(32 + host.len());
        q.extend_from_slice(&id.to_be_bytes());
        q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // RD, 1 soru
        for label in host.trim_end_matches('.').split('.') {
            if label.is_empty() || label.len() > 63 {
                bail!("geçersiz alan adı: {host}");
            }
            q.push(label.len() as u8);
            q.extend_from_slice(label.as_bytes());
        }
        q.push(0);
        if q.len() - 12 > 255 {
            bail!("alan adı çok uzun: {host}");
        }
        q.extend_from_slice(&ty.to_be_bytes());
        q.extend_from_slice(&[0, 1]); // IN
        Ok(q)
    }

    fn u16_at(b: &[u8], i: usize) -> Result<u16> {
        Ok(u16::from_be_bytes([
            *b.get(i).ok_or_else(short)?,
            *b.get(i + 1).ok_or_else(short)?,
        ]))
    }

    fn short() -> anyhow::Error {
        anyhow!("DNS yanıtı eksik")
    }

    fn skip_name(b: &[u8], mut i: usize) -> Result<usize> {
        loop {
            let len = *b.get(i).ok_or_else(short)? as usize;
            if len == 0 {
                return Ok(i + 1);
            }
            if len & 0xC0 == 0xC0 {
                return Ok(i + 2);
            }
            i += 1 + len;
        }
    }

    /// Kimlik tutmazsa `None` (başka bir yanıt), tutarsa adresler ve en küçük TTL.
    pub fn parse_response(b: &[u8], query: &[u8], ty: u16) -> Result<Option<(Vec<IpAddr>, u64)>> {
        if b.len() < query.len()
            || b[..2] != query[..2]
            || u16_at(b, 4)? != 1
            || !b[12..query.len()].eq_ignore_ascii_case(&query[12..])
        {
            return Ok(None);
        }
        let flags = u16_at(b, 2)?;
        if flags & 0xF800 != 0x8000 {
            return Ok(None); // yanıt değil
        }
        if flags & 0x0200 != 0 {
            bail!("DNS yanıtı kesildi");
        }
        match flags & 0x000F {
            0 => {}
            3 => return Err(NxDomain(String::new()).into()),
            rc => bail!("DNS hata kodu {rc}"),
        }
        let an = u16_at(b, 6)?;
        let mut i = query.len();
        let mut ips = Vec::new();
        let mut ttl = u64::MAX;
        for _ in 0..an {
            i = skip_name(b, i)?;
            let rtype = u16_at(b, i)?;
            let rttl = u32::from_be_bytes(b.get(i + 4..i + 8).ok_or_else(short)?.try_into()?);
            let rdlen = u16_at(b, i + 8)? as usize;
            let data = b.get(i + 10..i + 10 + rdlen).ok_or_else(short)?;
            if rtype == ty && u16_at(b, i + 2)? == 1 {
                let ip = match (ty, rdlen) {
                    (1, 4) => Some(IpAddr::V4(Ipv4Addr::new(
                        data[0], data[1], data[2], data[3],
                    ))),
                    (28, 16) => Some(IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(data)?))),
                    _ => None,
                };
                if let Some(ip) = ip {
                    ips.push(ip);
                    ttl = ttl.min(rttl as u64);
                }
            }
            i += 10 + rdlen;
        }
        Ok(Some((ips, if ttl == u64::MAX { 300 } else { ttl })))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn answer(q: &[u8], rcode: u8, ips: &[[u8; 4]]) -> Vec<u8> {
            let mut r = q.to_vec();
            r[2] = 0x81;
            r[3] = 0x80 | rcode;
            r[6..8].copy_from_slice(&(ips.len() as u16).to_be_bytes());
            for ip in ips {
                // ad: sorudaki ada işaretçi (0xC00C), A, IN, TTL 300, 4 bayt
                r.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 1, 44, 0, 4]);
                r.extend_from_slice(ip);
            }
            r
        }

        #[test]
        fn roundtrip_a_records() {
            let q = build_query(0x1234, "discord.com", 1).unwrap();
            let r = answer(&q, 0, &[[162, 159, 128, 233], [162, 159, 135, 232]]);
            let (ips, ttl) = parse_response(&r, &q, 1).unwrap().unwrap();
            assert_eq!(
                ips,
                vec![
                    IpAddr::V4(Ipv4Addr::new(162, 159, 128, 233)),
                    IpAddr::V4(Ipv4Addr::new(162, 159, 135, 232))
                ]
            );
            assert_eq!(ttl, 300);
        }

        #[test]
        fn wrong_id_is_ignored() {
            let q = build_query(1, "discord.com", 1).unwrap();
            let other = build_query(2, "discord.com", 1).unwrap();
            assert!(parse_response(&answer(&q, 0, &[[1, 2, 3, 4]]), &other, 1)
                .unwrap()
                .is_none());
        }

        #[test]
        fn wrong_question_is_ignored() {
            let q = build_query(7, "discord.com", 1).unwrap();
            let other = build_query(7, "example.com", 1).unwrap();
            assert!(parse_response(&answer(&other, 3, &[]), &q, 1)
                .unwrap()
                .is_none());
        }

        #[test]
        fn nxdomain() {
            let q = build_query(7, "yok.example", 1).unwrap();
            let e = parse_response(&answer(&q, 3, &[]), &q, 1).unwrap_err();
            assert!(e.is::<NxDomain>());
        }

        #[test]
        fn rejects_bad_names() {
            assert!(build_query(1, "a..b", 1).is_err());
        }
    }
}
