//! Arayüzsüz köprü: test ve hata ayıklama için.
//! Kullanım: kopru-proxy [port] [--test | --test-windows | --dns | --issuer ip:port | --install | --state]

use kopru_core::{
    init_crypto,
    proxy::{Proxy, DEFAULT_PORT},
    self_test,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_crypto();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let port = args
        .iter()
        .find_map(|a| a.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    if args.iter().any(|a| a == "--state") {
        let st = kopru_core::discord::state(port);
        println!("{}", serde_json::to_string(&st)?);
        return Ok(());
    }
    let proxy = Proxy::start(port).await?;
    if args.iter().any(|a| a == "--install") {
        let progress = std::sync::Arc::new(kopru_core::install::InstallProgress::default());
        let p2 = progress.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                let s = p2.get();
                eprintln!("{} {}/{}", s.phase, s.downloaded, s.total);
            }
        });
        let r = kopru_core::install::install(proxy.port, &progress).await;
        println!("{}", serde_json::to_string(&progress.get())?);
        std::process::exit(if r.is_ok() { 0 } else { 1 });
    }
    if let Some(i) = args.iter().position(|a| a == "--issuer") {
        let addr: std::net::SocketAddr = args
            .get(i + 1)
            .map(|s| s.as_str())
            .unwrap_or("1.1.1.1:443")
            .parse()?;
        println!(
            "{addr} sertifikasını veren: {:#}",
            match kopru_core::tls::peer_issuer(addr).await {
                Ok(s) => s,
                Err(e) => format!("hata: {e:#}"),
            }
        );
        return Ok(());
    }
    if args.iter().any(|a| a == "--dns") {
        for p in proxy.doh.check_all("discord.com").await {
            println!(
                "{} {:<13} {:>5} ms  {}",
                if p.ok { "✓" } else { "✗" },
                p.name,
                p.ms,
                p.detail
            );
        }
        return Ok(());
    }
    let windows_test = args.iter().any(|a| a == "--test-windows");
    if windows_test || args.iter().any(|a| a == "--test") {
        let r = if windows_test {
            kopru_core::self_test_for(&proxy, Some("stable")).await?
        } else {
            self_test(&proxy).await?
        };
        println!("{}", serde_json::to_string_pretty(&r)?);
        std::process::exit(if r.ok() { 0 } else { 1 });
    }
    println!("socks5://127.0.0.1:{0}  http://127.0.0.1:{0}", proxy.port);
    tokio::signal::ctrl_c().await?;
    Ok(())
}
