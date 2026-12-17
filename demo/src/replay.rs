//! Sends the recorded orders to a fresh copy of the shop.

use crate::services::{Services, Versions};
use crate::shop;
use std::error::Error;
use std::path::Path;
use unblame_replay::{Reply, failed};

/// Replays the orders in a recording and prints what is different now.
pub fn run(recording: &Path, versions: Versions) -> Result<(), Box<dyn Error>> {
    let exchanges = unblame_record::load(recording)?;
    let copy = Services::start(versions, None)?;
    let answers = unblame_replay::replay(&exchanges, "shop", copy.shop)?;

    println!("Replay with {versions}");
    for answer in &answers {
        let id = answer.request.header(shop::ORDER_ID).unwrap_or("?");
        let recorded = show(&answer.recorded);
        if answer.differs() {
            println!("  order {id}: {recorded}  ->  {}", show(&answer.replayed));
        } else {
            println!("  order {id}: {recorded}  (same)");
        }
    }
    let total = answers.len();
    let before = answers.iter().filter(|a| failed(&a.recorded)).count();
    let now = answers.iter().filter(|a| failed(&a.replayed)).count();
    println!("  {before} of {total} orders failed in the recording, {now} in the replay");
    Ok(())
}

fn show(reply: &Reply) -> String {
    match reply {
        Ok(reply) => {
            let text = reply.body_text().unwrap_or("(not text)");
            format!("{} {text}", reply.status)
        }
        Err(reason) => format!("no reply ({reason})"),
    }
}
