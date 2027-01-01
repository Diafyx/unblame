//! The report of `unblame judge --json`: one JSON object on one line, for
//! scripts. The user guide describes every field.
//!
//! The format has a version. A new field may come in the same version, but a
//! field that changes or goes away, or a new word in `conclusion`, gives a new
//! version.

use std::fmt::Write;
use unblame_judge::{Conclusion, Report, Set, Tested, Verdict};

/// The version of the format, in the field `version`.
pub const VERSION: u32 = 1;

/// The report as one JSON object, without a line break at the end.
pub fn report(report: &Report) -> String {
    let names: Vec<String> = report
        .results
        .iter()
        .map(|tested| tested.change.clone())
        .collect();
    let mut out = String::new();
    out.push('{');
    field(&mut out, "version", &VERSION.to_string());
    field(
        &mut out,
        "conclusion",
        &text(conclusion(report.conclusion())),
    );
    field(&mut out, "found", &report.found().to_string());
    field(&mut out, "causes", &texts(&report.causes()));
    field(&mut out, "needed", &texts(&report.needed));
    field(&mut out, "requests", &report.requests.to_string());
    field(&mut out, "failures", &report.failures.to_string());
    field(
        &mut out,
        "baseline",
        &format!(
            "{{\"replays\":{},\"mismatches\":{}}}",
            report.baseline, report.mismatches
        ),
    );
    let changes: Vec<String> = report.results.iter().map(one).collect();
    field(&mut out, "changes", &format!("[{}]", changes.join(",")));
    let together = report
        .together
        .as_ref()
        .map_or_else(|| "null".to_owned(), |tested| several(&names, tested));
    field(&mut out, "together", &together);
    let sets: Vec<String> = report
        .sets
        .iter()
        .map(|Set { changes, tested }| several(changes, tested))
        .collect();
    field(&mut out, "sets", &format!("[{}]", sets.join(",")));
    field(&mut out, "unstable", &report.unstable().to_string());
    field(&mut out, "timed_out", &report.timed_out.to_string());
    out.pop();
    out.push('}');
    out
}

/// Adds `"name":value,` to `out`.
fn field(out: &mut String, name: &str, value: &str) {
    let _ = write!(out, "{}:{value},", text(name));
}

/// The result of one change.
fn one(tested: &Tested) -> String {
    format!("{{\"change\":{},{}}}", text(&tested.change), result(tested))
}

/// The result of several changes undone together.
fn several(changes: &[String], tested: &Tested) -> String {
    format!("{{\"changes\":{},{}}}", texts(changes), result(tested))
}

/// The fields that every result has.
fn result(tested: &Tested) -> String {
    let verdict = match tested.verdict {
        Verdict::Confirmed => "confirmed",
        Verdict::RuledOut => "ruled_out",
        Verdict::CannotTell => "cannot_tell",
    };
    let not_started = tested
        .not_started
        .as_deref()
        .map_or_else(|| "null".to_owned(), text);
    format!(
        "\"verdict\":{},\"fixed\":{},\"new_problems\":{},\"replays\":{},\"unstable\":{},\"not_started\":{not_started}",
        text(verdict),
        tested.fixed,
        tested.new_problems,
        tested.replays,
        tested.unstable,
    )
}

fn conclusion(conclusion: Conclusion) -> &'static str {
    match conclusion {
        Conclusion::Cause => "cause",
        Conclusion::AnyOf => "any_of",
        Conclusion::Together => "together",
        Conclusion::Mismatch => "mismatch",
        Conclusion::Unstable => "unstable",
        Conclusion::Untested => "untested",
        Conclusion::NotListed => "not_listed",
        Conclusion::Unknown => "unknown",
    }
}

/// A list of strings.
fn texts(items: &[impl AsRef<str>]) -> String {
    let items: Vec<String> = items.iter().map(|item| text(item.as_ref())).collect();
    format!("[{}]", items.join(","))
}

/// A JSON string. Quotes, backslashes and control characters are escaped.
/// Everything else stays as it is, in UTF-8.
fn text(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// A JSON value, as read back by [`parse`].
    #[derive(Debug, Clone, PartialEq)]
    enum Value {
        Null,
        Bool(bool),
        Number(u64),
        Text(String),
        List(Vec<Value>),
        Object(BTreeMap<String, Value>),
    }

    impl Value {
        fn get(&self, name: &str) -> &Value {
            match self {
                Value::Object(fields) => fields
                    .get(name)
                    .unwrap_or_else(|| panic!("no field {name}")),
                other => panic!("not an object: {other:?}"),
            }
        }

        fn names(&self) -> Vec<&str> {
            match self {
                Value::Object(fields) => fields.keys().map(String::as_str).collect(),
                other => panic!("not an object: {other:?}"),
            }
        }

        fn list(&self) -> &[Value] {
            match self {
                Value::List(items) => items,
                other => panic!("not a list: {other:?}"),
            }
        }
    }

    fn text_of(value: &str) -> Value {
        Value::Text(value.to_owned())
    }

    fn texts_of(values: &[&str]) -> Value {
        Value::List(values.iter().map(|value| text_of(value)).collect())
    }

    /// Reads one JSON value that fills the whole of `input`. Only what
    /// [`report`] writes: no spaces, no fractions and no negative numbers.
    fn parse(input: &str) -> Value {
        let chars: Vec<char> = input.chars().collect();
        let mut at = 0;
        let value = value(&chars, &mut at);
        assert_eq!(at, chars.len(), "more after the value: {input}");
        value
    }

    fn value(chars: &[char], at: &mut usize) -> Value {
        let rest: String = chars[*at..].iter().take(5).collect();
        match chars[*at] {
            '{' => {
                *at += 1;
                let mut fields = BTreeMap::new();
                while chars[*at] != '}' {
                    let Value::Text(name) = value(chars, at) else {
                        panic!("a name must be a string");
                    };
                    assert_eq!(chars[*at], ':');
                    *at += 1;
                    let value = value(chars, at);
                    assert!(fields.insert(name, value).is_none(), "a name twice");
                    if chars[*at] == ',' {
                        *at += 1;
                    }
                }
                *at += 1;
                Value::Object(fields)
            }
            '[' => {
                *at += 1;
                let mut items = Vec::new();
                while chars[*at] != ']' {
                    items.push(value(chars, at));
                    if chars[*at] == ',' {
                        *at += 1;
                    }
                }
                *at += 1;
                Value::List(items)
            }
            '"' => {
                *at += 1;
                let mut text = String::new();
                loop {
                    let c = chars[*at];
                    *at += 1;
                    match c {
                        '"' => break,
                        '\\' => {
                            let escaped = chars[*at];
                            *at += 1;
                            text.push(match escaped {
                                'n' => '\n',
                                'r' => '\r',
                                't' => '\t',
                                'u' => {
                                    let hex: String = chars[*at..*at + 4].iter().collect();
                                    *at += 4;
                                    char::from_u32(u32::from_str_radix(&hex, 16).unwrap()).unwrap()
                                }
                                other => other,
                            });
                        }
                        c => {
                            assert!(u32::from(c) >= 0x20, "a raw control character");
                            text.push(c);
                        }
                    }
                }
                Value::Text(text)
            }
            _ if rest.starts_with("null") => {
                *at += 4;
                Value::Null
            }
            _ if rest.starts_with("true") => {
                *at += 4;
                Value::Bool(true)
            }
            _ if rest.starts_with("false") => {
                *at += 5;
                Value::Bool(false)
            }
            _ => {
                let digits: String = chars[*at..]
                    .iter()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                assert!(!digits.is_empty(), "not a value: {rest}");
                *at += digits.len();
                Value::Number(digits.parse().unwrap())
            }
        }
    }

    fn tested(change: &str, verdict: Verdict, fixed: usize) -> Tested {
        Tested {
            change: change.to_owned(),
            verdict,
            fixed,
            new_problems: 0,
            replays: 3,
            unstable: false,
            not_started: None,
        }
    }

    /// Two failed requests of five, three changes, and nothing else yet.
    fn base(results: Vec<Tested>) -> Report {
        Report {
            requests: 5,
            failures: 2,
            baseline: 3,
            mismatches: 0,
            results,
            together: None,
            sets: Vec::new(),
            needed: Vec::new(),
            timed_out: false,
        }
    }

    const FIELDS: [&str; 13] = [
        "baseline",
        "causes",
        "changes",
        "conclusion",
        "failures",
        "found",
        "needed",
        "requests",
        "sets",
        "timed_out",
        "together",
        "unstable",
        "version",
    ];

    /// Checks the fields that every report has, and returns it read back.
    fn read(report: &Report) -> Value {
        let written = super::report(report);
        assert!(!written.contains('\n'), "{written}");
        let value = parse(&written);
        assert_eq!(value.names(), FIELDS, "{written}");
        assert_eq!(value.get("version"), &Value::Number(1));
        assert_eq!(value.get("requests"), &Value::Number(5));
        assert_eq!(value.get("failures"), &Value::Number(2));
        assert_eq!(value.get("timed_out"), &Value::Bool(report.timed_out));
        assert_eq!(value.get("unstable"), &Value::Bool(report.unstable()));
        assert_eq!(value.get("found"), &Value::Bool(report.found()));
        value
    }

    /// Checks one result against what it was made from.
    fn check(value: &Value, tested: &Tested) {
        let verdict = match tested.verdict {
            Verdict::Confirmed => "confirmed",
            Verdict::RuledOut => "ruled_out",
            Verdict::CannotTell => "cannot_tell",
        };
        assert_eq!(value.get("verdict"), &text_of(verdict));
        let number = |n: usize| Value::Number(u64::try_from(n).unwrap());
        assert_eq!(value.get("fixed"), &number(tested.fixed));
        assert_eq!(value.get("new_problems"), &number(tested.new_problems));
        assert_eq!(value.get("replays"), &number(tested.replays));
        assert_eq!(value.get("unstable"), &Value::Bool(tested.unstable));
        let not_started = tested.not_started.as_deref().map_or(Value::Null, text_of);
        assert_eq!(value.get("not_started"), &not_started);
    }

    #[test]
    fn a_named_cause() {
        let report = base(vec![
            tested("stock", Verdict::RuledOut, 0),
            tested("payment", Verdict::Confirmed, 2),
        ]);
        let value = read(&report);
        assert_eq!(value.get("conclusion"), &text_of("cause"));
        assert_eq!(value.get("causes"), &texts_of(&["payment"]));
        assert_eq!(value.get("needed"), &texts_of(&[]));
        assert_eq!(
            value.get("baseline"),
            &parse("{\"replays\":3,\"mismatches\":0}")
        );
        let changes = value.get("changes").list();
        assert_eq!(changes.len(), 2);
        for (value, tested) in changes.iter().zip(&report.results) {
            assert_eq!(value.get("change"), &text_of(&tested.change));
            check(value, tested);
        }
        assert_eq!(value.get("together"), &Value::Null);
        assert_eq!(value.get("sets"), &Value::List(Vec::new()));
    }

    #[test]
    fn a_set_of_changes() {
        let mut report = base(vec![
            tested("a", Verdict::RuledOut, 0),
            tested("b", Verdict::RuledOut, 0),
            tested("shop", Verdict::RuledOut, 0),
        ]);
        report.together = Some(tested("a, b, shop", Verdict::Confirmed, 2));
        report.sets = vec![
            Set {
                changes: vec!["b".to_owned(), "shop".to_owned()],
                tested: tested("b, shop", Verdict::RuledOut, 0),
            },
            Set {
                changes: vec!["a".to_owned(), "b".to_owned()],
                tested: tested("a, b", Verdict::Confirmed, 2),
            },
        ];
        report.needed = vec!["a".to_owned(), "b".to_owned()];
        let value = read(&report);
        assert_eq!(value.get("conclusion"), &text_of("together"));
        assert_eq!(value.get("found"), &Value::Bool(true));
        assert_eq!(value.get("causes"), &texts_of(&[]));
        assert_eq!(value.get("needed"), &texts_of(&["a", "b"]));
        let together = value.get("together");
        assert_eq!(together.get("changes"), &texts_of(&["a", "b", "shop"]));
        check(together, report.together.as_ref().unwrap());
        let sets = value.get("sets").list();
        assert_eq!(sets.len(), 2);
        for (value, set) in sets.iter().zip(&report.sets) {
            let names: Vec<&str> = set.changes.iter().map(String::as_str).collect();
            assert_eq!(value.get("changes"), &texts_of(&names));
            check(value, &set.tested);
        }
    }

    #[test]
    fn no_cause() {
        let mut report = base(vec![
            tested("a", Verdict::RuledOut, 0),
            tested("b", Verdict::RuledOut, 0),
        ]);
        report.together = Some(tested("a, b", Verdict::RuledOut, 0));
        report.timed_out = true;
        let value = read(&report);
        assert_eq!(value.get("conclusion"), &text_of("not_listed"));
        assert_eq!(value.get("found"), &Value::Bool(false));
        assert_eq!(value.get("causes"), &texts_of(&[]));
        assert_eq!(value.get("timed_out"), &Value::Bool(true));
        check(value.get("together"), report.together.as_ref().unwrap());
    }

    #[test]
    fn an_unstable_failure() {
        let mut flaky = tested("payment", Verdict::CannotTell, 0);
        flaky.unstable = true;
        flaky.replays = 2;
        let report = base(vec![tested("stock", Verdict::RuledOut, 0), flaky]);
        let value = read(&report);
        assert_eq!(value.get("conclusion"), &text_of("unstable"));
        assert_eq!(value.get("unstable"), &Value::Bool(true));
        check(&value.get("changes").list()[1], &report.results[1]);

        let mut mismatch = base(vec![tested("stock", Verdict::CannotTell, 0)]);
        mismatch.results[0].replays = 0;
        mismatch.mismatches = 1;
        mismatch.baseline = 2;
        let value = read(&mismatch);
        assert_eq!(value.get("conclusion"), &text_of("mismatch"));
        assert_eq!(
            value.get("baseline"),
            &parse("{\"replays\":2,\"mismatches\":1}")
        );
    }

    #[test]
    fn every_conclusion_has_its_own_name() {
        let mut not_started = tested("a", Verdict::CannotTell, 0);
        not_started.not_started = Some("a v1 did not start (exit status: 3).\n  | no".to_owned());
        let untested = base(vec![not_started, tested("b", Verdict::RuledOut, 0)]);
        let value = read(&untested);
        assert_eq!(value.get("conclusion"), &text_of("untested"));
        check(&value.get("changes").list()[0], &untested.results[0]);

        let any = base(vec![
            tested("a", Verdict::Confirmed, 2),
            tested("b", Verdict::Confirmed, 2),
        ]);
        let value = read(&any);
        assert_eq!(value.get("conclusion"), &text_of("any_of"));
        assert_eq!(value.get("causes"), &texts_of(&["a", "b"]));

        let unknown = base(vec![tested("a", Verdict::Confirmed, 1)]);
        assert_eq!(read(&unknown).get("conclusion"), &text_of("unknown"));
    }

    #[test]
    fn names_with_special_characters_are_valid_json() {
        let names = [
            "quote \" and backslash \\",
            "line\nbreak\rand\ttab",
            "bell \u{7} and nul \u{0}",
            "café ünïcode 价格",
            "</script>",
        ];
        for name in names {
            let report = base(vec![tested(name, Verdict::Confirmed, 2)]);
            let written = super::report(&report);
            assert!(!written.contains('\n') && !written.contains('\u{7}'));
            let value = parse(&written);
            assert_eq!(value.get("causes"), &texts_of(&[name]));
            assert_eq!(value.get("changes").list()[0].get("change"), &text_of(name));
        }
        assert_eq!(text("\u{1f}"), "\"\\u001f\"");
    }
}
