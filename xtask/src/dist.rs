//! Builds the files of a release: the Linux program in an archive, a
//! checksum file, and the release notes from `CHANGELOG.md`.
//!
//! The release workflow runs `cargo xtask dist`, and so can anyone on Linux.
//! With `RELEASE_TAG` set, as the workflow does for a version tag, it stops
//! before building if the tag is not `v` plus the version in `Cargo.toml`.
//! The files go to `dist/` in the target folder.
//!
//! A release has a program for each processor in [`ARCHES`]. One run builds
//! one of them: `x86_64`, or the one that `RELEASE_ARCH` names, such as
//! `RELEASE_ARCH=aarch64`. It must run on Linux on that processor, because
//! the build is checked by running it.
//!
//! The program is built for a musl Rust target, such as
//! `x86_64-unknown-linux-musl`, which links the C library musl into it. So it
//! needs no C library on the system, and runs on any Linux on its processor.
//! Before it is packed, the build is checked: it must not need a dynamic
//! loader, and it must print its version.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A processor that the release has a program for.
#[derive(Debug)]
struct Arch {
    /// The name of the processor, as Rust and `RELEASE_ARCH` spell it.
    name: &'static str,
    /// The Rust target of the program. The build says how to add it if it
    /// is missing.
    target: &'static str,
}

impl Arch {
    /// The name of the archive, and of the folder inside it, such as
    /// `unblame-x86_64-linux`. It has no version number, so that a link to
    /// the latest release always works.
    fn archive(&self) -> String {
        format!("unblame-{}-linux", self.name)
    }
}

/// The processors of the release. The first one is built when
/// `RELEASE_ARCH` is not set.
const ARCHES: &[Arch] = &[
    Arch {
        name: "x86_64",
        target: "x86_64-unknown-linux-musl",
    },
    Arch {
        name: "aarch64",
        target: "aarch64-unknown-linux-musl",
    },
];

/// The file with the checksum of the archive, in the format of `sha256sum`.
/// The release workflow joins the files of all the builds into one.
const CHECKSUMS: &str = "SHA256SUMS";

/// The release notes, for the releases page. Not part of the release.
const NOTES: &str = "notes.md";

/// The files next to the program in the archive. The license asks that
/// `LICENSE` and `NOTICE` go with every copy.
const EXTRA_FILES: &[&str] = &["LICENSE", "NOTICE", "README.md"];

/// Builds the release files. See the module docs.
pub fn run(root: &Path) -> Result<(), String> {
    let arch = pick_arch(env::var("RELEASE_ARCH").ok().as_deref())?;
    let name = arch.name;
    if !cfg!(target_os = "linux") || env::consts::ARCH != name {
        return Err(format!(
            "the program for {name} is built on {name} Linux, because the build runs it \
             to check it. This machine is {} on {}.",
            env::consts::OS,
            env::consts::ARCH
        ));
    }
    let version = workspace_version(&crate::read_text(&root.join("Cargo.toml"))?)?;
    if let Some(tag) = env::var("RELEASE_TAG").ok().filter(|tag| !tag.is_empty()) {
        check_tag(&tag, &version)?;
        println!("The tag {tag} matches the version in Cargo.toml.");
    }
    let notes = release_notes(&crate::read_text(&root.join("CHANGELOG.md"))?, &version)?;

    check_target(root, arch.target)?;
    crate::cargo(
        root,
        &[
            "build",
            "--release",
            "--locked",
            "--package",
            "unblame",
            "--target",
            arch.target,
        ],
        &[],
    )?;
    let target = target_dir(root);
    let program = target.join(arch.target).join("release").join("unblame");
    check_static(&program)?;
    check_program(root, &program, &version)?;

    let dist = target.join("dist");
    let folder_name = arch.archive();
    let folder = dist.join(&folder_name);
    fs::create_dir_all(&folder)
        .map_err(|error| format!("could not make {}: {error}", folder.display()))?;
    copy(&program, &folder.join("unblame"))?;
    for file in EXTRA_FILES {
        copy(&root.join(file), &folder.join(file))?;
    }
    let archive = format!("{folder_name}.tar.gz");
    pack(&dist, &folder_name, &archive)?;
    let line = checksum(&dist, &archive)?;
    write(&dist.join(CHECKSUMS), &line)?;
    write(&dist.join(NOTES), &notes)?;

    println!();
    println!("unblame {version} for {name} Linux, in {}:", dist.display());
    println!("  {archive}");
    println!("  {CHECKSUMS}: {}", line.trim_end());
    println!("  {NOTES} (the release notes, not a release file)");
    Ok(())
}

/// The processor that `RELEASE_ARCH` names. Not set or empty means the
/// first one, `x86_64`.
fn pick_arch(value: Option<&str>) -> Result<&'static Arch, String> {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Ok(&ARCHES[0]);
    };
    ARCHES
        .iter()
        .find(|arch| arch.name == value)
        .ok_or_else(|| {
            let names: Vec<&str> = ARCHES.iter().map(|arch| arch.name).collect();
            format!(
                "RELEASE_ARCH is `{value}`, but the release has a program only for: {}",
                names.join(", ")
            )
        })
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

/// Stops before building if the Rust target of the release is missing, with
/// the command that adds it. Cargo's own error would not say how.
fn check_target(root: &Path, target: &str) -> Result<(), String> {
    let output = crate::output(root, "rustc", &["--print", "sysroot"], None)?;
    let sysroot = String::from_utf8_lossy(&output.stdout);
    let library = Path::new(sysroot.trim()).join("lib/rustlib").join(target);
    if output.status.success() && library.is_dir() {
        Ok(())
    } else {
        Err(format!(
            "the release is built for the Rust target {target}, which is not installed. \
             Add it with `rustup target add {target}`."
        ))
    }
}

/// Stops if the built program needs a dynamic loader, such as the one of
/// glibc. Such a program runs only on systems with the right C library.
fn check_static(program: &Path) -> Result<(), String> {
    let elf = fs::read(program)
        .map_err(|error| format!("could not read {}: {error}", program.display()))?;
    if needs_loader(&elf)? {
        Err(format!(
            "{} needs a dynamic loader, so it would not run on every Linux",
            program.display()
        ))
    } else {
        println!("The program needs no dynamic loader.");
        Ok(())
    }
}

/// Whether a 64-bit little-endian ELF file names a dynamic loader: whether
/// one of its program headers has the type `PT_INTERP`.
fn needs_loader(elf: &[u8]) -> Result<bool, String> {
    const PT_INTERP: usize = 3;
    let not_elf = || "the program is not a 64-bit little-endian ELF file".to_owned();
    let bytes = |at: usize, size: usize| elf.get(at..at + size).ok_or_else(not_elf);
    if bytes(0, 6)? != b"\x7fELF\x02\x01" {
        return Err(not_elf());
    }
    let number = |at: usize, size: usize| {
        let mut word = [0; 8];
        word[..size].copy_from_slice(bytes(at, size)?);
        usize::try_from(u64::from_le_bytes(word)).map_err(|_| not_elf())
    };
    // From the ELF header: where the program headers start, how large each
    // one is and how many there are.
    let (start, size, count) = (number(0x20, 8)?, number(0x36, 2)?, number(0x38, 2)?);
    for header in 0..count {
        let at = header
            .checked_mul(size)
            .and_then(|offset| offset.checked_add(start))
            .ok_or_else(not_elf)?;
        if number(at, 4)? == PT_INTERP {
            return Ok(true);
        }
    }
    Ok(false)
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

/// Makes `<name>` in `dir` from `folder` in `dir`, with gzip. With
/// `SOURCE_DATE_EPOCH` set, as the workflow does, every file gets that time,
/// so the same commit gives the same archive.
fn pack(dir: &Path, folder: &str, name: &str) -> Result<(), String> {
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
    args.push(format!("{folder}/unblame"));
    args.extend(EXTRA_FILES.iter().map(|file| format!("{folder}/{file}")));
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
    fn release_arch_picks_the_program() {
        for value in [None, Some("")] {
            let arch = pick_arch(value).unwrap();
            assert_eq!(arch.target, "x86_64-unknown-linux-musl");
            // The name that the README and old download links use.
            assert_eq!(arch.archive(), "unblame-x86_64-linux");
        }
        let arch = pick_arch(Some("aarch64")).unwrap();
        assert_eq!(arch.target, "aarch64-unknown-linux-musl");
        assert_eq!(arch.archive(), "unblame-aarch64-linux");
        for value in ["arm64", "AARCH64", "x86_64 ", "riscv64"] {
            let error = pick_arch(Some(value)).unwrap_err();
            assert!(error.contains("only for: x86_64, aarch64"), "{error}");
        }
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

    /// A 64-bit ELF header with program headers of these types, 56 bytes
    /// each, right after it.
    fn elf(types: &[u32]) -> Vec<u8> {
        let mut elf = vec![0; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[0x20..0x28].copy_from_slice(&64_u64.to_le_bytes());
        elf[0x36..0x38].copy_from_slice(&56_u16.to_le_bytes());
        elf[0x38..0x3a].copy_from_slice(&u16::try_from(types.len()).unwrap().to_le_bytes());
        for kind in types {
            let mut header = vec![0; 56];
            header[..4].copy_from_slice(&kind.to_le_bytes());
            elf.extend(header);
        }
        elf
    }

    #[test]
    fn a_program_with_an_interpreter_needs_a_loader() {
        // 1 is PT_LOAD, 2 is PT_DYNAMIC and 3 is PT_INTERP. A static program
        // made as a PIE has PT_DYNAMIC too, but no PT_INTERP.
        assert!(!needs_loader(&elf(&[1, 1, 2])).unwrap());
        assert!(needs_loader(&elf(&[1, 3, 2])).unwrap());
        assert!(!needs_loader(&elf(&[])).unwrap());
    }

    #[test]
    fn a_file_that_is_not_elf_is_an_error() {
        for file in [
            Vec::new(),
            b"#!/bin/sh\n".to_vec(),
            elf(&[3])[..40].to_vec(),
        ] {
            let error = needs_loader(&file).unwrap_err();
            assert!(
                error.contains("not a 64-bit little-endian ELF file"),
                "{error}"
            );
        }
        // A 32-bit ELF file.
        let mut elf32 = elf(&[]);
        elf32[4] = 1;
        assert!(needs_loader(&elf32).is_err());
        // Program headers that end past the end of the file.
        let mut cut = elf(&[1, 1]);
        cut.truncate(64 + 56 + 2);
        assert!(needs_loader(&cut).is_err());
    }

    /// The test program itself is built for glibc, so it needs its loader.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn a_program_built_for_glibc_needs_a_loader() {
        let program = fs::read(env::current_exe().unwrap()).unwrap();
        assert!(needs_loader(&program).unwrap());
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
