use std::fs::File;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use veyrix_proto::{
    RECONNECT_PIPE, RECONNECT_VERSION, ServiceReconnectRequest, ServiceReconnectResult,
};

use crate::interlock::InstallLease;
use crate::service_pipe::Server;
use crate::store::{RECONNECT_TIMEOUT, Store};

const PIPE_TIMEOUT: Duration = Duration::from_secs(18);
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(50);

pub fn start(store: Store) -> Result<Server> {
    Server::start(
        RECONNECT_PIPE,
        "veyrix-reconnect-ipc",
        move |bytes, stop| {
            let code = handle(&store, bytes, stop);
            Ok(serde_json::to_vec(&code)?)
        },
    )
}

pub fn cli_request() -> Result<()> {
    let request = ServiceReconnectRequest {
        version: RECONNECT_VERSION,
    };
    let bytes = serde_json::to_vec(&request)?;
    let result = crate::service_pipe::exchange(RECONNECT_PIPE, &bytes, PIPE_TIMEOUT)
        .and_then(|response| Ok(serde_json::from_slice(&response)?))
        .unwrap_or(ServiceReconnectResult::Unavailable);
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

fn handle(store: &Store, bytes: &[u8], stop: &AtomicBool) -> ServiceReconnectResult {
    if !serde_json::from_slice::<ServiceReconnectRequest>(bytes)
        .is_ok_and(|request| request.version == RECONNECT_VERSION)
    {
        return ServiceReconnectResult::InvalidRequest;
    }
    let Ok(_admission) = InstallLease::acquire() else {
        return ServiceReconnectResult::Busy;
    };
    if !matches!(store.has_install_journal(), Ok(false)) || stop.load(Ordering::Acquire) {
        return ServiceReconnectResult::Busy;
    }
    match run_request(store, stop) {
        Ok(result) => result,
        Err(err) => {
            store.append_log("WARN", &format!("服务重连请求不可用：{err:#}"));
            ServiceReconnectResult::Unavailable
        }
    }
}

fn is_sharing_violation(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|io_err| io_err.raw_os_error() == Some(32))
    })
}

fn wait_for_guard_state_lock(
    store: &Store,
    stop: &AtomicBool,
    deadline: Instant,
) -> Result<Option<File>> {
    while !stop.load(Ordering::Acquire) {
        match store.lock_guard_state() {
            Ok(lock) => return Ok(Some(lock)),
            Err(err) if is_sharing_violation(&err) => {
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                thread::sleep(LOCK_RETRY_INTERVAL);
            }
            Err(err) => return Err(err),
        }
    }
    Ok(None)
}

fn run_request(store: &Store, stop: &AtomicBool) -> Result<ServiceReconnectResult> {
    let _pins = store.pin_storage()?;
    store.verify_runtime_storage()?;
    let _request_lock = match store.lock_reconnect_request() {
        Ok(lock) => lock,
        Err(err) if is_sharing_violation(&err) => return Ok(ServiceReconnectResult::Busy),
        Err(err) => return Err(err),
    };
    let deadline = Instant::now() + RECONNECT_TIMEOUT;
    let request = {
        let Some(_state) = wait_for_guard_state_lock(store, stop, deadline)? else {
            return Ok(if stop.load(Ordering::Acquire) {
                ServiceReconnectResult::Busy
            } else {
                ServiceReconnectResult::TimedOut
            });
        };
        if stop.load(Ordering::Acquire) {
            return Ok(ServiceReconnectResult::Busy);
        }
        store.write_reconnect_request()?
    };
    while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
        if let Some((ok, _message)) = store.read_reconnect_reply(&request)? {
            return Ok(if ok {
                ServiceReconnectResult::Issued
            } else {
                ServiceReconnectResult::Refused
            });
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(if stop.load(Ordering::Acquire) {
        ServiceReconnectResult::Busy
    } else {
        ServiceReconnectResult::TimedOut
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_rejects_unknown_fields_and_versions_before_opening_storage() {
        let store = Store::at("invalid-test-root");
        let stop = AtomicBool::new(false);
        for bytes in [
            br#"{"version":1,"profile":"other"}"#.as_slice(),
            br#"{"version":2}"#,
            br#"{"version":1,"operation":"authenticate"}"#,
            br#"{}"#,
        ] {
            assert_eq!(
                handle(&store, bytes, &stop),
                ServiceReconnectResult::InvalidRequest
            );
        }
        assert!(!store.root().exists());
    }

    #[test]
    fn reconnect_returns_the_existing_private_delegation_reply() {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).unwrap();
        let name = format!("veyrix-reconnect-{:032x}", u128::from_be_bytes(random));
        let store = Store::at(std::env::temp_dir().join(name));
        store.ensure_dirs().unwrap();
        let (session, consumer) = store.register_reconnect_consumer().unwrap();
        let stop = AtomicBool::new(false);

        thread::scope(|scope| {
            let guardian = scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(2);
                while Instant::now() < deadline {
                    if store.reconnect_request_path().is_file()
                        && let Ok(_state) = store.lock_guard_state()
                        && let Some(request) = store.take_reconnect_request(&session).unwrap()
                    {
                        store
                            .reply_to_reconnect(&request, true, "simulated")
                            .unwrap();
                        return;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                stop.store(true, Ordering::Release);
                panic!("the delegated reconnect never reached the guardian");
            });
            let reply = run_request(&store, &stop).unwrap();
            guardian.join().unwrap();
            assert_eq!(reply, ServiceReconnectResult::Issued);
        });

        drop(consumer);
        std::fs::remove_dir_all(store.root()).unwrap();
    }

    #[test]
    fn reconnect_waits_for_in_flight_guard_state_lock_and_succeeds() {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).unwrap();
        let name = format!("veyrix-reconnect-wait-{:032x}", u128::from_be_bytes(random));
        let store = Store::at(std::env::temp_dir().join(name));
        store.ensure_dirs().unwrap();
        let (session, consumer) = store.register_reconnect_consumer().unwrap();
        let held_state_lock = store.lock_guard_state().unwrap();
        let stop = AtomicBool::new(false);

        thread::scope(|scope| {
            let store_ref = &store;
            let stop_ref = &stop;
            let session_ref = &session;
            let guardian = scope.spawn(move || {
                // Simulate MonitorEngine::tick() holding guard_state.lock across probes.
                thread::sleep(Duration::from_millis(180));
                drop(held_state_lock);

                let deadline = Instant::now() + Duration::from_secs(2);
                while Instant::now() < deadline {
                    if store_ref.reconnect_request_path().is_file()
                        && let Ok(_state) = store_ref.lock_guard_state()
                        && let Some(request) =
                            store_ref.take_reconnect_request(session_ref).unwrap()
                    {
                        store_ref
                            .reply_to_reconnect(&request, true, "simulated")
                            .unwrap();
                        return;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                stop_ref.store(true, Ordering::Release);
                panic!("the delegated reconnect never reached the guardian after lock release");
            });
            let reply = run_request(&store, &stop).unwrap();
            guardian.join().unwrap();
            assert_eq!(reply, ServiceReconnectResult::Issued);
        });

        drop(consumer);
        std::fs::remove_dir_all(store.root()).unwrap();
    }

    #[test]
    fn reconnect_returns_busy_when_another_reconnect_is_in_flight() {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).unwrap();
        let name = format!("veyrix-reconnect-busy-{:032x}", u128::from_be_bytes(random));
        let store = Store::at(std::env::temp_dir().join(name));
        store.ensure_dirs().unwrap();
        let _active_request = store.lock_reconnect_request().unwrap();
        let stop = AtomicBool::new(false);

        let reply = run_request(&store, &stop).unwrap();
        assert_eq!(reply, ServiceReconnectResult::Busy);

        drop(_active_request);
        std::fs::remove_dir_all(store.root()).unwrap();
    }
}
