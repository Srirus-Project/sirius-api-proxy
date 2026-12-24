//! Start and stop of a service around its workers.

use crate::cli::service::Service;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

const LIMIT: Duration = Duration::from_secs(30);

fn service(listen: std::net::SocketAddr) -> Service {
    Service {
        name: "test",
        listen,
        router: axum::Router::new(),
        tls: None,
    }
}

#[tokio::test]
async fn a_service_asks_its_workers_to_stop_and_waits_for_them() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let (running, started) = oneshot::channel();
    let (stop, stopped) = oneshot::channel::<()>();
    let written = order.clone();
    let service = service("127.0.0.1:0".parse().unwrap()).run(
        move |stopping| {
            let worker = |name: &'static str, delay: Duration| {
                let (mut stopping, order) = (stopping.clone(), written.clone());
                tokio::spawn(async move {
                    stopping.wait_for(|stop| *stop).await.unwrap();
                    tokio::time::sleep(delay).await;
                    order.lock().unwrap().push(name);
                })
            };
            running.send(()).unwrap();
            vec![
                worker("slow", Duration::from_millis(50)),
                worker("quick", Duration::ZERO),
            ]
        },
        async { stopped.await.unwrap() },
    );
    let service = tokio::time::timeout(LIMIT, service);
    let asked = async {
        started.await.unwrap();
        assert!(order.lock().unwrap().is_empty(), "nobody asked to stop");
        stop.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(service, asked);
    result.unwrap().unwrap();
    assert_eq!(*order.lock().unwrap(), ["quick", "slow"]);
}

#[tokio::test]
async fn a_service_without_its_port_starts_no_worker() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let result = service(taken.local_addr().unwrap())
        .run(
            |_| panic!("a worker was started"),
            std::future::pending::<()>(),
        )
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn a_service_that_was_asked_to_stop_before_it_listens_starts_nothing() {
    // Taking the port would fail.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    service(taken.local_addr().unwrap())
        .run(|_| panic!("a worker was started"), std::future::ready(()))
        .await
        .unwrap();
}
