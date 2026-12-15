//! The service customers talk to. `POST /order` with `item=pen&quantity=2`
//! and an `x-order-id` header. It calls stock, then payment.

use crate::{Version, field};
use std::io;
use std::net::SocketAddr;
use unblame_http::{Request, Response};

/// Names the order a call is for. The shop passes it on to the other
/// services, so all the calls for one order can be linked.
pub const ORDER_ID: &str = "x-order-id";

/// All a customer is told when another service fails. It does not say which
/// one, like most real shops.
const FAILED: &str = "order failed";

pub struct Shop {
    pub version: Version,
    pub stock: SocketAddr,
    pub payment: SocketAddr,
}

/// The price of one piece, in cents, or `None` if the shop does not sell it.
pub fn price(item: &str) -> Option<u64> {
    match item {
        "pen" => Some(150),
        "lamp" => Some(2_500),
        "laptop" => Some(90_000),
        _ => None,
    }
}

impl Shop {
    pub fn handle(&self, request: &Request) -> Response {
        if (request.method.as_str(), request.path.as_str()) != ("POST", "/order") {
            return Response::new(404, "not found");
        }
        let Some(order_id) = request.header(ORDER_ID) else {
            return Response::new(400, "the x-order-id header is missing");
        };
        let item = field(request, "item").unwrap_or_default();
        let Some(price) = price(item) else {
            return Response::new(400, "we do not sell that");
        };
        let quantity = field(request, "quantity").and_then(|text| text.parse::<u64>().ok());
        let Some(quantity @ 1..=100) = quantity else {
            return Response::new(400, "quantity must be from 1 to 100");
        };

        let goods = format!("item={item}&quantity={quantity}");
        match call(self.stock, "/reserve", &goods, order_id) {
            Ok(200) => {}
            Ok(409) => return Response::new(409, "out of stock"),
            _ => return Response::new(502, FAILED),
        }

        let charge = format!("cents={}", price * quantity);
        if !matches!(call(self.payment, "/charge", &charge, order_id), Ok(200)) {
            // Nobody paid for the goods, so put them back.
            if !matches!(call(self.stock, "/release", &goods, order_id), Ok(200)) {
                eprintln!("shop: could not put back the goods of order {order_id}");
            }
            return Response::new(502, FAILED);
        }

        match self.version {
            Version::V1 => Response::new(200, "order placed"),
            // A harmless update: v2 has a friendlier message.
            Version::V2 => Response::new(200, "order placed, thank you"),
        }
    }
}

/// Calls another service and returns the status of its reply.
fn call(address: SocketAddr, path: &str, body: &str, order_id: &str) -> io::Result<u16> {
    let request = Request::post(path, body).with_header(ORDER_ID, order_id);
    Ok(unblame_http::send(address, &request)?.status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc::{self, Receiver};
    use std::thread;

    /// A service that gives every request the same status. Returns its
    /// address and the calls it got, as `path body order-id`.
    fn fake(status: u16) -> (SocketAddr, Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, calls) = mpsc::channel();
        thread::spawn(move || {
            unblame_http::serve(&listener, move |request| {
                let body = request.body_text().unwrap();
                let id = request.header(ORDER_ID).unwrap();
                sender
                    .send(format!("{} {body} {id}", request.path))
                    .unwrap();
                Response::new(status, "secret detail")
            })
        });
        (address, calls)
    }

    fn order(body: &str) -> Request {
        Request::post("/order", body).with_header(ORDER_ID, "7")
    }

    #[test]
    fn an_order_reserves_the_goods_then_charges_for_them() {
        for (version, message) in [
            (Version::V1, "order placed"),
            (Version::V2, "order placed, thank you"),
        ] {
            let (stock, stock_calls) = fake(200);
            let (payment, payment_calls) = fake(200);
            let shop = Shop {
                version,
                stock,
                payment,
            };
            let reply = shop.handle(&order("item=lamp&quantity=3"));
            assert_eq!(reply, Response::new(200, message));
            assert_eq!(
                stock_calls.try_iter().collect::<Vec<_>>(),
                ["/reserve item=lamp&quantity=3 7"]
            );
            assert_eq!(
                payment_calls.try_iter().collect::<Vec<_>>(),
                ["/charge cents=7500 7"]
            );
        }
    }

    #[test]
    fn a_failed_payment_puts_the_goods_back() {
        let (stock, stock_calls) = fake(200);
        let (payment, _payment_calls) = fake(500);
        let shop = Shop {
            version: Version::V1,
            stock,
            payment,
        };
        let reply = shop.handle(&order("item=pen&quantity=1"));
        assert_eq!(reply, Response::new(502, FAILED));
        assert_eq!(
            stock_calls.try_iter().collect::<Vec<_>>(),
            [
                "/reserve item=pen&quantity=1 7",
                "/release item=pen&quantity=1 7"
            ]
        );
    }

    #[test]
    fn a_stock_problem_stops_the_order_before_payment() {
        for (status, reply) in [
            (409, Response::new(409, "out of stock")),
            (500, Response::new(502, FAILED)),
        ] {
            let (stock, _stock_calls) = fake(status);
            let (payment, payment_calls) = fake(200);
            let shop = Shop {
                version: Version::V1,
                stock,
                payment,
            };
            assert_eq!(shop.handle(&order("item=pen&quantity=1")), reply);
            assert_eq!(payment_calls.try_iter().count(), 0);
        }
    }

    #[test]
    fn bad_orders_are_refused_without_calling_anyone() {
        let (stock, stock_calls) = fake(200);
        let (payment, payment_calls) = fake(200);
        let shop = Shop {
            version: Version::V1,
            stock,
            payment,
        };
        for (request, status) in [
            (order("item=boat&quantity=1"), 400),
            (order("quantity=1"), 400),
            (order("item=pen"), 400),
            (order("item=pen&quantity=0"), 400),
            (order("item=pen&quantity=101"), 400),
            (Request::post("/order", "item=pen&quantity=1"), 400),
            (Request::new("GET", "/order"), 404),
            (Request::post("/", "item=pen&quantity=1"), 404),
        ] {
            assert_eq!(shop.handle(&request).status, status, "{request:?}");
        }
        assert_eq!(stock_calls.try_iter().count(), 0);
        assert_eq!(payment_calls.try_iter().count(), 0);
    }
}
