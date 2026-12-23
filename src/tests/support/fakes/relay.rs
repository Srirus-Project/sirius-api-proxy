//! A CONNECT proxy and a relay whose connections can be frozen.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

pub(crate) struct TunnelProxy {
    pub(crate) url: String,
    pub(crate) seen: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TunnelProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) async fn tunnel_proxy(response: Vec<u8>, forward: bool, delay: Duration) -> TunnelProxy {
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

/// A plain TCP relay whose open connections can be blackholed: `freeze` makes every connection
/// open at that moment drop bytes both ways without closing; later connections forward normally.
pub(crate) struct BlackholeRelay {
    pub(crate) url: String,
    accepts: Arc<std::sync::atomic::AtomicUsize>,
    /// Client-to-server bytes read, forwarded or not.
    sent: Arc<std::sync::atomic::AtomicUsize>,
    open: Arc<Mutex<Vec<Arc<std::sync::atomic::AtomicBool>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for BlackholeRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl BlackholeRelay {
    pub(crate) fn freeze(&self) {
        for frozen in self.open.lock().unwrap().iter() {
            frozen.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    pub(crate) fn accepts(&self) -> usize {
        self.accepts.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub(crate) fn sent(&self) -> usize {
        self.sent.load(std::sync::atomic::Ordering::SeqCst)
    }
}

pub(crate) async fn blackhole_relay(target: &str) -> BlackholeRelay {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    async fn pump(
        mut from: impl AsyncRead + Unpin,
        mut to: impl AsyncWrite + Unpin,
        frozen: Arc<AtomicBool>,
        count: Option<Arc<AtomicUsize>>,
    ) {
        let mut buffer = vec![0; 16384];
        while let Ok(n @ 1..) = from.read(&mut buffer).await {
            if let Some(count) = &count {
                count.fetch_add(n, Ordering::SeqCst);
            }
            if !frozen.load(Ordering::SeqCst) && to.write_all(&buffer[..n]).await.is_err() {
                return;
            }
        }
    }
    let target: std::net::SocketAddr = target.strip_prefix("http://").unwrap().parse().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let accepts = Arc::new(AtomicUsize::new(0));
    let sent = Arc::new(AtomicUsize::new(0));
    let open = Arc::new(Mutex::new(Vec::new()));
    let (accepted, counted, registered) = (accepts.clone(), sent.clone(), open.clone());
    let task = tokio::spawn(async move {
        loop {
            let (client, _) = listener.accept().await.unwrap();
            accepted.fetch_add(1, Ordering::SeqCst);
            let frozen = Arc::new(AtomicBool::new(false));
            registered.lock().unwrap().push(frozen.clone());
            let upstream = tokio::net::TcpStream::connect(target).await.unwrap();
            let (client_read, client_write) = client.into_split();
            let (upstream_read, upstream_write) = upstream.into_split();
            tokio::spawn(pump(
                client_read,
                upstream_write,
                frozen.clone(),
                Some(counted.clone()),
            ));
            tokio::spawn(pump(upstream_read, client_write, frozen, None));
        }
    });
    BlackholeRelay {
        url,
        accepts,
        sent,
        open,
        task,
    }
}
