//! Keeps count of what is left to sell. `POST /reserve` sets goods aside and
//! `POST /release` puts them back, both with `item=pen&quantity=2`.

use crate::{Version, field};
use std::sync::{Mutex, PoisonError};
use unblame_http::{Request, Response};

pub struct Stock {
    version: Version,
    /// Each item and how many are left. Every connection has its own thread,
    /// and the mutex lets only one of them change the counts at a time.
    items: Mutex<[(&'static str, u32); 3]>,
}

impl Stock {
    pub fn new(version: Version) -> Self {
        Self {
            version,
            items: Mutex::new([("pen", 1000), ("lamp", 100), ("laptop", 20)]),
        }
    }

    pub fn handle(&self, request: &Request) -> Response {
        let change = match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/reserve") => u32::checked_sub,
            ("POST", "/release") => u32::checked_add,
            _ => return Response::new(404, "not found"),
        };
        let quantity = field(request, "quantity").and_then(|text| text.parse().ok());
        let (Some(item), Some(quantity)) = (field(request, "item"), quantity) else {
            return Response::new(400, "item or quantity is missing or wrong");
        };

        // The count is changed in one step, so it is right even if another
        // thread panicked while it held the lock.
        let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((_, left)) = items.iter_mut().find(|(name, _)| *name == item) else {
            return Response::new(404, "no such item");
        };
        let Some(new_left) = change(*left, quantity) else {
            return Response::new(409, "not enough stock");
        };
        *left = new_left;

        match self.version {
            Version::V1 => Response::new(200, format!("left={new_left}")),
            // A harmless update: v2 also names the warehouse.
            Version::V2 => Response::new(200, format!("left={new_left}&warehouse=main")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_go_down_and_up_but_never_below_zero() {
        for (version, end) in [(Version::V1, ""), (Version::V2, "&warehouse=main")] {
            let stock = Stock::new(version);
            let call = |path, quantity| {
                let body = format!("item=laptop&quantity={quantity}");
                let reply = stock.handle(&Request::post(path, body));
                (reply.status, reply.body_text().unwrap().to_owned())
            };
            assert_eq!(call("/reserve", 19), (200, format!("left=1{end}")));
            assert_eq!(call("/reserve", 2), (409, "not enough stock".to_owned()));
            assert_eq!(call("/reserve", 1), (200, format!("left=0{end}")));
            assert_eq!(call("/release", 2), (200, format!("left=2{end}")));
        }
    }

    #[test]
    fn bad_requests_are_refused() {
        let stock = Stock::new(Version::V1);
        for (path, body, status) in [
            ("/reserve", "item=boat&quantity=1", 404),
            ("/count", "item=pen&quantity=1", 404),
            ("/reserve", "item=pen", 400),
            ("/reserve", "quantity=1", 400),
            ("/reserve", "item=pen&quantity=-1", 400),
        ] {
            let reply = stock.handle(&Request::post(path, body));
            assert_eq!(reply.status, status, "{path} {body}");
        }
    }
}
