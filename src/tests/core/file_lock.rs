//! Exclusive ownership of files across handles.

#[test]
fn exclusive_file_ownership_ends_while_duplicate_description_remains_open() {
    use crate::file_lock::Exclusive;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("owner.lock");
    let open = || {
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap()
    };
    let first = Exclusive::acquire(open()).unwrap();
    let inherited = first.duplicate().unwrap();
    assert!(Exclusive::acquire(open()).is_err());
    drop(first);
    let next = Exclusive::acquire(open()).expect("duplicate must not extend logical ownership");
    drop(inherited);
    assert!(
        Exclusive::acquire(open()).is_err(),
        "old duplicate close must not release the next owner"
    );
    drop(next);
    assert!(Exclusive::acquire(open()).is_ok());
}
