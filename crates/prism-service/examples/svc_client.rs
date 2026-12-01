//! Talks to the installed TUN service the way Prism does, for live tests
//! (install the service with `--gui` pointing at this binary).
//!   svc_client status
//!   svc_client start <kind> <config file> [--kill-switch]
//!   svc_client stop
//! Prints the service's JSON response; exits 1 when it isn't ok.

#[cfg(target_os = "macos")]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    use prism_service::Request;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let req = match args.first().map(String::as_str) {
        Some("status") => Request::Status,
        Some("stop") => Request::Stop,
        Some("start") if args.len() >= 3 => Request::Start {
            core: args[1].clone(),
            config: std::fs::read_to_string(&args[2])?,
            files: Default::default(),
            kill_switch: args.iter().any(|a| a == "--kill-switch"),
            tailscale: false,
            kill_switch_apps: vec![],
            recovery: false,
        },
        _ => anyhow::bail!("usage: svc_client status | start <kind> <config> [--kill-switch] | stop"),
    };
    let r = prism_service::client::request(&req).await?;
    println!("{}", serde_json::to_string(&r)?);
    if !r.ok {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {}
