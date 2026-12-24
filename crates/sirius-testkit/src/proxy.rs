//! A CONNECT proxy.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

/// A running proxy with the head of each request. It ends with this value.
pub struct TunnelProxy {
    pub url: String,
    pub seen: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TunnelProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Answers each request with `response` after `delay` and then connects it, if `forward` is set, to
/// the loopback address it asked for.
pub async fn tunnel_proxy(response: Vec<u8>, forward: bool, delay: Duration) -> TunnelProxy {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let requests = seen.clone();
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let response = response.clone();
            let requests = requests.clone();
            tokio::spawn(async move {
                let mut bytes = vec![];
                while bytes.len() < 16384 && !bytes.ends_with(b"\r\n\r\n") {
                    let Ok(byte) = stream.read_u8().await else {
                        return;
                    };
                    bytes.push(byte);
                }
                let header = String::from_utf8(bytes).unwrap();
                requests.lock().unwrap().push(header.clone());
                tokio::time::sleep(delay).await;
                if stream.write_all(&response).await.is_err() {
                    return;
                }
                if forward {
                    let address: std::net::SocketAddr =
                        header.split_whitespace().nth(1).unwrap().parse().unwrap();
                    assert!(address.ip().is_loopback());
                    let mut upstream = tokio::net::TcpStream::connect(address).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
                }
            });
        }
    });
    TunnelProxy { url, seen, task }
}
