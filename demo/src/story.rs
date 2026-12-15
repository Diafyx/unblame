//! Plays the story: the shop works, three updates go out, some orders fail.

use crate::{Version, shop};
use std::io::{self, BufRead, BufReader};
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use unblame_http::Request;

/// The orders customers send, the same before and after the updates.
const ORDERS: [(&str, u64); 6] = [
    ("pen", 10),
    ("lamp", 1),
    ("laptop", 1),
    ("lamp", 26),
    ("pen", 100),
    ("lamp", 27),
];

pub fn play() -> io::Result<()> {
    println!("Before the updates: shop v1, stock v1, payment v1");
    send_orders(Version::V1)?;
    println!();
    println!("After the updates: shop v2, stock v2, payment v2");
    send_orders(Version::V2)
}

/// Starts the three services, sends every order and prints the replies.
fn send_orders(version: Version) -> io::Result<()> {
    let stock = Service::start("stock", version, &[])?;
    let payment = Service::start("payment", version, &[])?;
    let shop = Service::start("shop", version, &[stock.address, payment.address])?;

    let mut failed = 0;
    for (id, (item, quantity)) in (1..).zip(ORDERS) {
        let request = Request::post("/order", format!("item={item}&quantity={quantity}"))
            .with_header(shop::ORDER_ID, &format!("{id}"));
        let reply = unblame_http::send(shop.address, &request)?;
        if reply.status != 200 {
            failed += 1;
        }
        let cents = shop::price(item).unwrap_or_default() * quantity;
        println!(
            "  order {id}: {quantity:>3} x {item:<6}  ${:>3}.{:02}  {}  {}",
            cents / 100,
            cents % 100,
            reply.status,
            reply.body_text().unwrap_or("(not text)")
        );
    }
    println!("  {failed} of {} orders failed", ORDERS.len());
    Ok(())
}

/// A running service. It is stopped when this value is dropped.
struct Service {
    process: Child,
    address: SocketAddr,
}

impl Service {
    /// Runs this same program again as one service, and waits until it is
    /// ready. `calls` are the addresses of the services it calls.
    fn start(name: &str, version: Version, calls: &[SocketAddr]) -> io::Result<Self> {
        // The service runs until its standard input closes. `process` holds
        // the other end, so the service also stops if we return early here.
        let mut process = Command::new(std::env::current_exe()?)
            .arg(name)
            .arg(version.to_string())
            .args(calls.iter().map(SocketAddr::to_string))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;

        // It prints its address once it is ready.
        let mut line = String::new();
        if let Some(output) = process.stdout.take() {
            BufReader::new(output).read_line(&mut line)?;
        }
        let address = line
            .trim()
            .parse()
            .map_err(|_| io::Error::other(format!("{name} {version} did not start")))?;
        Ok(Self { process, address })
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        // Both fail only if the service is already gone.
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
