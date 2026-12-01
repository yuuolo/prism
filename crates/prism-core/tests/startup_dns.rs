//! Provider downloads while a core is built use the profile's DNS module,
//! not the system resolver (which a kill switch keeps from getting out).

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const HOST: &str = "provider.prism-test.invalid";

#[tokio::test]
async fn provider_download_resolves_with_the_dns_module() {
    // Only `hosts` maps it to the test server; the system resolver fails, or
    // (under a fake-ip DNS) gives some other address.
    let system = tokio::net::lookup_host((HOST, 80)).await.map(|a| a.map(|s| s.ip()).collect::<Vec<_>>()).unwrap_or_default();
    assert!(!system.iter().any(|ip| ip.is_loopback()), "{system:?}");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        loop {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf).await;
            let body = "proxies:\n  - {name: from-provider, type: socks5, server: 127.0.0.1, port: 1}\n";
            let reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            let _ = s.write_all(reply.as_bytes()).await;
        }
    });

    let home = std::env::temp_dir().join(format!("prism-startup-dns-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let raw = format!(
        "proxies: []\n\
         dns: {{enable: true, nameserver: [127.0.0.1]}}\n\
         hosts: {{{HOST}: 127.0.0.1}}\n\
         proxy-providers:\n  sub: {{type: http, url: 'http://{HOST}:{port}/sub', path: ./sub.yaml, interval: 0}}\n\
         proxy-groups: [{{name: G, type: select, use: [sub]}}]\n\
         rules: ['MATCH,G']\n"
    );
    let core = prism_core::build(prism_core::config::parse_any(&raw).unwrap(), &home, &prism_core::BuildEnv::standalone()).await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(&home);

    assert_eq!(core.proxy_providers[0].proxies, ["from-provider"], "warnings: {:?}", core.warnings);
}
