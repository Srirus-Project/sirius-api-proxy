//! Start and stop of a service around its workers.

use crate::cli::service::Service;
use sirius_http::endpoints::Endpoint;
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::{oneshot, Notify},
    task::JoinHandle,
};

const LIMIT: Duration = Duration::from_secs(30);

fn service(listen: SocketAddr) -> Service {
    Service {
        name: "test",
        listen,
        router: axum::Router::new(),
        internal: None,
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
async fn a_service_without_its_second_port_starts_no_worker_and_names_it() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let listen = taken.local_addr().unwrap();
    let service = Service {
        internal: Some(Endpoint {
            listen,
            router: axum::Router::new(),
        }),
        ..service("127.0.0.1:0".parse().unwrap())
    };
    let started = |_| panic!("a worker was started");
    let result = service.run(started, std::future::pending::<()>()).await;
    let refused = result.unwrap_err().to_string();
    assert!(
        refused.starts_with(&format!("cannot use {listen}: ")),
        "{refused}"
    );
}

/// Runs a service with `internal` at a second port. Both ports are free ones. Another test can take one
/// of them first, and then the start is tried again.
async fn with_two_ports(
    internal: axum::Router,
) -> (
    [SocketAddr; 2],
    oneshot::Sender<()>,
    JoinHandle<Result<(), String>>,
) {
    for _ in 0..5 {
        // Taken together, so that they differ.
        let free = [(); 2].map(|()| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
        let [listen, second] = free.map(|listener| listener.local_addr().unwrap());
        let service = Service {
            internal: Some(Endpoint {
                listen: second,
                router: internal.clone(),
            }),
            ..service(listen)
        };
        let (stop, stopped) = oneshot::channel::<()>();
        let (running, started) = oneshot::channel();
        let run = tokio::spawn(async move {
            let start = |_| {
                running.send(()).unwrap();
                Vec::new()
            };
            let result = service.run(start, async { stopped.await.unwrap() });
            result.await.map_err(|error| error.to_string())
        });
        // The workers start when both ports are taken, and otherwise never.
        if started.await.is_ok() {
            return ([listen, second], stop, run);
        }
    }
    panic!("no free port");
}

/// A request that has begun at the one port is answered, while nobody gets into either of them.
#[tokio::test]
async fn both_ports_are_closed_at_once_and_their_requests_are_answered() {
    let (entered, waiting) = oneshot::channel::<()>();
    let entered = Arc::new(Mutex::new(Some(entered)));
    let go = Arc::new(Notify::new());
    let held = go.clone();
    let slow = axum::Router::new().route(
        "/slow",
        axum::routing::get(move || {
            let (entered, held) = (entered.clone(), held.clone());
            async move {
                let entered = entered.lock().unwrap().take();
                entered.unwrap().send(()).unwrap();
                held.notified().await;
                "answered"
            }
        }),
    );
    let test = async {
        let (ports, stop, running) = with_two_ports(slow).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let request = client.get(format!("http://{}/slow", ports[1])).send();
        let answer = tokio::spawn(async { request.await.unwrap().text().await.unwrap() });
        waiting.await.unwrap();
        for port in ports {
            TcpStream::connect(port).await.unwrap();
        }
        stop.send(()).unwrap();
        for port in ports {
            while TcpStream::connect(port).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        assert!(!running.is_finished());
        go.notify_one();
        assert_eq!(answer.await.unwrap(), "answered");
        running.await.unwrap().unwrap();
    };
    tokio::time::timeout(LIMIT, test).await.unwrap();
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
