//! A relay whose connections can be frozen.

use std::sync::{Arc, Mutex};

/// A plain TCP relay whose open connections can be blackholed: `freeze` makes every connection
/// open at that moment drop bytes both ways without closing; later connections forward normally.
pub struct BlackholeRelay {
    pub url: String,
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
    pub fn freeze(&self) {
        for frozen in self.open.lock().unwrap().iter() {
            frozen.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    pub fn accepts(&self) -> usize {
        self.accepts.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub fn sent(&self) -> usize {
        self.sent.load(std::sync::atomic::Ordering::SeqCst)
    }
}

pub async fn blackhole_relay(target: &str) -> BlackholeRelay {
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
