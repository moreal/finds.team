use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use rustls::ServerConfig;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio_rustls::TlsAcceptor;

use super::support::*;

/// Terminates HTTPS, which browsers require for Passkeys, with a certificate that only this test accepts.
async fn serve_https(listener: TcpListener, server: String) {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let certified = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key.into())
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    loop {
        let (client, _) = listener.accept().await.unwrap();
        let (acceptor, server) = (acceptor.clone(), server.clone());
        tokio::spawn(async move {
            let mut client = acceptor.accept(client).await?;
            let mut server = TcpStream::connect(server).await?;
            copy_bidirectional(&mut client, &mut server).await
        });
    }
}

async fn expect(output: &mut Lines<BufReader<ChildStdout>>, line: &str) {
    let next = tokio::time::timeout(Duration::from_secs(60), output.next_line()).await;
    assert_eq!(next.expect("the browser stopped responding").unwrap().as_deref(), Some(line));
}

async fn send(input: &mut ChildStdin, line: &str) {
    input.write_all(format!("{line}\n").as_bytes()).await.unwrap();
}

#[tokio::test]
#[ignore = "needs Node, the frontend dependencies and Playwright's Chromium"]
async fn a_real_browser_enrolls_signs_in_and_recovers() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("https://localhost:{}", listener.local_addr().unwrap().port());
    let server = Server::with_settings(&[&format!("finds.security.allowed-origins={origin}")]).await;
    tokio::spawn(serve_https(listener, server.url.strip_prefix("http://").unwrap().to_owned()));

    let email = new_email();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../frontend/e2e/authentication-smoke.mjs");
    let mut browser = Command::new("node")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = browser.stdin.take().unwrap();
    let mut output = BufReader::new(browser.stdout.take().unwrap()).lines();
    send(&mut input, &json!({ "origin": origin, "email": email }).to_string()).await;
    for flow in ["enrollment", "recovery"] {
        expect(&mut output, &format!("otp:{flow}")).await;
        send(&mut input, &server.code(&email).await).await;
    }
    expect(&mut output, "passed").await;
    assert!(browser.wait().await.unwrap().success());
}
