pub mod desync;
pub mod discord;
pub mod doh;
pub mod install;
pub mod proxy;

use std::time::{Duration, Instant};

use serde::Serialize;

/// rustls için şifreleme sağlayıcısını kurar; uygulama başında bir kez çağrılmalı.
pub fn init_crypto() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Her platformda aynı davranan TLS ayarı: rustls'in kendi doğrulayıcısı ve
/// gömülü Mozilla kök sertifikaları. (İşletim sisteminin doğrulayıcısı
/// Windows'ta IP adresiyle bağlanılan DoH sunucularını reddedebiliyor.)
pub fn tls_config() -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut cfg = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("TLS sürümleri")
    .with_root_certificates(roots)
    .with_no_client_auth();
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    cfg
}

#[derive(Debug, Serialize)]
pub struct TestReport {
    pub dns_ok: bool,
    pub dns_ms: u64,
    pub dns_provider: String,
    pub https_ok: bool,
    pub https_ms: u64,
    pub error: Option<String>,
}

/// discord.com'u DoH ile çözer ve köprü üzerinden Discord API'sine istek atar.
pub async fn self_test(proxy: &proxy::Proxy) -> TestReport {
    let mut r = TestReport {
        dns_ok: false,
        dns_ms: 0,
        dns_provider: String::new(),
        https_ok: false,
        https_ms: 0,
        error: None,
    };
    let t = Instant::now();
    match proxy.doh.resolve("discord.com").await {
        Ok(_) => r.dns_ok = true,
        Err(e) => r.error = Some(format!("DNS: {e:#}")),
    }
    r.dns_ms = t.elapsed().as_millis() as u64;
    r.dns_provider = proxy.doh.provider_name().to_string();

    let t = Instant::now();
    let res = async {
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(tls_config())
            .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{}", proxy.port))?)
            .timeout(Duration::from_secs(12))
            .build()?;
        let resp = client.get("https://discord.com/api/v9/gateway").send().await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() || !body.contains("gateway") {
            anyhow::bail!("beklenmeyen yanıt: {status}");
        }
        anyhow::Ok(())
    }
    .await;
    r.https_ms = t.elapsed().as_millis() as u64;
    match res {
        Ok(()) => r.https_ok = true,
        Err(e) => {
            let msg = format!("HTTPS: {e:#}");
            r.error = Some(match r.error.take() {
                Some(prev) => format!("{prev}; {msg}"),
                None => msg,
            })
        }
    }
    r
}
