//! Delivery identities.

pub(crate) fn archive_dispatch_identity(version: &str) -> crate::asset_outbox::Identity {
    crate::asset_outbox::Identity {
        destination_sha256: "a".repeat(64),
        request: crate::asset_jobs::Request {
            region: crate::region::Region::Jp,
            profile: "full".into(),
            operation: crate::asset_jobs::Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "release".into(),
        platform: "iOS".into(),
        resource_version: version.into(),
        platform_hash: "hash".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    }
}
