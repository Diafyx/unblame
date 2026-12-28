//! The unblame build tool. Run it with `cargo xtask <command>`.
//!
//! `cargo xtask check` runs every check a pull request needs. CI calls the
//! same commands, so local runs and CI cannot drift apart.

mod dist;
mod filters;
mod hygiene;
mod select;
mod size;

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};

/// One command: its name, a short description, and the function that runs it.
struct Task {
    name: &'static str,
    about: &'static str,
    run: fn(&Path) -> Result<(), String>,
}

/// The commands that `check` runs, in this order.
const CHECKS: &[Task] = &[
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
    Task {
        name: "filters",
        about: "Check that every tracked file matches a CI path group",
        run: filters::check,
    },
    Task {
        name: "typos",
        about: "Check spelling",
        run: |root| uv_tool(root, &["typos"]),
    },
    Task {
        name: "workflows",
        about: "Check the GitHub workflows (actionlint and zizmor)",
        run: |root| {
            uv_tool(root, &["actionlint"])?;
            uv_tool(root, &["zizmor", ".github"])
        },
    },
];

/// The commands that `check` does not run.
const OTHERS: &[Task] = &[
    Task {
        name: "msrv",
        about: "Run the tests with the oldest supported Rust",
        run: msrv,
    },
    Task {
        name: "dist",
        about: "Build the release files for x86_64 Linux in target/dist",
        run: dist::run,
    },
    Task {
        name: "pr-size",
        about: "Print the size label for the changes since origin/main",
        run: size::run,
    },
    Task {
        name: "ci-select",
        about: "Pick the CI jobs to run (only for CI)",
        run: select::run,
    },
    Task {
        name: "pr-hygiene",
        about: "Check a pull request against the pull request rules (only for CI)",
        run: hygiene::run,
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
        Some(name) => match CHECKS.iter().chain(OTHERS).find(|task| task.name == name) {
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
    println!("  check       Run these, in order:");
    for task in CHECKS {
        println!("  {:<10}  {}", task.name, task.about);
    }
    println!();
    println!("Other commands:");
    for task in OTHERS {
        println!("  {:<10}  {}", task.name, task.about);
    }
}

fn check(root: &Path) -> Result<(), String> {
    for task in CHECKS {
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
    let lock = read_text(&root.join("Cargo.lock"))?;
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

/// Runs `cargo xtask test` with the Rust version that `rust-version` names. It
/// must be installed: `rustup toolchain install <version> --profile minimal`.
fn msrv(root: &Path) -> Result<(), String> {
    let manifest = read_text(&root.join("Cargo.toml"))?;
    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("rust-version = "))
        .map(|value| value.trim_matches('"'))
        .ok_or("rust-version is missing from the root Cargo.toml")?;
    run(
        root,
        "rustup",
        &["run", version, "cargo", "xtask", "test"],
        &[],
    )
}

/// Runs one of the lint tools that `pyproject.toml` and `uv.lock` pin. Without
/// uv, the step is skipped on a developer machine and fails in CI.
fn uv_tool(root: &Path, tool: &[&str]) -> Result<(), String> {
    let found = Command::new("uv").arg("--version").output().is_ok();
    if !found && env::var_os("CI").is_none() {
        println!(
            "Skipped, because uv is not installed. CI runs this step. \
             To run it here, see https://docs.astral.sh/uv/getting-started/installation/"
        );
        return Ok(());
    }
    let mut args = vec!["run", "--locked", "--isolated", "--only-group", "lint"];
    args.extend_from_slice(tool);
    run(root, "uv", &args, &[])
}

/// Runs the cargo that started this program, so every step uses the same toolchain.
fn cargo(root: &Path, args: &[&str], envs: &[(&str, &str)]) -> Result<(), String> {
    let program = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    run(root, &program, args, envs)
}

fn run(root: &Path, program: &str, args: &[&str], envs: &[(&str, &str)]) -> Result<(), String> {
    let name = program.rsplit('/').next().unwrap_or(program);
    let line = format!("{name} {}", args.join(" "));
    println!("$ {line}");
    let status = Command::new(program)
        .args(args)
        .envs(envs.iter().copied())
        .current_dir(root)
        .status()
        .map_err(|error| format!("could not start {name}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{line}` failed ({status})"))
    }
}

/// Runs a program and captures its output, whether it succeeds or not.
fn output(
    root: &Path,
    program: &str,
    args: &[&str],
    stdin: Option<&str>,
) -> Result<Output, String> {
    let mut child = Command::new(program)
        .args(args)
        .current_dir(root)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not start {program}: {error}"))?;
    // Write stdin from another thread, so a child that fills its output pipe
    // before reading all its input cannot block both sides.
    let pipe = child.stdin.take();
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || match (stdin, pipe) {
            (Some(text), Some(mut pipe)) => pipe.write_all(text.as_bytes()),
            _ => Ok(()),
        });
        let output = child
            .wait_with_output()
            .map_err(|error| format!("could not run {program}: {error}"))?;
        writer
            .join()
            .expect("the stdin writer does not panic")
            .map_err(|error| format!("could not write to {program}: {error}"))?;
        Ok(output)
    })
}

/// Appends text to the file that an environment variable names, such as
/// `GITHUB_OUTPUT`. Does nothing when the variable is not set.
fn append_env_file(name: &str, text: &str) -> Result<(), String> {
    let Some(path) = env::var_os(name) else {
        return Ok(());
    };
    OpenOptions::new()
        .append(true)
        .open(&path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|error| format!("could not write {name}: {error}"))
}

fn read_text(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| format!("could not read {}: {error}", path.display()))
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
