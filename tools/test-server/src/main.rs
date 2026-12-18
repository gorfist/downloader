//! Run the test server standalone: `cargo run -p test-server -- [port]`.

#[tokio::main]
async fn main() {
    let port = std::env::args().nth(1).unwrap_or_else(|| "8899".into());
    let server = test_server::TestServer::start_on(&format!("127.0.0.1:{port}")).await;
    println!("test server listening on http://{}", server.addr);
    println!(
        "try: {}",
        server.url("/f/big.bin?size=209715200&rate=1048576")
    );
    tokio::signal::ctrl_c().await.ok();
}
