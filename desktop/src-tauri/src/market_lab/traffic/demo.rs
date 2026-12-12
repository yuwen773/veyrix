use super::{Counter, Failure, HOUR, Kind, MIB, replace_minute, rules};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};

const APP: [&str; 3] = ["magpie.exe", "proxy.exe", "msedge.exe"];
const NIC: [&str; 2] = ["Wi-Fi", "TUN"];

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleMode {
    Spike,
    Idle,
    Gap,
}

#[derive(Serialize)]
pub struct Target {
    kind: Kind,
    target: &'static str,
}

pub fn targets() -> Vec<Target> {
    APP.map(|target| Target {
        kind: Kind::Application,
        target,
    })
    .into_iter()
    .chain(NIC.map(|target| Target {
        kind: Kind::Interface,
        target,
    }))
    .collect()
}

pub fn has_target(kind: Kind, target: &str) -> bool {
    match kind {
        Kind::Application => APP.contains(&target),
        Kind::Interface => NIC.contains(&target),
    }
}

fn sample(tx: &Transaction<'_>, minute: i64, multiplier: i64) -> Result<(), Failure> {
    let apps = [
        Counter {
            target: APP[0],
            upload: MIB * multiplier,
            download: MIB / 8,
            physical: false,
        },
        Counter {
            target: APP[1],
            upload: MIB * multiplier - MIB / 20,
            download: MIB / 8,
            physical: false,
        },
        Counter {
            target: APP[2],
            upload: MIB / 16,
            download: MIB / 4,
            physical: false,
        },
    ];
    let interfaces = [
        Counter {
            target: NIC[0],
            upload: MIB * multiplier + MIB / 4,
            download: MIB / 2,
            physical: true,
        },
        Counter {
            target: NIC[1],
            upload: MIB * multiplier,
            download: MIB / 8,
            physical: false,
        },
    ];
    replace_minute(tx, minute, Kind::Application, &apps)?;
    replace_minute(tx, minute, Kind::Interface, &interfaces)
}

pub fn seed(tx: &Transaction<'_>, through: i64) -> Result<(), Failure> {
    let peak = through - 2 * HOUR;
    for minute in through - 6 * HOUR..through {
        if (through - 4 * HOUR..through - 4 * HOUR + 17).contains(&minute) {
            continue;
        }
        let multiplier = if (peak..peak + HOUR / 2).contains(&minute) {
            14
        } else {
            1
        };
        sample(tx, minute, multiplier)?;
    }
    Ok(())
}

pub fn step(tx: &Transaction<'_>, minute: i64, mode: SampleMode) -> Result<(), Failure> {
    match mode {
        SampleMode::Spike => sample(tx, minute, 128)?,
        SampleMode::Idle => {
            replace_minute(tx, minute, Kind::Application, &[])?;
            replace_minute(tx, minute, Kind::Interface, &[])?;
        }
        SampleMode::Gap => {}
    }
    rules::evaluate(tx, minute)?;
    tx.execute(
        "UPDATE traffic_clock SET minute = ?1 WHERE slot = 1",
        [minute + 1],
    )?;
    Ok(())
}
