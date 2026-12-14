//! The unblame build tool. Run it with `cargo xtask <command>`.
//!
//! `cargo xtask check` runs every check a pull request needs. CI calls the
//! same commands, so local runs and CI cannot drift apart.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// One command: its name, a short description, and the function that runs it.
struct Task {
    name: &'static str,
    about: &'static str,
    run: fn(&Path) -> Result<(), String>,
}

/// Every command except `check`, which runs all of these in this order.
const TASKS: &[Task] = &[
    Task {
        name: "fmt",
        about: "Check formatting",
        run: |root| cargo(root, &["fmt", "--all", "--check"], &[]),
    },
    Task {
        name: "lint",
        about: "Run clippy with warnings as errors",
        run: |root| {
            let args = "clippy --workspace --all-targets --all-features --locked -- -D warnings";
            cargo(root, &args.split(' ').collect::<Vec<_>>(), &[])
        },
    },
    Task {
        name: "test",
        about: "Run the tests",
        run: |root| {
            let args = ["test", "--workspace", "--all-features", "--locked"];
            cargo(root, &args, &[])
        },
    },
    Task {
        name: "doc",
        about: "Build the docs with warnings as errors",
        run: |root| {
            let args = "doc --workspace --no-deps --all-features --locked";
            let envs = [("RUSTDOCFLAGS", "-D warnings")];
            cargo(root, &args.split(' ').collect::<Vec<_>>(), &envs)
        },
    },
    Task {
        name: "deps",
        about: "Check that no outside package is used",
        run: deps,
    },
];

fn main() -> ExitCode {
    let root = workspace_root();
    let name = env::args().nth(1);
    let result = match name.as_deref() {
        None | Some("help" | "-h" | "--help") => {
            help();
            Ok(())
        }
        Some("check") => check(&root),
        Some(name) => match TASKS.iter().find(|task| task.name == name) {
            Some(task) => (task.run)(&root),
            None => Err(format!(
                "unknown command `{name}`. Run `cargo xtask help` to list the commands."
            )),
        },
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn help() {
    println!("Usage: cargo xtask <command>");
    println!();
    println!("Commands:");
    println!("  check  Run every command below, in order");
    for task in TASKS {
        println!("  {:<5}  {}", task.name, task.about);
    }
}

fn check(root: &Path) -> Result<(), String> {
    for task in TASKS {
        println!("\n== {}", task.name);
        (task.run)(root)?;
    }
    println!("\nAll checks passed.");
    Ok(())
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask is a direct child of the workspace root")
        .to_path_buf()
}

/// Fails if `Cargo.lock` lists a package from outside this repository.
fn deps(root: &Path) -> Result<(), String> {
    let path = root.join("Cargo.lock");
    let lock = fs::read_to_string(&path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let outside = outside_packages(&lock);
    if outside.is_empty() {
        println!("No outside packages.");
        Ok(())
    } else {
        Err(format!(
            "unblame uses no outside packages, but Cargo.lock lists: {}",
            outside.join(", ")
        ))
    }
}

/// The names of the packages that cargo downloads. `Cargo.lock` gives each of
/// them a `source` line. Crates in this repository have none.
fn outside_packages(lock: &str) -> Vec<&str> {
    let mut name = "";
    let mut outside = Vec::new();
    for line in lock.lines() {
        if let Some(value) = line.strip_prefix("name = ") {
            name = value.trim_matches('"');
        } else if line.starts_with("source = ") {
            outside.push(name);
        }
    }
    outside
}

/// Runs the cargo that started this program, so every step uses the same toolchain.
fn cargo(root: &Path, args: &[&str], envs: &[(&str, &str)]) -> Result<(), String> {
    let program = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let line = format!("cargo {}", args.join(" "));
    println!("$ {line}");
    let status = Command::new(program)
        .args(args)
        .envs(envs.iter().copied())
        .current_dir(root)
        .status()
        .map_err(|error| format!("could not start cargo: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{line}` failed ({status})"))
    }
}

#[cfg(test)]
mod tests {
    use super::outside_packages;

    #[test]
    fn our_own_crates_are_allowed() {
        let lock = r#"
[[package]]
name = "http"
version = "0.0.0"

[[package]]
name = "xtask"
version = "0.0.0"
dependencies = [
 "http",
]
"#;
        assert_eq!(outside_packages(lock), [] as [&str; 0]);
    }

    #[test]
    fn registry_and_git_packages_are_found() {
        let lock = r#"
[[package]]
name = "serde"
version = "1.0.228"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "00"

[[package]]
name = "xtask"
version = "0.0.0"
dependencies = [
 "serde",
 "other",
]

[[package]]
name = "other"
version = "0.1.0"
source = "git+https://example.com/other#0000000"
"#;
        assert_eq!(outside_packages(lock), ["serde", "other"]);
    }
}
