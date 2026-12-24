//! Publications that find the remote branch where they would push it.

use super::repositories::{adopt_git, adopt_local_ref, adopt_remote};
use crate::{commit, publish, Error, Remote};
use sirius_master::fixtures::{install_plain_master, registry_scope};
use sirius_testkit::{git::git_output, http::peer_http_server};
use std::{
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
};

const BRANCH: &str = "refs/heads/master-data";

fn remote_branch(repository: &Path) -> Option<String> {
    git_output(repository, &["rev-parse", "--verify", "--quiet", BRANCH])
        .map(|commit| commit.trim().to_owned())
}

/// `receive.hideRefs` keeps the branch readable and refuses every push to it, also one that would
/// change nothing. A `pre-receive` hook proves nothing here, because Git does not run it then.
#[tokio::test]
async fn master_git_pushes_only_what_the_remote_does_not_have() {
    let root = tempfile::tempdir().unwrap();
    let (source, state) = (root.path().join("master"), root.path().join("git"));
    let remote_path = root.path().join("remote.git");
    let remote = adopt_remote(&remote_path);
    install_plain_master(&source, "1.0.0", None, &[("MasterAlpha", b"[1]")]);
    let publish = || publish(&source, &state, registry_scope(), &remote);
    let first = publish().await.unwrap();
    assert!(first.changed && first.remote_verified);

    adopt_git(&remote_path, &["config", "receive.hideRefs", BRANCH], b"");
    let push = Command::new("git")
        .arg("--git-dir")
        .arg(state.join("repository.git"))
        .args(["push", "--quiet", &remote.url])
        .arg(format!("{}:{BRANCH}", first.commit))
        .output()
        .unwrap();
    assert!(!push.status.success(), "the remote accepts pushes");
    for _ in 0..2 {
        let repeated = publish().await.unwrap();
        assert!(!repeated.changed && repeated.remote_verified);
        assert_eq!(repeated.commit, first.commit);
        assert_eq!(repeated.content_sha256, first.content_sha256);
    }

    // New content is pushed, and so is a commit that an earlier push did not deliver.
    install_plain_master(&source, "2.0.0", None, &[("MasterAlpha", b"[2]")]);
    for _ in 0..2 {
        assert!(matches!(publish().await, Err(Error::Git)));
        assert_eq!(remote_branch(&remote_path).as_ref(), Some(&first.commit));
    }
    let pending = adopt_local_ref(&state, "master-data").unwrap();
    assert_ne!(pending, first.commit);
    adopt_git(
        &remote_path,
        &["config", "--unset", "receive.hideRefs"],
        b"",
    );
    let recovered = publish().await.unwrap();
    assert!(!recovered.changed && recovered.remote_verified);
    assert_eq!(recovered.commit, pending);
    assert_eq!(remote_branch(&remote_path), Some(pending.clone()));

    // A branch that the remote lost comes back although nothing is new here.
    adopt_git(&remote_path, &["update-ref", "-d", BRANCH], b"");
    let restored = publish().await.unwrap();
    assert!(!restored.changed && restored.remote_verified);
    assert_eq!(remote_branch(&remote_path), Some(pending));
}

/// A smart HTTP remote that only advertises `line` for its references. It answers the paths and
/// queries of all requests.
async fn advertising(line: String) -> (Remote, Arc<Mutex<Vec<String>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        seen.lock().unwrap().push(uri.to_string());
        let service = uri.query().and_then(|query| query.strip_prefix("service="));
        let service = service.unwrap_or_default().to_owned();
        let packet = |text: String| format!("{:04x}{text}", text.len() + 4);
        let body = [
            packet(format!("# service={service}\n")),
            "0000".into(),
            packet(line.clone()),
            "0000".into(),
        ]
        .concat();
        let kind = format!("application/x-{service}-advertisement");
        async move { ([("content-type", kind)], body) }
    });
    let (origin, _server) = peer_http_server(app).await;
    let remote = Remote {
        url: format!("{origin}/repository.git"),
        authorization_env: None,
        proxy_url_env: None,
        allow_http: true,
        allow_file: false,
    };
    (remote, requests)
}

#[tokio::test]
async fn master_git_reads_a_remote_that_is_up_to_date_once() {
    const FETCH: &str = "/repository.git/info/refs?service=git-upload-pack";
    const PUSH: &str = "/repository.git/info/refs?service=git-receive-pack";
    let root = tempfile::tempdir().unwrap();
    let (source, state) = (root.path().join("master"), root.path().join("git"));
    install_plain_master(&source, "1.0.0", None, &[("MasterAlpha", b"[1]")]);
    let local = commit(&source, &state, registry_scope()).await.unwrap();
    assert!(local.changed && !local.remote_verified);

    let (remote, requests) = advertising(format!("{} {BRANCH}\0\n", local.commit)).await;
    let receipt = publish(&source, &state, registry_scope(), &remote)
        .await
        .unwrap();
    assert!(!receipt.changed && receipt.remote_verified);
    assert_eq!(receipt.commit, local.commit);
    assert_eq!(*requests.lock().unwrap(), [FETCH]);

    // The same content and a remote without the branch: the push is tried.
    let no_branch = format!("{} capabilities^{{}}\0\n", "0".repeat(40));
    let (remote, requests) = advertising(no_branch).await;
    let result = publish(&source, &state, registry_scope(), &remote).await;
    assert!(matches!(result, Err(Error::Git)));
    assert_eq!(requests.lock().unwrap()[..2], [FETCH, PUSH]);
}
