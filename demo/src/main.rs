//! A small shop that breaks in a known way, to check that unblame finds the
//! right cause.
//!
//! Customers send orders to the shop. The shop asks stock to set the goods
//! aside, then asks payment to charge the customer:
//!
//! ```text
//! customer -> shop -> stock
//!                  -> payment
//! ```
//!
//! Every service has a v1 and a v2. One of the three v2 updates has a bug.
//!
//! - `cargo run -p unblame-demo` plays the whole story: the same orders before
//!   and after the updates, then the search for the update that broke them. Each
//!   service runs as its own process.
//! - `cargo run -p unblame-demo -- record <file>` sends the same orders, and
//!   keeps the recording of the traffic after the updates.
//! - `cargo run -p unblame-demo -- judge <file>` finds the cause in a recording,
//!   by undoing one update at a time.
//! - `cargo run -p unblame-demo -- replay <file> payment=v1` sends the recorded
//!   orders to fresh services, with payment back on v1. A service that is not
//!   named runs v2, as in the recording.
//! - `cargo run -p unblame-demo -- stock v1` runs one service. It prints its
//!   address, and stops when its standard input closes.

mod judge;
mod payment;
mod replay;
mod services;
mod shop;
mod stock;
mod story;

use std::error::Error;
use std::fmt;
use std::io;
use std::net::TcpListener;
use std::path::Path;
use std::process::{self, ExitCode};
use std::str::FromStr;
use std::thread;
use unblame_http::{Request, Response};

const USAGE: &str = "usage: unblame-demo
       unblame-demo record <file>
       unblame-demo judge <file>
       unblame-demo replay <file> [<service>=<v1|v2>]...
       unblame-demo stock <v1|v2>
       unblame-demo payment <v1|v2>
       unblame-demo shop <v1|v2> <stock address> <payment address>";

/// Which release of a service is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Version {
    V1,
    V2,
}

impl FromStr for Version {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        match text {
            "v1" => Ok(Self::V1),
            "v2" => Ok(Self::V2),
            _ => Err(format!("unknown version `{text}`, use v1 or v2")),
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::V1 => "v1",
            Self::V2 => "v2",
        })
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[&str]) -> Result<(), Box<dyn Error>> {
    match *args {
        [] => {
            let recording = story::TemporaryFile::new();
            story::play(&recording.0)?;
            println!();
            judge::run(&recording.0)?;
        }
        ["record", file] => {
            let count = story::play(Path::new(file))?;
            println!("  {count} exchanges recorded in {file}");
        }
        ["judge", file] => judge::run(Path::new(file))?,
        ["replay", file, ref changes @ ..] => {
            // A recording holds the traffic after the updates.
            let mut versions = services::Versions::all(Version::V2);
            for change in changes {
                versions.change(change)?;
            }
            replay::run(Path::new(file), versions)?;
        }
        ["stock", version] => {
            let stock = stock::Stock::new(version.parse()?);
            serve(move |request| stock.handle(request))?;
        }
        ["payment", version] => {
            let version = version.parse()?;
            serve(move |request| payment::handle(version, request))?;
        }
        ["shop", version, stock, payment] => {
            let shop = shop::Shop {
                version: version.parse()?,
                stock: stock.parse()?,
                payment: payment.parse()?,
            };
            serve(move |request| shop.handle(request))?;
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

/// Runs one service until its standard input closes.
fn serve(handler: impl Fn(&Request) -> Response + Send + Sync + 'static) -> io::Result<()> {
    // Port 0 asks the system for any free port. Printing the address tells
    // whoever started this process where to connect.
    let listener = TcpListener::bind("127.0.0.1:0")?;
    println!("{}", listener.local_addr()?);

    // The system closes our standard input when the process that started us
    // ends, even if it crashed. So no service is ever left behind.
    thread::spawn(|| {
        let _ = io::copy(&mut io::stdin(), &mut io::sink());
        process::exit(0);
    });
    unblame_http::serve(&listener, move |request| handler(&request))
}

/// Finds one value in a body like `item=pen&quantity=2`.
fn field<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request
        .body_text()?
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_finds_a_value_by_its_full_name() {
        let request = Request::post("/", "item=pen&quantity=2&note=");
        assert_eq!(field(&request, "item"), Some("pen"));
        assert_eq!(field(&request, "quantity"), Some("2"));
        assert_eq!(field(&request, "note"), Some(""));
        assert_eq!(field(&request, "quant"), None);
        assert_eq!(field(&Request::post("/", [0xff]), "item"), None);
    }

    #[test]
    fn bad_arguments_are_an_error() {
        for args in [
            &["stock"][..],
            &["record"],
            &["judge"],
            &["judge", "missing.unblame"],
            &["replay"],
            &["replay", "missing.unblame", "payment=v3"],
            &["stock", "v3"],
            &["bank", "v1"],
            &["shop", "v1", "127.0.0.1:1"],
            &["shop", "v1", "127.0.0.1:1", "nowhere"],
        ] {
            assert!(run(args).is_err(), "accepted: {args:?}");
        }
    }
}
