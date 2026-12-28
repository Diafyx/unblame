//! `unblame check`: starts every service once, to show that the config file
//! works before anything is recorded or replayed.

use crate::config::{self, Config};
use crate::copy::{self, Copy, Pick};
use crate::guard::Guard;
use crate::say;
use std::fs;
use std::path::Path;

/// Where users read about the config file.
pub const CONFIG_HELP: &str = "https://github.com/Diafyx/unblame/blob/main/crates/cli/CONFIG.md";

/// Reads and checks a config file. The error names the file and the line.
pub fn load(path: &Path) -> Result<Config, String> {
    let read = |error: std::io::Error| {
        format!(
            "cannot read {}: {error}. Name the config file with --config, or write one as {CONFIG_HELP} explains.",
            path.display()
        )
    };
    let text = fs::read_to_string(path).map_err(read)?;
    let here = fs::canonicalize(path).map_err(read)?;
    let here = here.parent().unwrap_or(Path::new("/"));
    config::parse(&text, here).map_err(|error| {
        let separator = if error.line > 0 { ", " } else { ": " };
        format!("{}{separator}{error}", path.display())
    })
}

/// Runs the check, and prints what it does.
pub fn run(path: &Path) -> Result<(), String> {
    let config = load(path)?;
    let guard = Guard::start().map_err(|error| {
        format!("could not start the guard, which stops the services if unblame is killed: {error}")
    })?;
    say(format_args!(
        "Read {}: {}, customers call {}.",
        path.display(),
        count(config.services.len(), "service"),
        config.entry
    ));
    say("Starting the new version of every service:");
    round(&config, copy::new_versions, &guard)?;
    let changes = config.changes();
    if changes.is_empty() {
        say(
            "Every service starts and stops. No service has an `old` command, so there is no change to test yet.",
        );
        return Ok(());
    }
    say(old_round(&changes, config.services.len()));
    round(&config, copy::old_versions, &guard)
        .map_err(|error| format!("with the old versions, {error}"))?;
    say(format_args!(
        "Every service starts and stops. {} can be tested: {}.",
        count(changes.len(), "change"),
        list(&changes)
    ));
    Ok(())
}

/// Starts one copy, prints where each service listens, and stops it.
fn round(config: &Config, pick: Pick, guard: &Guard) -> Result<(), String> {
    let width = config
        .services
        .iter()
        .map(|service| service.name.len())
        .max()
        .unwrap_or(0);
    let mut copy = Copy::start(config, pick, guard, &mut |name, address, took| {
        let entry = if name == config.entry {
            ", the entry"
        } else {
            ""
        };
        say(format_args!(
            "  {name:width$}  ready at {address} after {:.1} s{entry}",
            took.as_secs_f64()
        ));
    })
    .map_err(|error| error.to_string())?;
    let ended = copy.stop();
    if let Some((name, status, output)) = ended.into_iter().next() {
        return Err(format!(
            "`{name}` was ready, but stopped by itself before unblame stopped it ({status}).{}",
            copy::show_output(&output)
        ));
    }
    say("  Stopped them again.");
    Ok(())
}

fn count(n: usize, thing: &str) -> String {
    if n == 1 {
        format!("1 {thing}")
    } else {
        format!("{n} {thing}s")
    }
}

/// The line before the round with the old versions. It names the rest only
/// if some services have no `old` command.
fn old_round(changes: &[&str], services: usize) -> String {
    if changes.len() == services {
        "Starting the old version of every service:".to_owned()
    } else {
        format!(
            "Starting the old version of {}, and the new version of the rest:",
            list(changes)
        )
    }
}

/// Joins names like "a, b and c".
fn list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_read_like_english() {
        assert_eq!(list(&[]), "");
        assert_eq!(list(&["a"]), "a");
        assert_eq!(list(&["a", "b"]), "a and b");
        assert_eq!(list(&["a", "b", "c"]), "a, b and c");
        assert_eq!(count(1, "change"), "1 change");
        assert_eq!(count(3, "change"), "3 changes");
    }

    #[test]
    fn the_rest_is_named_only_if_there_is_a_rest() {
        assert_eq!(
            old_round(&["a", "b"], 2),
            "Starting the old version of every service:"
        );
        assert_eq!(
            old_round(&["a"], 2),
            "Starting the old version of a, and the new version of the rest:"
        );
    }
}
