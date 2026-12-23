use sirius_api_proxy::{client::GameClient, deployment::DeploymentConfig};
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    sirius_api_proxy::api::mark_started();
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "registry-serve") {
        if args.len() != 2 {
            return Err("usage: sirius-api-proxy registry-serve REGISTRY_CONFIG".into());
        }
        let config =
            sirius_api_proxy::registry_service::Config::load(std::path::Path::new(&args[1]))?;
        let _logging = config.logging.clone().unwrap_or_default().init()?;
        sirius_api_proxy::region::warn_deprecated_alias();
        let prepared = config.prepare()?;
        let listener = tokio::net::TcpListener::bind(prepared.listen).await?;
        let (shutdown, receiver) = tokio::sync::watch::channel(false);
        let notifier = prepared
            .notifier
            .map(|notifier| tokio::spawn(notifier.run(receiver.clone())));
        let worker = prepared
            .owner
            .map(|owner| tokio::spawn(owner.run(receiver)));
        let signal_shutdown = shutdown.clone();
        tracing::info!(listen=%prepared.listen,"Sirius Master registry listening");
        let result =
            sirius_api_proxy::server::serve(listener, prepared.router, prepared.tls, async move {
                #[cfg(unix)]
                {
                    let mut term =
                        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                            .expect("signal handler");
                    tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
                }
                #[cfg(not(unix))]
                {
                    let _ = tokio::signal::ctrl_c().await;
                }
                let _ = signal_shutdown.send(true);
            })
            .await;
        let _ = shutdown.send(true);
        for task in worker.into_iter().chain(notifier) {
            task.await?;
        }
        result?;
        return Ok(());
    }
    let path = if args.is_empty() || (args == ["master-update"] || args == ["master-sync"]) {
        Some(std::path::PathBuf::from(
            std::env::var("SIRIUS_CONFIG_PATH").unwrap_or_else(|_| "sirius-api-config.yaml".into()),
        ))
    } else {
        None
    };
    let _logging = sirius_api_proxy::application_log::Config::from_file(path.as_deref())?.init()?;
    let result = run().await;
    if result.is_err() {
        tracing::error!(
            error_code = "operation_failed",
            "Sirius API Proxy stopped with an error"
        );
    }
    result
}
async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--version"] {
        println!("sirius-api-proxy {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.first().is_some_and(|a| a == "global-account") {
        return global_account(&args[1..]).await;
    }
    if args
        .first()
        .is_some_and(|a| matches!(a.as_str(), "master-db-import" | "master-db-migrate"))
    {
        if args.len() != 2 {
            return Err(
                "usage: sirius-api-proxy master-db-import|master-db-migrate DATABASE_CONFIG".into(),
            );
        }
        use std::io::Read;
        let mut bytes = Vec::new();
        std::fs::File::open(&args[1])
            .map_err(|_| "database configuration unavailable")?
            .take(65537)
            .read_to_end(&mut bytes)
            .map_err(|_| "database configuration unavailable")?;
        if bytes.len() > 65536 {
            return Err("database configuration too large".into());
        }
        let import: sirius_api_proxy::master_database::Import =
            yaml_serde::from_slice(&bytes).map_err(|_| "invalid database configuration")?;
        sirius_api_proxy::region::warn_deprecated_alias();
        let receipt = if args[0] == "master-db-migrate" {
            serde_json::to_value(
                sirius_api_proxy::master_database::migrate_history(
                    &import.database,
                    &import.source,
                    import.scope,
                )
                .await?,
            )?
        } else {
            serde_json::to_value(
                sirius_api_proxy::master_database::publish(
                    &import.database,
                    &import.source,
                    import.scope,
                )
                .await?,
            )?
        };
        println!("{}", serde_json::to_string(&receipt)?);
        return Ok(());
    }
    if matches!(
        args.first().map(String::as_str),
        Some(
            "asset-dispatch-status"
                | "asset-dispatch-adopt"
                | "asset-dispatch-archive"
                | "asset-dispatch-entry"
        )
    ) {
        let adopt = args[0] == "asset-dispatch-adopt";
        let archive = args[0] == "asset-dispatch-archive";
        let entry = args[0] == "asset-dispatch-entry";
        if args.len()
            != if adopt || archive {
                4
            } else if entry {
                3
            } else {
                2
            }
        {
            return Err("usage: sirius-api-proxy asset-dispatch-status STATE_DIRECTORY | asset-dispatch-adopt STATE_DIRECTORY DISPATCH_KEY JOB_UUID | asset-dispatch-archive STATE_DIRECTORY DISPATCH_KEY JOB_UUID | asset-dispatch-entry STATE_DIRECTORY DISPATCH_KEY".into());
        }
        let directory = std::path::Path::new(&args[1]);
        if !directory.join("outbox.json").is_file() {
            return Err("existing asset dispatch state is required".into());
        }
        // Exclusive ownership requires stopping the API worker before offline recovery.
        let mut outbox = sirius_api_proxy::asset_outbox::Outbox::open(directory, 100_000)?;
        if archive {
            println!(
                "{}",
                serde_json::to_string(&outbox.archive_completed(&args[2], &args[3])?)?
            );
        } else if entry {
            let value = outbox
                .entries()
                .get(&args[2])
                .cloned()
                .or(outbox.archived(&args[2])?);
            println!("{}", serde_json::to_string(&value)?);
        } else if adopt {
            outbox.adopt(&args[2], &args[3])?;
            println!(
                "{}",
                serde_json::to_string(&outbox.entries().get(&args[2]))?
            );
        } else {
            println!("{}", serde_json::to_string(outbox.entries())?);
        }
        return Ok(());
    }
    if args.first().is_some_and(|arg| {
        matches!(
            arg.as_str(),
            "master-git-commit" | "master-git-push" | "master-git-adopt"
        )
    }) {
        let push = args[0] == "master-git-push";
        let adopt = args[0] == "master-git-adopt";
        if args.len() != if push || adopt { 3 } else { 2 } {
            return Err("usage: sirius-api-proxy master-git-commit GIT_STATE_DIRECTORY | master-git-push GIT_STATE_DIRECTORY REMOTE_URL | master-git-adopt GIT_STATE_DIRECTORY REMOTE_URL".into());
        }
        let path =
            std::env::var("SIRIUS_CONFIG_PATH").unwrap_or_else(|_| "sirius-api-config.yaml".into());
        let deployment = DeploymentConfig::parse(&std::fs::read_to_string(path)?)?;
        sirius_api_proxy::region::warn_deprecated_alias();
        let config = deployment.single()?;
        let scope = sirius_core::scope::Scope {
            region: config.region,
            environment: config.environment.clone(),
            platform: config.platform(),
        };
        let policy = config
            .master_git
            .as_ref()
            .map(|g| g.commit.clone())
            .unwrap_or_default();
        let mut options = config
            .master_git
            .as_ref()
            .map(|g| g.options())
            .unwrap_or_default();
        options
            .apply_timeout_override(
                std::env::var_os("SIRIUS_MASTER_GIT_TIMEOUT_SECONDS").as_deref(),
            )
            .map_err(|_| "SIRIUS_MASTER_GIT_TIMEOUT_SECONDS must be an integer from 10 to 600")?;
        // Adoption reads only the scope, layout, branch and time budget: no Master
        // directory, commit policy or configured remote.
        if adopt {
            let adoption = sirius_api_proxy::master_git::adopt_with_options(
                std::path::Path::new(&args[1]),
                scope,
                &cli_remote(&args[2]),
                &options,
            )
            .await?;
            println!("{}", serde_json::to_string(&adoption)?);
            return Ok(());
        }
        let source = config
            .master_directory
            .as_deref()
            .ok_or("master_directory is required")?;
        let receipt = if push {
            sirius_api_proxy::master_git::publish_with_options(
                source,
                std::path::Path::new(&args[1]),
                scope,
                &cli_remote(&args[2]),
                &policy,
                &options,
            )
            .await?
        } else {
            sirius_api_proxy::master_git::commit_with_options(
                source,
                std::path::Path::new(&args[1]),
                scope,
                &policy,
                &options,
            )
            .await?
        };
        println!("{}", serde_json::to_string(&receipt)?);
        return Ok(());
    }
    if !args.is_empty() && args != ["master-update"] && args != ["master-sync"] {
        const USAGE: &str = "usage: sirius-api-proxy [master-update | master-sync | master-import ENCRYPTED_DIRECTORY OUTPUT_DIRECTORY [--resource-version VERSION] [--region jp|hk|en|kr] | asset-dispatch-status STATE_DIRECTORY | asset-dispatch-adopt STATE_DIRECTORY DISPATCH_KEY JOB_UUID]";
        if args.len() < 3 || args[0] != "master-import" || args.len().is_multiple_of(2) {
            return Err(USAGE.into());
        }
        let mut resource_version = None;
        let mut region = None;
        for pair in args[3..].chunks(2) {
            let slot = match pair[0].as_str() {
                "--resource-version" => &mut resource_version,
                "--region" => &mut region,
                _ => return Err(USAGE.into()),
            };
            if slot.replace(pair[1].as_str()).is_some() {
                return Err(USAGE.into());
            }
        }
        // Without --region the import is recorded as JP, as before 1.2.1.
        let region = match region {
            None => sirius_api_proxy::region::Region::Jp,
            Some(name) => sirius_api_proxy::region::Region::from_config_name(name)
                .filter(|r| r.master_supported())
                .ok_or("--region must be jp, hk, en or kr")?,
        };
        sirius_api_proxy::region::warn_deprecated_alias();
        use sirius_api_proxy::master::{import_directory_for_region, key_from_hex, MasterDecoder};
        let key = key_from_hex(
            &std::env::var("SIRIUS_MASTER_KEY_HEX")
                .map_err(|_| "SIRIUS_MASTER_KEY_HEX is missing")?,
        )?;
        let iv = key_from_hex(
            &std::env::var("SIRIUS_MASTER_IV_HEX")
                .map_err(|_| "SIRIUS_MASTER_IV_HEX is missing")?,
        )?;
        let receipt = import_directory_for_region(
            std::path::Path::new(&args[1]),
            std::path::Path::new(&args[2]),
            &MasterDecoder::new(&key, iv),
            resource_version,
            region,
        )
        .map_err(|error| error.to_string())?;
        println!("{}", serde_json::to_string(&receipt)?);
        return Ok(());
    }
    let path =
        std::env::var("SIRIUS_CONFIG_PATH").unwrap_or_else(|_| "sirius-api-config.yaml".into());
    let deployment = DeploymentConfig::parse(&std::fs::read_to_string(path)?)?;
    sirius_api_proxy::region::warn_deprecated_alias();
    if args == ["master-update"] || args == ["master-sync"] {
        let config = deployment.single()?;
        let client = GameClient::new(config.clone())?;
        if args == ["master-sync"] {
            let syncer = sirius_api_proxy::master_sync::Syncer::new(config, client)?;
            println!("{}", syncer.update_once().await?);
            return Ok(());
        }
        if config.master_update.is_none() {
            return Err("master_update configuration is required".into());
        }
        let updater = sirius_api_proxy::master_update::MasterUpdater::new(config, client)?;
        println!("{}", updater.update_once().await?);
        return Ok(());
    }
    let prepared = deployment.prepare()?;
    let listen = prepared.listen;
    let router = prepared.router;
    let tls = prepared.tls;
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let mut workers: Vec<_> = prepared
        .updaters
        .into_iter()
        .map(|u| tokio::spawn(u.run(receiver.clone())))
        .collect();
    workers.extend(
        prepared
            .syncers
            .into_iter()
            .map(|syncer| tokio::spawn(syncer.run(receiver.clone()))),
    );
    workers.extend(
        prepared
            .asset_dispatchers
            .into_iter()
            .map(|worker| tokio::spawn(worker.run(receiver.clone()))),
    );
    workers.extend(
        prepared
            .notifiers
            .into_iter()
            .map(|worker| tokio::spawn(worker.run(receiver.clone()))),
    );
    workers.extend(
        prepared
            .git_publishers
            .into_iter()
            .map(|worker| tokio::spawn(worker.run(receiver.clone()))),
    );
    workers.extend(
        prepared
            .sdk_keepalives
            .into_iter()
            .map(|worker| tokio::spawn(worker.run(receiver.clone()))),
    );
    workers.extend(
        prepared
            .database_publishers
            .into_iter()
            .map(|worker| tokio::spawn(worker.run(receiver.clone()))),
    );
    let signal_shutdown = shutdown.clone();
    tracing::info!(%listen,"Sirius API Proxy listening");
    let result = sirius_api_proxy::server::serve(listener, router, tls, async move {
        #[cfg(unix)]
        {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("signal handler");
            tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        let _ = signal_shutdown.send(true);
    })
    .await;
    let _ = shutdown.send(true);
    for worker in workers {
        worker.await?;
    }
    result?;
    Ok(())
}

const GLOBAL_ACCOUNT_USAGE: &str = "usage: sirius-api-proxy global-account bootstrap --device DEVICE_FILE --identity IDENTITY_FILE --client-version VERSION [--sdk-origin ORIGIN] [--sdk-app-key-env NAME] [--create-sdk-guest]\n       sirius-api-proxy global-account verify --account NAME [--region hk|en|kr] [--show-player-id]";

/// One-shot Global account operations. `bootstrap` creates an SDK guest identity only with
/// `--create-sdk-guest`; `verify` performs SDK cache.login and PlayerLogin once for a configured
/// account (configuration from SIRIUS_CONFIG_PATH). Neither prints tokens or retries.
async fn global_account(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let command = args.first().map(String::as_str);
    let mut values = std::collections::BTreeMap::<&str, &str>::new();
    let mut flags = std::collections::BTreeSet::<&str>::new();
    let mut rest = args.iter().skip(1).map(String::as_str);
    while let Some(arg) = rest.next() {
        match arg {
            "--create-sdk-guest" | "--show-player-id" => {
                if !flags.insert(arg) {
                    return Err(GLOBAL_ACCOUNT_USAGE.into());
                }
            }
            "--device" | "--identity" | "--sdk-origin" | "--sdk-app-key-env" | "--account"
            | "--region" | "--client-version" => {
                let value = rest.next().ok_or(GLOBAL_ACCOUNT_USAGE)?;
                if values.insert(arg, value).is_some() {
                    return Err(GLOBAL_ACCOUNT_USAGE.into());
                }
            }
            _ => return Err(GLOBAL_ACCOUNT_USAGE.into()),
        }
    }
    use sirius_api_proxy::global_account::BootstrapOptions;
    match command {
        Some("bootstrap") => {
            if flags.contains("--show-player-id")
                || values.contains_key("--account")
                || values.contains_key("--region")
            {
                return Err(GLOBAL_ACCOUNT_USAGE.into());
            }
            let options = BootstrapOptions {
                device_file: values.get("--device").ok_or(GLOBAL_ACCOUNT_USAGE)?.into(),
                identity_file: values.get("--identity").ok_or(GLOBAL_ACCOUNT_USAGE)?.into(),
                sdk_origin: values
                    .get("--sdk-origin")
                    .copied()
                    .unwrap_or(sirius_api_proxy::global_sdk::DEFAULT_SDK_ORIGIN)
                    .into(),
                app_key_env: values
                    .get("--sdk-app-key-env")
                    .copied()
                    .unwrap_or("SIRIUS_GLOBAL_SDK_APP_KEY")
                    .into(),
                client_version: values
                    .get("--client-version")
                    .ok_or(GLOBAL_ACCOUNT_USAGE)?
                    .to_string(),
                create_sdk_guest: flags.contains("--create-sdk-guest"),
            };
            let summary = sirius_api_proxy::global_account::bootstrap(
                &options,
                sirius_api_proxy::global_sdk::OriginPolicy::Official,
            )
            .await?;
            println!("{}", serde_json::to_string(&summary)?);
            Ok(())
        }
        Some("verify") => {
            if flags.contains("--create-sdk-guest")
                || [
                    "--device",
                    "--identity",
                    "--sdk-origin",
                    "--sdk-app-key-env",
                    "--client-version",
                ]
                .iter()
                .any(|k| values.contains_key(k))
            {
                return Err(GLOBAL_ACCOUNT_USAGE.into());
            }
            let account = values.get("--account").ok_or(GLOBAL_ACCOUNT_USAGE)?;
            let path = std::env::var("SIRIUS_CONFIG_PATH")
                .unwrap_or_else(|_| "sirius-api-config.yaml".into());
            let deployment = DeploymentConfig::parse(&std::fs::read_to_string(path)?)?;
            sirius_api_proxy::region::warn_deprecated_alias();
            let config = match (&deployment, values.get("--region")) {
                (DeploymentConfig::Single(config), None) => config.as_ref(),
                (DeploymentConfig::Single(config), Some(region))
                    if sirius_api_proxy::region::Region::from_config_name(region)
                        == Some(config.region) =>
                {
                    config.as_ref()
                }
                (DeploymentConfig::Multi(multi), Some(region)) => {
                    let region = sirius_api_proxy::region::Region::from_config_name(region)
                        .ok_or("--region must be hk, en or kr")?;
                    multi
                        .regions
                        .get(region.name())
                        .ok_or("the region is not configured")?
                }
                (DeploymentConfig::Multi(_), None) => {
                    return Err("--region is required for a multi-region configuration".into())
                }
                _ => return Err("--region does not match the configuration".into()),
            };
            let client = GameClient::new(config.clone())?;
            let summary = client
                .verify_global_account(account, flags.contains("--show-player-id"))
                .await?;
            println!("{}", serde_json::to_string(&summary)?);
            Ok(())
        }
        _ => Err(GLOBAL_ACCOUNT_USAGE.into()),
    }
}

/// Remote for `master-git-push` and `master-git-adopt`: credentials and proxy are passed by
/// environment variable name only, plain HTTP is never allowed, and `file://` only as given.
fn cli_remote(url: &str) -> sirius_api_proxy::master_git::Remote {
    sirius_api_proxy::master_git::Remote {
        proxy_url_env: std::env::var_os("SIRIUS_MASTER_GIT_PROXY_URL")
            .map(|_| "SIRIUS_MASTER_GIT_PROXY_URL".into()),
        url: url.to_owned(),
        authorization_env: std::env::var_os("SIRIUS_MASTER_GIT_AUTHORIZATION")
            .map(|_| "SIRIUS_MASTER_GIT_AUTHORIZATION".into()),
        allow_http: false,
        allow_file: url.starts_with("file://"),
    }
}
