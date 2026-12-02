pub mod desync;
pub mod discord;
pub mod doh;
pub mod install;
pub mod proxy;
pub mod tls;
pub mod update_relay;
pub mod update_profile;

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

#[derive(Clone, Serialize)]
pub struct TestReport {
    pub dns_ok: bool,
    pub dns_ms: u64,
    pub dns_provider: String,
    pub gateway: EndpointCheck,
    pub updates: Option<EndpointCheck>,
    pub error: Option<String>,
    pub providers: Vec<doh::ProviderCheck>,
}

impl TestReport {
    pub fn ok(&self) -> bool {
        self.dns_ok && self.gateway.ok && self.updates.as_ref().is_none_or(|check| check.ok)
    }
}

#[derive(Clone, Serialize)]
pub struct EndpointCheck {
    pub ok: bool,
    pub ms: u64,
    pub error: Option<String>,
}

async fn probe(request: impl std::future::Future<Output = anyhow::Result<()>>) -> EndpointCheck {
    let start = Instant::now();
    let result = request.await;
    EndpointCheck {
        ok: result.is_ok(),
        ms: start.elapsed().as_millis() as u64,
        error: result.err().map(|error| doh::short_error(&error)),
    }
}

async fn check_windows_updates(client: &reqwest::Client, channel: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    let manifest: serde_json::Value = client
        .get("https://updates.discord.com/distributions/app/manifests/latest")
        .query(&[("channel", channel), ("platform", "win"), ("arch", "x64")])
        .send()
        .await
        .context("güncelleme manifesti")?
        .error_for_status()?
        .json()
        .await?;
    let url = manifest
        .pointer("/modules/discord_desktop_core/full/url")
        .or_else(|| manifest.pointer("/full/url"))
        .and_then(|value| value.as_str())
        .context("manifestte güncelleme paketi bulunamadı")?;
    let url = reqwest::Url::parse(url).context("geçersiz güncelleme paketi adresi")?;
    anyhow::ensure!(
        url.scheme() == "https"
            && url.host_str().is_some_and(|host| {
                host == "discordapp.net"
                    || host.ends_with(".discordapp.net")
                    || host == "discord.com"
                    || host.ends_with(".discord.com")
                    || host == "discordapp.com"
                    || host.ends_with(".discordapp.com")
            }),
        "beklenmeyen güncelleme paketi sunucusu"
    );
    client
        .head(url)
        .send()
        .await
        .context("güncelleme paketi")?
        .error_for_status()?;
    Ok(())
}

/// Windows'ta Discord API ile güncelleme sunucularını ayrı ayrı sınar.
pub async fn self_test(proxy: &proxy::Proxy) -> anyhow::Result<TestReport> {
    #[cfg(windows)]
    let channel = Some(discord::windows_update_channel());
    #[cfg(not(windows))]
    let channel = None;
    self_test_for(proxy, channel).await
}

/// Windows güncelleme rotasını başka bir platformdan da teşhis edebilmek için.
pub async fn self_test_for(
    proxy: &proxy::Proxy,
    windows_channel: Option<&str>,
) -> anyhow::Result<TestReport> {
    let t = Instant::now();
    let dns = proxy.doh.resolve("discord.com").await;
    let dns_ms = t.elapsed().as_millis() as u64;
    let dns_provider = proxy.doh.provider_name().to_string();

    let client = reqwest::Client::builder()
        .tls_backend_preconfigured(tls_config())
        .proxy(reqwest::Proxy::all(format!(
            "http://127.0.0.1:{}",
            proxy.port
        ))?)
        .timeout(Duration::from_secs(12))
        .build()?;
    let gateway = probe(async {
        let info: serde_json::Value = client
            .get("https://discord.com/api/v9/gateway")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        anyhow::ensure!(
            info["url"]
                .as_str()
                .is_some_and(|url| url.starts_with("wss://")),
            "beklenmeyen sunucu yanıtı"
        );
        Ok(())
    });
    let updates = async {
        match windows_channel {
            Some(channel) => Some(probe(check_windows_updates(&client, channel)).await),
            None => None,
        }
    };
    let (gateway, updates) = tokio::join!(gateway, updates);

    let mut errors = Vec::new();
    if let Err(error) = &dns {
        errors.push(format!("DNS: {error}"));
    }
    if let Some(error) = &gateway.error {
        errors.push(format!("Discord API: {error}"));
    }
    if let Some(error) = updates.as_ref().and_then(|check| check.error.as_ref()) {
        errors.push(format!("Discord güncellemesi: {error}"));
    }
    let mut report = TestReport {
        dns_ok: dns.is_ok(),
        dns_ms,
        dns_provider,
        gateway,
        updates,
        error: (!errors.is_empty()).then(|| errors.join("\n")),
        providers: Vec::new(),
    };
    if !report.ok() || proxy.doh.using_udp() {
        report.providers = proxy.doh.check_all("discord.com").await;
    }
    Ok(report)
}
