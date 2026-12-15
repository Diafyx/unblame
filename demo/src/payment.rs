//! Charges customers. `POST /charge` with `cents=1500`.

use crate::{Version, field};
use unblame_http::{Request, Response};

pub fn handle(version: Version, request: &Request) -> Response {
    if (request.method.as_str(), request.path.as_str()) != ("POST", "/charge") {
        return Response::new(404, "not found");
    }
    let Some(cents) = field(request, "cents").and_then(|text| text.parse().ok()) else {
        return Response::new(400, "cents is missing or is not a number");
    };
    match charge(version, cents) {
        Ok(()) => Response::new(200, "payment=accepted"),
        Err(reason) => Response::new(500, reason),
    }
}

/// Pretends to charge a customer.
fn charge(version: Version, cents: u64) -> Result<(), &'static str> {
    match version {
        Version::V1 => Ok(()),
        // The planted bug. v2 keeps the amount in a smaller number type to
        // save space. A u16 stops at 65,535, so any amount over $655.35 fails.
        Version::V2 => match u16::try_from(cents) {
            Ok(_) => Ok(()),
            Err(_) => Err("the amount does not fit"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(version: Version, body: &str) -> u16 {
        handle(version, &Request::post("/charge", body)).status
    }

    #[test]
    fn only_v2_fails_and_only_above_the_limit() {
        for cents in ["0", "65535"] {
            assert_eq!(status(Version::V1, &format!("cents={cents}")), 200);
            assert_eq!(status(Version::V2, &format!("cents={cents}")), 200);
        }
        assert_eq!(status(Version::V1, "cents=65536"), 200);
        assert_eq!(status(Version::V2, "cents=65536"), 500);
    }

    #[test]
    fn bad_requests_are_refused() {
        assert_eq!(status(Version::V1, "cents=ten"), 400);
        assert_eq!(status(Version::V1, ""), 400);
        let wrong_path = Request::post("/refund", "cents=1");
        assert_eq!(handle(Version::V1, &wrong_path).status, 404);
        let wrong_method = Request::new("GET", "/charge");
        assert_eq!(handle(Version::V1, &wrong_method).status, 404);
    }
}
