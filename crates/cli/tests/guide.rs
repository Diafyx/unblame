//! Runs the user guide, `docs/guide.md`, as it is written, so that it cannot
//! go out of date.
//!
//! - Every `console` block is a shell session. A line that starts with `$ `
//!   is a command, and the lines after it are what the command prints. The
//!   test runs the commands in a copy of `docs/example`, with `unblame` on the
//!   `PATH`, and compares. Ports and times differ from run to run, so they
//!   are hidden on both sides.
//! - A block after `<!-- file: <path> -->` must be the file at that path,
//!   from the `docs` folder.
//! - In `README.md`, every line of a block after `<!-- from the guide -->`
//!   must be in the guide, as it is or as a command.
//!
//! The example services are Python programs, so this test needs `python3`.

use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const UNBLAME: &str = env!("CARGO_BIN_EXE_unblame");
const MARK: &str = "UNBLAME_TEST_MARK";

/// Printed between the commands of a session, to split their output.
const BETWEEN: &str = "--- unblame guide test: next command ---";

/// How long one session may take.
const SESSION_LIMIT: Duration = Duration::from_secs(300);

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// A fenced block of a Markdown file.
#[derive(Debug)]
struct Block {
    /// The word after the opening fence, like `console`.
    kind: String,
    /// The text of the last line before the block, if it is a comment
    /// like `<!-- file: example/unblame.conf -->`.
    note: Option<String>,
    /// The lines inside the fences, without the indent of the fence.
    lines: Vec<String>,
}

/// Finds the fenced blocks of a Markdown text.
fn blocks(text: &str) -> Vec<Block> {
    let mut found = Vec::new();
    let mut before: Option<&str> = None;
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let indent = line.len() - line.trim_start().len();
        let Some(kind) = line.trim_start().strip_prefix("```") else {
            if !line.trim().is_empty() {
                before = Some(line.trim());
            }
            continue;
        };
        let note = before
            .and_then(|line| line.strip_prefix("<!--"))
            .and_then(|line| line.strip_suffix("-->"))
            .map(|note| note.trim().to_owned());
        let mut inside = Vec::new();
        for line in lines.by_ref() {
            if line.trim_start().starts_with("```") {
                break;
            }
            inside.push(line.get(indent..).unwrap_or(line.trim_start()).to_owned());
        }
        found.push(Block {
            kind: kind.trim().to_owned(),
            note,
            lines: inside,
        });
        before = None;
    }
    found
}

/// The commands of a `console` block, each with the lines it prints.
fn session(block: &Block) -> Vec<(String, Vec<String>)> {
    let mut commands: Vec<(String, Vec<String>)> = Vec::new();
    for line in &block.lines {
        if let Some(command) = line.strip_prefix("$ ") {
            commands.push((command.to_owned(), Vec::new()));
        } else {
            let (_, output) = commands
                .last_mut()
                .unwrap_or_else(|| panic!("a console block must start with `$ `: {block:?}"));
            output.push(line.clone());
        }
    }
    commands
}

/// Hides what differs from run to run: ports, and how long a service took
/// to start.
fn normalize(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    loop {
        // A port has only digits. A time like `0.1` has a dot too.
        let port = rest
            .find("127.0.0.1:")
            .map(|at| (at, "127.0.0.1:", "<port>", false));
        let time = rest.find("after ").map(|at| (at, "after ", "<time>", true));
        let Some((at, word, mark, dot)) = [port, time].into_iter().flatten().min_by_key(|f| f.0)
        else {
            out.push_str(rest);
            return out;
        };
        let after = &rest[at + word.len()..];
        let number = after
            .find(|c: char| !(c.is_ascii_digit() || (dot && c == '.')))
            .unwrap_or(after.len());
        out.push_str(&rest[..at + word.len()]);
        if number > 0 {
            out.push_str(mark);
        }
        rest = &after[number..];
    }
}

/// A folder of the test's own, with a copy of the example and a temporary
/// folder for unblame. It is removed at the end.
struct Test {
    dir: PathBuf,
    mark: String,
}

impl Test {
    fn new() -> Self {
        let mark = format!("guide-{}", std::process::id());
        let dir = std::env::temp_dir().join(format!("unblame-cli-test-{mark}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tmp")).unwrap();
        fs::create_dir_all(dir.join("example")).unwrap();
        for entry in fs::read_dir(repository().join("docs/example")).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), dir.join("example").join(entry.file_name())).unwrap();
        }
        Self { dir, mark }
    }

    /// Runs the commands one after another in one shell, in the copy of the
    /// example, and returns what each one printed, standard output and
    /// standard error together.
    fn run(&self, commands: &[String]) -> Vec<Vec<String>> {
        let mut script = String::from("exec 2>&1\n");
        for command in commands {
            // `(exit $status)` keeps the exit code for `echo $?`.
            let _ = writeln!(
                script,
                "status=$?; printf '%s\\n' '{BETWEEN}'; (exit $status); {command}"
            );
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut folders = vec![Path::new(UNBLAME).parent().unwrap().to_owned()];
        folders.extend(std::env::split_paths(&path));
        let mut child = Command::new("sh")
            .args(["-c", &script])
            .current_dir(self.dir.join("example"))
            .env("PATH", std::env::join_paths(folders).unwrap())
            .env(MARK, &self.mark)
            .env("TMPDIR", self.dir.join("tmp"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let reader = thread::spawn(move || {
            let mut text = String::new();
            stdout.read_to_string(&mut text).unwrap();
            text
        });
        let start = Instant::now();
        while child.try_wait().unwrap().is_none() {
            if start.elapsed() > SESSION_LIMIT {
                let _ = child.kill();
                panic!("the commands took longer than {SESSION_LIMIT:?}: {commands:?}");
            }
            thread::sleep(Duration::from_millis(50));
        }
        let text = reader.join().unwrap();
        let mut outputs: Vec<Vec<String>> = Vec::new();
        for line in text.lines() {
            if line == BETWEEN {
                outputs.push(Vec::new());
            } else if let Some(output) = outputs.last_mut() {
                output.push(line.to_owned());
            } else {
                panic!("printed before the first command: {line}");
            }
        }
        outputs
    }

    /// The processes with this test's mark that are still running.
    fn left(&self) -> Vec<u32> {
        let wanted = format!("{MARK}={}", self.mark);
        let mut found = Vec::new();
        for entry in fs::read_dir("/proc").unwrap().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
                continue;
            };
            // Fails for a process that has just ended. Empty for a zombie.
            let Ok(environment) = fs::read(entry.path().join("environ")) else {
                continue;
            };
            if environment
                .split(|&byte| byte == 0)
                .any(|variable| variable == wanted.as_bytes())
            {
                found.push(pid);
            }
        }
        found
    }

    /// Checks that no process and no temporary folder is left.
    fn assert_clean(&self) {
        let start = Instant::now();
        while !self.left().is_empty() && start.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(self.left().is_empty(), "processes left: {:?}", self.left());
        let temporary: Vec<_> = fs::read_dir(self.dir.join("tmp")).unwrap().collect();
        assert!(temporary.is_empty(), "left in tmp: {temporary:?}");
    }
}

impl Drop for Test {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn the_guide_runs_as_written() {
    let python = Command::new("python3").arg("--version").output();
    assert!(
        python.is_ok_and(|output| output.status.success()),
        "python3 is missing. The example of the user guide, docs/guide.md, needs it, and so does this test. Install python3."
    );
    let guide = read(&repository().join("docs/guide.md"));
    let test = Test::new();
    let mut ran = Vec::new();
    for block in blocks(&guide)
        .iter()
        .filter(|block| block.kind == "console")
    {
        let commands = session(block);
        let lines: Vec<String> = commands
            .iter()
            .map(|(command, _)| command.clone())
            .collect();
        let outputs = test.run(&lines);
        assert_eq!(outputs.len(), commands.len(), "{outputs:?}");
        for ((command, expected), actual) in commands.iter().zip(&outputs) {
            let expected: Vec<String> = expected.iter().map(|line| normalize(line)).collect();
            let actual: Vec<String> = actual.iter().map(|line| normalize(line)).collect();
            assert_eq!(
                actual.join("\n"),
                expected.join("\n"),
                "`{command}` printed something else than docs/guide.md shows"
            );
            ran.push(command.clone());
        }
    }
    for command in [
        "unblame check",
        "unblame record",
        "unblame judge",
        "unblame --help",
    ] {
        assert!(
            ran.iter().any(|ran| ran.starts_with(command)),
            "the guide runs no `{command}`: {ran:?}"
        );
    }
    test.assert_clean();
}

#[test]
fn the_files_in_the_guide_are_the_real_ones() {
    let guide = read(&repository().join("docs/guide.md"));
    let mut shown = 0;
    for block in blocks(&guide) {
        let Some(path) = block
            .note
            .as_deref()
            .and_then(|note| note.strip_prefix("file:"))
        else {
            continue;
        };
        let file = read(&repository().join("docs").join(path.trim()));
        assert_eq!(
            block.lines.join("\n"),
            file.trim_end(),
            "docs/guide.md shows {path} differently"
        );
        shown += 1;
    }
    assert!(shown > 0, "the guide shows no file");
}

#[test]
fn the_readme_quotes_the_guide() {
    let guide = read(&repository().join("docs/guide.md"));
    let guide_lines: Vec<&str> = guide.lines().map(str::trim_end).collect();
    let readme = read(&repository().join("README.md"));
    let mut quoted = 0;
    for block in blocks(&readme) {
        if block.note.as_deref() != Some("from the guide") {
            continue;
        }
        for line in block.lines.iter().filter(|line| !line.trim().is_empty()) {
            let command = format!("$ {line}");
            assert!(
                guide_lines.contains(&line.as_str()) || guide_lines.contains(&command.as_str()),
                "README.md has `{line}`, which docs/guide.md does not have"
            );
        }
        quoted += 1;
    }
    assert!(quoted > 0, "README.md quotes nothing from the guide");
}

#[test]
fn ports_and_times_are_hidden() {
    assert_eq!(
        normalize("  shop  ready at 127.0.0.1:35937 after 0.1 s, the entry"),
        "  shop  ready at 127.0.0.1:<port> after <time> s, the entry"
    );
    assert_eq!(
        normalize("UNBLAME_ENTRY=127.0.0.1:35005. The recording"),
        "UNBLAME_ENTRY=127.0.0.1:<port>. The recording"
    );
    assert_eq!(normalize("after all"), "after all");
    assert_eq!(normalize("no numbers"), "no numbers");
}
