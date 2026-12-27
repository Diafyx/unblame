//! Finds which of the three updates broke the shop.

use crate::Version;
use crate::services::{Services, Versions};
use std::error::Error;
use std::fmt;
use std::io;
use std::path::Path;

/// The update of one service from v1 to v2.
struct Update(&'static str);

impl fmt::Display for Update {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} v2", self.0)
    }
}

/// Replays the orders in a recording with one update undone at a time, and
/// prints the report. Every replay runs the default number of times.
pub fn run(recording: &Path) -> Result<(), Box<dyn Error>> {
    let exchanges = unblame_record::load(recording)?;
    let updates = ["shop", "stock", "payment"].map(Update);
    let times = unblame_judge::DEFAULT_TIMES;
    let report = unblame_judge::judge(&exchanges, "shop", &updates, times, |undone| {
        let mut versions = Versions::all(Version::V2);
        if let Some(Update(service)) = undone {
            versions
                .change(&format!("{service}=v1"))
                .map_err(io::Error::other)?;
        }
        let copy = Services::start(versions, None)?;
        Ok((copy.shop, copy))
    })?;
    println!("Undoing one update at a time");
    println!("{report}");
    Ok(())
}
