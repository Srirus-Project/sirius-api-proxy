//! Process-local ownership must end even if a fork/duplicate retains the open description.
pub struct Exclusive(std::fs::File);
impl Exclusive {
    pub fn acquire(file: std::fs::File) -> Result<Self, std::fs::TryLockError> {
        file.try_lock()?;
        Ok(Self(file))
    }
    #[cfg(test)]
    fn duplicate(&self) -> std::io::Result<std::fs::File> {
        self.0.try_clone()
    }
}
impl Drop for Exclusive {
    fn drop(&mut self) {
        // Explicit unlock prevents a concurrent fork's inherited description from
        // extending ownership until exec, including early returns after acquisition.
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::Exclusive;

    #[test]
    fn exclusive_file_ownership_ends_while_duplicate_description_remains_open() {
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
}
