pub mod desync;
pub mod discord;
pub mod doh;
pub mod install;
pub mod proxy;
pub mod tls;

use std::time::{Duration, Instant};

use serde::Serialize;

/// rustls için şifreleme sağlayıcısını kurar; uygulama başında bir kez çağrılmalı.
pub fn init_crypto() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Köprünün kendi HTTPS istekleri için TLS ayarı (bkz. `tls` modülü).
pub fn tls_config() -> rustls::ClientConfig {
    tls::client_config()
}

#[derive(Serialize)]
pub struct TestReport {
    pub dns_ok: bool,
    pub dns_ms: u64,
    pub dns_provider: String,
    pub https_ok: bool,
    pub https_ms: u64,
    pub error: Option<String>,
    /// Sorun varsa: her DNS sağlayıcısının ayrı sonucu
    pub providers: Vec<doh::ProviderCheck>,
}

/// discord.com'u köprünün DNS çözümleyicisiyle çözer ve köprü üzerinden Discord API'sine istek atar.
pub async fn self_test(proxy: &proxy::Proxy) -> TestReport {
    let mut r = TestReport {
        dns_ok: false,
        dns_ms: 0,
        dns_provider: String::new(),
        https_ok: false,
        https_ms: 0,
        error: None,
        providers: Vec::new(),
    };
    let t = Instant::now();
    match proxy.doh.resolve("discord.com").await {
        Ok(_) => r.dns_ok = true,
        Err(e) => r.error = Some(format!("DNS: {e}")),
    }
    r.dns_ms = t.elapsed().as_millis() as u64;
    r.dns_provider = proxy.doh.provider_name().to_string();

    let t = Instant::now();
    let res = async {
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(tls_config())
            .proxy(reqwest::Proxy::all(format!(
                "http://127.0.0.1:{}",
                proxy.port
            ))?)
            .timeout(Duration::from_secs(12))
            .build()?;
        let resp = client
            .get("https://discord.com/api/v9/gateway")
            .send()
            .await?;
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
            let msg = format!("Discord: {}", doh::short_error(&e));
            r.error = Some(match r.error.take() {
                Some(prev) => format!("{prev}; {msg}"),
                None => msg,
            })
        }
    }

    if !r.dns_ok || !r.https_ok || proxy.doh.using_udp() {
        r.providers = proxy.doh.check_all("discord.com").await;
    }
    r
}
