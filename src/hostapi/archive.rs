//! The `archive` module (PRD §7): extract zip and tar.gz without relying
//! on `tar`/`unzip` existing on the target — bootstrapping must not
//! depend on them.

use std::path::Path;

use wscript::Module;

fn extract_zip(archive: &str, dest: &str) -> Result<i64, String> {
    let file = std::fs::File::open(archive).map_err(|e| format!("cannot open {archive}: {e}"))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("cannot read {archive}: {e}"))?;
    std::fs::create_dir_all(dest).map_err(|e| format!("cannot create {dest}: {e}"))?;
    // extract() guards against path traversal internally.
    zip.extract(Path::new(dest))
        .map_err(|e| format!("extracting {archive} to {dest}: {e}"))?;
    Ok(zip.len() as i64)
}

fn extract_tar_gz(archive: &str, dest: &str) -> Result<i64, String> {
    let file = std::fs::File::open(archive).map_err(|e| format!("cannot open {archive}: {e}"))?;
    let gz = flate2::read::MultiGzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    // Joined tar.gz archives have tar end markers between gzip members.
    tar.set_ignore_zeros(true);
    std::fs::create_dir_all(dest).map_err(|e| format!("cannot create {dest}: {e}"))?;
    let mut count = 0i64;
    // unpack_in guards each entry against escaping dest.
    for entry in tar
        .entries()
        .map_err(|e| format!("cannot read {archive}: {e}"))?
    {
        let mut entry = entry.map_err(|e| format!("cannot read {archive}: {e}"))?;
        let unpacked = entry
            .unpack_in(dest)
            .map_err(|e| format!("extracting {archive} to {dest}: {e}"))?;
        if !unpacked {
            let path = entry.path_bytes();
            let name = String::from_utf8_lossy(&path);
            return Err(format!("extracting {archive} to {dest}: refused {name:?}"));
        }
        count += 1;
    }
    Ok(count)
}

pub fn module() -> Module {
    let mut m = Module::new("archive");
    m.doc("Extract archives (no external tar/unzip needed)");

    m.doc_next("Extract a .zip into a directory; returns the entry count");
    m.fn_(
        "extract_zip",
        |archive: &str, dest: &str| -> Result<i64, String> { extract_zip(archive, dest) },
    );
    m.doc_next("Extract all .tar.gz members and return the entry count or fail on a refused path");
    m.fn_(
        "extract_tar_gz",
        |archive: &str, dest: &str| -> Result<i64, String> { extract_tar_gz(archive, dest) },
    );
    m.doc_next("Extract by file extension (.zip, .tar.gz, .tgz)");
    m.fn_(
        "extract",
        |archive: &str, dest: &str| -> Result<i64, String> {
            if archive.ends_with(".zip") {
                extract_zip(archive, dest)
            } else if archive.ends_with(".tar.gz") || archive.ends_with(".tgz") {
                extract_tar_gz(archive, dest)
            } else {
                Err(format!("unsupported archive type: {archive}"))
            }
        },
    );
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    fn tar_file(name: &str) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        // Write the name directly so we can also test a parent component.
        header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        header.set_mode(0o644);
        header.set_size(name.len() as u64);
        header.set_cksum();
        tar.append(&header, name.as_bytes()).unwrap();
        tar.into_inner().unwrap()
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn check_two_members(first: &[u8]) {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("files.tar.gz");
        let dest = dir.path().join("out");
        let bytes = [gzip(first), gzip(&tar_file("second"))].concat();
        std::fs::write(&archive, bytes).unwrap();
        let count = extract_tar_gz(archive.to_str().unwrap(), dest.to_str().unwrap()).unwrap();
        assert_eq!(count, 2);
        for name in ["first", "second"] {
            assert_eq!(std::fs::read_to_string(dest.join(name)).unwrap(), name);
        }
    }

    #[test]
    fn reads_tar_split_across_gzip_members() {
        // Keep the header and padded data block, omitting the end markers.
        check_two_members(&tar_file("first")[..1024]);
    }

    #[test]
    fn reads_joined_tar_gz_archives() {
        check_two_members(&tar_file("first"));
    }

    #[test]
    fn refuses_tar_parent_path() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("files.tar.gz");
        let dest = dir.path().join("out");
        std::fs::write(&archive, gzip(&tar_file("../outside"))).unwrap();
        let err = extract_tar_gz(archive.to_str().unwrap(), dest.to_str().unwrap()).unwrap_err();
        assert!(err.contains("../outside"), "{err}");
        assert!(!dir.path().join("outside").exists());
    }

    #[test]
    fn refuses_zip_parent_path() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("files.zip");
        let dest = dir.path().join("out");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        zip.start_file("../outside", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"data").unwrap();
        zip.finish().unwrap();
        assert!(extract_zip(archive.to_str().unwrap(), dest.to_str().unwrap()).is_err());
        assert!(!dir.path().join("outside").exists());
    }
}
