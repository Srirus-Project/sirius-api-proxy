//! Manifests, decryption, JSON checks, import and the writer lock.

use crate::tests::support::{
    encrypted_master_body, global_scope, master_fixture, registry_fixture, registry_scope,
};
use serde_json::{json, Value};

#[test]
fn master_decryption_matches_independent_reference_and_rejects_corruption() {
    use crate::master::{key_from_hex, MasterDecoder, MasterError};
    let (manifest, decoder, data) = master_fixture();
    assert_eq!(
        decoder.decode(&manifest.files[0], data).unwrap(),
        include_bytes!("../../../tests/fixtures/master-synthetic.json")
    );
    let mut corrupt = data.to_vec();
    corrupt[33] ^= 1;
    assert!(matches!(
        decoder.decode(&manifest.files[0], &corrupt),
        Err(MasterError::Integrity)
    ));
    assert!(matches!(
        decoder.decode(&manifest.files[0], &data[..data.len() - 1]),
        Err(MasterError::Integrity)
    ));
    assert!(matches!(
        MasterDecoder::new(&[0; 32], [0; 32]).decode(&manifest.files[0], data),
        Err(MasterError::Cipher)
    ));
    assert!(key_from_hex("1234").is_err());
    assert!(key_from_hex(&"é".repeat(32)).is_err());
    assert_eq!(key_from_hex(&"00".repeat(32)).unwrap(), [0; 32]);
}

#[test]
fn master_manifest_rejects_traversal_duplicates_bad_hash_and_unbounded_files() {
    use crate::master::Manifest;
    let (manifest, _, _) = master_fixture();
    let original = serde_json::to_value(manifest).unwrap();
    for changes in [
        json!({"name":"../MasterFixture.bin"}),
        json!({"name":"Master/Other.bin"}),
        json!({"name":"MasterFixture.json"}),
        json!({"size":33554464}),
        json!({"size":0}),
        json!({"size":65}),
        json!({"hash":"0"}),
    ] {
        let mut value = original.clone();
        value["files"][0]
            .as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        assert!(Manifest::parse(&serde_json::to_vec(&value).unwrap()).is_err());
    }
    for version in ["../escape", "", "x/y", "x?y"] {
        let mut value = original.clone();
        value["version"] = json!(version);
        assert!(Manifest::parse(&serde_json::to_vec(&value).unwrap()).is_err());
    }
    let mut duplicate = original.clone();
    duplicate["files"]
        .as_array_mut()
        .unwrap()
        .push(original["files"][0].clone());
    assert!(Manifest::parse(&serde_json::to_vec(&duplicate).unwrap()).is_err());
}

#[test]
fn master_manifest_keeps_the_optional_release_version_and_stays_strict() {
    use crate::master::Manifest;
    let (manifest, _, _) = master_fixture();
    // Manifests from before client 1.3 serialize to the same bytes, so content hashes hold.
    let original = serde_json::to_value(manifest).unwrap();
    assert!(original.get("releaseVersion").is_none());
    let mut value = original.clone();
    value["releaseVersion"] = json!("1.3.0.300");
    let parsed = Manifest::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
    assert_eq!(parsed.release_version.as_deref(), Some("1.3.0.300"));
    assert_eq!(serde_json::to_value(parsed).unwrap(), value);
    for invalid in [json!("../escape"), json!(""), json!("1.3 0"), json!(1.3)] {
        value["releaseVersion"] = invalid;
        assert!(Manifest::parse(&serde_json::to_vec(&value).unwrap()).is_err());
    }
    let mut unknown = original;
    unknown["other"] = json!("x");
    assert!(Manifest::parse(&serde_json::to_vec(&unknown).unwrap()).is_err());
}

#[test]
fn master_import_publishes_complete_snapshot_and_preserves_previous_on_failure() {
    use crate::master::import_directory;
    let (mut manifest, decoder, data) = master_fixture();
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input");
    let output = root.path().join("output");
    std::fs::create_dir(&input).unwrap();
    let write_manifest = |manifest: &crate::master::Manifest| {
        std::fs::write(
            input.join("MasterManifest.json"),
            serde_json::to_vec(manifest).unwrap(),
        )
        .unwrap()
    };
    write_manifest(&manifest);
    std::fs::write(input.join("MasterFixture.bin"), data).unwrap();
    let receipt = import_directory(&input, &output, &decoder).unwrap();
    assert_eq!(receipt.tables, 1);
    assert_eq!(
        std::fs::read_to_string(output.join("CURRENT")).unwrap(),
        receipt.snapshot
    );
    assert_eq!(
        std::fs::read(output.join(&receipt.snapshot).join("MasterFixture.json")).unwrap(),
        include_bytes!("../../../tests/fixtures/master-synthetic.json")
    );
    // A late failure must not replace CURRENT or expose a partial second snapshot.
    let mut absent = manifest.files[0].clone();
    absent.name = "MasterAbsent.bin".into();
    manifest.files.push(absent);
    manifest.version = "fixture-v2".into();
    write_manifest(&manifest);
    assert!(import_directory(&input, &output, &decoder).is_err());
    assert_eq!(
        std::fs::read_to_string(output.join("CURRENT")).unwrap(),
        receipt.snapshot
    );
    assert_eq!(std::fs::read_dir(&output).unwrap().count(), 3);
}

#[test]
fn master_writer_lock_excludes_concurrent_imports_and_releases_on_drop() {
    let root = tempfile::tempdir().unwrap();
    let lock = crate::master::WriterLock::acquire(root.path()).unwrap();
    assert!(crate::master::WriterLock::acquire(root.path()).is_err());
    drop(lock);
    assert!(crate::master::WriterLock::acquire(root.path()).is_ok());
}

#[test]
fn master_versions_accept_version_hash_without_allowing_arbitrary_paths() {
    for version in [
        "fixture",
        "2.3.4.567",
        "2.3.4.567/0123456789abcdef0123456789abcdef",
    ] {
        assert!(sirius_core::names::safe_version(version));
        let input = json!({"version":version,"files":[{"name":"MasterFixture.bin","hash":"a".repeat(64),"size":96}]}).to_string();
        assert!(crate::master::Manifest::parse(input.as_bytes()).is_ok());
    }
    for version in [
        "",
        ".",
        "..",
        "/hash",
        "version/",
        "version/../hash",
        "../hash",
        "version/..",
        "a/b/c",
        "a/%2e%2e",
        "a?x/b",
        "a#b",
    ] {
        assert!(!sirius_core::names::safe_version(version));
    }
    assert!(!sirius_core::names::safe_component("version/hash"));
}

fn json_nested_arrays(depth: usize) -> Vec<u8> {
    ["[".repeat(depth), "]".repeat(depth)].concat().into_bytes()
}

fn json_nested_objects(depth: usize) -> Vec<u8> {
    ["{\"a\":".repeat(depth), "1".into(), "}".repeat(depth)]
        .concat()
        .into_bytes()
}

#[test]
fn master_json_validator_matches_value_parser() {
    use crate::master::validate_json;
    let agree = |bytes: &[u8]| {
        assert_eq!(
            validate_json(bytes).is_ok(),
            serde_json::from_slice::<serde_json::Value>(bytes).is_ok(),
            "{}",
            String::from_utf8_lossy(bytes)
        );
    };
    let mut corpus: Vec<Vec<u8>> = [
        &b"\"\xff\""[..],
        b"{\"\xff\":1}",
        b"\"\\ud800\"",
        b"{\"\\udc00\":1}",
        b"\"\\ud83d\\ude00\"",
        b"1e400",
        b"[-1e400]",
        b"1.7976931348623157e308",
        b"18446744073709551615",
        b"18446744073709551616",
        b"-9223372036854775809",
        b"123456789012345678901234567890",
        b"-0",
        b"{\"a\":1,\"a\":2}",
        b"\"a\x01b\"",
        b"\"\\x\"",
        b"\"\\u12\"",
        b"01",
        b"-",
        b"1.",
        b".5",
        b"NaN",
        b"\xef\xbb\xbf{}",
        b"",
        b" \n\t ",
        b"{} \n",
        b"{} x",
        b"[1,]",
        b"{\"a\":1,}",
        b"{\"a\" 1}",
        b"{1:2}",
        b"[true,false,null]",
        b"tru",
    ]
    .iter()
    .map(|bytes| bytes.to_vec())
    .collect();
    for depth in [127, 128, 129, 200_000] {
        corpus.push(json_nested_arrays(depth));
        corpus.push(json_nested_objects(depth));
    }
    for bytes in &corpus {
        agree(bytes);
    }
    assert!(validate_json(&json_nested_arrays(127)).is_ok());
    assert!(validate_json(&json_nested_objects(127)).is_ok());
    for depth in [128, 200_000] {
        assert!(validate_json(&json_nested_arrays(depth)).is_err());
        assert!(validate_json(&json_nested_objects(depth)).is_err());
    }
    for invalid in [&b"1e400"[..], b"\"\xff\"", b"{\"\xff\":1}", b"\"\\ud800\""] {
        assert!(validate_json(invalid).is_err());
    }
    assert!(validate_json(b"{\"a\":1,\"a\":2}").is_ok());
    // IgnoredAny skips these unchecked; the differential above would catch a regression to it.
    for skipped in [&b"1e400"[..], b"\"\xff\"", b"\"\\ud800\""] {
        assert!(serde_json::from_slice::<serde::de::IgnoredAny>(skipped).is_ok());
    }
    assert!(serde_json::from_slice::<serde::de::IgnoredAny>(&json_nested_arrays(200)).is_ok());
    let inline = br#"{"a":[[1,-2,3.5,-0.0,1e10,2E-3,1.5e+2,0,true,false,null],[]],"s":"x\u00e9\ud83d\ude00\n\"\\\/","o":{"k":{},"l":[{}]},"n":18446744073709551615,"m":-9223372036854775808,"f":1.7976931348623157e308}"#;
    let substitutions = [
        b'"', b'\\', b'{', b'}', b'[', b']', b',', b':', b'0', b'e', b'-', b' ', 0x00, 0xff,
    ];
    for document in [
        &include_bytes!("../../../tests/fixtures/master-synthetic.json")[..],
        &inline[..],
    ] {
        assert!(validate_json(document).is_ok());
        for end in 0..=document.len() {
            agree(&document[..end]);
        }
        let mut mutated = document.to_vec();
        for position in 0..document.len() {
            for byte in substitutions {
                mutated[position] = byte;
                agree(&mutated);
            }
            mutated[position] = document[position];
        }
    }
}

#[test]
fn master_decoder_rejects_decrypted_bodies_that_are_not_json() {
    use crate::master::{Entry, MasterError};
    let (_, decoder, _) = master_fixture();
    let entry = |data: &[u8]| Entry {
        name: "MasterFixture.bin".into(),
        size: data.len() as u64,
        hash: sirius_core::digest::digest(data),
    };
    let valid = encrypted_master_body(b"{\"items\":[]}");
    assert_eq!(
        decoder.decode(&entry(&valid), &valid).unwrap(),
        b"{\"items\":[]}"
    );
    for body in [
        &b"{\"items\":\"\xff\"}"[..],
        b"{\"items\":[1e400]}",
        b"{} x",
    ] {
        let data = encrypted_master_body(body);
        assert!(matches!(
            decoder.decode(&entry(&data), &data),
            Err(MasterError::Format)
        ));
    }
}

#[test]
fn master_import_records_region_and_directories_never_mix_regions() {
    use crate::{master, master_registry as registry, region::Region};
    let (_root, input, jp_output, first) = registry_fixture();
    assert_eq!(first.region, Region::Jp);
    let (_, decoder, _) = master_fixture();
    // A JP directory never accepts another region's import.
    assert!(
        master::import_directory_for_region(&input, &jp_output, &decoder, None, Region::Hk)
            .is_err()
    );
    assert!(
        master::import_directory_for_region(&input, &jp_output, &decoder, None, Region::Cn)
            .is_err()
    );
    let root = tempfile::tempdir().unwrap();
    let kr = root.path().join("kr");
    let receipt =
        master::import_directory_for_region(&input, &kr, &decoder, Some("1.0.0.104"), Region::Kr)
            .unwrap();
    assert_eq!(receipt.region, Region::Kr);
    registry::manifest(&kr, None, global_scope(Region::Kr)).unwrap();
    let history = registry::history(&kr, global_scope(Region::Kr), 10).unwrap();
    assert_eq!(history.entries.len(), 1);
    assert!(registry::history(&kr, global_scope(Region::En), 10).is_err());
    assert!(master::import_directory(&input, &kr, &decoder).is_err());
    // Legacy JP receipts (no region field) remain JP snapshots and keep their identity.
    let snapshot = std::fs::read_to_string(jp_output.join("CURRENT")).unwrap();
    let path = jp_output.join(&snapshot).join("receipt.json");
    let mut legacy: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(legacy["region"], "jp");
    let before = registry::manifest(&jp_output, None, registry_scope()).unwrap();
    legacy.as_object_mut().unwrap().remove("region");
    std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let after = registry::manifest(&jp_output, None, registry_scope()).unwrap();
    assert_eq!(before.bytes, after.bytes);
    assert!(registry::manifest(&jp_output, None, global_scope(Region::Hk)).is_err());
    let status: Value = serde_json::from_slice(
        &master::read_current_in(&jp_output, None, Region::Jp)
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(status["region"], "jp");
    master::import_directory(&input, &jp_output, &decoder).unwrap();
    for bad in [json!("cn"), json!("global"), json!(1)] {
        legacy["region"] = bad;
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(registry::history(&jp_output, registry_scope(), 10).is_err());
    }
}
