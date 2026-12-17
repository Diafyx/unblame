//! Plays the story: the shop works, three updates go out, some orders fail.

use crate::services::{Services, Versions};
use crate::{Version, shop};
use std::io;
use std::path::Path;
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

/// Plays the story. With a path, records the traffic after the updates there,
/// because that is when the orders fail.
pub fn play(recording: Option<&Path>) -> io::Result<()> {
    // Created first, so a bad path is an error before the story starts.
    let recorder = recording.map(create_recorder).transpose()?;

    let before = Versions::all(Version::V1);
    println!("Before the updates: {before}");
    send_orders(before, None)?;
    println!();
    let after = Versions::all(Version::V2);
    println!("After the updates: {after}");
    send_orders(after, recorder.as_ref())?;

    if let (Some(recorder), Some(path)) = (recorder, recording) {
        let count = recorder.finish()?;
        println!("  {count} exchanges recorded in {}", path.display());
    }
    Ok(())
}

fn create_recorder(path: &Path) -> io::Result<Recorder> {
    Recorder::create(path).map_err(|error| {
        let message = format!("could not create {}: {error}", path.display());
        io::Error::new(error.kind(), message)
    })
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
