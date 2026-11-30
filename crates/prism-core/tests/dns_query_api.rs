//! DNS diagnostics use real local packets, never the host's resolver or TUN.
use std::{sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::Duration};
use prism_core::{api, config, dns::wire, hub::{Hub, Source}};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn request(address: std::net::SocketAddr, name: &str, kind: &str) -> serde_json::Value {
    let mut socket = tokio::net::TcpStream::connect(address).await.unwrap();
    socket.write_all(format!("GET /dns/query?name={name}&type={kind} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer diagnostic-test\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut response = Vec::new(); socket.read_to_end(&mut response).await.unwrap();
    assert!(response.starts_with(b"HTTP/1.1 200"));
    let body = response.windows(4).position(|s| s == b"\r\n\r\n").unwrap() + 4;
    serde_json::from_slice(&response[body..]).unwrap()
}

#[tokio::test]
async fn distinguishes_nodata_nxdomain_and_upstream_failure_and_preserves_ttl() {
    let dns = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let dns_address = dns.local_addr().unwrap();
    let queries = Arc::new(AtomicUsize::new(0)); let counted = queries.clone();
    let upstream = tokio::spawn(async move {
        let mut buffer = [0; 4096];
        loop {
            let (size, peer) = dns.recv_from(&mut buffer).await.unwrap();
            counted.fetch_add(1, Ordering::SeqCst);
            let name = wire::question(&buffer[..size]).unwrap().0.name;
            let (code, answers) = match name.as_str() {
                "answer.test" => (wire::RCODE_NOERROR, vec![("203.0.113.9".parse().unwrap(), 17)]),
                "nodata.test" => (wire::RCODE_NOERROR, vec![]),
                "missing.test" => (wire::RCODE_NXDOMAIN, vec![]),
                _ => (wire::RCODE_SERVFAIL, vec![]),
            };
            let packet = wire::response(&buffer[..size], code, &answers).unwrap();
            dns.send_to(&packet, peer).await.unwrap();
        }
    });
    let raw = format!("secret: diagnostic-test\nproxies: []\nrules: ['MATCH,DIRECT']\ndns:\n  enable: true\n  ipv6: false\n  enhanced-mode: fake-ip\n  nameserver: ['{dns_address}']\n");
    let hub = Hub::new(Source::default(), std::env::temp_dir(), config::parse_any(&raw).unwrap()).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, api::router(hub)).await.unwrap(); });
    let answer = request(address, "answer.test", "A").await;
    assert_eq!(answer["Status"], 0); assert_eq!(answer["Answer"][0]["data"], "203.0.113.9");
    assert_eq!(answer["Answer"][0]["TTL"], 17, "diagnostics must preserve the actual TTL");
    let nodata = request(address, "nodata.test", "A").await;
    assert_eq!(nodata["Status"], 0); assert!(nodata["Answer"].as_array().unwrap().is_empty());
    let missing = request(address, "missing.test", "A").await;
    assert_eq!(missing["Status"], 3);
    let failure = request(address, "failure.test", "A").await;
    assert_eq!(failure["Status"], 2); assert!(failure.get("Error").is_some());
    let before = queries.load(Ordering::SeqCst);
    let disabled = request(address, "blocked-v6.test", "AAAA").await;
    assert_eq!(disabled["Status"], 0); assert!(disabled["Answer"].as_array().unwrap().is_empty());
    assert_eq!(queries.load(Ordering::SeqCst), before, "AAAA disabled must not cause a DNS request or be mislabeled NXDOMAIN");
    server.abort(); upstream.abort();
    let _ = tokio::time::timeout(Duration::from_secs(1), server).await;
}
