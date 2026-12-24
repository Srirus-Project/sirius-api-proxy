//! One-shot creation of an SDK guest with its identity file.
use crate::{
    client::SdkClient,
    device::Device,
    error::SdkError,
    identity::{IDENTITY_SCHEMA, MAX_IDENTITY_BYTES},
    origin::OriginPolicy,
    private::private_options,
};
use chrono::Utc;
use serde_json::{json, Value};
use sirius_core::{files::read_private_file, secret::secret};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Options of `global-account bootstrap`.
pub struct BootstrapOptions {
    pub device_file: PathBuf,
    pub identity_file: PathBuf,
    pub sdk_origin: String,
    pub app_key_env: String,
    /// The client version sent as the SDK `app_ver` (the current Global APK version name).
    pub client_version: String,
    /// Without it the command is an offline plan and sends nothing.
    pub create_sdk_guest: bool,
}

fn write_private(path: &Path, value: &Value) -> Result<(), &'static str> {
    use std::io::Write;
    let mut file = private_options()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| "cannot create the private output file")?;
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| "cannot encode output")?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| "cannot write the private output file")
}
pub(crate) fn attempt_marker(identity: &Path) -> PathBuf {
    let mut name = identity.as_os_str().to_owned();
    name.push(".attempt.json");
    PathBuf::from(name)
}

/// One-shot SDK guest creation. Without `create_sdk_guest` it only validates the device file
/// and reports the plan. With it, it sends exactly one `tourist.login` and writes a schema-1
/// identity file (created exclusively, mode 0600, in a directory private to its owner). An
/// attempt marker is created before the request; an existing marker or identity file refuses,
/// so an uncertain outcome is never repeated automatically. The command passes
/// [`OriginPolicy::Official`].
pub async fn bootstrap(
    options: &BootstrapOptions,
    origins: OriginPolicy,
) -> Result<Value, &'static str> {
    let device_bytes = read_private_file(
        &options.device_file,
        MAX_IDENTITY_BYTES,
        "device file unavailable",
        "invalid device file",
        "device file must be private to its owner",
    )
    .map_err(|_| "device file must be a private regular file of at most 16 KiB")?;
    let device: Device =
        serde_json::from_slice(&device_bytes).map_err(|_| "invalid device file")?;
    device.validate()?;
    if semver::Version::parse(&options.client_version).is_err() {
        return Err("the client version must be a version such as 1.0.3");
    }
    if !origins.allows(&options.sdk_origin) {
        return Err("the SDK origin must be one of the official SDK HTTPS origins");
    }
    let marker = attempt_marker(&options.identity_file);
    if options.identity_file.exists() || marker.exists() {
        return Err(
            "the identity file or a previous attempt marker exists; inspect it, nothing was sent",
        );
    }
    let parent = options
        .identity_file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let metadata = std::fs::metadata(parent).map_err(|_| "identity directory unavailable")?;
    if !metadata.is_dir() {
        return Err("identity directory unavailable");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err("the identity directory must be private to its owner (mode 0700)");
        }
    }
    if !options.create_sdk_guest {
        return Ok(json!({
            "mode": "offline-plan",
            "network_requests": 0,
            "planned_requests": [{"operation": "tourist.login", "origin": options.sdk_origin}],
            "device_valid": true,
            "note": "pass --create-sdk-guest to create one SDK guest identity; it is not repeated",
        }));
    }
    let app_key = secret(&options.app_key_env)
        .map_err(|_| "the SDK app key environment variable is missing or invalid")?;
    let client = SdkClient::new(
        &options.sdk_origin,
        app_key,
        &options.client_version,
        Duration::from_secs(25),
        None,
        origins,
    )
    .map_err(|_| "invalid SDK client configuration")?;
    write_private(
        &marker,
        &json!({"operation": "tourist.login", "origin": options.sdk_origin, "at": Utc::now(), "retries": 0}),
    )?;
    let account = match client.tourist_login(&device).await {
        Ok(account) => account,
        Err(SdkError::Captcha) => {
            return Err("SDK requires CAPTCHA; finish verification in the official client")
        }
        Err(SdkError::Refused(_)) => return Err("SDK refused tourist.login"),
        Err(SdkError::Transport) => {
            return Err("SDK transport failed; the outcome is unknown; do not repeat automatically")
        }
        Err(_) => return Err("SDK response is invalid; the outcome is unknown"),
    };
    let mut sdk =
        json!({"uid": account.uid, "access_key": account.access_key, "id_token": account.id_token});
    if let Some(mid) = &account.mid {
        sdk["mid"] = json!(mid);
    }
    write_private(
        &options.identity_file,
        &json!({"schema": IDENTITY_SCHEMA, "sdk": sdk, "device": device, "players": {}}),
    )?;
    Ok(json!({
        "sdk_guest_created": true,
        "identity_file": options.identity_file,
        "game_login_verified": false,
        "next": "reference the identity file from a hk/en/kr account and run global-account verify",
    }))
}
