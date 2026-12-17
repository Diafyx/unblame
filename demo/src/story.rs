//! Plays the story: the shop works, three updates go out, some orders fail.

use crate::services::{Services, Versions};
use crate::{Version, shop};
use std::path::{Path, PathBuf};
use std::{env, fs, io, process};
use unblame_http::Request;
use unblame_record::Recorder;

/// The orders customers send, the same before and after the updates.
const ORDERS: [(&str, u64); 6] = [
    ("pen", 10),
    ("lamp", 1),
    ("laptop", 1),
    ("lamp", 26),
    ("pen", 100),
    ("lamp", 27),
];

/// A path for a new file in the system's temporary folder. The file is removed
/// when this value is dropped.
pub struct TemporaryFile(pub PathBuf);

impl TemporaryFile {
    pub fn new() -> Self {
        let name = format!("unblame-demo-{}.unblame", process::id());
        Self(env::temp_dir().join(name))
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        // This fails only if the file was never made, or is already gone.
        let _ = fs::remove_file(&self.0);
    }
}

/// Plays the story. Records the traffic after the updates in a new file,
/// because that is when the orders fail. Returns the number of exchanges.
pub fn play(recording: &Path) -> io::Result<u64> {
    // Created first, so a bad path is an error before the story starts.
    let recorder = Recorder::create(recording).map_err(|error| {
        let message = format!("could not create {}: {error}", recording.display());
        io::Error::new(error.kind(), message)
    })?;

    let before = Versions::all(Version::V1);
    println!("Before the updates: {before}");
    send_orders(before, None)?;
    println!();
    let after = Versions::all(Version::V2);
    println!("After the updates: {after}");
    send_orders(after, Some(&recorder))?;
    recorder.finish()
}

/// Starts the three services, sends every order and prints the replies. A
/// recorder goes in front of every service.
fn send_orders(versions: Versions, recorder: Option<&Recorder>) -> io::Result<()> {
    let services = Services::start(versions, recorder)?;
    let mut failed = 0;
    for (id, (item, quantity)) in (1..).zip(ORDERS) {
        let request = Request::post("/order", format!("item={item}&quantity={quantity}"))
            .with_header(shop::ORDER_ID, &format!("{id}"));
        let reply = unblame_http::send(services.shop, &request)?;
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
