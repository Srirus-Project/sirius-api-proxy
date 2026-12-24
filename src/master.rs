//! Old paths of the Master store, which lives in `sirius-master`.

pub use sirius_master::{
    decoder::{key_from_hex, MasterDecoder},
    error::MasterError,
    import::{
        import_directory, import_directory_for_region, import_directory_with_resource_version,
    },
    manifest::{Entry, Manifest},
    snapshot::ImportReceipt,
    store::{read_current, read_current_in, MasterDocument},
};
pub(crate) use sirius_master::{
    import::{prepare_directory, prepare_registry},
    json_shape::validate_json,
    limits::MAX_MANIFEST,
    store::{current_table_intact, WriterLock},
};
