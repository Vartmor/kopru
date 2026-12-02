//! Discord'un yerel güncelleme deposu. Resmî manifestteki paket adreslerini
//! yerel aktarım adreslerine çevirir ve paket baytlarını olduğu gibi gönderir.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures_util::stream;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full, StreamBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::header::{self, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use reqwest::Url;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::proxy::{Proxy, Stats};

const MANIFEST: &str = "https://updates.discord.com/distributions/app/manifests/latest";
const MAX_MANIFEST: usize = 2 * 1024 * 1024;
const MAX_PACKAGES: usize = 4096;
type Body = UnsyncBoxBody<Bytes, reqwest::Error>;

pub struct UpdateRelay {
    repository: String,
    prefix: String,
    client: reqwest::Client,
    stats: Arc<Stats>,
    packages: Mutex<HashMap<usize, Url>>,
}

impl UpdateRelay {
    pub async fn start(proxy: &Proxy) -> Result<Arc<Self>> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("oturum kimliği: {e}"))?;
        let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let prefix = format!("/kopru-update/{token}/");
        let repository = format!("http://{addr}{prefix}");
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(crate::tls_config())
            .proxy(reqwest::Proxy::all(format!(
                "http://127.0.0.1:{}",
                proxy.port
            ))?)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(45))
            .build()?;
        let relay = Arc::new(Self {
            repository,
            prefix,
            client,
            stats: proxy.stats.clone(),
            packages: Mutex::new(HashMap::new()),
        });
        tokio::spawn(relay.clone().serve(listener));
        Ok(relay)
    }

    pub fn repository(&self) -> &str {
        &self.repository
    }

    async fn serve(self: Arc<Self>, listener: TcpListener) {
        let connections = Arc::new(Semaphore::new(32));
        loop {
            let (socket, _) = match listener.accept().await {
                Ok(socket) => socket,
                Err(error) => {
                    self.stats
                        .log("error", format!("Güncelleme aktarımı durdu: {error}"));
                    return;
                }
            };
            let Ok(slot) = connections.clone().try_acquire_owned() else {
                continue;
            };
            let relay = self.clone();
            tokio::spawn(async move {
                let _slot = slot;
                let service = service_fn(move |request| {
                    let relay = relay.clone();
                    async move { Ok::<_, Infallible>(relay.handle(request).await) }
                });
                let _ = http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(Duration::from_secs(5))
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(socket), service)
                    .await;
            });
        }
    }

    async fn handle(&self, request: Request<Incoming>) -> Response<Body> {
        let Some(path) = request.uri().path().strip_prefix(&self.prefix) else {
            return reply(StatusCode::NOT_FOUND);
        };
        if request.method() != Method::GET && request.method() != Method::HEAD {
            return reply(StatusCode::METHOD_NOT_ALLOWED);
        }

        let result =
            if path == "distributions/app/manifests/latest" && request.method() == Method::GET {
                self.manifest(request.uri().query()).await
            } else if let Some(id) = path
                .strip_prefix("package/")
                .and_then(|id| id.parse::<usize>().ok())
            {
                let package = self.packages.lock().unwrap().get(&id).cloned();
                let Some(package) = package else {
                    return reply(StatusCode::NOT_FOUND);
                };
                self.package(request, id, package).await
            } else {
                self.stats.log(
                    "warn",
                    "Discord güncelleyicisi desteklenmeyen bir yerel yol istedi",
                );
                return reply(StatusCode::NOT_FOUND);
            };

        match result {
            Ok(response) => response,
            Err(error) => {
                self.stats.log(
                    "error",
                    format!(
                        "Discord güncelleme aktarımı: {}",
                        crate::doh::short_error(&error)
                    ),
                );
                reply(StatusCode::BAD_GATEWAY)
            }
        }
    }

    async fn manifest(&self, query: Option<&str>) -> Result<Response<Body>> {
        self.stats.log(
            "info",
            "Discord güncelleyicisi manifesti Köprü üzerinden istedi",
        );
        let started = Instant::now();
        let mut upstream = Url::parse(MANIFEST)?;
        upstream.set_query(query);
        let mut response = self
            .client
            .get(upstream)
            .send()
            .await
            .map_err(|error| error.without_url())?
            .error_for_status()
            .map_err(|error| error.without_url())?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| error.without_url())?
        {
            anyhow::ensure!(
                bytes.len() + chunk.len() <= MAX_MANIFEST,
                "güncelleme manifesti çok büyük"
            );
            bytes.extend_from_slice(&chunk);
        }
        let mut manifest: Value =
            serde_json::from_slice(&bytes).context("Discord manifesti okunamadı")?;
        let mut packages = self.packages.lock().unwrap();
        let rewritten = rewrite_manifest(&mut manifest, &self.repository, &mut packages)?;
        anyhow::ensure!(
            rewritten > 0,
            "manifestte aktarılabilir resmî paket bulunamadı"
        );
        self.stats.log(
            "info",
            format!(
                "Güncelleme manifesti hazır · {rewritten} resmî paket · {} ms",
                started.elapsed().as_millis()
            ),
        );
        let mut output = Response::new(full(serde_json::to_vec(&manifest)?));
        output.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        Ok(output)
    }

    async fn package(
        &self,
        request: Request<Incoming>,
        id: usize,
        url: Url,
    ) -> Result<Response<Body>> {
        let head = request.method() == Method::HEAD;
        let mut upstream = self.client.request(request.method().clone(), url);
        for name in [header::RANGE, header::IF_RANGE] {
            if let Some(value) = request.headers().get(&name) {
                upstream = upstream.header(name, value);
            }
        }
        let response = upstream.send().await.map_err(|error| error.without_url())?;
        let status = response.status();
        if status.is_redirection() {
            anyhow::bail!("güncelleme paketi beklenmeyen yönlendirme döndürdü ({status})");
        }

        let length = response
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
        let download_length = response.content_length();
        self.stats.log(
            if status.is_success() { "info" } else { "warn" },
            format!(
                "Güncelleme paketi #{id} · {} · HTTP {}{}",
                request.method(),
                status.as_u16(),
                length.map_or(String::new(), |bytes| format!(" · {bytes} bayt"))
            ),
        );

        let mut output = Response::builder().status(status);
        for name in [
            header::CONTENT_TYPE,
            header::CONTENT_LENGTH,
            header::CONTENT_ENCODING,
            header::CONTENT_RANGE,
            header::ACCEPT_RANGES,
            header::ETAG,
            header::LAST_MODIFIED,
        ] {
            if let Some(value) = response.headers().get(&name) {
                output = output.header(name, value);
            }
        }

        let body = if head {
            full(Bytes::new())
        } else {
            let stats = self.stats.clone();
            let chunks = stream::try_unfold(
                (response, 0usize, stats),
                move |(mut response, count, stats)| async move {
                    match response.chunk().await {
                        Ok(Some(bytes)) => {
                            let count = count + bytes.len();
                            if download_length == Some(count as u64) {
                                stats.log(
                                    "info",
                                    format!("Güncelleme paketi #{id} aktarıldı · {count} bayt"),
                                );
                            }
                            Ok(Some((Frame::data(bytes), (response, count, stats))))
                        }
                        Ok(None) => {
                            if download_length.is_none() {
                                stats.log(
                                    "info",
                                    format!("Güncelleme paketi #{id} aktarıldı · {count} bayt"),
                                );
                            }
                            Ok(None)
                        }
                        Err(error) => {
                            stats.log(
                                "warn",
                                format!("Güncelleme paketi #{id} yarıda kesildi · {count} bayt"),
                            );
                            Err(error.without_url())
                        }
                    }
                },
            );
            StreamBody::new(chunks).boxed_unsync()
        };
        Ok(output.body(body)?)
    }
}

fn full(body: impl Into<Bytes>) -> Body {
    Full::new(body.into())
        .map_err(|never| match never {})
        .boxed_unsync()
}

fn reply(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(full(Bytes::new()));
    *response.status_mut() = status;
    response
}

fn official_package(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.path().starts_with("/distro/")
        && url.host_str().is_some_and(|host| {
            ["discordapp.net", "discord.com", "discordapp.com"]
                .iter()
                .any(|domain| {
                    host == *domain
                        || host
                            .strip_suffix(domain)
                            .is_some_and(|label| label.ends_with('.'))
                })
        })
}

fn rewrite_manifest(
    value: &mut Value,
    repository: &str,
    packages: &mut HashMap<usize, Url>,
) -> Result<usize> {
    let count = match value {
        Value::Object(fields) => {
            let mut count = 0;
            if fields.contains_key("package_sha256") {
                if let Some(Value::String(link)) = fields.get_mut("url") {
                    let url = Url::parse(link).context("geçersiz resmî güncelleme adresi")?;
                    anyhow::ensure!(
                        official_package(&url),
                        "beklenmeyen güncelleme paketi adresi"
                    );
                    let existing = packages
                        .iter()
                        .find_map(|(id, found)| (found == &url).then_some(*id));
                    let id = match existing {
                        Some(id) => id,
                        None => {
                            anyhow::ensure!(
                                packages.len() < MAX_PACKAGES,
                                "yerel güncelleme listesi doldu"
                            );
                            let id = packages.len();
                            packages.insert(id, url);
                            id
                        }
                    };
                    *link = format!("{repository}package/{id}");
                    count += 1;
                }
            }
            for field in fields.values_mut() {
                count += rewrite_manifest(field, repository, packages)?;
            }
            count
        }
        Value::Array(values) => {
            let mut count = 0;
            for value in values {
                count += rewrite_manifest(value, repository, packages)?;
            }
            count
        }
        _ => 0,
    };
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rewrites_only_package_urls_and_keeps_hash_and_previous_routes() {
        let original = json!({
            "full":{"url":"https://stable.dl2.discordapp.net/distro/full.distro","package_sha256":"original"},
            "modules":{"core":{"deltas":[{"url":"https://dl.discordapp.net/distro/part.distro","package_sha256":"delta"}]}},
            "other":{"url":"https://discord.com/info"}
        });
        let mut manifest = original.clone();
        let mut packages = HashMap::new();
        assert_eq!(
            rewrite_manifest(&mut manifest, "http://127.0.0.1/token/", &mut packages).unwrap(),
            2
        );
        assert_eq!(manifest["full"]["package_sha256"], "original");
        assert_eq!(manifest["other"], original["other"]);
        assert!(manifest["full"]["url"]
            .as_str()
            .unwrap()
            .starts_with("http://127.0.0.1/token/package/"));
        assert_eq!(
            rewrite_manifest(
                &mut original.clone(),
                "http://127.0.0.1/token/",
                &mut packages
            )
            .unwrap(),
            2
        );
        assert_eq!(packages.len(), 2);
    }

    #[test]
    fn rejects_non_discord_package_hosts() {
        for url in [
            "http://dl.discordapp.net/distro/file",
            "https://fake-discordapp.net/distro/file",
            "https://dl.discordapp.net@evil.test/distro/file",
            "https://127.0.0.1/distro/file",
        ] {
            let mut manifest = json!({"url": url, "package_sha256": "original"});
            assert!(
                rewrite_manifest(&mut manifest, "http://localhost/", &mut HashMap::new()).is_err()
            );
        }
    }
}
