//! The config file, which lists the services and how to start them.
//!
//! [`CONFIG.md`](../CONFIG.md) describes the format for users. In short:
//!
//! ```text
//! entry = shop
//!
//! [stock]
//! old = ./stock-v1 --port {port}
//! new = ./stock-v2 --port {port}
//!
//! [shop]
//! new = ./shop --port {port} --stock {stock}
//! ```

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The file unblame reads when no other is named.
pub const DEFAULT_FILE: &str = "unblame.conf";

/// How long a service may take to accept connections, if the file does not
/// say.
const DEFAULT_WAIT: u64 = 30;

/// The longest wait the file may ask for, in seconds.
const MAX_WAIT: u64 = 3600;

/// How long one read or write on a connection may wait, if the file does not
/// say. It is the HTTP library's own default.
const DEFAULT_TIMEOUT: u64 = 5;

/// The longest timeout the file may ask for, in seconds.
const MAX_TIMEOUT: u64 = 3600;

/// Placeholders that are not the name of a service.
const BUILT_IN: [&str; 3] = ["port", "dir", "here"];

/// A config file that has been read and checked.
#[derive(Debug)]
pub struct Config {
    /// The service that customers call.
    pub entry: String,
    /// How long a service may take to accept connections.
    pub wait: Duration,
    /// How long one read or write on a connection may wait, when recording
    /// and when replaying.
    pub timeout: Duration,
    /// The services, in an order in which they can start: every service
    /// comes after the services whose addresses it needs.
    pub services: Vec<Service>,
    /// The folder that holds the config file.
    pub here: PathBuf,
}

impl Config {
    /// The services that have an old command, so undoing their change can
    /// be tested.
    pub fn changes(&self) -> Vec<&str> {
        self.services
            .iter()
            .filter(|service| service.old.is_some())
            .map(|service| service.name.as_str())
            .collect()
    }
}

/// One service in the file.
#[derive(Debug)]
pub struct Service {
    pub name: String,
    /// The command that starts the version that runs now.
    pub new: Command,
    /// The command that starts the version before the change, if there is a
    /// change to test.
    pub old: Option<Command>,
    pub address: Address,
    /// A folder to copy into the service's own folder before it starts.
    pub files: Option<PathBuf>,
    /// Whether the service speaks HTTP. A service that does not, such as a
    /// database, gets no recorder in front of it.
    pub http: bool,
}

/// How unblame learns where a service listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Address {
    /// unblame picks a free port and puts it in the command as `{port}`.
    Given,
    /// The service picks its own port and prints its address as the first
    /// line of its output.
    Printed,
}

/// A command with placeholders, as written in the file.
#[derive(Debug)]
pub struct Command {
    /// The line it is on, for error messages.
    pub line: usize,
    words: Vec<Vec<Part>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Text(String),
    Port,
    Dir,
    Here,
    Service(String),
}

/// The values that fill in the placeholders of one command.
pub struct Values<'a> {
    pub port: Option<u16>,
    pub dir: &'a Path,
    pub here: &'a Path,
    pub addresses: &'a BTreeMap<String, SocketAddr>,
}

impl Command {
    /// Fills in the placeholders. Returns the program and its arguments.
    ///
    /// A program path that has a `/` in it but does not start with one is
    /// taken from the folder of the config file, as if it were run there.
    ///
    /// # Panics
    ///
    /// If a value is missing. [`parse`] makes sure that every placeholder
    /// has one, as long as the services start in the order of the config.
    pub fn expand(&self, values: &Values<'_>) -> (PathBuf, Vec<OsString>) {
        let mut words = self.words.iter().map(|parts| {
            let mut word = OsString::new();
            for part in parts {
                match part {
                    Part::Text(text) => word.push(text),
                    Part::Port => word.push(values.port.expect("checked by parse").to_string()),
                    Part::Dir => word.push(values.dir),
                    Part::Here => word.push(values.here),
                    Part::Service(name) => word.push(values.addresses[name].to_string()),
                }
            }
            word
        });
        let program = PathBuf::from(words.next().expect("parse refuses empty commands"));
        let program = if program.is_relative() && program.components().count() > 1 {
            values.here.join(program)
        } else {
            program
        };
        (program, words.collect())
    }

    fn uses(&self) -> impl Iterator<Item = &Part> {
        self.words.iter().flatten()
    }

    fn services(&self) -> impl Iterator<Item = &str> {
        self.uses().filter_map(|part| match part {
            Part::Service(name) => Some(name.as_str()),
            _ => None,
        })
    }
}

/// A mistake in the config file.
#[derive(Debug, PartialEq, Eq)]
pub struct Error {
    /// The line of the mistake, or 0 if it is about the whole file.
    pub line: usize,
    pub message: String,
}

impl Error {
    fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line > 0 {
            write!(f, "line {}: ", self.line)?;
        }
        f.write_str(&self.message)
    }
}

/// One `key = value` line.
struct Setting<'a> {
    line: usize,
    value: &'a str,
}

/// A `[name]` section, before its settings are checked.
struct Section<'a> {
    name: &'a str,
    line: usize,
    settings: BTreeMap<&'a str, Setting<'a>>,
}

const TOP_KEYS: [&str; 3] = ["entry", "wait", "timeout"];
const SERVICE_KEYS: [&str; 5] = ["old", "new", "address", "files", "http"];

/// Reads a config file. `here` is the folder that holds it, as an absolute
/// path. Relative paths in the file start there.
///
/// # Errors
///
/// If the file has a mistake. The error says where, and what to do.
pub fn parse(text: &str, here: &Path) -> Result<Config, Error> {
    let mut top = BTreeMap::new();
    let mut sections: Vec<Section<'_>> = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let content = raw.trim();
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        if let Some(rest) = content.strip_prefix('[') {
            let Some(name) = rest.strip_suffix(']') else {
                return Err(Error::new(line, "a section must look like `[stock]`."));
            };
            let name = name.trim();
            check_name(name).map_err(|message| Error::new(line, message))?;
            if let Some(first) = sections.iter().find(|section| section.name == name) {
                return Err(Error::new(
                    line,
                    format!(
                        "the service `{name}` is already on line {}. Give each service one section.",
                        first.line
                    ),
                ));
            }
            sections.push(Section {
                name,
                line,
                settings: BTreeMap::new(),
            });
            continue;
        }
        let Some((key, value)) = content.split_once('=') else {
            return Err(Error::new(
                line,
                "this is not like `name = value` or `[service]`. Lines that start with # are comments.",
            ));
        };
        let (key, value) = (key.trim(), value.trim());
        if value.is_empty() {
            return Err(Error::new(line, format!("`{key}` has no value.")));
        }
        let (settings, allowed, place) = match sections.last_mut() {
            None => (&mut top, &TOP_KEYS[..], "at the top of the file"),
            Some(section) => (&mut section.settings, &SERVICE_KEYS[..], "in a service"),
        };
        if !allowed.contains(&key) {
            return Err(Error::new(line, misplaced(key, place)));
        }
        if let Some(first) = settings.insert(key, Setting { line, value }) {
            return Err(Error::new(
                line,
                format!(
                    "`{key}` is already set on line {}. Keep one of them.",
                    first.line
                ),
            ));
        }
    }
    build(&top, &sections, here)
}

fn misplaced(key: &str, place: &str) -> String {
    if TOP_KEYS.contains(&key) {
        format!("`{key}` belongs at the top of the file, before the first [service].")
    } else if SERVICE_KEYS.contains(&key) {
        format!("`{key}` belongs to a service. Put it below a line like [stock].")
    } else {
        let allowed = if place.starts_with("at") {
            TOP_KEYS.join(", ")
        } else {
            SERVICE_KEYS.join(", ")
        };
        format!("unknown setting `{key}`. Use one of these {place}: {allowed}.")
    }
}

fn check_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let good = chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if !good {
        return Err(format!(
            "`{name}` cannot be a service name. Use small letters, digits, - and _, starting with a letter."
        ));
    }
    if BUILT_IN.contains(&name) {
        return Err(format!(
            "`{name}` cannot be a service name, because {{{name}}} is a placeholder already."
        ));
    }
    Ok(())
}

fn build(
    top: &BTreeMap<&str, Setting<'_>>,
    sections: &[Section<'_>],
    here: &Path,
) -> Result<Config, Error> {
    if sections.is_empty() {
        return Err(Error::new(
            0,
            "the file lists no services. Add one like this:\n\n[shop]\nnew = ./shop --port {port}",
        ));
    }
    let names: Vec<&str> = sections.iter().map(|section| section.name).collect();
    let Some(entry) = top.get("entry") else {
        return Err(Error::new(
            0,
            format!(
                "the file does not say which service customers call. Add a line like `entry = {}` at the top.",
                names[0]
            ),
        ));
    };
    if !names.contains(&entry.value) {
        return Err(Error::new(
            entry.line,
            format!(
                "the entry `{}` is not a service in this file. The services are: {}.",
                entry.value,
                names.join(", ")
            ),
        ));
    }
    let wait = match top.get("wait") {
        None => DEFAULT_WAIT,
        Some(wait) => wait
            .value
            .parse()
            .ok()
            .filter(|seconds| (1..=MAX_WAIT).contains(seconds))
            .ok_or_else(|| {
                Error::new(
                    wait.line,
                    format!(
                        "`wait` is the number of seconds a service may take to start, a whole number from 1 to {MAX_WAIT}, like `wait = 30`."
                    ),
                )
            })?,
    };
    let timeout = match top.get("timeout") {
        None => DEFAULT_TIMEOUT,
        Some(timeout) => timeout
            .value
            .parse()
            .ok()
            .filter(|seconds| (1..=MAX_TIMEOUT).contains(seconds))
            .ok_or_else(|| {
                Error::new(
                    timeout.line,
                    format!(
                        "`timeout` is the number of seconds a service may send nothing before it counts as failed, a whole number from 1 to {MAX_TIMEOUT}, like `timeout = 30`."
                    ),
                )
            })?,
    };
    let services = sections
        .iter()
        .map(|section| service(section, &names, here))
        .collect::<Result<Vec<_>, _>>()?;
    let entry_section = sections
        .iter()
        .find(|section| section.name == entry.value)
        .expect("the entry is one of the services");
    if let Some(http) = entry_section.settings.get("http") {
        return Err(Error::new(
            http.line,
            format!(
                "the entry `{}` has `http = no`, but the entry must speak HTTP: unblame records the requests that customers send to it, and sends them again.",
                entry.value
            ),
        ));
    }
    Ok(Config {
        entry: entry.value.to_owned(),
        wait: Duration::from_secs(wait),
        timeout: Duration::from_secs(timeout),
        services: start_order(services, sections)?,
        here: here.to_owned(),
    })
}

fn service(section: &Section<'_>, names: &[&str], here: &Path) -> Result<Service, Error> {
    let name = section.name;
    let settings = &section.settings;
    let address = match settings.get("address") {
        None => Address::Given,
        Some(setting) if setting.value == "printed" => Address::Printed,
        Some(setting) => {
            return Err(Error::new(
                setting.line,
                "`address` can only be `printed`, for a service that picks its own port and prints its address. Without it, unblame picks the port.",
            ));
        }
    };
    let command = |key| {
        settings
            .get(key)
            .map(|setting| command(name, setting, names, address))
            .transpose()
    };
    let Some(new) = command("new")? else {
        return Err(Error::new(
            section.line,
            format!(
                "the service `{name}` has no `new` command. Add a line like `new = ./{name} --port {{port}}` below it."
            ),
        ));
    };
    let old = command("old")?;
    let http = match settings.get("http") {
        None => true,
        Some(setting) if setting.value == "no" => false,
        Some(setting) => {
            return Err(Error::new(
                setting.line,
                "`http` can only be `no`, for a service that does not speak HTTP, such as a database. Leave it out for a service that speaks HTTP.",
            ));
        }
    };
    let files = match settings.get("files") {
        None => None,
        Some(setting) => {
            let path = here.join(setting.value);
            if !path.is_dir() {
                return Err(Error::new(
                    setting.line,
                    format!(
                        "`files` must name a folder, and {} is not one.",
                        path.display()
                    ),
                ));
            }
            Some(path)
        }
    };
    Ok(Service {
        name: name.to_owned(),
        new,
        old,
        address,
        files,
        http,
    })
}

fn command(
    name: &str,
    setting: &Setting<'_>,
    names: &[&str],
    address: Address,
) -> Result<Command, Error> {
    let line = setting.line;
    let error = |message: String| Error::new(line, message);
    let words = split(setting.value).map_err(error)?;
    let words = words.iter().map(|word| parts(word)).collect();
    let command = Command { line, words };
    for part in command.uses() {
        if let Part::Service(used) = part {
            if used == name {
                return Err(error(format!(
                    "the command of `{name}` uses {{{name}}}, its own address. Use {{port}} instead."
                )));
            }
            if !names.contains(&used.as_str()) {
                return Err(error(format!(
                    "unknown placeholder {{{used}}}. Use {{port}}, {{dir}}, {{here}} or the name of a service: {}.",
                    names.join(", ")
                )));
            }
        }
    }
    let port = command.uses().any(|part| *part == Part::Port);
    match address {
        Address::Printed if port => Err(error(
            "this service prints its own address (`address = printed`), so {port} has no value. Remove one of them.".to_owned(),
        )),
        Address::Given if !port => Err(error(
            "the command does not use {port}, so the service cannot know which port to listen on. Add {port} where the service takes its port, or add `address = printed` if it picks its own port and prints its address.".to_owned(),
        )),
        _ => Ok(command),
    }
}

/// Splits a command into words at spaces and tabs. Quotes keep spaces in a
/// word, and are removed. There is no other escaping.
fn split(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote = None;
    for c in text.chars() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => word.push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                in_word = true;
            }
            None if c == ' ' || c == '\t' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            None => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if let Some(open) = quote {
        return Err(format!(
            "a {open} quote is not closed. Close it, or put the text in the other kind of quotes."
        ));
    }
    if in_word {
        words.push(word);
    }
    if words.first().is_none_or(String::is_empty) {
        return Err("the command has no program.".to_owned());
    }
    Ok(words)
}

/// Finds the placeholders in one word. A placeholder is a name of small
/// letters, digits, - and _ in braces, starting with a letter, like
/// `{port}`. Other braces are kept as they are.
fn parts(word: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let mut rest = word;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let name_end = after
            .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'))
            .unwrap_or(after.len());
        let name = &after[..name_end];
        let is_placeholder = name.starts_with(|c: char| c.is_ascii_lowercase())
            && after[name_end..].starts_with('}');
        if !is_placeholder {
            text.push_str(&rest[..=start]);
            rest = after;
            continue;
        }
        text.push_str(&rest[..start]);
        if !text.is_empty() {
            parts.push(Part::Text(std::mem::take(&mut text)));
        }
        parts.push(match name {
            "port" => Part::Port,
            "dir" => Part::Dir,
            "here" => Part::Here,
            _ => Part::Service(name.to_owned()),
        });
        rest = &after[name_end + 1..];
    }
    text.push_str(rest);
    if !text.is_empty() || parts.is_empty() {
        parts.push(Part::Text(text));
    }
    parts
}

/// Puts every service after the services whose addresses it uses, and keeps
/// the order of the file where it can.
fn start_order(
    mut services: Vec<Service>,
    sections: &[Section<'_>],
) -> Result<Vec<Service>, Error> {
    let mut ordered = Vec::with_capacity(services.len());
    while !services.is_empty() {
        let ready = services.iter().position(|service| {
            let uses = service
                .new
                .services()
                .chain(service.old.iter().flat_map(Command::services));
            uses.into_iter()
                .all(|used| ordered.iter().any(|done: &Service| done.name == used))
        });
        let Some(ready) = ready else {
            let names: Vec<&str> = services
                .iter()
                .map(|service| service.name.as_str())
                .collect();
            let line = sections
                .iter()
                .find(|section| section.name == names[0])
                .map_or(0, |section| section.line);
            return Err(Error::new(
                line,
                format!(
                    "these services use each other's addresses, so none of them can start first: {}.",
                    names.join(", ")
                ),
            ));
        };
        ordered.push(services.remove(ready));
    }
    Ok(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOP: &str = "\
# The demo shop
entry = shop
wait = 5

[shop]
old = ./shop-v1 --port {port} --stock {stock}
new = ./shop-v2 --port {port} --stock {stock} --data {dir}/data

[stock]
new = 'stock server' --listen 127.0.0.1:{port} --config {here}/stock.conf
";

    fn here() -> PathBuf {
        PathBuf::from("/srv/my shop")
    }

    fn error(text: &str) -> Error {
        parse(text, &here()).expect_err("accepted a broken file")
    }

    #[test]
    fn reads_a_whole_file() {
        let config = parse(SHOP, &here()).unwrap();
        assert_eq!(config.entry, "shop");
        assert_eq!(config.wait, Duration::from_secs(5));
        let names: Vec<&str> = config.services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["stock", "shop"], "stock must start first");
        assert_eq!(config.changes(), ["shop"]);
        assert_eq!(config.services[1].new.line, 7);
        assert_eq!(config.services[1].old.as_ref().unwrap().line, 6);
        assert!(config.services[0].old.is_none());
        assert_eq!(config.services[0].address, Address::Given);
    }

    #[test]
    fn fills_in_the_placeholders() {
        let config = parse(SHOP, &here()).unwrap();
        let addresses = BTreeMap::from([("stock".to_owned(), "127.0.0.1:4001".parse().unwrap())]);
        let dir = PathBuf::from("/tmp/unblame-1-0/shop");
        let values = Values {
            port: Some(4002),
            dir: &dir,
            here: &here(),
            addresses: &addresses,
        };
        let (program, args) = config.services[1].new.expand(&values);
        assert_eq!(program, Path::new("/srv/my shop/./shop-v2"));
        assert_eq!(
            args,
            [
                "--port",
                "4002",
                "--stock",
                "127.0.0.1:4001",
                "--data",
                "/tmp/unblame-1-0/shop/data"
            ]
        );
        let (program, args) = config.services[0].new.expand(&values);
        assert_eq!(
            program,
            Path::new("stock server"),
            "no slash, so found on the PATH"
        );
        assert_eq!(
            args,
            [
                "--listen",
                "127.0.0.1:4002",
                "--config",
                "/srv/my shop/stock.conf"
            ]
        );
    }

    #[test]
    fn an_absolute_program_is_kept() {
        let text = "entry = a\n[a]\nnew = /bin/a {port}\n";
        let config = parse(text, &here()).unwrap();
        let values = Values {
            port: Some(1),
            dir: Path::new("/d"),
            here: &here(),
            addresses: &BTreeMap::new(),
        };
        assert_eq!(
            config.services[0].new.expand(&values).0,
            Path::new("/bin/a")
        );
    }

    #[test]
    fn splits_words_like_a_shell_without_escapes() {
        assert_eq!(split("a  b\tc").unwrap(), ["a", "b", "c"]);
        assert_eq!(
            split(r#"sh -c 'echo "hi there"' x"#).unwrap(),
            ["sh", "-c", "echo \"hi there\"", "x"]
        );
        assert_eq!(split(r#"a "" b"#).unwrap(), ["a", "", "b"]);
        assert_eq!(split(r#"a"b c"d"#).unwrap(), ["ab cd"]);
        assert!(split("a 'b").unwrap_err().contains("' quote is not closed"));
        assert!(
            split(r#"a "b"#)
                .unwrap_err()
                .contains("\" quote is not closed")
        );
        assert!(split("''").is_err());
    }

    #[test]
    fn only_lowercase_names_in_braces_are_placeholders() {
        assert_eq!(parts("{port}"), [Part::Port]);
        assert_eq!(
            parts("x{dir}y{here}"),
            [
                Part::Text("x".into()),
                Part::Dir,
                Part::Text("y".into()),
                Part::Here
            ]
        );
        for kept in [
            "${HOME}",
            "{}",
            "{1}",
            "{port",
            "a{b c}",
            "{-x}",
            "{{port}}x",
        ] {
            let found = parts(kept);
            let all_text = found.iter().all(|part| matches!(part, Part::Text(_)));
            if kept == "{{port}}x" {
                assert_eq!(
                    found,
                    [Part::Text("{".into()), Part::Port, Part::Text("}x".into())]
                );
            } else {
                assert!(all_text, "{kept} gave {found:?}");
                assert_eq!(found, [Part::Text(kept.into())]);
            }
        }
    }

    /// Broken files, the line of the mistake, and words of the message.
    const MISTAKES: &[(&str, usize, &str)] = &[
        (
            "entry = a\n[a]\nnew = a {port}\nnew = b {port}\n",
            4,
            "already set on line 3",
        ),
        (
            "entry = a\n[a]\nnew = a {port}\n[a]\nnew = a {port}\n",
            4,
            "already on line 2",
        ),
        (
            "entry = a\n[a]\nnew = a {port}\nport 4000\n",
            4,
            "not like `name = value`",
        ),
        (
            "entry = a\n[a\nnew = a {port}\n",
            2,
            "must look like `[stock]`",
        ),
        (
            "entry = a\n[A]\nnew = a {port}\n",
            2,
            "cannot be a service name",
        ),
        (
            "entry = a\n[port]\nnew = a {port}\n",
            2,
            "is a placeholder already",
        ),
        ("entry = a\n[a]\nnew =\n", 3, "`new` has no value"),
        (
            "entry = a\n[a]\nnew = a {port}\nentry = a\n",
            4,
            "belongs at the top",
        ),
        ("new = a {port}\n[a]\n", 1, "belongs to a service"),
        (
            "colour = red\n",
            1,
            "Use one of these at the top of the file: entry, wait, timeout",
        ),
        (
            "entry = a\n[a]\nnew = a {port}\nolde = a\n",
            4,
            "Use one of these in a service: old, new",
        ),
        (
            "entry = b\n[a]\nnew = a {port}\n",
            1,
            "The services are: a.",
        ),
        (
            "wait = 0\nentry = a\n[a]\nnew = a {port}\n",
            1,
            "from 1 to 3600",
        ),
        (
            "wait = 3601\nentry = a\n[a]\nnew = a {port}\n",
            1,
            "from 1 to 3600",
        ),
        (
            "wait = soon\nentry = a\n[a]\nnew = a {port}\n",
            1,
            "like `wait = 30`",
        ),
        (
            "entry = a\ntimeout = 0\n[a]\nnew = a {port}\n",
            2,
            "`timeout` is the number of seconds a service may send nothing",
        ),
        (
            "entry = a\ntimeout = 3601\n[a]\nnew = a {port}\n",
            2,
            "a whole number from 1 to 3600, like `timeout = 30`",
        ),
        (
            "entry = a\ntimeout = 2.5\n[a]\nnew = a {port}\n",
            2,
            "like `timeout = 30`",
        ),
        (
            "entry = a\ntimeout = -1\n[a]\nnew = a {port}\n",
            2,
            "like `timeout = 30`",
        ),
        (
            "entry = a\ntimeout =\n[a]\nnew = a {port}\n",
            2,
            "`timeout` has no value",
        ),
        (
            "entry = a\n[a]\nnew = a {port}\ntimeout = 30\n",
            4,
            "belongs at the top",
        ),
        (
            "entry = a\n\n[a]\nold = a {port}\n",
            3,
            "has no `new` command",
        ),
        (
            "entry = a\n[a]\nnew = a {port} {stok}\n",
            3,
            "unknown placeholder {stok}",
        ),
        ("entry = a\n[a]\nnew = a {port} {a}\n", 3, "its own address"),
        (
            "entry = a\n[a]\nnew = a --port 80\n",
            3,
            "does not use {port}",
        ),
        (
            "entry = a\n[a]\nnew = a {port}\naddress = printed\n",
            3,
            "Remove one of them",
        ),
        (
            "entry = a\n[a]\nnew = a {port}\naddress = given\n",
            4,
            "can only be `printed`",
        ),
        (
            "entry = a\n[a]\nnew = 'a {port}\n",
            3,
            "quote is not closed",
        ),
        ("entry = a\n[a]\nnew = '' {port}\n", 3, "has no program"),
        (
            "entry = a\n[a]\nnew = a {port}\nfiles = no-such-folder\n",
            4,
            "must name a folder",
        ),
        (
            "entry = a\n[a]\nnew = a {port} {b}\n[b]\nnew = b {port} {a}\n",
            2,
            "none of them can start first: a, b",
        ),
        (
            "entry = a\n[a]\nnew = a {port} {b}\n[b]\nnew = b {port}\nhttp = yes\n",
            6,
            "`http` can only be `no`",
        ),
        (
            "entry = a\n[a]\nnew = a {port} {b}\nhttp = no\n[b]\nnew = b {port}\n",
            4,
            "the entry must speak HTTP",
        ),
    ];

    #[test]
    fn mistakes_give_the_line_and_what_to_do() {
        for (text, line, words) in MISTAKES {
            let found = error(text);
            assert_eq!(found.line, *line, "{text:?} gave {found}");
            assert!(found.message.contains(words), "{text:?} gave {found}");
        }
    }

    #[test]
    fn whole_file_mistakes_have_no_line() {
        let found = error("# nothing\n");
        assert_eq!(found.line, 0);
        assert!(found.message.contains("lists no services"));
        assert_eq!(found.to_string(), found.message);
        let found = error("[shop]\nnew = shop {port}\n");
        assert_eq!(found.line, 0);
        assert!(found.message.contains("`entry = shop`"));
    }

    #[test]
    fn comments_blank_lines_and_windows_line_ends_are_fine() {
        let text = "  # hi\r\n\r\nentry = a \r\n [ a ] \r\n  new =  a   {port}  \r\n";
        let config = parse(text, &here()).unwrap();
        assert_eq!(config.services[0].name, "a");
        assert_eq!(config.wait, Duration::from_secs(DEFAULT_WAIT));
    }

    #[test]
    fn the_timeout_is_5_seconds_unless_the_file_says_otherwise() {
        let config = parse("entry = a\n[a]\nnew = a {port}\n", &here()).unwrap();
        assert_eq!(config.timeout, Duration::from_secs(DEFAULT_TIMEOUT));
        // So nothing changes without the setting: the HTTP library has the
        // same default.
        assert_eq!(config.timeout, unblame_http::TIMEOUT);
        for seconds in [1, 30, 3600] {
            let text = format!("timeout = {seconds}\nentry = a\n[a]\nnew = a {{port}}\n");
            let config = parse(&text, &here()).unwrap();
            assert_eq!(config.timeout, Duration::from_secs(seconds));
        }
    }

    #[test]
    fn a_printed_address_needs_no_port() {
        let text = "entry = a\n[a]\nnew = a\nold = a --old\naddress = printed\n";
        let config = parse(text, &here()).unwrap();
        assert_eq!(config.services[0].address, Address::Printed);
        assert_eq!(config.changes(), ["a"]);
    }

    #[test]
    fn a_service_can_say_that_it_does_not_speak_http() {
        let text =
            "entry = shop\n[shop]\nnew = shop {port} {db}\n[db]\nnew = db {port}\nhttp = no\n";
        let config = parse(text, &here()).unwrap();
        let http: Vec<(&str, bool)> = config
            .services
            .iter()
            .map(|service| (service.name.as_str(), service.http))
            .collect();
        assert_eq!(http, [("db", false), ("shop", true)]);
    }

    #[test]
    fn the_old_command_also_sets_the_start_order() {
        let text = "entry = a\n[a]\nnew = a {port}\nold = a {port} {b}\n[b]\nnew = b {port}\n";
        let config = parse(text, &here()).unwrap();
        let names: Vec<&str> = config.services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["b", "a"]);
    }

    #[test]
    fn the_error_shows_the_line() {
        assert_eq!(Error::new(3, "bad.").to_string(), "line 3: bad.");
    }
}
