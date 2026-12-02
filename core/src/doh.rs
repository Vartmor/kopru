//! DNS-over-HTTPS çözümleyici. Sistem DNS'i Discord alan adlarını
//! çözmediği (ya da yanlış çözdüğü) için tüm adlar DoH ile çözülür.
//! Sağlayıcılara IP adresiyle bağlanılır; böylece DoH'nin kendisi için
//! DNS gerekmez ve SNI gönderilmez.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};

/// Alan adı gerçekten yok: diğer sağlayıcıları ya da sistem DNS'ini denemenin anlamı yok.
#[derive(Debug)]
pub struct NxDomain(pub String);

impl std::fmt::Display for NxDomain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} diye bir alan adı yok", self.0)
    }
}

impl std::error::Error for NxDomain {}
use serde::Deserialize;

struct Provider {
    name: &'static str,
    url: &'static str,
}

const PROVIDERS: &[Provider] = &[
    Provider { name: "Cloudflare", url: "https://1.1.1.1/dns-query" },
    Provider { name: "Google", url: "https://8.8.8.8/resolve" },
    Provider { name: "Cloudflare (yedek)", url: "https://1.0.0.1/dns-query" },
    Provider { name: "Google (yedek)", url: "https://8.8.4.4/resolve" },
];

#[derive(Deserialize)]
struct DohAnswer {
    #[serde(rename = "type")]
    ty: u16,
    data: String,
    #[serde(rename = "TTL", default)]
    ttl: u64,
}

#[derive(Deserialize)]
struct DohResponse {
    #[serde(rename = "Status")]
    status: u32,
    #[serde(rename = "Answer", default)]
    answer: Vec<DohAnswer>,
}

pub struct Doh {
    client: reqwest::Client,
    cache: Mutex<HashMap<String, (Vec<IpAddr>, Instant)>>,
    preferred: AtomicUsize,
}

impl Doh {
    pub fn new() -> Result<Self> {
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(crate::tls_config())
            .no_proxy()
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(6))
            .build()?;
        Ok(Self { client, cache: Mutex::new(HashMap::new()), preferred: AtomicUsize::new(0) })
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
        let mut last_err = anyhow!("DoH sağlayıcısı yok");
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
                Err(e) => last_err = e.context(PROVIDERS[idx].name),
            }
        }
        Err(last_err)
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
        let resp: DohResponse = self
            .client
            .get(p.url)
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
            bail!("DoH hata kodu {}", resp.status);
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
