//! Limits, file names and errors of the log outputs.

use crate::sink::{Error, Output, Rotation};
use std::{io::Write, path::Path};

fn file(path: &Path, rotation: Rotation, max_files: usize) -> Output {
    Output::File {
        path: path.to_owned(),
        rotation,
        max_files,
    }
}

#[test]
fn log_outputs_accept_exactly_the_documented_limits() {
    let log = |max_files| file(Path::new("application.log"), Rotation::Never, max_files);
    for (output, queue_capacity, expected) in [
        (Output::Stdout {}, 1, Ok(())),
        (Output::Stderr {}, 65536, Ok(())),
        (Output::Stdout {}, 0, Err(Error::QueueCapacity)),
        (Output::Stderr {}, 65537, Err(Error::QueueCapacity)),
        (log(1), 1, Ok(())),
        (log(3650), 1, Ok(())),
        (log(0), 1, Err(Error::MaxFiles)),
        (log(3651), 1, Err(Error::MaxFiles)),
        (log(1), 0, Err(Error::QueueCapacity)),
        (
            file(Path::new("/"), Rotation::Never, 1),
            1,
            Err(Error::FileName),
        ),
        (
            file(Path::new("logs/.."), Rotation::Never, 1),
            1,
            Err(Error::FileName),
        ),
    ] {
        assert_eq!(output.validate(queue_capacity), expected);
        // Nothing is opened before the check.
        if let Err(error) = expected {
            assert_eq!(output.open(queue_capacity).err(), Some(error));
        }
    }
    assert!(!Path::new("application.log").exists());
}

#[test]
fn log_files_append_and_carry_the_period_of_their_rotation() {
    for (rotation, digits) in [
        (Rotation::Never, 0),
        (Rotation::Daily, "2026-12-24".len()),
        (Rotation::Hourly, "2026-12-24-23".len()),
    ] {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("missing/logs");
        let output = file(&directory.join("access.log"), rotation, 7);
        for line in ["first\n", "second\n"] {
            let (mut writer, guard) = output.open(16).unwrap();
            writer.write_all(line.as_bytes()).unwrap();
            drop(guard);
        }
        let mut text = String::new();
        for entry in std::fs::read_dir(&directory).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            let period = name.strip_prefix("access.log").unwrap();
            let period = period.strip_prefix('.').unwrap_or(period);
            assert_eq!(period.len(), digits, "{name}");
            if digits > 0 {
                chrono::NaiveDate::parse_from_str(&period[..10], "%Y-%m-%d").unwrap();
            }
            text += &std::fs::read_to_string(entry.path()).unwrap();
        }
        // Two files if the period ended between the two lines.
        assert!(text.contains("first\n") && text.contains("second\n"));
        assert_eq!(text.lines().count(), 2);
    }
}

#[test]
fn unusable_log_files_are_refused_without_their_path() {
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let output = file(&blocked.path().join("private.log"), Rotation::Never, 1);
    assert_eq!(output.validate(1), Ok(()));
    let error = output.open(1).err().unwrap();
    assert_eq!(error, Error::Open);
    let text = error.to_string();
    let name = blocked.path().file_name().unwrap().to_str().unwrap();
    assert!(!text.contains("private") && !text.contains(name), "{text}");
}
