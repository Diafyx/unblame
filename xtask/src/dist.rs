//! Builds the files of a release: the Linux program in an archive, a
//! checksum file, and the release notes from `CHANGELOG.md`.
//!
//! The release workflow runs `cargo xtask dist`, and so can anyone on Linux.
//! With `RELEASE_TAG` set, as the workflow does for a version tag, it stops
//! before building if the tag is not `v` plus the version in `Cargo.toml`.
//! The files go to `dist/` in the target folder.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The name of the archive, and of the folder inside it. It has no version
/// number, so that a link to the latest release always works.
const ARCHIVE: &str = "unblame-x86_64-linux";

/// The file with the checksum of the archive, in the format of `sha256sum`.
const CHECKSUMS: &str = "SHA256SUMS";

/// The release notes, for the releases page. Not part of the release.
const NOTES: &str = "notes.md";

/// The files next to the program in the archive. The license asks that
/// `LICENSE` and `NOTICE` go with every copy.
const EXTRA_FILES: &[&str] = &["LICENSE", "NOTICE", "README.md"];

/// Builds the release files. See the module docs.
pub fn run(root: &Path) -> Result<(), String> {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Err(format!(
            "the release is built on x86_64 Linux, for {ARCHIVE}"
        ));
    }
    let version = workspace_version(&crate::read_text(&root.join("Cargo.toml"))?)?;
    if let Some(tag) = env::var("RELEASE_TAG").ok().filter(|tag| !tag.is_empty()) {
        check_tag(&tag, &version)?;
        println!("The tag {tag} matches the version in Cargo.toml.");
    }
    let notes = release_notes(&crate::read_text(&root.join("CHANGELOG.md"))?, &version)?;

    crate::cargo(
        root,
        &["build", "--release", "--locked", "--package", "unblame"],
        &[],
    )?;
    let target = target_dir(root);
    let program = target.join("release").join("unblame");
    check_program(root, &program, &version)?;

    let dist = target.join("dist");
    let folder = dist.join(ARCHIVE);
    fs::create_dir_all(&folder)
        .map_err(|error| format!("could not make {}: {error}", folder.display()))?;
    copy(&program, &folder.join("unblame"))?;
    for name in EXTRA_FILES {
        copy(&root.join(name), &folder.join(name))?;
    }
    let archive = format!("{ARCHIVE}.tar.gz");
    pack(&dist, &archive)?;
    let line = checksum(&dist, &archive)?;
    write(&dist.join(CHECKSUMS), &line)?;
    write(&dist.join(NOTES), &notes)?;

    println!();
    println!("unblame {version} for x86_64 Linux, in {}:", dist.display());
    println!("  {archive}");
    println!("  {CHECKSUMS}: {}", line.trim_end());
    println!("  {NOTES} (the release notes, not a release file)");
    Ok(())
}

/// The version in the `[workspace.package]` table of the root `Cargo.toml`,
/// which every crate uses.
fn workspace_version(manifest: &str) -> Result<String, String> {
    let mut in_table = false;
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            in_table = line == "[workspace.package]";
        } else if in_table && let Some(value) = line.strip_prefix("version = ") {
            return Ok(value.trim_matches('"').to_owned());
        }
    }
    Err("the root Cargo.toml has no version in [workspace.package]".to_owned())
}

/// A release tag is `v` plus the exact version, such as `v0.1.0`.
fn check_tag(tag: &str, version: &str) -> Result<(), String> {
    if tag == format!("v{version}") {
        Ok(())
    } else {
        Err(format!(
            "the tag {tag} does not match the version {version} in Cargo.toml. \
             Nothing was built. Tag the commit as v{version}, or change the version \
             in a pull request first."
        ))
    }
}

/// The text of the section `## [<version>]` of the changelog, without its
/// heading. It must exist and must not be empty.
fn release_notes(changelog: &str, version: &str) -> Result<String, String> {
    let heading = format!("## [{version}]");
    let mut lines = changelog
        .lines()
        .skip_while(|line| !line.starts_with(&heading));
    if lines.next().is_none() {
        return Err(format!(
            "CHANGELOG.md has no section for {version}. Add `{heading} - <date>` first."
        ));
    }
    let notes: Vec<&str> = lines.take_while(|line| !line.starts_with("## ")).collect();
    let notes = notes.join("\n").trim().to_owned();
    if notes.is_empty() {
        return Err(format!("the section {heading} of CHANGELOG.md is empty"));
    }
    // Link definitions such as `[0.1.0]: https://...` belong to the whole
    // changelog, not to the notes of one release.
    let notes: Vec<&str> = notes
        .lines()
        .filter(|line| !(line.starts_with('[') && line.contains("]: ")))
        .collect();
    let notes = full_links(notes.join("\n").trim_end(), version);
    Ok(format!("{notes}\n"))
}

/// Turns a link to a file of the repository, such as `](docs/guide.md)`,
/// into a link to that file at the tag of the release. On the releases page
/// a relative link would point below the page of the release, where there
/// is no such file. Full links and links within the page stay as they are.
fn full_links(notes: &str, version: &str) -> String {
    let mut out = String::with_capacity(notes.len());
    let mut rest = notes;
    while let Some(at) = rest.find("](") {
        let (before, link) = rest.split_at(at + 2);
        out.push_str(before);
        let full = ["http://", "https://", "mailto:", "#", "/"]
            .iter()
            .any(|start| link.starts_with(start));
        if !full && !link.starts_with(')') {
            out.push_str("https://github.com/Diafyx/unblame/blob/v");
            out.push_str(version);
            out.push('/');
        }
        rest = link;
    }
    out.push_str(rest);
    out
}

/// Where cargo puts what it builds: `CARGO_TARGET_DIR`, or `target`.
fn target_dir(root: &Path) -> PathBuf {
    match env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => root.join(dir),
        None => root.join("target"),
    }
}

/// Runs the built program, so that a broken build is never released.
fn check_program(root: &Path, program: &Path, version: &str) -> Result<(), String> {
    let path = program.to_string_lossy();
    let output = crate::output(root, &path, &["--version"], None)?;
    let printed = String::from_utf8_lossy(&output.stdout);
    let expected = format!("unblame {version}");
    if output.status.success() && printed.trim() == expected {
        println!("The program prints `{expected}`.");
        Ok(())
    } else {
        Err(format!(
            "`unblame --version` printed `{}`, not `{expected}`",
            printed.trim()
        ))
    }
}

/// Makes `<name>` in `dir` from the folder `ARCHIVE`, with gzip. With
/// `SOURCE_DATE_EPOCH` set, as the workflow does, every file gets that time,
/// so the same commit gives the same archive.
fn pack(dir: &Path, name: &str) -> Result<(), String> {
    let mut args = vec![
        "--create".to_owned(),
        "--file".to_owned(),
        name.to_owned(),
        "--use-compress-program=gzip -n -9".to_owned(),
        "--format=gnu".to_owned(),
        "--sort=name".to_owned(),
        "--owner=0".to_owned(),
        "--group=0".to_owned(),
        "--numeric-owner".to_owned(),
        "--mode=go-w".to_owned(),
    ];
    if let Some(epoch) = env::var("SOURCE_DATE_EPOCH")
        .ok()
        .filter(|time| !time.is_empty())
    {
        args.push(format!("--mtime=@{epoch}"));
    }
    // Only the named files, so nothing else in the folder ends up inside.
    args.push(format!("{ARCHIVE}/unblame"));
    args.extend(EXTRA_FILES.iter().map(|file| format!("{ARCHIVE}/{file}")));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    crate::run(dir, "tar", &args, &[])
}

/// The `sha256sum` line of a file in `dir`.
fn checksum(dir: &Path, name: &str) -> Result<String, String> {
    let output = Command::new("sha256sum")
        .arg(name)
        .current_dir(dir)
        .output()
        .map_err(|error| format!("could not start sha256sum: {error}"))?;
    let line = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() && line.ends_with(&format!("  {name}\n")) {
        Ok(line)
    } else {
        Err(format!("sha256sum {name} failed ({})", output.status))
    }
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    fs::copy(from, to)
        .map(|_| ())
        .map_err(|error| format!("could not copy {}: {error}", from.display()))
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    fs::write(path, text).map_err(|error| format!("could not write {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_workspace_version() {
        let manifest = r#"
[workspace]
members = ["crates/*"]

[workspace.package]
edition = "2024"
version = "0.1.0"

[workspace.dependencies]
version = "9.9.9"
"#;
        assert_eq!(workspace_version(manifest).unwrap(), "0.1.0");
        let other = "[package]\nversion = \"1.0.0\"\n\n[workspace.package]\nedition = \"2024\"\n";
        assert!(workspace_version(other).is_err());
    }

    #[test]
    fn the_tag_must_be_v_and_the_exact_version() {
        assert!(check_tag("v0.1.0", "0.1.0").is_ok());
        for tag in [
            "0.1.0",
            "v0.1.1",
            "v0.1",
            "v0.1.0-rc.1",
            "V0.1.0",
            "v0.1.0 ",
        ] {
            let error = check_tag(tag, "0.1.0").unwrap_err();
            assert!(
                error.contains("does not match the version 0.1.0"),
                "{error}"
            );
        }
    }

    #[test]
    fn the_notes_are_the_section_of_the_version() {
        let changelog = "\
# Changelog

## [Unreleased]

- Not yet.

## [0.2.0] - 2027-02-01

### Added

- Something new.

## [0.1.0] - 2027-01-01

- The first release.

[0.2.0]: https://example.com/0.2.0
[0.1.0]: https://example.com/0.1.0
";
        assert_eq!(
            release_notes(changelog, "0.2.0").unwrap(),
            "### Added\n\n- Something new.\n"
        );
        assert_eq!(
            release_notes(changelog, "0.1.0").unwrap(),
            "- The first release.\n"
        );
        let error = release_notes(changelog, "0.3.0").unwrap_err();
        assert!(error.contains("no section for 0.3.0"), "{error}");
        let empty = "## [0.1.0] - 2027-01-01\n\n## [0.0.1]\n- Old.\n";
        let error = release_notes(empty, "0.1.0").unwrap_err();
        assert!(error.contains("is empty"), "{error}");
        // `## [0.1.0]` must not match the section of 0.1.0-rc.1 or 0.1.01.
        let close = "## [0.1.01] - 2027-01-01\n\n- Wrong.\n";
        assert!(release_notes(close, "0.1.0").is_err());
    }

    #[test]
    fn links_to_files_point_to_the_tag() {
        let changelog = "\
## [0.1.0] - 2027-01-01

- A [guide](docs/guide.md) and [`CONFIG.md`](crates/cli/CONFIG.md) (#38).
- [Keep a Changelog](https://keepachangelog.com/), [below](#limits), [root](/LICENSE).
";
        assert_eq!(
            release_notes(changelog, "0.1.0").unwrap(),
            "- A [guide](https://github.com/Diafyx/unblame/blob/v0.1.0/docs/guide.md) \
             and [`CONFIG.md`](https://github.com/Diafyx/unblame/blob/v0.1.0/crates/cli/CONFIG.md) (#38).\n\
             - [Keep a Changelog](https://keepachangelog.com/), [below](#limits), [root](/LICENSE).\n"
        );
    }
}
