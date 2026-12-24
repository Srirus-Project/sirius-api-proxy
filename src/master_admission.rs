//! Old paths of the table read gate. It lives in `sirius-master`, the body that holds a permit in
//! `sirius-master-http`.
use axum::response::Response;
pub(crate) use sirius_master::admission::{Admission, Gate};

/// For routes that admit only table reads.
pub(crate) fn attach(admission: Option<Admission>, response: Response) -> Response {
    match admission {
        Some(admission) => sirius_master_http::admission_body::attach(admission, response),
        None => response,
    }
}
