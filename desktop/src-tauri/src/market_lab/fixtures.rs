use super::signature::{TrustKey, decode_hex};
use super::{Failure, Scenario};
use semver::Version;
use std::io::{Cursor, Read};

const BASE: &[u8] = include_bytes!("fixtures/catalog-base.json");
const UPDATE: &[u8] = include_bytes!("fixtures/catalog-update.json");
const EXPIRES: u64 = 1_800_003_600;

pub fn keys() -> [TrustKey<'static>; 3] {
    [
        TrustKey {
            id: "market-lab",
            coordinates: decode_hex(include_str!("fixtures/public-key.hex").trim())
                .expect("built-in market lab key"),
        },
        TrustKey {
            id: "traffic-lab",
            coordinates: decode_hex(include_str!("traffic/fixtures/public-key.hex").trim())
                .expect("built-in traffic lab key"),
        },
        TrustKey {
            id: "traffic-update-lab",
            coordinates: decode_hex(include_str!("traffic/update-fixtures/public-key.hex").trim())
                .expect("built-in traffic update lab key"),
        },
    ]
}

pub fn catalog(scenario: Scenario) -> Result<&'static [u8], Failure> {
    match scenario {
        Scenario::Traffic => Ok(include_bytes!("traffic/fixtures/catalog.json")),
        Scenario::TrafficUpdate
        | Scenario::TrafficHealthFailed
        | Scenario::TrafficDownloadFailed
        | Scenario::TrafficBadPackage
        | Scenario::TrafficCancelled
        | Scenario::HostRollback
        | Scenario::HostUpgrade => Ok(include_bytes!("traffic/update-fixtures/catalog.json")),
        Scenario::Empty => Ok(include_bytes!("fixtures/catalog-empty.json")),
        Scenario::Base => Ok(BASE),
        Scenario::Update
        | Scenario::BadPackage
        | Scenario::DownloadFailed
        | Scenario::Cancelled
        | Scenario::HealthFailed => Ok(UPDATE),
        Scenario::Delisted => Ok(include_bytes!("fixtures/catalog-delisted.json")),
        Scenario::Disabled => Ok(include_bytes!("fixtures/catalog-disabled.json")),
        Scenario::Incompatible => Ok(include_bytes!("fixtures/catalog-incompatible.json")),
        Scenario::Offline | Scenario::Expired => Err(Failure::Offline),
        Scenario::BadSignature => Ok(include_bytes!("fixtures/catalog-bad-signature.json")),
    }
}

pub fn now(scenario: Scenario) -> u64 {
    match scenario {
        Scenario::Expired => EXPIRES,
        _ => EXPIRES - 60,
    }
}

pub fn build_host() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("host version")
}

/// The lab simulates a rolled back or upgraded host by version alone.
pub fn host(scenario: Scenario) -> Version {
    match scenario {
        Scenario::HostRollback => Version::new(0, 3, 0),
        Scenario::HostUpgrade => Version::new(0, 5, 0),
        _ => build_host(),
    }
}

pub fn fetch(
    scenario: Scenario,
    id: &str,
    version: &Version,
    limit: u64,
) -> Result<(Vec<u8>, &'static [u8]), Failure> {
    if matches!(
        scenario,
        Scenario::DownloadFailed | Scenario::TrafficDownloadFailed
    ) {
        return Err(Failure::DownloadFailed);
    }
    let (body, manifest) = match (id, version.major, version.minor, version.patch) {
        ("traffic-monitor", 0, 1, 0) => (
            include_bytes!("traffic/fixtures/package.txt").as_slice(),
            include_bytes!("traffic/fixtures/manifest.json").as_slice(),
        ),
        ("traffic-monitor", 0, 2, 0) => (
            include_bytes!("traffic/update-fixtures/package.txt").as_slice(),
            include_bytes!("traffic/update-fixtures/manifest.json").as_slice(),
        ),
        ("fixture-worker", 0, 2, 0) => (
            include_bytes!("fixtures/package-0.2.0.txt").as_slice(),
            include_bytes!("fixtures/manifest-0.2.0.json").as_slice(),
        ),
        ("fixture-worker", 0, 3, 0) => (
            include_bytes!("fixtures/package-0.3.0.txt").as_slice(),
            include_bytes!("fixtures/manifest-0.3.0.json").as_slice(),
        ),
        _ => return Err(Failure::DownloadFailed),
    };
    let mut bytes = Vec::new();
    Cursor::new(body)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Failure::DownloadFailed)?;
    if matches!(scenario, Scenario::BadPackage | Scenario::TrafficBadPackage) {
        bytes[0] ^= 1;
    }
    Ok((bytes, manifest))
}
