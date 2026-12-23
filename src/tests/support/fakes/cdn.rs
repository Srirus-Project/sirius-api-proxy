//! A CDN that answers from a script.

use crate::tests::support::{Fixture, ReceivedRequests, Reply};
use http_body_util::BodyExt;
use std::sync::{Arc, Mutex};

pub(crate) async fn cdn_fixture(replies: Vec<Reply>) -> Fixture {
    use axum::{extract::State, routing::any, Router};
    type CdnState = (
        Arc<Mutex<std::collections::VecDeque<Reply>>>,
        ReceivedRequests,
    );
    async fn serve(
        State((replies, seen)): State<CdnState>,
        request: axum::extract::Request,
    ) -> axum::response::Response {
        let (parts, body) = request.into_parts();
        let body = body.collect().await.unwrap().to_bytes().to_vec();
        seen.lock()
            .unwrap()
            .push((parts.uri.path().into(), parts.headers, body));
        let reply = replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected CDN request");
        tokio::time::sleep(reply.delay).await;
        let mut response = axum::response::Response::builder()
            .status(reply.http_status)
            .body(axum::body::Body::from(reply.bytes))
            .unwrap();
        response.headers_mut().extend(reply.headers);
        response
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let received = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .fallback(any(serve))
        .with_state((Arc::new(Mutex::new(replies.into())), received.clone()));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Fixture {
        url,
        received,
        task,
    }
}

pub(crate) fn cdn_reply(bytes: Vec<u8>) -> Reply {
    let mut reply = Reply::version();
    reply.bytes = bytes;
    reply
}
