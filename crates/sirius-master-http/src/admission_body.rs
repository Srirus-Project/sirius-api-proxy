//! Table answers that hold their read permit until the connection has taken the last byte.
use axum::{
    body::{Body, Bytes, HttpBody},
    response::Response,
};
use bytes::Buf;
use http_body::{Frame, SizeHint};
use sirius_master::admission::Admission;
use std::{
    pin::Pin,
    task::{ready, Context, Poll},
};

/// Largest data frame handed to the connection. hyper queues a frame whole and drops the body
/// once it reports its end, so one frame holding the table would release the permit while the
/// table still waits on a client that does not read. Smaller frames are only polled as the
/// connection drains its write buffer, and copies keep a queued tail from pinning the whole
/// table after the permit is gone.
const CHUNK: usize = 64 * 1024;

/// A 200 carries the permit in its body and hands the body over in `CHUNK` copies; 304 and errors
/// release the permit here.
pub(crate) fn attach(admission: Admission, response: Response) -> Response {
    if response.status() != 200 {
        return response;
    }
    let (parts, inner) = response.into_parts();
    Response::from_parts(
        parts,
        Body::new(Held {
            inner,
            pending: Bytes::new(),
            _permit: admission,
        }),
    )
}

/// Forwards `size_hint` too, so the response keeps its Content-Length.
struct Held {
    inner: Body,
    /// The rest of an oversized data frame, handed on in `CHUNK` copies.
    pending: Bytes,
    _permit: Admission,
}
impl HttpBody for Held {
    type Data = Bytes;
    type Error = axum::Error;
    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();
        if this.pending.is_empty() {
            match ready!(Pin::new(&mut this.inner).poll_frame(cx)) {
                Some(Ok(frame)) => match frame.into_data() {
                    Ok(data) if data.len() > CHUNK => this.pending = data,
                    Ok(data) => return Poll::Ready(Some(Ok(Frame::data(data)))),
                    Err(frame) => return Poll::Ready(Some(Ok(frame))),
                },
                other => return Poll::Ready(other),
            }
        }
        let n = this.pending.len().min(CHUNK);
        let chunk = Bytes::copy_from_slice(&this.pending[..n]);
        this.pending.advance(n);
        if this.pending.is_empty() {
            // Free the table now; only copies stay queued once the permit is released.
            this.pending = Bytes::new();
        }
        Poll::Ready(Some(Ok(Frame::data(chunk))))
    }
    fn is_end_stream(&self) -> bool {
        self.pending.is_empty() && self.inner.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        let inner = self.inner.size_hint();
        let pending = self.pending.len() as u64;
        let mut hint = SizeHint::new();
        hint.set_lower(inner.lower() + pending);
        if let Some(upper) = inner.upper() {
            hint.set_upper(upper + pending);
        }
        hint
    }
}
