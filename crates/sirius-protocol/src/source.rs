//! Shared, deterministic source snapshot compiler used by build.rs and at run time.
use serde::Deserialize;
use sirius_core::{
    digest::{hex, Hasher},
    family::Family,
};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

const MANIFEST: &str = "bundle.json";
const PROTO: &str = "proto";
const MAX_MANIFEST_BYTES: u64 = 4096;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
const MAX_FILES: usize = 512;
const MAX_DEPTH: usize = 16;
const TOO_LARGE: &str = "is too large";

/// Why a directory is not a usable bundle. Files are named relative to the bundle, so the text says
/// nothing about the host. What the operating system or a parser found is the source of the error.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("{name} cannot be read")]
    Unreadable {
        name: String,
        #[source]
        cause: io::Error,
    },
    /// Readable, but outside of the rules or limits for a bundle.
    #[error("{name} {reason}")]
    Refused { name: String, reason: &'static str },
    #[error("bundle.json is not valid")]
    Manifest(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("there is no protocol for the family {}", .0.name())]
    Family(Family),
    #[error("{} does not compile", compiled_file(.0))]
    Compile(#[source] protox::Error),
}
fn compiled_file(error: &protox::Error) -> String {
    match error.file() {
        Some(file) => format!("{PROTO}/{file}"),
        None => "the bundle".into(),
    }
}
fn refused<T>(name: &str, reason: &'static str) -> Result<T, SourceError> {
    Err(SourceError::Refused {
        name: name.into(),
        reason,
    })
}
fn unreadable(name: &str) -> impl Fn(io::Error) -> SourceError + Copy + '_ {
    move |cause| SourceError::Unreadable {
        name: name.into(),
        cause,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: String,
    #[serde(default = "jp_family")]
    family: Family,
}
fn jp_family() -> Family {
    Family::Jp
}
impl Manifest {
    fn read(bundle: &Path) -> Result<Self, SourceError> {
        let text = read(&bundle.join(MANIFEST), MANIFEST, MAX_MANIFEST_BYTES)?;
        let manifest: Self =
            serde_json::from_str(&text).map_err(|error| SourceError::Manifest(error.into()))?;
        semver::Version::parse(&manifest.version)
            .map_err(|error| SourceError::Manifest(error.into()))?;
        if !manifest.family.has_protocol() {
            return Err(SourceError::Family(manifest.family));
        }
        Ok(manifest)
    }
}
pub struct Compiled {
    pub family: Family,
    pub version: String,
    pub encoded: Vec<u8>,
    pub sha256: String,
    pub files: usize,
}
struct Sources(BTreeMap<String, String>);
impl protox::file::FileResolver for Sources {
    fn open_file(&self, name: &str) -> Result<protox::file::File, protox::Error> {
        let source = self
            .0
            .get(name)
            .ok_or_else(|| protox::Error::file_not_found(name))?;
        protox::file::File::from_source(name, source)
    }
}
fn read(path: &Path, name: &str, limit: u64) -> Result<String, SourceError> {
    let unreadable = unreadable(name);
    let metadata = fs::symlink_metadata(path).map_err(unreadable)?;
    if !metadata.is_file() {
        return refused(name, "is not a regular file");
    }
    if metadata.len() > limit {
        return refused(name, TOO_LARGE);
    }
    let mut value = String::new();
    fs::File::open(path)
        .map_err(unreadable)?
        .take(limit + 1)
        .read_to_string(&mut value)
        .map_err(unreadable)?;
    // It may have grown since.
    if value.len() as u64 > limit {
        return refused(name, TOO_LARGE);
    }
    Ok(value)
}

/// The sources below the directory `proto` of a bundle, read within fixed limits.
struct Snapshot {
    root: PathBuf,
    files: BTreeMap<String, String>,
    total: usize,
}
impl Snapshot {
    fn read(bundle: &Path) -> Result<BTreeMap<String, String>, SourceError> {
        let root = bundle.join(PROTO);
        let mut snapshot = Self {
            root: root.clone(),
            files: BTreeMap::new(),
            total: 0,
        };
        snapshot.collect(&root, PROTO, 0)?;
        if snapshot.files.is_empty() {
            return refused(PROTO, "contains no .proto file");
        }
        Ok(snapshot.files)
    }
    /// `place` is the name of the directory `path` in errors.
    fn collect(&mut self, path: &Path, place: &str, depth: usize) -> Result<(), SourceError> {
        let cannot_read = unreadable(place);
        if depth > MAX_DEPTH {
            return refused(place, "is nested too deeply");
        }
        if !fs::symlink_metadata(path).map_err(cannot_read)?.is_dir() {
            return refused(place, "is not a directory");
        }
        for entry in fs::read_dir(path).map_err(cannot_read)? {
            let entry = entry.map_err(cannot_read)?;
            let path = entry.path();
            let place = format!("{place}/{}", entry.file_name().to_string_lossy());
            let kind = entry.file_type().map_err(unreadable(&place))?;
            if kind.is_symlink() {
                return refused(&place, "is a symbolic link");
            }
            if kind.is_dir() {
                self.collect(&path, &place, depth + 1)?;
            } else if path.extension().is_some_and(|x| x == "proto") {
                self.add(&path, &place)?;
            }
        }
        Ok(())
    }
    fn add(&mut self, path: &Path, place: &str) -> Result<(), SourceError> {
        if self.files.len() >= MAX_FILES {
            return refused(PROTO, "contains too many files");
        }
        let Some(name) = path.strip_prefix(&self.root).ok().and_then(Path::to_str) else {
            return refused(place, "has a name that is not text");
        };
        let name = name.replace('\\', "/");
        let source = read(path, place, MAX_FILE_BYTES)?;
        self.total += source.len();
        if self.total > MAX_TOTAL_BYTES {
            return refused(PROTO, TOO_LARGE);
        }
        self.files.insert(name, source);
        Ok(())
    }
}
pub fn compile(directory: &Path) -> Result<Compiled, SourceError> {
    // Resolve a deployment symlink once. Deploy complete immutable directories.
    let directory = fs::canonicalize(directory).map_err(unreadable("the bundle directory"))?;
    let manifest = Manifest::read(&directory)?;
    let files = Snapshot::read(&directory)?;
    let names = files.keys().cloned().collect::<Vec<_>>();
    let mut compiler = protox::Compiler::with_file_resolver(Sources(files));
    compiler
        .include_imports(true)
        .include_source_info(false)
        .open_files(&names)
        .map_err(SourceError::Compile)?;
    let encoded = compiler.encode_file_descriptor_set();
    let mut hash = Hasher::default();
    hash.update(manifest.family.name().as_bytes());
    hash.update(&[0]);
    hash.update(manifest.version.as_bytes());
    hash.update(&[0]);
    hash.update(&encoded);
    Ok(Compiled {
        family: manifest.family,
        version: manifest.version,
        encoded,
        sha256: hex(&hash.finish()),
        files: names.len(),
    })
}
