//! Starts all three services, each as its own process.

use crate::Version;
use std::fmt;
use std::io::{self, BufRead, BufReader};
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use unblame_record::Recorder;

/// Which version of each service to start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Versions {
    pub shop: Version,
    pub stock: Version,
    pub payment: Version,
}

impl Versions {
    /// The same version for every service.
    pub fn all(version: Version) -> Self {
        Self {
            shop: version,
            stock: version,
            payment: version,
        }
    }

    /// Changes one service, written like `payment=v1`.
    pub fn change(&mut self, text: &str) -> Result<(), String> {
        let Some((name, version)) = text.split_once('=') else {
            return Err(format!("`{text}` is not like payment=v1"));
        };
        let service = match name {
            "shop" => &mut self.shop,
            "stock" => &mut self.stock,
            "payment" => &mut self.payment,
            _ => return Err(format!("unknown service `{name}`")),
        };
        *service = version.parse()?;
        Ok(())
    }
}

impl fmt::Display for Versions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            shop,
            stock,
            payment,
        } = self;
        write!(f, "shop {shop}, stock {stock}, payment {payment}")
    }
}

/// Three running services. They are new, so nothing is sold yet, and they know
/// only each other's addresses. They stop when this value is dropped.
pub struct Services {
    /// Where customers send their orders.
    pub shop: SocketAddr,
    _running: [Service; 3],
}

impl Services {
    /// Starts the three services. A recorder goes in front of every one.
    pub fn start(versions: Versions, recorder: Option<&Recorder>) -> io::Result<Self> {
        let address_of = |name, service: &Service| match recorder {
            Some(recorder) => recorder.watch(name, service.address),
            None => Ok(service.address),
        };
        let stock = Service::start("stock", versions.stock, &[])?;
        let payment = Service::start("payment", versions.payment, &[])?;
        let calls = [
            address_of("stock", &stock)?,
            address_of("payment", &payment)?,
        ];
        let shop = Service::start("shop", versions.shop, &calls)?;
        Ok(Self {
            shop: address_of("shop", &shop)?,
            _running: [shop, stock, payment],
        })
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_service_can_have_another_version() {
        for (change, expected) in [
            ("shop=v1", "shop v1, stock v2, payment v2"),
            ("stock=v1", "shop v2, stock v1, payment v2"),
            ("payment=v1", "shop v2, stock v2, payment v1"),
        ] {
            let mut versions = Versions::all(Version::V2);
            versions.change(change).unwrap();
            assert_eq!(versions.to_string(), expected);
        }
    }

    #[test]
    fn a_wrong_change_is_an_error() {
        let before = Versions::all(Version::V2);
        for change in ["payment", "payment=v3", "payment=", "bank=v1", "=v1", ""] {
            let mut versions = before;
            assert!(versions.change(change).is_err(), "accepted: {change:?}");
            assert_eq!(versions, before);
        }
    }
}
